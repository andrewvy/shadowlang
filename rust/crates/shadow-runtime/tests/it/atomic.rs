//! `Table.atomic` in the runtime (atomic.rs), on tables in memory whose transactions get in each
//! other's way when the test says so. The databases' own are tested in shadow-db.

use crate::durable::Mem;
use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::atomic::{CONFLICT, TABLE_MADE, TRIES, Transaction};
use shadow_runtime::durable::{Journal, suspended};
use shadow_runtime::eval::{is_jobs_table, rt_error};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::rules::BROKEN;
use shadow_runtime::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, Value, co};
use shadow_store::MemoryStore;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SRC: &str = r#"
table a.rows: Table<Text, Int>
origin a.site = "https://site.example"
effect Count { fn tick(): Int }

fn a.n(k: Text): Int / {Db} { match Table.get(a.rows, k) { Some(n) => n, None => 0 } }
fn a.add(k: Text): Int / {Db} { let n = a.n(k) + 1; Table.put(a.rows, k, n); n }
fn a.all(): List<Int> / {Db} { [a.n("x"), a.n("y"), a.n("z")] }

fn a.move(): Option<Int> / {Db} { Table.tryAtomic(fn() => { a.add("x"); a.add("y") }) }
fn a.failing(): Result<Option<Int>, Text> / {Db} { catch(fn() => Table.tryAtomic(fn() => { a.add("x"); Fail.fail("no") })) }
fn a.pure(): Option<Int> { Table.tryAtomic(fn() => 7) }

// A handler around the transaction sees each effect of the try that went in, once.
fn a.counted(): Int / {Db} {
  handle Table.tryAtomic(fn() => { Count.tick(); a.add("x"); Count.tick() }) with Count(n = 0) {
    tick() => resume(n, n + 1),
    return(_) => n,
  }
}

// The program's own tables, in the state of a handler: undone like a database's.
fn a.faked(): List<Int> / {Db} {
  handle {
    Table.put(a.rows, "x", 5);
    let r = catch(fn() => Table.tryAtomic(fn() => { Table.put(a.rows, "x", 6); Fail.fail("no") }));
    let n = a.n("x");
    let no: Option<Result<Int, Text>> = Table.tryAtomic(fn() => { Table.put(a.rows, "x", 6); Err("no") });
    [n, a.n("x")]
  } with Db(rows: List<DbChange> = []) {
    read(t, plan) => resume(match List.get(List.reverse(rows), 0) {
      Some(c) => match c.then { ThenPut(v) => [DbRow { key: c.key, value: v }], _ => [] },
      None => [],
    }),
    write(changes) => resume(true, List.concat(rows, changes)),
  }
}

// One inside another: only its own part is undone.
fn a.nested(): Option<Option<Int>> / {Db} {
  Table.tryAtomic(fn() => {
    a.add("x");
    let inner = catch(fn() => Table.tryAtomic(fn() => { a.add("y"); Fail.fail("no") }));
    Table.tryAtomic(fn() => a.add("z"))
  })
}
fn a.nestedCaught(): Option<Text> / {Db} {
  Table.tryAtomic(fn() => {
    a.add("x");
    match catch(fn() => Table.tryAtomic(fn() => { a.add("y"); Fail.fail("no") })) { Ok(_) => "ok", Err(e) => e }
  })
}

fn a.job(k: Text): Unit / {Db} { a.add(k); }
fn a.queues(): Option<Int> / {Db, Jobs, Events} {
  Table.tryAtomic(fn() => {
    Events.publish("rows", "changed");
    Jobs.enqueue(a.job, "x");
    Jobs.enqueueOnce("k", a.job, "y");
    Jobs.enqueueOnce("k", a.job, "z");
    let undone = catch(fn() => Table.tryAtomic(fn() => { Jobs.enqueue(a.job, "no"); Fail.fail("no") }));
    a.add("x")
  })
}
fn a.queuesNothing(): Result<Option<Int>, Text> / {Db, Jobs, Events} {
  catch(fn() => Table.tryAtomic(fn() => { Jobs.enqueue(a.job, "x"); Events.publish("rows", "changed"); Fail.fail("no") }))
}

// One that answers `Err` has come to nothing, like one that fails. `None` is an answer like others.
fn a.refuses(): Option<Result<Int, Text>> / {Db, Jobs, Events} {
  Table.tryAtomic(fn() => { Jobs.enqueue(a.job, "z"); Events.publish("rows", "changed"); a.add("x"); a.checked(a.add("y"))? + 1 |> Ok })
}
fn a.checked(n: Int): Result<Int, Text> { if n < 2 { Err("too few") } else { Ok(n) } }
fn a.refusesInside(): Option<Text> / {Db, Jobs} {
  Table.tryAtomic(fn() => {
    a.add("x");
    let no: Option<Result<Int, Text>> = Table.tryAtomic(fn() => { Jobs.enqueue(a.job, "z"); a.add("y"); Err("no") });
    a.add("z");
    match no { Some(Err(why)) => why, _ => "went in" }
  })
}
fn a.keeps(): List<Bool> / {Db} {
  let none: Option<Option<Int>> = Table.tryAtomic(fn() => { a.add("x"); None });
  let held: Option<List<Result<Int, Text>>> = Table.tryAtomic(fn() => { a.add("y"); [Err("no")] });
  [none == Some(None), held == Some([Err("no")])]
}
fn a.attempts(): Result<Result<Int, Text>, Json> / {Db} { Table.attempt(fn() => { a.sit("x", "ann"); Err("no") }) }
fn a.attemptsBroken(): Result<Result<Int, Text>, Json> / {Db} { Table.attempt(fn() => { a.plain(); Err("no") }) }
// A row may be an `Err`, and changing one to that is no refusal.
table a.checks: Table<Text, Result<Int, Text>>
fn a.fails(): List<Option<Result<Int, Text>>> / {Db} {
  let next = Table.update(a.checks, "x", fn(was) => Some(Err("down")));
  [next, Table.get(a.checks, "x")]
}

fn a.reads(): Option<Int> / {Db, Http<a.site>} { Table.tryAtomic(fn() => { Http.read(a.site, Request.get("/")); 1 }) }
fn a.sends(): Option<Int> / {Db, Net<a.site>} { Table.tryAtomic(fn() => { Http.send(a.site, Request.get("/")); 1 }) }
fn a.puts(): Option<Int> / {Db} { Table.tryAtomic(fn() => { Db.put("k", "v"); 1 }) }
fn a.starts(): Option<Int> / {Db, Workflows} { Table.tryAtomic(fn() => { Workflows.start(a.job, "x"); 1 }) }

fn a.branches(): Option<List<Int>> / {Db} {
  Table.tryAtomic(fn() => Task.all([fn() => a.add("x"), fn() => a.add("y"), fn() => match Table.tryAtomic(fn() => a.add("z")) { Some(n) => n, None => 0 }]))
}
// The transaction is a branch's own, and has branches of its own.
fn a.inBranch(): List<Text> / {Db} {
  Task.all([
    fn() => match catch(fn() => Table.tryAtomic(fn() => { Task.all([fn() => a.add("x"), fn() => a.add("x")]); Fail.fail("no") })) { Ok(_) => "went in", Err(e) => e },
    fn() => match Table.tryAtomic(fn() => Task.all([fn() => a.add("y"), fn() => a.add("y")])) { Some(ns) => Text.join(List.map(ns, Int.toText), ","), None => "gave up" },
  ])
}
// The branch that fails is not the race's answer, but its transaction can't go in.
fn a.race(): Option<Int> / {Db} { Table.tryAtomic(fn() => Task.race([fn() => a.add("x"), fn() => { a.add("y"); 7 }])) }
fn a.timeout(): Option<Option<Int>> / {Db, Clock} {
  Task.timeout(60, fn() => Table.tryAtomic(fn() => { a.add("x"); a.add("y"); a.add("z"); a.add("x"); a.add("y") }))
}
fn a.slow(): Option<Int> / {Db} { Table.tryAtomic(fn() => { a.add("x"); a.add("y"); a.add("z") }) }

fn a.up(): Option<Int> / {Db} { Table.update(a.rows, "x", fn(n) => Some(match n { Some(n) => n + 1, None => 1 })) }
fn a.upInside(): Option<Option<Int>> / {Db} { Table.tryAtomic(fn() => { a.add("x"); a.up() }) }
// A handler that answers with effects a transaction refuses.
fn a.upHandled(): Option<Int> / {Db, Http<a.site>} {
  handle a.up() with Db {
    read(t, plan) => { Http.read(a.site, Request.get("/")); resume([]) },
    write(changes) => resume(true),
  }
}

// A rule as a library gives it: no two rows are alike in this field.
type Plan = { rule: Text, paths: List<List<Text>> }
fn unique<k, r, a: Eq + Column>(f: Field<r, a>): TableRule<k, r> {
  TableRule { plan: Json.from(Plan { rule: "unique", paths: [Field.path(f)] }), tables: [] }
}
type Seat = { who: Text }
#[unique(.who)] table a.seats: Table<Text, Seat>
fn a.sit(k: Text, who: Text): Int / {Db} { Table.put(a.seats, k, Seat { who: who }); 1 }
fn a.seated(): List<Text> / {Db} { List.map(Table.rows(a.seats), fn(s: Seat) => s.who) }
fn a.said(r: Result<Int, Json>): Text { match r { Ok(n) => "${n}", Err(rule) => Json.encode(rule) } }

fn a.plain(): Int / {Db} { a.sit("x", "ann") + a.sit("y", "ann") }
fn a.fits(): Result<Int, Json> / {Db} { Table.attempt(fn() => a.sit("x", "ann") + a.sit("y", "bob") + Table.count(a.seats)) }
fn a.twice(): Result<Int, Json> / {Db} { Table.attempt(a.plain) }
fn a.reads2(): Result<Int, Json> / {Db} { Table.attempt(fn() => { a.plain(); Table.count(a.seats) }) }
fn a.failsAfter(): Result<Result<Int, Json>, Text> / {Db} { catch(fn() => Table.attempt(fn() => { a.plain(); Fail.fail("no") })) }
fn a.failsAlone(): Result<Result<Int, Json>, Text> / {Db} { catch(fn() => Table.attempt(fn() => { a.sit("x", "ann"); Fail.fail("no") })) }
fn a.returns(): Result<Int, Text> / {Db} {
  let r = Table.attempt(fn() => { a.plain(); let n = Err("early")?; Ok(n) });
  Ok(1)
}
fn a.stops(): Result<Int, Json> / {Db} { Table.attempt(fn() => a.plain() / (a.n("x") * 0)) }
fn a.other(): Result<Int, Json> / {Db} { Table.attempt(fn() => a.sit("x", "ann") / 0) }
fn a.goesOn(): Option<Text> / {Db} {
  Table.tryAtomic(fn() => {
    a.sit("x", "ann");
    let r = Table.attempt(fn() => { a.sit("y", "bob"); a.sit("z", "ann") });
    a.sit("w", "cid");
    a.said(r)
  })
}
fn a.earlier(): Option<Result<Int, Json>> / {Db} { Table.tryAtomic(fn() => { a.plain(); Table.attempt(fn() => 1) }) }
fn a.later(): Result<Int, Json> / {Db} {
  Table.attempt(fn() => { let r = Table.attempt(fn() => a.sit("x", "ann")); a.sit("y", "bob"); a.sit("z", "ann") })
}
fn a.deep(): Result<Int, Json> / {Db} {
  Table.attempt(fn() => { a.sit("x", "ann"); Table.tryAtomic(fn() => { a.sit("y", "bob"); a.sit("z", "ann") }); 5 })
}
fn a.deeper(): Option<Text> / {Db} {
  Table.tryAtomic(fn() => {
    a.sit("x", "ann");
    let r = Table.attempt(fn() => {
      a.sit("y", "bob");
      Table.tryAtomic(fn() => { a.sit("z", "cid"); Table.tryAtomic(fn() => { a.sit("v", "ann"); Table.count(a.seats) }) });
      5
    });
    a.sit("y", "dan");
    a.said(r)
  })
}
fn a.inner(): Result<Text, Json> / {Db} {
  Table.attempt(fn() => { a.sit("x", "ann"); let r = Table.attempt(fn() => a.sit("y", "ann")); a.sit("z", "bob"); a.said(r) })
}
fn a.inBranches(): Result<List<Int>, Json> / {Db} { Table.attempt(fn() => Task.all([fn() => a.sit("x", "ann"), fn() => a.sit("y", "ann")])) }
// What a handler around it saw goes back too, as if it had not run.
fn a.ticks(): Int / {Db} {
  handle { Table.attempt(fn() => { Count.tick(); a.plain() }); Count.tick() } with Count(n = 0) {
    tick() => resume(n, n + 1),
    return(_) => n,
  }
}
fn a.queuesTried(): Result<Int, Json> / {Db, Jobs, Events} {
  Table.attempt(fn() => { Jobs.enqueue(a.job, "x"); Events.publish("rows", "changed"); a.plain() })
}

// In workflows.
fn a.flow(): List<Int> / {Db, Jobs, Durable} {
  let r = Table.tryAtomic(fn() => { Jobs.enqueue(a.job, "x"); let n = a.add("x"); Task.all([fn() => a.add("y"), fn() => a.add("z")]); n });
  Durable.sleep(100);
  List.append(a.all(), match r { Some(n) => n, None => 0 })
}
fn a.flowTries(): Text / {Db, Durable} {
  let r = Table.attempt(fn() => { a.n("x"); a.sit("x", "ann"); a.sit("y", "ann") });
  let n = Table.count(a.seats);
  Durable.sleep(100);
  "${n} ${a.said(r)}"
}
fn a.flowTriesInside(): List<Text> / {Db, Durable} {
  let r = Table.tryAtomic(fn() => {
    a.sit("x", "ann");
    let no = Table.attempt(fn() => { a.n("x"); a.n("y"); Task.all([fn() => a.sit("y", "ann")]); 1 });
    let n = Table.count(a.seats);
    let yes = Table.attempt(fn() => { Task.all([fn() => a.n("x")]); a.sit("z", "bob") });
    [a.said(no), a.said(yes), "${n}, ${Table.count(a.seats)}"]
  });
  Durable.sleep(100);
  match r { Some(l) => l, None => [] }
}
fn a.flowFails(): Text / {Db, Durable} {
  let r = catch(fn() => Table.tryAtomic(fn() => if a.add("x") == 1 { Fail.fail("first") } else { "went on" }));
  Durable.sleep(100);
  match r { Ok(_) => "went in", Err(e) => e }
}
fn a.flowRefuses(): Text / {Db, Durable} {
  let r = Table.tryAtomic(fn() => if a.add("x") == 1 { Err("first") } else { Ok("went on") });
  Durable.sleep(100);
  match r { Some(Err(e)) => e, _ => "went in" }
}

// `Table.atomic` gives what its function gives.
fn a.whole(): Int / {Db} { Table.atomic(fn() => { a.add("x"); a.add("y") }) }
fn a.wholeErr(): Result<Int, Text> / {Db} { Table.atomic(fn() => { a.add("x"); Err("no") }) }
fn a.wholeInside(): Int / {Db} { Table.atomic(fn() => { a.add("x"); Table.atomic(fn() => a.add("y")) }) }
fn a.wholeCaught(): Result<Int, Text> / {Db} { catch(fn() => Table.atomic(fn() => { a.add("x"); a.add("y") })) }
fn a.flowWhole(): Int / {Db, Durable} { let n = Table.atomic(fn() => a.add("x")); Durable.sleep(100); n }
"#;

/// The tutorial's transaction, and the tables it goes on from.
const TODOS: &str = include_str!("../../../../../examples/tutorial/07-tables.shd");
const TRANSACTIONS: &str = include_str!("../../../../../examples/tutorial/17-transactions.shd");

struct Fixture {
    defs: Arc<dyn Defs>,
    ns: HashMap<String, String>,
}

fn fixture() -> Fixture {
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let store = Arc::new(MemoryStore::new());
    tokio.block_on(async {
        let mut cb = Codebase::new(store.clone());
        cb.init().await.unwrap();
        for source in [SRC, TODOS, TRANSACTIONS] {
            cb.edit("main", &EditRequest { source: Some(source.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() })
                .await
                .map_err(|e| format!("{}: {:?}", e.text, e.pos))
                .unwrap();
        }
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        for h in ns.values() {
            cb.get_def(h).await.unwrap();
        }
        let ns = ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Fixture { defs: FrozenDefs::of(&cb) as Arc<dyn Defs>, ns }
    })
}

/// Where a transaction fails: with this code, at its nth operation (from 1), or at its commit (0).
type Trouble = (&'static str, usize);

/// The test handler, whose transactions fail as `trouble` says, each in turn, and take their
/// time over every operation if `slow`. If `late`, it says like a database that a put broke a
/// rule only when it is asked something next. Logs what it is asked.
struct Racing {
    inner: Arc<TestHandler>,
    trouble: Mutex<VecDeque<Trouble>>,
    log: Arc<Mutex<Vec<String>>>,
    jobs_with_tables: bool,
    slow: Duration,
    late: bool,
}

struct Raced {
    inner: Option<Box<dyn Transaction>>,
    trouble: Option<Trouble>,
    ops: usize,
    log: Arc<Mutex<Vec<String>>>,
    slow: Duration,
    late: bool,
    /// What a put broke, and whether anyone has heard. From then on all fails until its part is undone.
    broke: Option<(Error, bool)>,
}

impl Raced {
    fn heard(&mut self) -> Result<(), Error> {
        let Some((e, heard)) = &mut self.broke else { return Ok(()) };
        *heard = true;
        Err(e.clone())
    }
    fn trouble(&self, at: usize) -> Result<(), Error> {
        match self.trouble {
            Some((code, n)) if n == at => Err(rt_error(code, "another transaction got in the way")),
            _ => Ok(()),
        }
    }
}

impl Transaction for Raced {
    fn perform(&mut self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if !self.slow.is_zero() {
            co::co_await(tokio::time::sleep(self.slow));
        }
        self.ops += 1;
        self.trouble(self.ops)?;
        if op != "Table.put" || self.broke.as_ref().is_some_and(|(_, heard)| *heard) {
            self.heard()?;
        }
        if op == "Table.write" && args[0].as_list().is_some_and(|l| l.iter().any(|c| c.as_list().is_some_and(|c| is_jobs_table(&c[0])))) {
            self.log.lock().unwrap().push("a job's row".into());
            return Ok(Value::Bool(true));
        }
        self.log.lock().unwrap().push(format!("{op} {}", args.get(1).and_then(|k| k.as_str()).unwrap_or_default()));
        match self.inner.as_mut().unwrap().perform(op, args) {
            Err(e) if self.late && op == "Table.put" && e.code == BROKEN => {
                self.broke.get_or_insert((e, false));
                Ok(Value::Unit)
            }
            r => r,
        }
    }
    fn settle(&mut self) -> Result<(), Error> {
        self.heard()
    }
    fn save(&mut self, part: usize) -> Result<(), Error> {
        self.log.lock().unwrap().push(format!("save {part}"));
        self.inner.as_mut().unwrap().save(part)
    }
    fn end(&mut self, part: usize, undo: bool) -> Result<(), Error> {
        self.log.lock().unwrap().push(format!("{} {part}", if undo { "undo" } else { "keep" }));
        self.broke.take_if(|(_, heard)| undo && *heard);
        self.inner.as_mut().unwrap().end(part, undo)
    }
    fn commit(mut self: Box<Self>) -> Result<(), Error> {
        self.trouble(0)?;
        self.heard()?;
        self.log.lock().unwrap().push("commit".into());
        self.inner.take().unwrap().commit()
    }
    fn rollback(mut self: Box<Self>) {
        self.log.lock().unwrap().push("rollback".into());
        self.inner.take().unwrap().rollback()
    }
}

impl EffectHandler for Racing {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        self.log.lock().unwrap().push(format!("outside: {op}"));
        self.inner.perform(op, args)
    }
    fn jobs_with_tables(&self) -> bool {
        self.jobs_with_tables
    }
    fn begin(self: Arc<Self>, tries: u32, row: Option<[&Value; 2]>) -> Result<Box<dyn Transaction>, Error> {
        let of = row.map_or(String::new(), |[_, k]| format!(" for {}", k.as_str().unwrap_or_default()));
        self.log.lock().unwrap().push(format!("begin {tries}{of}"));
        let inner = Some(self.inner.clone().begin(tries, row)?);
        let trouble = self.trouble.lock().unwrap().pop_front();
        Ok(Box::new(Raced { inner, trouble, ops: 0, log: self.log.clone(), slow: self.slow, late: self.late, broke: None }))
    }
}

fn racing(f: &Fixture, trouble: &[Trouble]) -> Racing {
    Racing {
        inner: Arc::new(TestHandler::new(Some(f.defs.clone()))),
        trouble: Mutex::new(trouble.iter().copied().collect()),
        log: Arc::default(),
        jobs_with_tables: false,
        slow: Duration::ZERO,
        late: false,
    }
}

/// What a call gave (or its error), and the effects it logged.
type Ran = (Result<String, String>, Vec<String>);

fn runtime(f: &Fixture, h: &Arc<Racing>, compiled: bool) -> Runtime {
    Runtime::new(f.defs.clone(), RuntimeOptions { handler: h.clone(), granted: None, fuel: Some(5_000_000) }).compiled(compiled)
}

fn call(rt: &Runtime, f: &Fixture, name: &str) -> Ran {
    let r = rt.call(&f.ns[name], vec![]);
    let shown = |v: &Value| shadow_runtime::value::show_value(v);
    let events =
        rt.events().iter().map(|e| format!("{} {}", e.op, e.args.iter().skip(1).map(shown).collect::<Vec<_>>().join(" ")).trim().to_string()).collect();
    (r.map(|v| shown(&v)).map_err(|e| format!("{}: {}", e.code, e.message())), events)
}

/// Call `name` as a test does, evaluated and compiled alike.
fn ran(f: &Fixture, name: &str, trouble: &[Trouble]) -> (Ran, Arc<Racing>) {
    let both = [false, true].map(|compiled| {
        let h = Arc::new(racing(f, trouble));
        (call(&runtime(f, &h, compiled), f, name), h)
    });
    let [(a, h), (b, h2)] = both;
    assert_eq!(a, b);
    assert_eq!(log(&h), log(&h2));
    (a, h)
}

/// Call `name` in a coroutine, as a server does.
fn served(f: &Fixture, h: &Arc<Racing>, name: &str) -> Ran {
    let (rt, hash) = (runtime(f, h, true), f.ns[name].clone());
    let f = Fixture { defs: f.defs.clone(), ns: HashMap::from([(name.to_string(), hash)]) };
    let name = name.to_string();
    in_coroutine(co::run(move || call(&rt, &f, &name))).unwrap()
}

fn in_coroutine<T>(run: impl Future<Output = T>) -> T {
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&tokio, run)
}

fn log(h: &Racing) -> Vec<String> {
    h.log.lock().unwrap().clone()
}

/// The rows x, y and z now.
fn rows(f: &Fixture, h: &Arc<Racing>) -> String {
    call(&runtime(f, h, true), f, "a.all").0.unwrap()
}

#[test]
fn it_all_goes_in_or_none_of_it() {
    let f = fixture();
    let ((r, events), h) = ran(&f, "a.move", &[]);
    assert_eq!(r.unwrap(), "Some(1)");
    assert_eq!(log(&h), ["begin 0", "Table.get x", "Table.put x", "Table.get y", "Table.put y", "commit"]);
    assert_eq!(events, [r#"Table.get "x""#, r#"Table.put "x" 1"#, r#"Table.get "y""#, r#"Table.put "y" 1"#]);
    assert_eq!(rows(&f, &h), "[1, 1, 0]");

    let ((r, events), h) = ran(&f, "a.failing", &[]);
    assert_eq!(r.unwrap(), r#"Err("no")"#);
    assert_eq!(log(&h), ["begin 0", "Table.get x", "Table.put x", "rollback"]);
    assert_eq!(events, [r#"Table.get "x""#], "what was taken back is not logged as done");
    assert_eq!(rows(&f, &h), "[0, 0, 0]");

    let ((r, _), h) = ran(&f, "a.pure", &[]);
    assert_eq!(r.unwrap(), "Some(7)");
    assert_eq!(log(&h), [""; 0], "no table, no transaction");

    let ((r, _), h) = ran(&f, "a.move", &[("store", 3)]);
    assert_eq!(r.unwrap_err(), "store: another transaction got in the way", "any other failure is the program's to see");
    assert_eq!(log(&h), ["begin 0", "Table.get x", "Table.put x", "rollback"]);
    assert_eq!(rows(&f, &h), "[0, 0, 0]");
}

#[test]
fn the_tutorials_limit_holds() {
    let f = fixture();
    let ((r, _), h) = ran(&f, "onlyAHundredTodosFit", &[]);
    assert_eq!(r.unwrap(), "true");
    assert_eq!(log(&h).iter().filter(|l| *l == "commit").count(), 101);
}

#[test]
fn it_runs_again_when_another_gets_in_the_way() {
    let f = fixture();
    let ((r, events), h) = ran(&f, "a.counted", &[(CONFLICT, 2), (CONFLICT, 0), (TABLE_MADE, 1)]);
    assert_eq!(r.unwrap(), "2", "a handler around it sees only the try that went in");
    assert_eq!(events, [r#"Table.get "x""#, r#"Table.put "x" 1"#]);
    let begins: Vec<_> = log(&h).into_iter().filter(|l| l.starts_with("begin")).collect();
    assert_eq!(begins, ["begin 0", "begin 1", "begin 2", "begin 2"], "a table made is not a try");
    assert_eq!(rows(&f, &h), "[1, 0, 0]");

    let ((r, events), h) = ran(&f, "a.counted", &[(CONFLICT, 0); 100]);
    assert_eq!(r.unwrap(), "0");
    assert_eq!(events, [""; 0]);
    assert_eq!(log(&h).iter().filter(|l| l.starts_with("begin")).count(), TRIES as usize);
    let ((r, _), h) = ran(&f, "a.move", &[(CONFLICT, 0); 100]);
    assert_eq!(r.unwrap(), "None");
    assert_eq!(rows(&f, &h), "[0, 0, 0]");
}

#[test]
fn it_gives_what_its_function_gives_or_fails() {
    let f = fixture();
    for (name, gives, like, rows_then) in [
        ("a.whole", "1", "a.move", "[1, 1, 0]"),
        ("a.wholeErr", r#"Err("no")"#, "a.failing", "[0, 0, 0]"),
        ("a.wholeInside", "1", "", "[1, 1, 0]"),
        ("a.wholeCaught", "Ok(1)", "a.move", "[1, 1, 0]"),
    ] {
        let ((r, events), h) = ran(&f, name, &[(CONFLICT, 2)]);
        assert_eq!(r.unwrap(), gives, "{name}");
        if !like.is_empty() {
            let ((_, as_there), as_that) = ran(&f, like, &[(CONFLICT, 2)]);
            assert_eq!((events, log(&h)), (as_there, log(&as_that)), "{name}");
        }
        assert_eq!(rows(&f, &h), rows_then, "{name}");
    }
    // Nothing in the program goes on as if it had worked: `catch` is for what code fails with.
    for name in ["a.whole", "a.wholeErr", "a.wholeCaught"] {
        let ((r, events), h) = ran(&f, name, &[(CONFLICT, 1); 100]);
        assert_eq!(r.unwrap_err(), "conflict: Table.atomic gave up: others kept changing what it read (20 tries)", "{name}");
        assert_eq!((events, rows(&f, &h).as_str()), (vec![], "[0, 0, 0]"), "{name}");
    }

    let (h, j) = (Arc::new(racing(&f, &[])), Arc::new(Mem::default()));
    assert_eq!(flow(&f, &h, &j, "a.flowWhole").unwrap(), "asleep");
    call(&runtime(&f, &h, true), &f, "a.move").0.unwrap();
    j.now.store(100, Ordering::SeqCst);
    assert_eq!(flow(&f, &h, &j, "a.flowWhole").unwrap(), "1", "as it was, whatever the row is now");
}

#[test]
fn an_update_is_a_transaction_of_its_row() {
    let f = fixture();
    let ((r, events), h) = ran(&f, "a.up", &[(CONFLICT, 2), (CONFLICT, 0)]);
    assert_eq!(r.unwrap(), "Some(1)");
    let once = ["Table.get x", "Table.swap x"];
    assert_eq!(log(&h), [&["begin 0 for x", once[0], "rollback", "begin 1 for x"], &once[..], &["begin 2 for x"], &once, &["commit"]].concat());
    assert_eq!(events, [r#"Table.get "x""#, r#"Table.swap "x" None Some(1)"#], "only what went in");
    assert_eq!(rows(&f, &h), "[1, 0, 0]");

    let ((r, _), h) = ran(&f, "a.up", &[(CONFLICT, 0); 100]);
    assert_eq!(r.unwrap_err(), "conflict: Table.update gave up: others kept changing the row (20 tries)");
    assert_eq!(rows(&f, &h), "[0, 0, 0]");

    // Inside a transaction it is a part of that one like any other operation.
    let ((r, _), h) = ran(&f, "a.upInside", &[]);
    assert_eq!(r.unwrap(), "Some(Some(2))");
    assert_eq!(log(&h), ["begin 0", "Table.get x", "Table.put x", once[0], once[1], "commit"]);

    let ((r, events), h) = ran(&f, "a.upHandled", &[]);
    assert_eq!(r.unwrap(), "Some(1)");
    assert_eq!((log(&h).len(), events.len()), (1, 1), "the program's handler answered it, with one request");
}

#[test]
fn a_programs_own_tables_are_undone_too() {
    let f = fixture();
    let ((r, _), h) = ran(&f, "a.faked", &[]);
    assert_eq!(r.unwrap(), "[5, 5]");
    assert_eq!(log(&h), [""; 0], "the program's handler answered all of it");
}

#[test]
fn an_answer_of_err_takes_it_all_back() {
    let f = fixture();
    let ((r, events), h) = ran(&f, "a.refuses", &[]);
    assert_eq!(r.unwrap(), r#"Some(Err("too few"))"#, "and is the answer");
    assert_eq!(log(&h), ["begin 0", "Table.get x", "Table.put x", "Table.get y", "Table.put y", "rollback"], "no job, no event");
    assert_eq!(events, [r#"Table.get "x""#, r#"Table.get "y""#], "what was taken back is not logged as done");
    assert_eq!(rows(&f, &h), "[0, 0, 0]");

    // It still runs again if others got in its way, which it may only hear at the end.
    let ((r, _), h) = ran(&f, "a.refuses", &[(CONFLICT, 3)]);
    assert_eq!(r.unwrap(), r#"Some(Err("too few"))"#);
    assert_eq!(log(&h).iter().filter(|l| l.starts_with("begin")).count(), 2);

    // Inside another, only its own part is undone.
    let ((r, _), h) = ran(&f, "a.refusesInside", &[]);
    assert_eq!(r.unwrap(), r#"Some("no")"#);
    assert_eq!(log(&h), ["begin 0", "Table.get x", "Table.put x", "save 1", "Table.get y", "Table.put y", "undo 1", "Table.get z", "Table.put z", "commit"]);
    assert_eq!(rows(&f, &h), "[1, 0, 1]");

    let ((r, _), h) = ran(&f, "a.keeps", &[]);
    assert_eq!(r.unwrap(), "[true, true]", "any other answer is one");
    assert_eq!(rows(&f, &h), "[1, 1, 0]");
    let ((r, _), h) = ran(&f, "a.fails", &[]);
    assert_eq!(r.unwrap(), r#"[Some(Err("down")), Some(Err("down"))]"#, "what an update gives is a row");
    assert_eq!(log(&h).iter().filter(|l| *l == "commit").count(), 1);
}

#[test]
fn one_inside_another_is_part_of_it() {
    let f = fixture();
    let ((r, _), h) = ran(&f, "a.nested", &[]);
    assert_eq!(r.unwrap(), "Some(Some(1))");
    assert_eq!(
        log(&h),
        ["begin 0", "Table.get x", "Table.put x", "save 1", "Table.get y", "Table.put y", "undo 1", "save 1", "Table.get z", "Table.put z", "keep 1", "commit"]
    );
    assert_eq!(rows(&f, &h), "[1, 0, 1]");

    // Nothing catches a conflict: the outermost runs again.
    let ((r, _), h) = ran(&f, "a.nestedCaught", &[(CONFLICT, 4)]);
    assert_eq!(r.unwrap(), r#"Some("no")"#);
    assert_eq!(log(&h).iter().filter(|l| l.starts_with("begin")).count(), 2);
    assert_eq!(rows(&f, &h), "[1, 0, 0]");
}

#[test]
fn jobs_and_events_go_out_once_it_is_in() {
    let f = fixture();
    let ((r, events), h) = ran(&f, "a.queues", &[(CONFLICT, 0)]);
    assert_eq!(r.unwrap(), "Some(1)");
    let done = log(&h);
    let at = done.iter().position(|l| l == "commit").unwrap();
    assert_eq!(done[at + 1..], ["outside: Events.publish", "outside: Jobs.enqueue", "outside: Jobs.enqueueOnce"]);
    assert!(done[..at].iter().all(|l| !l.starts_with("outside")), "{done:?}");
    assert_eq!(events.len(), 5, "{events:?}");
    assert!(events[4].ends_with(r#""z""#), "the last job queued with a key is the one: {events:?}");

    let ((r, events), h) = ran(&f, "a.queuesNothing", &[]);
    assert_eq!(r.unwrap(), r#"Err("no")"#);
    assert_eq!((log(&h), events), (vec![], vec![]));

    // With the queue in the tables' database, the jobs are rows of the transaction.
    let h = Arc::new(Racing { jobs_with_tables: true, ..racing(&f, &[]) });
    let (r, events) = call(&runtime(&f, &h, true), &f, "a.queues");
    assert_eq!(r.unwrap(), "Some(1)");
    let done = log(&h);
    assert_eq!(done.iter().filter(|l| *l == "a job's row").count(), 4);
    assert_eq!(done.last().unwrap(), "outside: Events.publish");
    assert_eq!(events.len(), 5, "{events:?}");
}

#[test]
fn what_could_not_be_taken_back_is_refused() {
    let f = fixture();
    for (name, op) in [("a.reads", "Http.read"), ("a.sends", "Http.send"), ("a.puts", "Db.put"), ("a.starts", "Workflows.start")] {
        let ((r, _), h) = ran(&f, name, &[]);
        let e = r.unwrap_err();
        assert!(e.starts_with(&format!("runtime: {op} ran inside a transaction")), "{e}");
        assert_eq!(log(&h), [""; 0]);
    }
}

#[test]
fn branches_take_turns_in_it() {
    let f = fixture();
    let h = Arc::new(Racing { slow: Duration::from_millis(5), ..racing(&f, &[]) });
    let (r, _) = served(&f, &h, "a.branches");
    assert_eq!(r.unwrap(), "Some([1, 1, 1])");
    // The one inside has the transaction to itself from its first operation to its last.
    let done = log(&h);
    let (from, to) = (done.iter().position(|l| l == "save 1").unwrap(), done.iter().position(|l| l == "keep 1").unwrap());
    assert_eq!(done[from..=to], ["save 1", "Table.get z", "Table.put z", "keep 1"], "{done:?}");
    assert_eq!(rows(&f, &h), "[1, 1, 1]");

    let h = Arc::new(racing(&f, &[]));
    let (r, _) = served(&f, &h, "a.inBranch");
    assert_eq!(r.unwrap(), r#"["no", "1,2"]"#);
    assert!(log(&h).iter().all(|l| !l.starts_with("outside")), "{:?}", log(&h));
    assert_eq!(rows(&f, &h), "[0, 2, 0]", "what a branch of a branch wrote is taken back with the transaction around it");
    assert_eq!(ran(&f, "a.inBranch", &[]).0.0.unwrap(), r#"["no", "1,2"]"#);

    // A conflict in a branch that lost runs all of it again.
    let ((r, _), h) = ran(&f, "a.race", &[(CONFLICT, 1)]);
    assert_eq!(r.unwrap(), "Some(1)");
    assert_eq!(log(&h).iter().filter(|l| l.starts_with("begin")).count(), 2);
    assert_eq!(rows(&f, &h), "[1, 0, 0]");
    let ((r, _), h) = ran(&f, "a.race", &[("store", 1)]);
    assert_eq!(r.unwrap_err(), "store: another transaction got in the way");
    assert_eq!(rows(&f, &h), "[0, 0, 0]");
}

#[test]
fn one_that_is_stopped_or_dropped_is_taken_back() {
    let f = fixture();
    let h = Arc::new(Racing { slow: Duration::from_millis(20), ..racing(&f, &[]) });
    let (r, events) = served(&f, &h, "a.timeout");
    assert_eq!(r.unwrap(), "None", "the time passed");
    assert_eq!(log(&h).last().unwrap(), "rollback");
    assert!(events.iter().all(|e| e.starts_with("Table.get")), "{events:?}");
    assert_eq!(rows(&f, &h), "[0, 0, 0]");

    // The client goes away in the middle: the run is dropped where it waits.
    let h = Arc::new(Racing { slow: Duration::from_millis(20), ..racing(&f, &[]) });
    let (rt, hash) = (runtime(&f, &h, true), f.ns["a.slow"].clone());
    let out = in_coroutine(async move { tokio::time::timeout(Duration::from_millis(70), co::run(move || rt.call(&hash, vec![]).is_ok())).await });
    assert!(out.is_err());
    assert_eq!(log(&h).iter().filter(|l| l.starts_with("Table.put")).count(), 1);
    assert_eq!(rows(&f, &h), "[0, 0, 0]");
}

/// Who has a seat now.
fn seated(f: &Fixture, h: &Arc<Racing>) -> String {
    call(&runtime(f, h, true), f, "a.seated").0.unwrap()
}

#[test]
fn an_attempt_gives_the_rule_that_a_write_broke() {
    let f = fixture();
    let refused = r#"Err(Json({"rule":"unique","table":"a.seats","fields":["who"]}))"#;
    let said = r#"Some("{\"rule\":\"unique\",\"table\":\"a.seats\",\"fields\":[\"who\"]}")"#;
    let error = "brokenRule: the table a.seats already has a row with the same `who`";
    let cases: &[(&str, Result<&str, &str>, &str)] = &[
        ("a.plain", Err(error), "[\"ann\"]"),
        ("a.fits", Ok("Ok(4)"), "[\"ann\", \"bob\"]"),
        ("a.twice", Ok(refused), "[]"),
        ("a.reads2", Ok(refused), "[]"),
        ("a.failsAfter", Ok(&format!("Ok({refused})")), "[]"),
        ("a.failsAlone", Ok("Err(\"no\")"), "[]"),
        ("a.stops", Ok(refused), "[]"),
        ("a.other", Err("runtime: division by zero"), "[]"),
        ("a.attempts", Ok("Ok(Err(\"no\"))"), "[]"),
        ("a.attemptsBroken", Ok(refused), "[]"),
        ("a.goesOn", Ok(said), "[\"cid\", \"ann\"]"),
        ("a.earlier", Err(error), "[]"),
        ("a.later", Ok(refused), "[]"),
        ("a.deep", Ok(refused), "[]"),
        ("a.deeper", Ok(said), "[\"ann\", \"dan\"]"),
        ("a.inBranches", Ok(refused), "[]"),
        ("a.ticks", Ok("1"), "[]"),
        ("a.queuesTried", Ok(refused), "[]"),
    ];
    for (name, want, seats) in cases {
        // A database may say so later, which changes nothing.
        for late in [false, true] {
            let h = Arc::new(Racing { late, ..racing(&f, &[]) });
            let (r, _) = call(&runtime(&f, &h, true), &f, name);
            if late && *name == "a.plain" {
                continue; // Each write on its own: the engine hears of it at once.
            }
            assert_eq!(r.as_deref().map_err(|e| e.as_str()), *want, "{name}, late: {late}");
            assert_eq!(seated(&f, &h), *seats, "{name}, late: {late}: {:?}", log(&h));
            assert!(log(&h).iter().all(|l| !l.starts_with("outside: Jobs") && !l.starts_with("outside: Events")), "{name}");
        }
    }
}

/// Run a workflow once, up to its end or its next sleep.
fn flow(f: &Fixture, h: &Arc<Racing>, j: &Arc<Mem>, name: &str) -> Result<String, String> {
    let (rt, hash) = (runtime(f, h, true).with_journal(j.clone()), f.ns[name].clone());
    in_coroutine(co::run(move || match rt.call(&hash, vec![]) {
        Ok(v) => Ok(shadow_runtime::value::show_value(&v)),
        Err(e) if suspended(&e).is_some() => Ok("asleep".into()),
        Err(e) => Err(format!("{}: {}", e.code, e.message())),
    }))
    .unwrap()
}

#[test]
fn a_workflow_runs_it_once() {
    let f = fixture();
    let (h, j) = (Arc::new(racing(&f, &[(CONFLICT, 0)])), Arc::new(Mem::default()));
    assert_eq!(flow(&f, &h, &j, "a.flow").unwrap(), "asleep");
    let first = log(&h);
    assert_eq!(first.iter().filter(|l| *l == "commit").count(), 1);
    assert_eq!(first.last().unwrap(), "outside: Jobs.enqueue");
    assert_eq!(j.len(), 2, "the transaction and the sleep");

    // Awake: the transaction's function runs again on what the journal holds, and nothing else.
    j.now.store(100, Ordering::SeqCst);
    assert_eq!(flow(&f, &h, &j, "a.flow").unwrap(), "[1, 1, 1, 1]");
    assert_eq!(log(&h)[first.len()..], ["outside: Table.get", "outside: Table.get", "outside: Table.get"]);

    // One that failed fails again the same way, whatever the rows are now, and so does one that
    // answered `Err`.
    for name in ["a.flowFails", "a.flowRefuses"] {
        let (h, j) = (Arc::new(racing(&f, &[])), Arc::new(Mem::default()));
        assert_eq!(flow(&f, &h, &j, name).unwrap(), "asleep");
        call(&runtime(&f, &h, true), &f, "a.move").0.unwrap();
        j.now.store(100, Ordering::SeqCst);
        assert_eq!(flow(&f, &h, &j, name).unwrap(), r#""first""#, "{name}");
        assert_eq!(rows(&f, &h), "[1, 1, 0]", "{name}");
    }
}

#[test]
fn a_workflow_whose_transaction_gave_up_tries_again_later() {
    let f = fixture();
    let (h, j) = (Arc::new(racing(&f, &[(CONFLICT, 0); TRIES as usize])), Arc::new(Mem::default()));
    let gave_up = flow(&f, &h, &j, "a.flow").unwrap_err();
    assert!(gave_up.starts_with("conflict: the transaction gave up"), "{gave_up}");
    assert_eq!(flow(&f, &h, &j, "a.flow").unwrap_err(), gave_up, "the same attempt fails the same way");
    j.attempt.store(2, Ordering::SeqCst);
    assert_eq!(flow(&f, &h, &j, "a.flow").unwrap(), "asleep");
    assert_eq!(rows(&f, &h), "[1, 1, 1]");
}

#[test]
fn a_workflow_remembers_what_an_attempt_gave() {
    let f = fixture();
    let rule = r#"{\"rule\":\"unique\",\"table\":\"a.seats\",\"fields\":[\"who\"]}"#;
    let cases = [("a.flowTries", format!(r#""0 {rule}""#), "[]"), ("a.flowTriesInside", format!(r#"["{rule}", "1", "1, 2"]"#), r#"["ann", "bob"]"#)];
    for (name, want, seats) in cases {
        for late in [false, true] {
            let (h, j) = (Arc::new(Racing { late, ..racing(&f, &[(CONFLICT, 2)]) }), Arc::new(Mem::default()));
            assert_eq!(flow(&f, &h, &j, name).unwrap(), "asleep", "{name}");
            let first = log(&h).len();
            assert_eq!(seated(&f, &h), seats, "{name}, late: {late}");
            j.now.store(100, Ordering::SeqCst);
            assert_eq!(flow(&f, &h, &j, name).unwrap(), want, "{name}, late: {late}");
            assert_eq!(log(&h)[first..], ["outside: Table.rows"], "nothing ran again but this test's own look");
        }
    }
}
