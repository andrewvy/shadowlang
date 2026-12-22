//! Transactions that run at the same time: each goes in as if it had run alone, or runs again.

use crate::sqlite::{Fx, databases, edit, ns, setup_on};
use indexmap::IndexMap;
use shadow_runtime::atomic::Transaction;
use shadow_runtime::co;
use shadow_runtime::eval::{EffectHandler, Error, Runtime, RuntimeOptions};
use shadow_runtime::tables::block_on;
use shadow_runtime::value::{Str, Value, show_value};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(20);

const APP: &str = r#"
type Seat = { show: Text, who: Int }
table seats: Table<Text, Seat>
type Tally = { n: Int }
table tallies: Table<Text, Tally>
type Price = { cents: Int }
table prices: Table<Text, Price>
type Sale = { item: Text, cents: Int }
table sales: Table<Text, Sale>

// A show has two seats, and rows nobody has made yet are what says whether one is free.
fn book(show: Text, who: Int): Bool / {Db, Fail<Text>} {
  db.atomic(fn() => {
    let taken = db.from(seats) |> db.where(db.eq(.show, show)) |> db.count;
    if taken < 2 { Table.put(seats, "${show} ${Int.toText(who)}", Seat { show, who }); true } else { false }
  })
}
fn booked(show: Text): Int / {Db} { db.from(seats) |> db.where(db.eq(.show, show)) |> db.count }

fn tally(k: Text): Int / {Db} { Option.withDefault(Option.map(Table.get(tallies, k), fn(t) => t.n), 0) }
fn addInside(k: Text, times: Int): Unit / {Db, Fail<Text>} {
  List.fold(List.range(0, times), (), fn(acc, i) => db.atomic(fn() => Table.put(tallies, k, Tally { n: tally(k) + 1 })))
}
fn addAlone(k: Text, times: Int): Unit / {Db} {
  List.fold(List.range(0, times), (), fn(acc, i) => { Table.update(tallies, k, fn(t) => Some(Tally { n: Option.withDefault(Option.map(t, fn(x) => x.n), 0) + 1 })); () })
}
fn overwrite(k: Text, times: Int): Unit / {Db} { List.fold(List.range(0, times), (), fn(acc, i) => Table.put(tallies, k, Tally { n: i })) }

fn setPrice(item: Text, cents: Int): Unit / {Db} { Table.put(prices, item, Price { cents: cents }) }
fn price(item: Text): Int / {Db} { Option.withDefault(Option.map(Table.get(prices, item), fn(p) => p.cents), 0) }
fn sell(id: Text, item: Text): Int / {Db, Log, Fail<Text>} {
  db.atomic(fn() => {
    let cents = price(item);
    Log.info("priced");
    Table.put(sales, id, Sale { item, cents });
    cents
  })
}
fn saleCents(): List<Int> / {Db} { List.map(Table.rows(sales), fn(s) => s.cents) }
// After a change of price: every sale made at the old one gets the new one.
fn reprice(item: Text): Int / {Db, Fail<Text>} {
  db.atomic(fn() => {
    let now = price(item);
    let old = List.filter(Table.keys(sales), fn(k) => Table.get(sales, k) != Some(Sale { item, cents: now }));
    List.fold(old, (), fn(acc, k) => Table.put(sales, k, Sale { item, cents: now }));
    List.length(old)
  })
}

// Each part takes back only what it did itself, and rows it made show in queries.
fn parts(): List<Int> / {Db, Fail<Text>} {
  db.atomic(fn() => {
    setPrice("a", 1);
    let failed = catch(fn() => db.atomic(fn() => {
      setPrice("a", 2);
      setPrice("b", 2);
      let r = catch(fn() => db.atomic(fn() => { setPrice("c", 3); Fail.fail("inner") }));
      Fail.fail(Int.toText(db.count(db.from(prices))))
    }));
    db.atomic(fn() => setPrice("d", 4));
    let seen = match failed { Err(n) => Option.withDefault(Text.toInt(n), 0), Ok(x) => 0 };
    [seen, price("a"), price("b"), price("c"), price("d"), db.count(db.from(prices) |> db.where(db.gt(.cents, 0)))]
  })
}
"#;

fn app() -> String {
    let lib = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../libs/db/db.shd")).unwrap();
    format!("{lib}\n{APP}\n")
}

pub fn call(fx: &Fx, handler: Arc<dyn EffectHandler>, h: &str, args: Vec<Value>) -> Result<Value, Error> {
    Runtime::new(fx.defs.clone(), RuntimeOptions { handler, granted: None, fuel: None }).call(h, args)
}

/// Run `f` on this many threads at once; what each gave.
pub fn at_once<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let start = Barrier::new(n);
    std::thread::scope(|s| {
        let all: Vec<_> = (0..n)
            .map(|i| {
                let (start, f) = (&start, &f);
                s.spawn(move || {
                    start.wait();
                    f(i)
                })
            })
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

#[test]
fn a_seat_is_sold_once() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, &app(), false);
        let ns = ns(&fx.defs);
        for show in ["mon", "tue", "wed"] {
            let won = at_once(12, |i| show_value(&call(&fx, fx.tables.clone(), &ns["book"], vec![Value::text(show), Value::Int(i as i64)]).unwrap()));
            assert_eq!(won.iter().filter(|w| *w == "true").count(), 2, "{}: {won:?}", fx.engine());
            assert_eq!(fx.call(&ns["booked"], vec![Value::text(show)]).as_int(), Some(2), "{}", fx.engine());
        }
    }
}

#[test]
fn no_addition_is_lost() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, &app(), false);
        let ns = ns(&fx.defs);
        // Some add inside a transaction and some with one operation, all to the same row, while
        // others keep writing one of their own.
        at_once(9, |i| {
            let (f, k) = [("addInside", "hits"), ("addAlone", "hits"), ("overwrite", "last")][i % 3];
            call(&fx, fx.tables.clone(), &ns[f], vec![Value::text(k), Value::Int(12)]).unwrap_or_else(|e| panic!("{} {f}: {}", fx.engine(), e.message()));
        });
        assert_eq!(fx.call(&ns["tally"], vec![Value::text("hits")]).as_int(), Some(72), "{}", fx.engine());
        assert_eq!(fx.call(&ns["tally"], vec![Value::text("last")]).as_int(), Some(11), "{}", fx.engine());
    }
}

#[test]
fn a_part_that_fails_takes_back_only_its_own() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, &app(), false);
        let ns = ns(&fx.defs);
        let got = call(&fx, fx.tables.clone(), &ns["parts"], vec![]).unwrap();
        assert_eq!(show_value(&got), "[2, 1, 0, 0, 4, 2]", "{}", fx.engine());
        assert_eq!(fx.call(&ns["price"], vec![Value::text("a")]).as_int(), Some(1));
        assert_eq!(fx.call(&ns["price"], vec![Value::text("b")]).as_int(), Some(0));
    }
}

#[test]
fn a_transaction_let_go_of_is_taken_back() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, &app(), false);
        let ns = ns(&fx.defs);
        // As a server runs it: a connection is closed right away only in a coroutine.
        let run = co::run(move || {
            let price = || fx.call(&ns["price"], vec![Value::text("tea")]).as_int();
            let set = |cents: i64| {
                let mut tx: Box<dyn Transaction> = fx.tables.clone().begin(0, None).unwrap();
                let row = Value::rec([(Str::from("cents"), Value::Int(cents))].into_iter().collect());
                tx.perform("Table.put", &[Value::fn_ref(&ns["prices"]), Value::text("tea"), row]).unwrap();
                tx
            };
            fx.call(&ns["setPrice"], vec![Value::text("tea"), Value::Int(3)]);
            drop(set(4));
            assert_eq!(price(), Some(3), "{}", fx.engine());
            set(5).commit().unwrap();
            assert_eq!(price(), Some(5), "{}", fx.engine());
            set(6).rollback();
            assert_eq!(price(), Some(5), "{}", fx.engine());
        });
        block_on(run).unwrap();
    }
}

/// The tables, where each `Log.info` says it was reached and waits until the test lets it go on.
struct Paced {
    fx: Arc<Fx>,
    reached: Mutex<Sender<String>>,
    go: Mutex<Receiver<()>>,
}

impl EffectHandler for Paced {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op == "Log.info" {
            let _ = self.reached.lock().unwrap().send(args[0].as_str().unwrap_or_default().to_string());
            // Once the test let go of its end, nothing waits.
            let _ = self.go.lock().unwrap().recv();
            return Ok(Value::Unit);
        }
        self.fx.tables.perform(op, args)
    }
    fn begin(self: Arc<Self>, tries: u32, row: Option<[&Value; 2]>) -> Result<Box<dyn Transaction>, Error> {
        self.fx.tables.clone().begin(tries, row)
    }
}

/// A call on a thread of its own, which waits at its first `Log.info`.
struct Sale {
    thread: std::thread::JoinHandle<String>,
    reached: Receiver<String>,
    go: Sender<()>,
}

impl Sale {
    fn start(fx: &Arc<Fx>, sell: &str, id: &str) -> Sale {
        let (tell, reached) = channel();
        let (go, wait) = channel();
        let (fx, sell, args) = (fx.clone(), sell.to_string(), vec![id.to_string(), "tea".to_string()]);
        let thread = std::thread::spawn(move || {
            let paced = Arc::new(Paced { fx: fx.clone(), reached: Mutex::new(tell), go: Mutex::new(wait) });
            let r = call(&fx, paced, &sell, args.iter().map(Value::text).collect());
            r.map(|v| show_value(&v)).unwrap_or_else(|e| format!("{}: {}", e.code, e.message()))
        });
        Sale { thread, reached, go }
    }
    /// Whether it has read the price by then.
    fn priced(&self, within: Duration) -> bool {
        self.reached.recv_timeout(within).is_ok()
    }
    /// Let it go on: what it gave.
    fn end(self) -> String {
        drop(self.go);
        self.thread.join().unwrap()
    }
}

/// A sale reads the price; then that changes, by one write on its own, and all sales are repriced.
/// The sale would go in at the old price after both, which no order of the three explains.
#[test]
fn a_write_on_its_own_counts_too() {
    let Some((url, dir)) = databases().into_iter().find(|(url, _)| url.starts_with("postgres")) else { return };
    let fx = Arc::new(setup_on(url, dir, &app(), false));
    let ns = ns(&fx.defs);
    fx.call(&ns["setPrice"], vec![Value::text("tea"), Value::Int(3)]);
    assert_eq!(Sale::start(&fx, &ns["sell"], "s0").end(), "3");
    let sale = Sale::start(&fx, &ns["sell"], "s1");
    assert!(sale.priced(LONG));
    fx.call(&ns["setPrice"], vec![Value::text("tea"), Value::Int(4)]);
    assert_eq!(call(&fx, fx.tables.clone(), &ns["reprice"], vec![Value::text("tea")]).unwrap().as_int(), Some(1));
    assert_eq!(sale.end(), "4");
    assert_eq!(show_value(&fx.call(&ns["saleCents"], vec![])), "[4, 4]");
}

/// A new version's tables wait for a transaction, and what waits for them sees them as they are then.
#[test]
fn a_migration_and_a_transaction_take_turns() {
    for (url, dir) in databases() {
        let fx = Arc::new(setup_on(url, dir, &app(), false));
        let old = ns(&fx.defs);
        fx.call(&old["setPrice"], vec![Value::text("tea"), Value::Int(3)]);
        fx.call(&old["saleCents"], vec![]);
        edit(&fx.defs, "", vec![("Sale".into(), "SaleV1".into())]);
        edit(
            &fx.defs,
            r#"
type Sale = { item: Text, cents: Int, paid: Bool }
fn saleUp(s: SaleV1): Sale { Sale { item: s.item, cents: s.cents, paid: true } }
fn saleDown(s: Sale): SaleV1 { SaleV1 { item: s.item, cents: s.cents } }
table sales: Table<Text, Sale> { from SaleV1 up saleUp down saleDown }
fn paid(): List<Bool> / {Db} { List.map(Table.rows(sales), fn(s) => s.paid) }
fn newPrice(item: Text): Int / {Db} { price(item) + List.length(Table.rows(sales)) }
"#,
            vec![],
        );
        let new = ns(&fx.defs);
        let sale = Sale::start(&fx, &old["sell"], "s1");
        assert!(sale.priced(LONG));
        let entries: IndexMap<String, String> = [("paid", "paid"), ("newPrice", "newPrice")].map(|(n, f)| (n.to_string(), new[f].clone())).into();
        let (done, swapped) = channel();
        let engine = fx.engine();
        std::thread::scope(|s| {
            s.spawn(|| {
                let steps = fx.tables.prepare(&entries, "v2", &[]).unwrap_or_else(|e| panic!("{}", e.message()));
                done.send(steps.iter().filter(|s| s.action == "migrated").map(|s| (s.table.clone(), s.rows)).collect::<Vec<_>>()).unwrap();
            });
            assert!(swapped.recv_timeout(Duration::from_millis(300)).is_err(), "{engine}: it migrated under a transaction");
            // This waits for the migration, which waits for the sale.
            let next = Sale::start(&fx, &old["sell"], "s2");
            assert!(!next.priced(Duration::from_millis(200)), "{engine}: it didn't wait");
            assert_eq!(sale.end(), "3", "{engine}");
            assert_eq!(swapped.recv_timeout(LONG).unwrap(), [("sales".to_string(), Some(1))], "{engine}");
            assert_eq!(next.end(), "3", "{engine}");
        });
        assert_eq!(show_value(&fx.call(&new["paid"], vec![])), "[true, true]", "{engine}");
    }
}
