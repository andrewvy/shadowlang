//! `Task.*` and `Table.getMany` (docs/concurrency.md). Outside a coroutine (tests, `shadow run`)
//! branches run one after the other in list order; inside one (a server's request) they wait
//! together, the first failure stops the rest between effects, and caps hold.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::co;
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SRC: &str = r#"
origin t.Site = "http://site.test"
table t.notes: Table<Int, Text>

effect Count {
  fn tick(): Int
}
effect Quit {
  fn quit(code: Int): Never
}

fn t.get(ms: Int): Text / {Http<t.Site>} {
  match Http.read(t.Site, Request.get("/sleep/" ++ Int.toText(ms))) {
    Ok(r) => Response.body(r),
    Err(_) => "failed",
  }
}
fn t.put(k: Text, v: Text): Text / {Db} { Db.put(k, v); v }

fn t.all(): List<Text> / {Http<t.Site>} { Task.all([fn() => t.get(100), fn() => t.get(100), fn() => t.get(100)]) }
fn t.both(): Text / {Http<t.Site>, Db} {
  let got = Task.both(fn() => t.get(50), fn() => List.length(Db.keys("")));
  got.first ++ ":" ++ Int.toText(got.second)
}
fn t.map(n: Int): Int / {Http<t.Site>} { List.length(Task.map(List.range(0, n), fn(i: Int) => t.get(20))) }
fn t.mapUpTo(n: Int): Int / {Http<t.Site>} { List.length(Task.mapUpTo(3, List.range(0, n), fn(i: Int) => t.get(20))) }
fn t.wide(n: Int): Int / {Http<t.Site>} { List.length(Task.all(List.map(List.range(0, n), fn(i: Int) => fn() => t.get(20)))) }
fn t.nested(): List<List<Text>> / {Http<t.Site>} {
  Task.all([fn() => Task.all([fn() => t.get(60), fn() => t.get(60)]), fn() => Task.all([fn() => t.get(60)])])
}

// One branch fails soon; the other is still reading, so it is dropped where it waits.
fn t.failFast(): Result<List<Text>, Text> / {Http<t.Site>} {
  catch(fn() => Task.all([fn() => t.get(2000), fn() => { let x = t.get(10); Fail.fail("boom") }]))
}
// One branch fails soon; the other is writing, so the write finishes, then it stops.
fn t.failWrite(): Result<List<Text>, Text> / {Http<t.Site>, Db} {
  catch(fn() => Task.all([fn() => { let w = t.put("slow", "done"); t.put("after", "never") }, fn() => { let x = t.get(10); Fail.fail("boom") }]))
}
fn t.inOrder(): List<Text> / {Db} {
  Task.all([fn() => t.put("a", "1"), fn() => t.put("b", "2"), fn() => Task.all([fn() => t.put("c", "3")]) |> Text.join("")])
}
fn t.firstFailureStopsTheRestInOrder(): Result<List<Text>, Text> / {Db} {
  catch(fn() => Task.all([fn() => t.put("a", "1"), fn() => Fail.fail("no"), fn() => t.put("z", "never")]))
}

fn t.race(): Text / {Http<t.Site>} { Task.race([fn() => t.get(300), fn() => t.get(20), fn() => t.get(200)]) }
fn t.raceAllFail(): Result<Text, Text> / {Http<t.Site>} {
  catch(fn() => Task.race([fn() => { let x = t.get(10); Fail.fail("one") }, fn() => { let x = t.get(30); Fail.fail("two") }]))
}
fn t.raceCaught(): Text / {Http<t.Site>} { Task.race([fn() => match catch(fn() => { let x = t.get(5); Fail.fail("x") }) { Ok(v) => v, Err(e) => "-" }, fn() => t.get(40)]) }

fn t.timeout(limit: Int, ms: Int): Text / {Clock, Http<t.Site>} {
  match Task.timeout(limit, fn() => t.get(ms)) {
    Some(body) => body,
    None => "too slow",
  }
}

// A code store's answer: a GET can be left, a request that may write is waited for.
fn t.store(req: Request, limit: Int): Text / {Clock, CodeStore} {
  let at = CodeStoreRef { location: "p/a/", state: "projects/a/files", kind: "code", name: "acme/shop", owner: "acme", url: "/p/acme/shop", names: [], maxStreams: 0, bucket: None };
  match Task.timeout(limit, fn() => Response.body(CodeStore.serve(req, at, "/sleep/300", None))) {
    Some(body) => body,
    None => "too slow",
  }
}
fn t.storeRead(limit: Int): Text / {Clock, CodeStore} { t.store(Request.get("/"), limit) }
fn t.storeWrite(limit: Int): Text / {Clock, CodeStore} { t.store(Request.new("POST", "/", ""), limit) }

fn t.busy(n: Int): Int { if n == 0 { 0 } else { 1 + t.busy(n - 1) } }
fn t.spin(): List<Int> { Task.all([fn() => t.busy(5000), fn() => t.busy(5000)]) }

// A program's own effect: handled inside each branch it may be; around the Task call it may not,
// which the checker can't see when another function makes the call.
fn t.counted(): List<Int> {
  Task.all([fn() => handle Count.tick() with Count(n = 0) { tick() => resume(n, n + 1), }])
}
fn t.together<e>(f: fn() -> Int / {e}): List<Int> / {e} { Task.all([f]) }
fn t.countedOutside(): List<Int> {
  handle t.together(fn() => Count.tick()) with Count(n = 0) { tick() => resume(n, n + 1), }
}

// An operation that never returns ends the whole call, so a handler around the call answers it.
fn t.failHandled(): Text { handle Text.join(Task.all([fn() => "a", fn() => Fail.fail("boom")]), ",") with Fail<Text> { fail(e) => "handled " ++ e } }
fn t.quits(): Int / {Http<t.Site>, Db} {
  handle {
    let both = Task.both(fn() => { let w = t.put("slow", "done"); t.put("after", "never") }, fn() => { let x = t.get(10); Quit.quit(7) });
    0
  } with Quit { quit(code) => { t.put("slow", "clause"); code } }
}
fn t.quitsNested(): Int { handle { let xs = Task.all([fn() => Task.all([fn() => Quit.quit(3)])]); 0 } with Quit { quit(code) => code } }
fn t.quitLoses(): Text / {Http<t.Site>, Db} { handle Task.race([fn() => Quit.quit(1), fn() => t.get(20)]) with Quit { quit(_) => t.put("slow", "clause") } }

// A handler wrapping a granted effect: inside each branch it may; around the Task call it may not.
fn t.wrappedInside(): List<Option<Text>> / {Db} {
  Task.all([fn() => handle Db.get("k") with Db { get(_) => resume(Some("made up")) }])
}
fn t.wrappedOutside(): List<Option<Text>> / {Db} {
  handle Task.all([fn() => Db.get("k")]) with Db { get(_) => resume(Some("made up")) }
}

// The same in a branch: the branches of its own `Task` call are inside its handlers.
fn t.innerCounted(): List<List<Int>> {
  Task.all([fn() => handle t.together(fn() => Count.tick()) with Count(n = 0) { tick() => resume(n, n + 1), }])
}
fn t.innerWrapped(): List<List<Option<Text>>> / {Db} { Task.all([fn() => t.wrappedOutside()]) }
fn t.innerQuits(): List<Int> { Task.all([fn() => t.quitsNested(), fn() => handle Task.all([fn() => Quit.quit(4)]) |> List.length with Quit { quit(code) => code }]) }
fn t.innerCaught(): List<Text> {
  Task.all([fn() => match catch(fn() => Task.all([fn() => Fail.fail("boom")])) { Ok(_) => "went on", Err(e) => "caught " ++ e }])
}
fn t.inside(n: Int): Int { if n == 0 { 0 } else { 1 + List.fold(Task.all([fn() => t.inside(n - 1)]), 0, fn(sum: Int, k: Int) => sum + k) } }
fn t.endless(): List<Int> { Task.all([fn() => List.length(t.endless())]) }

fn t.many(): List<Option<Text>> / {Db<t.notes>} {
  Table.put(t.notes, 1, "one");
  Table.put(t.notes, 3, "three");
  Table.getMany(t.notes, [3, 2, 1, 3])
}
"#;

/// The test handler, with `Http.read` and `CodeStore.serve` of `/sleep/<ms>` answering after that
/// long and a `Db.put` of the key "slow" taking 150 ms. Counts the reads waiting at once.
struct Slow {
    inner: TestHandler,
    waiting: AtomicUsize,
    most: AtomicUsize,
    log: Mutex<Vec<String>>,
}

impl EffectHandler for Slow {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let s = |i: usize| args.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        match op {
            "Http.read" => {
                let path = args.get(1).and_then(|r| r.field("path")).and_then(|p| p.as_str()).unwrap_or_default().to_string();
                let ms: u64 = path.rsplit('/').next().unwrap().parse().unwrap();
                let now = self.waiting.fetch_add(1, Ordering::SeqCst) + 1;
                self.most.fetch_max(now, Ordering::SeqCst);
                co::co_await(tokio::time::sleep(Duration::from_millis(ms)));
                self.waiting.fetch_sub(1, Ordering::SeqCst);
                self.log.lock().unwrap().push(format!("got {ms}"));
                Ok(Value::ctor("Ok", vec![shadow_runtime::http::resp(200, vec![], &format!("slept {ms}"), vec![])]))
            }
            "CodeStore.serve" => {
                let ms: u64 = s(2).rsplit('/').next().unwrap().parse().unwrap();
                co::co_await(tokio::time::sleep(Duration::from_millis(ms)));
                self.log.lock().unwrap().push("served".into());
                Ok(shadow_runtime::http::resp(200, vec![], &format!("slept {ms}"), vec![]))
            }
            "Db.put" if s(0) == "slow" => {
                co::co_await(tokio::time::sleep(Duration::from_millis(150)));
                self.log.lock().unwrap().push("wrote slow".into());
                self.inner.perform(op, args)
            }
            _ => self.inner.perform(op, args),
        }
    }
}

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
        cb.edit("main", &EditRequest { source: Some(SRC.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() })
            .await
            .map_err(|e| format!("{}: {:?}", e.text, e.pos))
            .unwrap();
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        for h in ns.values() {
            cb.get_def(h).await.unwrap();
        }
        let ns = ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Fixture { defs: FrozenDefs::of(&cb) as Arc<dyn Defs>, ns }
    })
}

fn slow(f: &Fixture) -> Arc<Slow> {
    Arc::new(Slow { inner: TestHandler::new(Some(f.defs.clone())), waiting: AtomicUsize::new(0), most: AtomicUsize::new(0), log: Mutex::new(vec![]) })
}

/// A multi-threaded tokio runtime to block on outside a coroutine (the handler's sleeps need one).
fn outside() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap()
}

fn runtime(f: &Fixture, h: Arc<Slow>) -> Runtime {
    Runtime::new(f.defs.clone(), RuntimeOptions { handler: h, granted: None, fuel: Some(5_000_000) })
}

fn show(v: &Value) -> String {
    shadow_runtime::value::stringify(&shadow_runtime::to_json(v))
}

/// Call `name` in a coroutine, as a server does: (result, time taken, the handler).
fn served(f: &Fixture, name: &str, args: Vec<Value>) -> (Result<String, String>, Duration, Arc<Slow>) {
    let h = slow(f);
    let (defs, h2, hash) = (f.defs.clone(), h.clone(), f.ns[name].clone());
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = tokio::task::LocalSet::new();
    let t0 = Instant::now();
    let out = local
        .block_on(
            &tokio,
            co::run(move || {
                let rt = Runtime::new(defs, RuntimeOptions { handler: h2, granted: None, fuel: Some(5_000_000) });
                rt.call(&hash, args).map(|v| show(&v)).map_err(|e| format!("{}: {}", e.code, e.message()))
            }),
        )
        .unwrap();
    (out, t0.elapsed(), h)
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn branches_wait_together_in_a_coroutine() {
    let f = fixture();
    let (r, took, h) = served(&f, "t.all", vec![]);
    assert_eq!(r.unwrap(), r#"["slept 100","slept 100","slept 100"]"#);
    assert!(took < ms(250), "three 100 ms reads together, not one after another: {took:?}");
    assert_eq!(h.most.load(Ordering::SeqCst), 3);

    let (r, took, _) = served(&f, "t.both", vec![]);
    assert_eq!(r.unwrap(), r#""slept 50:0""#);
    assert!(took < ms(200), "{took:?}");

    let (r, took, _) = served(&f, "t.nested", vec![]);
    assert_eq!(r.unwrap(), r#"[["slept 60","slept 60"],["slept 60"]]"#);
    assert!(took < ms(150), "nested branches wait together too: {took:?}");
}

#[test]
fn caps_hold() {
    let f = fixture();
    let (r, _, h) = served(&f, "t.map", vec![Value::Int(40)]);
    assert_eq!(r.unwrap(), "40");
    assert_eq!(h.most.load(Ordering::SeqCst), 8, "Task.map keeps 8 in flight");
    let (r, _, h) = served(&f, "t.mapUpTo", vec![Value::Int(10)]);
    assert_eq!(r.unwrap(), "10");
    assert_eq!(h.most.load(Ordering::SeqCst), 3);
    let (r, _, h) = served(&f, "t.wide", vec![Value::Int(40)]);
    assert_eq!(r.unwrap(), "40");
    assert_eq!(h.most.load(Ordering::SeqCst), 16, "at most 16 branches of a run wait at once");
}

#[test]
fn the_first_failure_stops_the_rest_between_effects() {
    let f = fixture();
    // The sibling is reading: dropped at once.
    let (r, took, h) = served(&f, "t.failFast", vec![]);
    assert_eq!(r.unwrap(), r#"{"$":"ctor","c":"Err","a":["boom"]}"#);
    assert!(took < ms(500), "the 2 s read was dropped: {took:?}");
    assert_eq!(*h.log.lock().unwrap(), ["got 10"]);

    // The sibling is writing: the write finishes, then it stops before its next effect.
    let (r, took, h) = served(&f, "t.failWrite", vec![]);
    assert!(r.unwrap().contains("boom"));
    assert!(took >= ms(150), "the write was waited for: {took:?}");
    assert_eq!(*h.log.lock().unwrap(), ["got 10", "wrote slow"]);
}

#[test]
fn race_and_timeout() {
    let f = fixture();
    let (r, took, _) = served(&f, "t.race", vec![]);
    assert_eq!(r.unwrap(), r#""slept 20""#);
    assert!(took < ms(150), "the others were stopped: {took:?}");
    let (r, _, _) = served(&f, "t.raceAllFail", vec![]);
    assert!(r.unwrap().contains("two"), "every branch failed: the last failure");
    let (r, _, _) = served(&f, "t.raceCaught", vec![]);
    assert_eq!(r.unwrap(), r#""-""#, "a branch that catches its own failure succeeds");

    let (r, took, _) = served(&f, "t.timeout", vec![Value::Int(50), Value::Int(2000)]);
    assert_eq!(r.unwrap(), r#""too slow""#);
    assert!(took < ms(500), "{took:?}");
    let (r, _, _) = served(&f, "t.timeout", vec![Value::Int(500), Value::Int(10)]);
    assert_eq!(r.unwrap(), r#""slept 10""#);
    let (r, _, _) = served(&f, "t.timeout", vec![Value::Int(0), Value::Int(10)]);
    assert!(r.unwrap_err().contains("Task.timeout: ms is 1 to 600000, not 0"));
}

#[test]
fn a_stopped_branch_leaves_a_code_stores_get_and_nothing_else() {
    let f = fixture();
    let (r, _, _) = served(&f, "t.storeRead", vec![Value::Int(2000)]);
    assert_eq!(r.unwrap(), r#""slept 300""#);
    let (r, took, h) = served(&f, "t.storeRead", vec![Value::Int(20)]);
    assert_eq!(r.unwrap(), r#""too slow""#);
    assert!(took < ms(250), "it did not wait for the store: {took:?}");
    assert!(h.log.lock().unwrap().is_empty());
    let (_, took, h) = served(&f, "t.storeWrite", vec![Value::Int(20)]);
    assert!(took >= ms(300), "what may write is not cut off: {took:?}");
    assert_eq!(*h.log.lock().unwrap(), ["served"]);
}

#[test]
fn branches_share_fuel_and_use_the_same_as_in_order() {
    let f = fixture();
    let tokio = outside();
    let _in = tokio.enter();
    let rt = runtime(&f, slow(&f));
    let before = rt.fuel_left();
    rt.call(&f.ns["t.spin"], vec![]).unwrap();
    let in_order = before - rt.fuel_left();
    let (r, _, _) = served(&f, "t.spin", vec![]);
    assert_eq!(r.unwrap(), "[5000,5000]");
    assert!(in_order > 10000);
}

#[test]
fn outside_a_coroutine_branches_run_in_list_order() {
    let f = fixture();
    let tokio = outside();
    let _in = tokio.enter();
    let rt = runtime(&f, slow(&f));
    let t0 = Instant::now();
    assert_eq!(show(&rt.call(&f.ns["t.all"], vec![]).unwrap()), r#"["slept 100","slept 100","slept 100"]"#);
    assert!(t0.elapsed() >= ms(300), "one after another");

    let rt = runtime(&f, slow(&f));
    assert_eq!(show(&rt.call(&f.ns["t.inOrder"], vec![]).unwrap()), r#"["1","2","3"]"#);
    let at: Vec<(String, String)> = rt.events().iter().map(|e| (e.op.clone(), e.at.to_string())).collect();
    assert_eq!(at, [("Db.put".into(), "1.1".into()), ("Db.put".into(), "1.2".into()), ("Db.put".into(), "1.3.1.1".into())], "each effect knows its branch");

    let rt = runtime(&f, slow(&f));
    assert!(show(&rt.call(&f.ns["t.firstFailureStopsTheRestInOrder"], vec![]).unwrap()).contains("no"));
    assert_eq!(rt.events().iter().map(|e| e.args[0].as_str().unwrap().to_string()).collect::<Vec<_>>(), ["a"], "the branch after the failure never ran");

    let rt = runtime(&f, slow(&f));
    assert_eq!(show(&rt.call(&f.ns["t.race"], vec![]).unwrap()), r#""slept 300""#, "in order, the first that succeeds wins");
    let rt = runtime(&f, slow(&f));
    assert_eq!(show(&rt.call(&f.ns["t.timeout"], vec![Value::Int(1), Value::Int(30)]).unwrap()), r#""slept 30""#, "no clock to race in tests");
}

#[test]
fn a_programs_own_effect_is_handled_inside_the_branch() {
    let f = fixture();
    let tokio = outside();
    let _in = tokio.enter();
    let rt = runtime(&f, slow(&f));
    assert_eq!(show(&rt.call(&f.ns["t.counted"], vec![]).unwrap()), "[0]");
    let e = rt.call(&f.ns["t.countedOutside"], vec![]).unwrap_err();
    assert!(e.message().contains("ran in a branch of a Task call but is handled outside it"), "{}", e.message());
    let (r, _, _) = served(&f, "t.countedOutside", vec![]);
    assert!(r.unwrap_err().contains("handled outside it"));
}

#[test]
fn an_operation_that_never_returns_ends_the_call_and_is_answered_outside_it() {
    let f = fixture();
    // The branch that was writing finishes that write and no more; only then does the clause run.
    let (r, took, h) = served(&f, "t.quits", vec![]);
    assert_eq!(r.unwrap(), "7");
    assert_eq!(*h.log.lock().unwrap(), ["got 10", "wrote slow", "wrote slow"]);
    assert!(took >= ms(290), "one write after the other: {took:?}");
    // A race goes on: the handler hears of it only when no branch succeeds.
    let (r, _, h) = served(&f, "t.quitLoses", vec![]);
    assert_eq!(r.unwrap(), r#""slept 20""#);
    assert_eq!(*h.log.lock().unwrap(), ["got 20"]);

    let tokio = outside();
    let _in = tokio.enter();
    for (name, want) in [("t.failHandled", r#""handled boom""#), ("t.quits", "7"), ("t.quitsNested", "3"), ("t.quitLoses", r#""slept 20""#)] {
        let (r, _, _) = served(&f, name, vec![]);
        assert_eq!(r.unwrap(), want, "{name}");
        assert_eq!(show(&runtime(&f, slow(&f)).call(&f.ns[name], vec![]).unwrap()), want, "{name}, in order");
    }
}

#[test]
fn get_many_reads_rows_in_key_order() {
    let f = fixture();
    let tokio = outside();
    let _in = tokio.enter();
    let rt = runtime(&f, slow(&f));
    assert_eq!(
        show(&rt.call(&f.ns["t.many"], vec![]).unwrap()),
        r#"[{"$":"ctor","c":"Some","a":["three"]},{"$":"ctor","c":"None","a":[]},{"$":"ctor","c":"Some","a":["one"]},{"$":"ctor","c":"Some","a":["three"]}]"#
    );
    let (r, _, _) = served(&f, "t.many", vec![]);
    assert!(r.unwrap().contains("three"));
}

#[test]
fn a_run_dropped_while_its_branches_wait_ends_cleanly() {
    let f = fixture();
    let h = slow(&f);
    let (defs, hash) = (f.defs.clone(), f.ns["t.nested"].clone());
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = tokio::task::LocalSet::new();
    let h2 = h.clone();
    let out = local.block_on(&tokio, async move {
        tokio::time::timeout(
            ms(20),
            co::run(move || {
                let rt = Runtime::new(defs, RuntimeOptions { handler: h2, granted: None, fuel: Some(5_000_000) });
                rt.call(&hash, vec![]).is_ok()
            }),
        )
        .await
    });
    assert!(out.is_err(), "the run was dropped at its timeout");
    assert_eq!(h.waiting.load(Ordering::SeqCst), 3, "its three reads were dropped where they waited");
    // The thread goes on running other coroutines.
    let (r, _, _) = served(&f, "t.all", vec![]);
    assert!(r.is_ok());
}

#[test]
fn a_wrapping_handler_must_be_inside_the_branch() {
    let f = fixture();
    let (r, _, _) = served(&f, "t.wrappedInside", vec![]);
    assert_eq!(r.unwrap(), r#"[{"$":"ctor","c":"Some","a":["made up"]}]"#);
    let (r, _, _) = served(&f, "t.wrappedOutside", vec![]);
    let e = r.unwrap_err();
    assert!(e.contains("Db.get ran in a branch of a Task call but a handler around the Task call wraps it"), "{e}");
}

/// Outside a coroutine and in one, the branches of a call that a branch makes start where that
/// branch is: in its handlers, and as deep as it is.
#[test]
fn a_branch_of_a_branch_starts_where_that_branch_is() {
    let f = fixture();
    let tokio = outside();
    let _in = tokio.enter();
    let both = |name: &str, args: Vec<Value>| {
        let (r, _, _) = served(&f, name, args.clone());
        let in_order = runtime(&f, slow(&f)).call(&f.ns[name], args).map(|v| show(&v)).map_err(|e| format!("{}: {}", e.code, e.message()));
        assert_eq!(r, in_order, "{name}");
        r
    };
    assert_eq!(both("t.innerQuits", vec![]).unwrap(), "[3,4]");
    assert_eq!(both("t.innerCaught", vec![]).unwrap(), r#"["caught boom"]"#);
    for (name, said) in [
        ("t.innerCounted", "ran in a branch of a Task call but is handled outside it"),
        ("t.innerWrapped", "Db.get ran in a branch of a Task call but a handler around the Task call wraps it"),
    ] {
        let e = both(name, vec![]).unwrap_err();
        assert!(e.contains(said), "{name}: {e}");
    }
}

#[test]
fn calls_inside_one_another_come_to_an_end() {
    let test = || {
        let f = fixture();
        let tokio = outside();
        let _in = tokio.enter();
        assert_eq!(served(&f, "t.inside", vec![Value::Int(500)]).0.unwrap(), "500");
        let (r, _, _) = served(&f, "t.endless", vec![]);
        assert_eq!(r.unwrap_err(), "runtime: Maximum call stack size exceeded");
        let e = runtime(&f, slow(&f)).call(&f.ns["t.endless"], vec![]).unwrap_err();
        assert_eq!(e.message(), "Maximum call stack size exceeded");
    };
    // With the stack that a server's evaluation threads have.
    std::thread::Builder::new().stack_size(shadow_core::nested::STACK).spawn(test).unwrap().join().unwrap();
}
