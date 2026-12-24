//! What goes to the database in one round trip, and what the connections see of each other.

use crate::common::{self, DRIVERS};
use crate::races::{at_once, call};
use crate::sqlite::{V1, V2, databases, edit, ns, rows, setup_on, t, txt};
use indexmap::IndexMap;
use shadow_db::SqlTables;
use shadow_db::driver::{Answer, Cmp, ColumnSpec, Conflict, Database, Expr, Failed, Kind, Lock, SqlDriver, SqlRow, SqlValue, Stmt, Why, open_database};
use shadow_runtime::co;
use shadow_runtime::eval::BUSY;
use shadow_runtime::net::IO_TIMEOUT;
use shadow_runtime::value::{Value, show_value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const APP: &str = r#"
type Mark = { n: Int, text: Text }
table marks: Table<Text, Mark>

fn set(k: Text, n: Int): Unit / {Db} { Table.put(marks, k, Mark { n, text: "" }) }
fn add(k: Text, n: Int): Bool / {Db} { Table.insert(marks, k, Mark { n, text: "" }) }
fn drop(k: Text): Unit / {Db} { Table.delete(marks, k) }
fn up(k: Text): Unit / {Db} { Table.update(marks, k, fn(m) => Option.map(m, fn(x) => Mark { ..x, n: x.n + 1 })); () }
fn get(k: Text): Int / {Db} { Option.withDefault(Option.map(Table.get(marks, k), fn(m) => m.n), 0) }
fn count(): Int / {Db} { Table.count(marks) }

// Two rows that change together.
fn both(n: Int): Bool / {Db} { Option.isSome(Table.atomic(fn() => { set("a", n); set("b", n) })) }
fn pair(): List<Int> / {Db} { List.map(Table.getMany(marks, ["a", "b"]), fn(m) => Option.withDefault(Option.map(m, fn(x) => x.n), 0)) }

// Writes n rows in one transaction, and takes them back unless `keep`.
fn fill(first: Int, n: Int, text: Text, keep: Bool): Bool / {Db} {
  let r = catch(fn() => Table.atomic(fn() => {
    List.fold(List.range(first, first + n), (), fn(acc, i) => Table.put(marks, Int.toText(i), Mark { n: i, text }));
    if keep { () } else { Fail.fail("not kept") }
  }));
  r == Ok(Some(()))
}
"#;

/// How many statements each round trip took along, and what the next one fails with.
type Trips = Arc<Mutex<(Vec<usize>, Option<Failed>)>>;

/// A database that notes the round trips to it.
struct Noting<T> {
    to: T,
    trips: Trips,
}

impl Database for Noting<Box<dyn Database>> {
    fn engine(&self) -> &'static str {
        self.to.engine()
    }
    fn where_(&self) -> &str {
        self.to.where_()
    }
    fn connect(&self) -> Result<Box<dyn SqlDriver>, String> {
        Ok(Box::new(Noting { to: self.to.connect()?, trips: self.trips.clone() }))
    }
    fn reader(&self) -> Result<Box<dyn SqlDriver>, String> {
        Ok(Box::new(Noting { to: self.to.reader()?, trips: self.trips.clone() }))
    }
    fn close(&self) -> Result<(), String> {
        self.to.close()
    }
}

impl SqlDriver for Noting<Box<dyn SqlDriver>> {
    fn run_all(&mut self, all: &[Stmt]) -> Result<Vec<Answer>, Failed> {
        let mut trips = self.trips.lock().unwrap();
        trips.0.push(all.len());
        trips.1.take().map_or_else(|| self.to.run_all(all), Err)
    }
    fn inspect(&mut self, sql: &str) -> Result<Vec<SqlRow>, String> {
        self.to.inspect(sql)
    }
}

#[test]
fn an_operation_takes_one_round_trip() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, APP, false);
        let ns = ns(&fx.defs);
        fx.call(&ns["set"], vec![t("a"), Value::Int(1)]);
        let trips = Trips::default();
        let tables = SqlTables::open(Box::new(Noting { to: fx.open(), trips: trips.clone() }), fx.defs.clone(), "prod", None);
        let tables = Arc::new(tables.unwrap_or_else(|e| panic!("{}", e.message())));
        let run = |f: &str, args: Vec<Value>| {
            trips.lock().unwrap().0.clear();
            let v = call(&fx, tables.clone(), &ns[f], args).map_or_else(|e| e.message().to_string(), |v| show_value(&v));
            (v, trips.lock().unwrap().0.clone())
        };
        let engine = fx.engine();
        // The first use of a table finds out how the database holds it.
        assert_eq!(run("get", vec![t("a")]).0, "1", "{engine}");
        let a = |n: i64| vec![t("a"), Value::Int(n)];
        for (f, args, gives, takes) in [
            ("get", vec![t("a")], "1", vec![2]),
            ("count", vec![], "1", vec![2]),
            ("set", a(2), "()", vec![4]),
            ("add", a(3), "false", vec![4]),
            ("add", vec![t("b"), Value::Int(4)], "true", vec![4]),
            ("drop", vec![t("b")], "()", vec![4]),
            // What a transaction only writes goes along with its end, and before that is one for each read.
            ("both", vec![Value::Int(5)], "true", vec![5]),
            ("up", vec![t("a")], "()", vec![3, 2]),
            ("pair", vec![], "[6, 5]", vec![2]),
            // Many go in parts, and so do big ones.
            ("fill", vec![Value::Int(0), Value::Int(250), t("small"), Value::Bool(true)], "true", vec![100, 100, 53]),
            ("fill", vec![Value::Int(250), Value::Int(10), t(&"b".repeat(300_000)), Value::Bool(true)], "true", vec![5, 3, 3, 2]),
            ("count", vec![], "262", vec![2]),
            // What went out before is taken back; what still waits never goes.
            ("fill", vec![Value::Int(300), Value::Int(150), t(""), Value::Bool(false)], "false", vec![100, 1]),
            ("fill", vec![Value::Int(300), Value::Int(50), t(""), Value::Bool(false)], "false", vec![]),
            ("count", vec![], "262", vec![2]),
        ] {
            assert_eq!(run(f, args), (gives.to_string(), takes), "{engine}: {f}");
        }
        // A read that fails looks at the table and asks again, unless it took too long.
        trips.lock().unwrap().1 = Some("gone".to_string().into());
        assert_eq!(run("get", vec![t("a")]), ("6".to_string(), vec![2, 3, 1]), "{engine}");
        trips.lock().unwrap().1 = Some(Failed { message: "too slow".into(), why: Why::Slow });
        assert_eq!(run("get", vec![t("a")]), ("too slow".to_string(), vec![2]), "{engine}");
    }
}

#[test]
fn a_read_sees_whole_transactions_and_the_writes_before_it() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, APP, false);
        let ns = ns(&fx.defs);
        let run = |f: &str, args: Vec<Value>| show_value(&call(&fx, fx.tables.clone(), &ns[f], args).unwrap_or_else(|e| panic!("{f}: {}", e.message())));
        run("both", vec![Value::Int(0)]);
        at_once(6, |i| {
            for n in 1..=50 {
                if i < 2 {
                    run("both", vec![Value::Int(n)]);
                    continue;
                }
                let pair = run("pair", vec![]);
                let (a, b) = pair.trim_matches(['[', ']']).split_once(", ").unwrap();
                assert_eq!(a, b, "{}", fx.engine());
                let own = format!("own {i}");
                run("set", vec![t(&own), Value::Int(n)]);
                assert_eq!(run("get", vec![t(&own)]), n.to_string(), "{}", fx.engine());
            }
        });
    }
}

/// Another server brings a table to a new version's shape. This one still knows it as it was, and
/// goes on with the old version's code.
#[test]
fn a_table_changed_by_another_server() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, V1, false);
        let v1 = ns(&fx.defs);
        assert!(fx.call(&v1["add"], vec![t("a"), t("https://a")]).truthy());
        assert_eq!(fx.call(&v1["count"], vec![]).as_int(), Some(1));
        edit(&fx.defs, V2, vec![(shadow_core::short_hash(&v1["Link"]), "LinkV1".into())]);
        let v2 = ns(&fx.defs);
        let other = SqlTables::open(fx.open(), fx.defs.clone(), "prod", None).unwrap_or_else(|e| panic!("{}", e.message()));
        let entries: IndexMap<String, String> = [("add".to_string(), v2["add"].clone())].into_iter().collect();
        assert_eq!(other.prepare(&entries, "v2", &[], &[]).unwrap()[0].action, "migrated");

        assert!(show_value(&fx.call(&v1["get"], vec![t("a")])).contains("hits: 0, url: \"https://a\" }"), "{}", fx.engine());
        fx.call(&v1["hit"], vec![t("a")]);
        assert!(!fx.call(&v1["add"], vec![t("a"), t("https://other")]).truthy());
        assert!(fx.call(&v1["add"], vec![t("b"), t("https://b")]).truthy());
        assert!(fx.call(&v2["add"], vec![t("c"), t("https://c")]).truthy());
        assert_eq!(
            rows(&mut fx.peek(), "SELECT url, hits, title FROM links ORDER BY url"),
            [("https://a", 1, ""), ("https://b", 0, ""), ("https://c", 0, "new")].map(|(url, hits, title)| vec![txt(url), SqlValue::Int(hits), txt(title)]),
            "{}",
            fx.engine()
        );
    }
}

fn column(name: &str, kind: Kind) -> ColumnSpec {
    ColumnSpec { name: name.into(), kind, nullable: false }
}

/// A table of numbers under numbers, `n` in the column named so.
fn make(name: &str) -> [Stmt; 3] {
    let columns = vec![column("k", Kind::Int), column(name, Kind::Int)];
    [Stmt::Drop { table: "t".into(), if_exists: true }, Stmt::Create { table: "t".into(), columns, key: vec!["k".into()], if_missing: false }, add(1, name, 10)]
}

fn add(k: i64, name: &str, n: i64) -> Stmt {
    let values = vec![SqlValue::Int(k), SqlValue::Int(n)];
    Stmt::Insert { table: "t".into(), columns: vec!["k".into(), name.into()], values, key: vec!["k".into()], conflict: Conflict::Fail }
}

fn select(name: &str, cond: Expr) -> Stmt {
    Stmt::Select { table: "t".into(), columns: vec![name.into()], cond, order: vec![], limit: None, offset: 0 }
}

fn is(col: &str, kind: Kind, value: SqlValue) -> Expr {
    Expr::Cmp { col: col.into(), kind, op: Cmp::Eq, value }
}

fn expect(k: i64) -> Stmt {
    Stmt::Expect { table: "t".into(), cond: is("k", Kind::Int, SqlValue::Int(k)) }
}

fn numbers(a: &Answer, name: &str) -> Vec<SqlValue> {
    a.rows.iter().map(|r| r[name].clone()).collect()
}

#[test]
fn statements_run_together_fail_together() {
    for (url, _dir) in databases() {
        let mut c = open_database(&url, &DRIVERS, None, None).unwrap().connect().unwrap();
        c.run_all(&make("n")).unwrap();
        let did = c.run_all(&[select("n", Expr::True), expect(1), add(2, "n", 20)]).unwrap();
        assert_eq!((did.len(), numbers(&did[0], "n"), did[2].changed), (3, vec![SqlValue::Int(10)], 1));

        let e = c.run_all(&[add(3, "n", 30), expect(9), add(4, "n", 40)]).unwrap_err();
        assert_eq!(e.why, Why::Unmet, "{e:?}");
        let e = c.run_all(&[add(3, "n", 30), add(1, "n", 11), expect(1)]).unwrap_err();
        assert!(matches!(e.why, Why::Other | Why::Alike { .. }), "{e:?}");
        assert_eq!(c.run(&select("n", Expr::True)).unwrap().rows.len(), 2, "none of them went in");

        // In a transaction, what fails takes back all of it.
        let begin = Stmt::Begin { lock: Lock::Setup, isolated: true };
        c.run_all(&[begin, add(3, "n", 30)]).unwrap();
        assert_eq!(c.run(&expect(9)).unwrap_err().why, Why::Unmet);
        c.run(&Stmt::Rollback).unwrap();
        assert_eq!(c.run(&select("n", Expr::True)).unwrap().rows.len(), 2);
    }
}

/// A migration puts another table in the place of the one that a read waits for. As of before the
/// migration that table is empty, and so it is for the read in a database set to show a whole
/// transaction one moment.
#[test]
fn a_read_that_waited_for_a_migration() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let name = url.rsplit('/').next().and_then(|n| n.split('?').next()).unwrap();
    let open = || open_database(&url, &DRIVERS, None, None).unwrap();
    for level in ["read committed", "repeatable read", "serializable"] {
        open().connect().unwrap().inspect(&format!("ALTER DATABASE {name} SET default_transaction_isolation = '{level}'")).unwrap();
        let db = open();
        let (mut w, mut r, mut look) = (db.connect().unwrap(), db.connect().unwrap(), db.connect().unwrap());
        let table = [&[Stmt::Begin { lock: Lock::Setup, isolated: false }][..], &make("n"), &[Stmt::Commit]].concat();
        w.run_all(&table).unwrap();
        w.inspect("DROP TABLE IF EXISTS held").unwrap();
        w.inspect("CREATE TABLE held AS SELECT 1 AS k").unwrap();
        let held = Stmt::Expect { table: "held".into(), cond: is("k", Kind::Int, SqlValue::Int(1)) };

        // A migration that isn't done yet.
        w.run_all(&table[..4]).unwrap();
        w.inspect("UPDATE held SET k = 2").unwrap();
        let did = std::thread::scope(|s| {
            let read = s.spawn(|| r.run_all(&[select("n", Expr::True), held]));
            let waits = "SELECT 1 AS n FROM pg_locks l JOIN pg_database d ON d.oid = l.database WHERE NOT l.granted AND d.datname = current_database()";
            while !read.is_finished() && look.inspect(waits).unwrap().is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
            w.run(&Stmt::Commit).unwrap();
            read.join().unwrap()
        });
        assert!(did.is_err(), "{level}: {did:?}");
    }
    // Such a database only takes more round trips.
    let fx = setup_on(url.clone(), None, APP, false);
    let ns = ns(&fx.defs);
    fx.call(&ns["set"], vec![t("a"), Value::Int(1)]);
    assert_eq!(fx.call(&ns["get"], vec![t("a")]).as_int(), Some(1));
    assert_eq!(fx.call(&ns["count"], vec![]).as_int(), Some(1));
}

/// SQLite connections find out only on the way to a table that another has changed it.
#[test]
fn a_reader_finds_a_table_changed() {
    for (url, _dir) in databases() {
        let db = open_database(&url, &DRIVERS, None, None).unwrap();
        let (mut w, mut r) = (db.connect().unwrap(), db.reader().unwrap());
        // The third differs from the second only in its case.
        for name in ["first", "Second", "second"] {
            w.run_all(&make(name)).unwrap();
            assert_eq!(numbers(&r.run(&select(name, Expr::True)).unwrap(), name), [SqlValue::Int(10)], "{url}");
        }
        assert!(r.run(&select("first", Expr::True)).is_err(), "{url}: a name isn't read as a text");
    }
}

/// A Postgres server that can't send an answer on, because it isn't read yet, reads nothing more.
#[test]
fn big_questions_after_a_big_answer() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let mut c = open_database(&url, &DRIVERS, None, None).unwrap().connect().unwrap();
    let columns = vec![column("k", Kind::Int), column("text", Kind::Text)];
    c.run(&Stmt::Create { table: "t".into(), columns: columns.clone(), key: vec!["k".into()], if_missing: false }).unwrap();
    let mb = "m".repeat(1 << 20);
    for k in [0, 10] {
        let rows = (k..k + 10).map(|k| vec![SqlValue::Int(k), txt(&mb)]).collect();
        c.run(&Stmt::InsertMany { table: "t".into(), columns: columns.clone(), rows }).unwrap();
    }
    let mut all = vec![select("text", Expr::True)];
    all.extend((0..10).map(|i| select("k", Expr::And(vec![is("text", Kind::Text, txt(&mb)), is("k", Kind::Int, SqlValue::Int(i))]))));
    all.push(expect(19));
    let did = c.run_all(&all).unwrap();
    assert_eq!((did.len(), did[0].rows.len(), numbers(&did[10], "k")), (12, 20, vec![SqlValue::Int(9)]));
    // One of a later part can fail too, and the connection goes on.
    all.push(expect(20));
    all.push(select("text", Expr::True));
    assert_eq!(c.run_all(&all).unwrap_err().why, Why::Unmet);
    assert_eq!(c.run(&select("k", Expr::True)).unwrap().rows.len(), 20);
}

/// Postgres ends a transaction in which something failed with a rollback, also when it is told to
/// commit. That is an error, and the connection goes on.
#[test]
fn a_commit_of_what_had_failed() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let mut c = open_database(&url, &DRIVERS, None, None).unwrap().connect().unwrap();
    c.run_all(&make("n")).unwrap();
    for commit in [vec![Stmt::Commit], vec![expect(1), Stmt::Commit]] {
        c.run_all(&[Stmt::Begin { lock: Lock::Setup, isolated: true }, add(7, "n", 70)]).unwrap();
        assert_eq!(c.run(&expect(9)).unwrap_err().why, Why::Unmet);
        let e = c.run_all(&commit).unwrap_err();
        assert!(e.message.contains("25P02"), "{}", e.message);
        c.run(&Stmt::Rollback).unwrap();
        assert_eq!(numbers(&c.run(&select("n", Expr::True)).unwrap(), "n"), [SqlValue::Int(10)]);
    }
}

/// A connection that the server closed answers nothing, so a read asks on another.
#[test]
fn a_read_whose_connection_is_gone() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let fx = setup_on(url, None, APP, false);
    let ns = ns(&fx.defs);
    let get = || fx.call(&ns["get"], vec![t("a")]).as_int();
    fx.call(&ns["set"], vec![t("a"), Value::Int(1)]);
    assert_eq!(get(), Some(1));
    let mut c = fx.peek();
    let gone =
        c.inspect("SELECT pg_terminate_backend(pid) AS gone FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()").unwrap();
    assert!(!gone.is_empty());
    assert_eq!(get(), Some(1));
    fx.call(&ns["set"], vec![t("a"), Value::Int(2)]);
    assert_eq!(get(), Some(2));
}

/// What a row holds comes back, a lot of it too, however the database is set to write bytes and to
/// take text. And others find the same text there.
#[test]
fn what_a_row_holds_whatever_the_settings() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let name = url.rsplit('/').next().and_then(|n| n.split('?').next()).unwrap();
    let app = r#"
type Blob = { data: Bytes, text: Text }
table blobs: Table<Text, Blob>

fn put(k: Text, data: Bytes, text: Text): Unit / {Db} { Table.put(blobs, k, Blob { data, text }) }
fn same(k: Text, data: Bytes, text: Text): Bool / {Db} { Table.get(blobs, k) == Some(Blob { data, text }) }
fn count(): Int / {Db} { List.length(Table.rows(blobs)) }
"#;
    let all: Vec<u8> = (0..=255).collect();
    let rows = [("all", all, "ÉCOLE \\ '😀'"), ("none", vec![], ""), ("like hex", br"\x41\\101".to_vec(), r"\x41"), ("big", vec![b'\\'; 3 << 20], "")];
    for set in ["bytea_output = 'hex'", "bytea_output = 'escape'", "client_encoding = 'LATIN1'"] {
        let admin = open_database(&url, &DRIVERS, None, None).unwrap();
        admin.connect().unwrap().inspect(&format!("ALTER DATABASE {name} SET {set}")).unwrap();
        let fx = setup_on(url.clone(), None, app, false);
        let ns = ns(&fx.defs);
        for f in ["put", "same"] {
            for (k, data, text) in &rows {
                let did = fx.call(&ns[f], vec![t(k), Value::Bytes(Arc::new(data.clone())), t(text)]);
                assert!(f == "put" || did.truthy(), "{set}: {k}");
            }
        }
        assert_eq!(fx.call(&ns["count"], vec![]).as_int(), Some(4), "{set}");
        let letters = fx.peek().inspect("SELECT length(text) AS n FROM blobs WHERE key = 'all'").unwrap();
        assert_eq!(letters[0]["n"], SqlValue::Int(11), "{set}");
    }
}

/// A read is dropped while it waits, as in a branch of a `Task` that is stopped. What is left of
/// its answer isn't the next one's: that has a connection of its own.
#[test]
fn a_read_that_is_dropped_part_way() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let db: Arc<dyn Database> = Arc::from(open_database(&format!("{url}&pool=1"), &DRIVERS, None, None).unwrap());
    let columns = vec![column("k", Kind::Int), column("n", Kind::Int)];
    let rows = (2..=6_000).map(|k| vec![SqlValue::Int(k), SqlValue::Int(k)]).collect();
    db.connect().unwrap().run_all(&[&make("n")[..], &[Stmt::InsertMany { table: "t".into(), columns, rows }]].concat()).unwrap();
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio.block_on(async {
        let (t0, mut stopped) = (Instant::now(), 0);
        for ms in 0..12 {
            let (of, next) = (db.clone(), db.clone());
            let read = co::run(move || of.connect().unwrap().run(&select("n", Expr::True)).unwrap().rows.len());
            match tokio::time::timeout(Duration::from_millis(ms), read).await {
                Ok(all) => assert_eq!(all.unwrap(), 6_000),
                Err(_) => stopped += 1,
            }
            let one = co::run(move || next.connect().unwrap().run(&select("n", is("k", Kind::Int, SqlValue::Int(1)))).unwrap());
            assert_eq!(numbers(&one.await.unwrap(), "n"), [SqlValue::Int(10)], "after {ms} ms");
        }
        assert!(stopped > 0);
        // Nobody waits for what the driver can't make sense of.
        assert!(t0.elapsed() < Duration::from_secs(4), "{:?}", t0.elapsed());
    });
}

/// Ends the connections of others to this database, and waits until they are gone.
const END_ALL: &str = "SELECT pg_terminate_backend(pid, 5000) AS gone FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()";

/// The database closed every connection of the pool a moment ago, as when it restarts.
#[test]
fn a_write_after_the_database_restarted() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let fx = setup_on(url, None, APP, false);
    let ns = ns(&fx.defs);
    let set = |key: String, n: i64| fx.call(&ns["set"], vec![t(&key), Value::Int(n)]);
    for n in 1..=3 {
        at_once(4, |i| set(i.to_string(), n));
        assert!(!fx.peek().inspect(END_ALL).unwrap().is_empty());
        at_once(4, |i| set(i.to_string(), 10 * n));
        assert_eq!(fx.call(&ns["get"], vec![t("3")]).as_int(), Some(10 * n));
    }
}

/// A pool has as many connections as it was told to, and what a sign-in that failed opened is
/// closed: once the database lets it in again, it goes on.
#[test]
fn a_pool_that_was_kept_out() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let name = url.rsplit('/').next().and_then(|n| n.split('?').next()).unwrap();
    let mut admin = open_database(&url.replace(name, "trusty"), &DRIVERS, None, None).unwrap().connect().unwrap();
    let db = open_database(&format!("{url}&pool=35"), &DRIVERS, None, None).unwrap();
    let all: Vec<_> = (0..35).map(|_| db.connect().unwrap_or_else(|e| panic!("{e}"))).collect();
    drop(all);
    db.connect().unwrap().inspect(END_ALL).unwrap();
    admin.inspect(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).unwrap();
    db.connect().unwrap().inspect("SELECT pg_terminate_backend(pg_backend_pid())").unwrap_err();
    for _ in 0..40 {
        let e = db.connect().err().unwrap();
        assert!(e.contains("55000"), "{e}");
    }
    admin.inspect(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).unwrap();
    db.connect().unwrap_or_else(|e| panic!("{e}")).inspect("SELECT 1 AS n").unwrap();
}

/// While another server is at a migration, for longer than the driver waits for any other answer:
/// a server that starts finds its tables and reads them, a write fails and doesn't go in later, and
/// the next migration waits its turn.
#[test]
fn a_long_migration_by_another_server() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let fx = setup_on(url.clone(), None, APP, false);
    let ns = ns(&fx.defs);
    fx.call(&ns["set"], vec![t("a"), Value::Int(1)]);
    let begin = Stmt::Begin { lock: Lock::Migration, isolated: false };
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let (mut one, mut next) = (db.connect().unwrap(), db.connect().unwrap());
    one.run(&begin).unwrap();
    let t0 = Instant::now();
    std::thread::scope(|s| {
        let waits = s.spawn(|| next.run_all(&[begin.clone(), Stmt::Rollback]).map(|_| t0.elapsed()));
        let new = SqlTables::open(fx.open(), fx.defs.clone(), "prod", None).unwrap_or_else(|e| panic!("{}", e.message()));
        assert_eq!(call(&fx, Arc::new(new), &ns["get"], vec![t("a")]).unwrap().as_int(), Some(1));
        assert!(t0.elapsed() < Duration::from_secs(10));
        let e = call(&fx, fx.tables.clone(), &ns["set"], vec![t("a"), Value::Int(2)]).unwrap_err();
        assert_eq!(e.code, BUSY, "{}", e.message());
        let more_than_usual = IO_TIMEOUT + Duration::from_millis(1_500);
        std::thread::sleep(more_than_usual.saturating_sub(t0.elapsed()));
        one.run(&Stmt::Rollback).unwrap();
        assert!(waits.join().unwrap().unwrap() >= more_than_usual);
    });
    assert_eq!(fx.call(&ns["get"], vec![t("a")]).as_int(), Some(1));
}

/// SQLite has one writer at a time. Another program may be it for longer than a write waits.
#[test]
fn a_file_that_another_program_writes_to() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite:{}", dir.path().join("app.db").display());
    let connect = || open_database(&url, &DRIVERS, None, None).unwrap().connect().unwrap_or_else(|e| panic!("{e}"));
    let (mut other, mut mine) = (connect(), connect());
    let begin = Stmt::Begin { lock: Lock::Migration, isolated: false };
    other.run(&begin).unwrap();
    mine.inspect("PRAGMA busy_timeout = 1").unwrap();
    assert_eq!(mine.run(&begin).unwrap_err().why, Why::Locked);
    other.run(&Stmt::Rollback).unwrap();
    mine.run(&begin).unwrap();
}
