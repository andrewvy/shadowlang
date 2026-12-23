//! Durable workflows in the runtime (durable.rs): a run with a journal replays its effects,
//! sleeps and waits by suspending, and runs again from the start to resume.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::co;
use shadow_runtime::durable::{Entry, Journal, REPLAY, Suspended, next_send, signal_parts, signals_of, suspended};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

const SRC: &str = r#"
signal w.approved: Bool

origin mail = "https://mail.example"

fn w.onboard(id: Text): Text / {Db, Net<mail>, Durable} {
  Db.put("step", "1");
  Http.send(mail, Request.new("POST", "/welcome", id));
  Durable.sleep(1000);
  match Durable.wait(w.approved, 5000) {
    Some(true) => {
      Http.send(mail, Request.new("POST", "/activated", id));
      "activated"
    },
    _ => {
      Http.send(mail, Request.new("POST", "/reminder", id));
      "reminded"
    },
  }
}

// What a run can wait for: the signals that its code names, wherever.
signal w.first: Int
signal w.second: List<Text>
signal w.sent: Bool
trait Pause<a> { fn pause(x: a): Unit / {Durable} }
type Long = { n: Int }
impl Pause<Long> { fn pause(x: Long): Unit / {Durable} { match Durable.wait(w.second, x.n) { Some(_) => (), None => () } } }
fn w.even(n: Int): Unit / {Durable} { if n == 0 { () } else { w.odd(n - 1) } }
fn w.odd(n: Int): Unit / {Durable} {
  let other = w.first;
  Pause.pause(Long { n: match Durable.wait(other, 5) { Some(sent) => sent, None => 5 } });
  w.even(n)
}
fn w.send(run: Text): Bool / {Workflows} { Workflows.signal(run, w.sent, true) }

fn w.both(): List<Text> / {Db, Durable} {
  Durable.all([fn() => { Durable.sleep(100); Db.put("a", "1"); "a" }, fn() => { Durable.sleep(300); "b" }])
}

// A read in a branch, and one in a branch of the branch beside it.
fn w.inside(): Text / {Db, Durable} {
  let got = Task.both(fn() => Db.get("a"), fn() => Task.all([fn() => Db.get("b"), fn() => Text.join(Db.keys(""), ",") |> Some]));
  Durable.sleep(100);
  Text.join(List.map(List.concat([got.first], got.second), fn(o) => match o { Some(v) => v, None => "none" }), ";")
}

// Two that wait for the same signal, at once and one after the other.
signal w.vote: Text
fn w.said(v: Option<Text>): Text { match v { Some(who) => who, None => "nobody" } }
fn w.votes(): List<Text> / {Durable} {
  List.map(Durable.all([fn() => Durable.wait(w.vote, 1000), fn() => Durable.wait(w.vote, 5000)]), w.said)
}
fn w.again(): List<Text> / {Durable} { [w.said(Durable.wait(w.vote, 1000)), w.said(Durable.wait(w.vote, 1000))] }

fn w.flaky(): Text / {Db} {
  match Db.get("flaky") {
    Some(v) => v,
    None => "none",
  }
}

fn w.race(): Text / {Db} { Task.race([fn() => "x"]) }
fn w.stream(): Result<Int, HttpFailure> / {Net<mail>} {
  Http.sendStream(mail, Request.post("/v1/send"), fn(r: Response) => Continue(0), fn(n: Int, p: Bytes) => Continue(n + 1))
}
fn w.notInAWorkflow(): Unit / {Durable} { Durable.sleep(5) }

// A handler of a granted effect in the workflow's own code: it counts the reads it passes on.
fn w.counted(): Int / {Db, Durable} {
  handle {
    Db.put("a", "1");
    let _ = Db.get("a");
    Durable.sleep(100);
    let _ = Db.get("a");
    Db.put("b", "2");
  } with Db(n: Int = 0) {
    get(k) => { let v = Db.get(k); resume(v, n + 1) },
    return(_) => n,
  }
}

// Rows that such a handler passes on are the same after a sleep.
type Note = { text: Text, by: Option<Int>, raw: Bytes }
table notes: Table<Int, Note>
fn w.reads(): List<Bool> / {Db, Durable} {
  let first = Note { text: "first", by: Some(1), raw: Bytes.fromText("hi") };
  let second = Note { text: "second", by: None, raw: Bytes.fromText("") };
  handle {
    Table.put(notes, 1, first);
    let before = Table.rows(notes);
    Table.put(notes, 1, second);
    Durable.sleep(100);
    [before == [first], Table.get(notes, 1) == Some(second), Table.swap(notes, 1, Some(second), None), Table.keys(notes) == []]
  } with Db {
    read(t, plan) => resume(Db.read(t, plan)),
    write(changes) => resume(Db.write(changes)),
  }
}

// A key of its own, and a secret that is kept sealed elsewhere.
fn w.keys(kept: Text): Bool / {Random, Seal, Declassify, Db, Durable} {
  let key = Signing.newKey();
  let other = Seal.open("other", kept);
  Db.put("first", declassify(key, "a test"));
  Durable.sleep(100);
  Db.put("then", declassify(key, "a test"));
  match other { Ok(o) => Secret.equals(o, "opened"), Err(_) => false }
}
"#;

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

/// A journal in memory, read as a server reads its own: from the text it was written as. The
/// test moves its clock.
#[derive(Default)]
pub struct Mem {
    entries: Mutex<HashMap<String, Entry>>,
    signals: Mutex<HashMap<(String, u32), serde_json::Value>>,
    pub now: AtomicI64,
    pub attempt: AtomicU32,
    /// As the journal of a run that a build started which mixed up branches of branches.
    mixed: bool,
}

impl Journal for Mem {
    fn run(&self) -> &str {
        "wf1"
    }
    fn attempt(&self) -> u32 {
        self.attempt.load(Ordering::SeqCst).max(1)
    }
    fn get(&self, pos: &str) -> Option<Entry> {
        self.entries.lock().unwrap().get(pos).map(|e| serde_json::from_str(&serde_json::to_string(e).unwrap()).unwrap())
    }
    fn put(&self, pos: &str, e: Entry, replace: bool) -> Result<Entry, Error> {
        {
            let mut m = self.entries.lock().unwrap();
            if !replace && let Some(old) = m.get(pos) {
                return Ok(old.clone());
            }
            m.insert(pos.to_string(), e.clone());
        }
        // Other branches go on while a store writes.
        co::tick();
        Ok(e)
    }
    fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
    fn next_index(&self, signal: &str) -> u32 {
        next_send(self.entries.lock().unwrap().values(), signal)
    }
    fn signal(&self, signal: &str, index: u32) -> Result<Option<serde_json::Value>, Error> {
        co::tick();
        Ok(self.signals.lock().unwrap().get(&(signal.to_string(), index)).cloned())
    }
    fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
    fn nests(&self) -> bool {
        !self.mixed
    }
}

/// The test handler, counting the effects it really performs and the idempotency keys it is given.
/// Each signing key it makes is another one.
struct Counting {
    inner: TestHandler,
    log: Mutex<Vec<String>>,
    keys: Mutex<Vec<String>>,
    fail_flaky: Mutex<bool>,
    made: AtomicU32,
    master_key: AtomicBool,
}

fn secret(text: &str) -> Value {
    Value::Secret(Arc::new(Value::text(text)))
}

impl EffectHandler for Counting {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let a0 = args.first().and_then(|v| v.as_str()).unwrap_or_default().to_string();
        if op == "Db.get" && a0 == "flaky" && std::mem::replace(&mut *self.fail_flaky.lock().unwrap(), false) {
            return Err(shadow_runtime::eval::rt_error("store", "the store did not answer"));
        }
        if op.starts_with("Seal.") {
            let key = self.master_key.load(Ordering::SeqCst);
            return if key { self.inner.perform(op, args) } else { Err(shadow_runtime::eval::rt_error("config", "Seal needs a master key")) };
        }
        // A request shows as its path and body.
        let shown = |v: &Value| match v.field("path") {
            Some(p) => format!("{} {}", p.as_str().unwrap_or_default(), v.field("body").and_then(|b| b.as_str()).unwrap_or_default()),
            None => v.as_str().unwrap_or_default().to_string(),
        };
        let line = format!("{op} {}", args.iter().map(shown).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "));
        self.log.lock().unwrap().push(line.trim_end().to_string());
        if op == "Signing.newKey" {
            return Ok(secret(&format!("key {}", self.made.fetch_add(1, Ordering::SeqCst) + 1)));
        }
        self.inner.perform(op, args)
    }
    fn perform_keyed(&self, op: &str, args: &[Value], key: &str) -> Result<Value, Error> {
        self.keys.lock().unwrap().push(key.to_string());
        self.perform(op, args)
    }
}

fn counting(f: &Fixture) -> Arc<Counting> {
    Arc::new(Counting {
        inner: TestHandler::new(Some(f.defs.clone())),
        log: Mutex::new(vec![]),
        keys: Mutex::new(vec![]),
        fail_flaky: Mutex::new(false),
        made: AtomicU32::new(0),
        master_key: AtomicBool::new(true),
    })
}

enum Out {
    Done(String),
    Suspended(Suspended),
    Failed(String),
}

/// Run a workflow once, as a server's runner does: in a coroutine, with the journal.
fn run(f: &Fixture, h: &Arc<Counting>, j: &Arc<Mem>, name: &str, args: Vec<Value>) -> Out {
    let (defs, h, j, hash) = (f.defs.clone(), h.clone(), j.clone(), f.ns[name].clone());
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = tokio::task::LocalSet::new();
    let granted: HashSet<String> = ["Db", "Net", "Random", "Seal", "Declassify"].iter().map(|s| s.to_string()).collect();
    local
        .block_on(
            &tokio,
            co::run(move || {
                let rt = Runtime::new(defs, RuntimeOptions { handler: h, granted: Some(granted), fuel: Some(1_000_000) }).with_journal(j);
                match rt.call(&hash, args) {
                    Ok(v) => Out::Done(shadow_runtime::value::stringify(&shadow_runtime::to_json(&v))),
                    Err(e) => match suspended(&e) {
                        Some(s) => Out::Suspended(s),
                        None => Out::Failed(format!("{}: {}", e.code, e.message())),
                    },
                }
            }),
        )
        .unwrap()
}

/// What the signals that a workflow can wait for are known by.
fn signals(f: &Fixture, workflow: &str) -> Vec<String> {
    signals_of(f.defs.as_ref(), &f.ns[workflow]).unwrap().into_iter().collect()
}

fn approved(f: &Fixture) -> String {
    signals(f, "w.onboard").pop().unwrap()
}

#[test]
fn a_workflow_can_wait_for_the_signals_its_code_names() {
    let f = fixture();
    let parts = |w: &str| signals(&f, w).iter().map(|id| signal_parts(id)).map(|(name, h)| (name.to_string(), h.to_string())).collect::<Vec<_>>();
    let known = |names: &[&str]| names.iter().map(|n| (n.to_string(), f.ns[*n].clone())).collect::<Vec<_>>();
    assert_eq!(parts("w.onboard"), known(&["w.approved"]));
    // In a function of a cycle, in another one of it, and in an impl.
    assert_eq!(parts("w.even"), known(&["w.first", "w.second"]));
    assert_eq!(parts("w.odd"), known(&["w.first", "w.second"]));
    assert_eq!(parts("w.both"), []);
}

fn log(h: &Counting) -> Vec<String> {
    std::mem::take(&mut *h.log.lock().unwrap())
}

#[test]
fn a_workflow_replays_its_journal_then_sleeps_waits_and_finishes() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    let id = || vec![Value::text("ann@example.com")];

    // First run: two effects, then the sleep suspends it until 1000.
    let Out::Suspended(s) = run(&f, &h, &j, "w.onboard", id()) else { panic!("should sleep") };
    assert_eq!(s, Suspended { until: Some(1000), waits: vec![] });
    assert_eq!(log(&h), vec!["Db.put step 1", "Http.send https://mail.example /welcome ann@example.com"]);

    // Woken early: everything before the sleep comes from the journal; nothing runs again.
    j.now.store(500, Ordering::SeqCst);
    assert!(matches!(run(&f, &h, &j, "w.onboard", id()), Out::Suspended(_)));
    assert!(log(&h).is_empty());

    // After the sleep it waits for the signal, until 1000 + 5000.
    j.now.store(1000, Ordering::SeqCst);
    let Out::Suspended(s) = run(&f, &h, &j, "w.onboard", id()) else { panic!("should wait") };
    let approved = approved(&f);
    assert_eq!(s, Suspended { until: Some(6000), waits: vec![(approved.clone(), 1)] });

    // The signal comes: it takes the activated path, sending that email once.
    j.signals.lock().unwrap().insert((approved, 1), serde_json::json!(true));
    j.now.store(1200, Ordering::SeqCst);
    let Out::Done(v) = run(&f, &h, &j, "w.onboard", id()) else { panic!("should finish") };
    assert_eq!(v, r#""activated""#);
    assert_eq!(log(&h), vec!["Http.send https://mail.example /activated ann@example.com"]);
    // A send gets an idempotency key: the run and the effect's position.
    assert_eq!(*h.keys.lock().unwrap(), vec!["wf1:#2", "wf1:#5"]);

    // Running it again (a crash after it finished, before that was recorded) does nothing again.
    let Out::Done(v) = run(&f, &h, &j, "w.onboard", id()) else { panic!("should finish") };
    assert_eq!(v, r#""activated""#);
    assert!(log(&h).is_empty());
}

#[test]
fn a_wait_that_times_out_gives_none() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    let id = || vec![Value::text("bo@example.com")];
    assert!(matches!(run(&f, &h, &j, "w.onboard", id()), Out::Suspended(_)));
    j.now.store(1000, Ordering::SeqCst);
    assert!(matches!(run(&f, &h, &j, "w.onboard", id()), Out::Suspended(_)));
    j.now.store(6000, Ordering::SeqCst);
    let Out::Done(v) = run(&f, &h, &j, "w.onboard", id()) else { panic!("should finish") };
    assert_eq!(v, r#""reminded""#);
    // A signal sent after the wait gave up changes nothing: the journal says None.
    j.signals.lock().unwrap().insert((approved(&f), 1), serde_json::json!(true));
    let Out::Done(v) = run(&f, &h, &j, "w.onboard", id()) else { panic!("should finish") };
    assert_eq!(v, r#""reminded""#);
}

#[test]
fn each_send_goes_to_one_wait_and_none_is_lost() {
    let f = fixture();
    let h = counting(&f);
    let vote = signals(&f, "w.votes").pop().unwrap();
    // Run it again at `at`, when these have been sent: what it gives, or how many waits go on.
    let go = |j: &Arc<Mem>, name: &str, at: i64, sent: &[&str]| {
        for (n, who) in sent.iter().enumerate() {
            j.signals.lock().unwrap().insert((vote.clone(), n as u32 + 1), serde_json::json!(who));
        }
        j.now.store(at, Ordering::SeqCst);
        match run(&f, &h, j, name, vec![]) {
            Out::Done(v) => v,
            Out::Suspended(s) => format!("until {}", s.until.unwrap()),
            Out::Failed(e) => panic!("{e}"),
        }
    };
    let j = Arc::new(Mem::default());
    assert_eq!(go(&j, "w.votes", 0, &[]), "until 1000");
    assert_eq!(go(&j, "w.votes", 1, &["ann"]), "until 5000", "one vote isn't two");
    assert_eq!(go(&j, "w.votes", 2, &["ann", "bo"]), r#"["ann","bo"]"#);

    let j = Arc::new(Mem::default());
    assert_eq!(go(&j, "w.votes", 0, &[]), "until 1000");
    assert_eq!(go(&j, "w.votes", 1000, &[]), "until 5000");
    assert_eq!(go(&j, "w.votes", 1001, &["ann"]), r#"["nobody","ann"]"#, "the first gave up, so it goes to the other");

    let j = Arc::new(Mem::default());
    assert_eq!(go(&j, "w.again", 0, &[]), "until 1000");
    assert_eq!(go(&j, "w.again", 1000, &[]), "until 2000");
    assert_eq!(go(&j, "w.again", 1001, &["ann"]), r#"["nobody","ann"]"#);

    let j = Arc::new(Mem::default());
    assert_eq!(go(&j, "w.again", 0, &["ann", "bo", "cy"]), r#"["ann","bo"]"#, "what is sent early is kept");
}

#[test]
fn durable_all_lets_branches_sleep_without_stopping_each_other() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    let Out::Suspended(s) = run(&f, &h, &j, "w.both", vec![]) else { panic!("should sleep") };
    assert_eq!(s.until, Some(100), "the earliest branch to wake");
    j.now.store(100, Ordering::SeqCst);
    let Out::Suspended(s) = run(&f, &h, &j, "w.both", vec![]) else { panic!("should sleep") };
    assert_eq!(s.until, Some(300), "the first branch finished; the second still sleeps");
    assert_eq!(log(&h), vec!["Db.put a 1"]);
    j.now.store(300, Ordering::SeqCst);
    let Out::Done(v) = run(&f, &h, &j, "w.both", vec![]) else { panic!("should finish") };
    assert_eq!(v, r#"["a","b"]"#);
    assert!(log(&h).is_empty(), "the first branch's write came from the journal");
    // Branch positions: the first Task call's branches are 1.1 and 1.2.
    let mut keys: Vec<String> = j.entries.lock().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["1.1#1", "1.1#2", "1.2#1"]);
}

#[test]
fn an_effect_in_a_branch_of_a_branch_has_a_position_of_its_own() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    for (k, v) in [("a", "1"), ("b", "2")] {
        h.inner.perform("Db.put", &[Value::text(k), Value::text(v)]).unwrap();
    }
    assert!(matches!(run(&f, &h, &j, "w.inside", vec![]), Out::Suspended(_)));
    j.now.store(100, Ordering::SeqCst);
    let Out::Done(v) = run(&f, &h, &j, "w.inside", vec![]) else { panic!("should finish") };
    assert_eq!(v, r#""1;2;a,b""#, "each read has its own answer");
    assert_eq!(log(&h).len(), 3, "and none runs again");
    let mut keys: Vec<String> = j.entries.lock().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["#1", "1.1#1", "1.2.1.1#1", "1.2.1.2#1"]);

    // An older build mixed them up, so a run that it started doesn't go on there.
    let old = || Arc::new(Mem { mixed: true, ..Mem::default() });
    let Out::Failed(e) = run(&f, &h, &old(), "w.inside", vec![]) else { panic!("should be refused") };
    assert!(e.starts_with(&format!("{REPLAY}: this workflow was started by an older build")), "{e}");
    assert!(matches!(run(&f, &h, &old(), "w.both", vec![]), Out::Suspended(_)), "branches alone are as they were");
}

#[test]
fn a_failed_attempt_tries_its_effect_again() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    *h.fail_flaky.lock().unwrap() = true;
    j.attempt.store(1, Ordering::SeqCst);
    let Out::Failed(e) = run(&f, &h, &j, "w.flaky", vec![]) else { panic!("should fail") };
    assert!(e.starts_with("store:"), "{e}");
    assert!(j.get("#1").unwrap().err.is_some(), "the failure is journaled");
    // The runner tries the run again as attempt 2: the failure from attempt 1 is not replayed.
    j.attempt.store(2, Ordering::SeqCst);
    let Out::Done(v) = run(&f, &h, &j, "w.flaky", vec![]) else { panic!("should finish") };
    assert_eq!(v, r#""none""#);
    assert_eq!(j.get("#1").unwrap().ok, Some(serde_json::json!({"$": "ctor", "c": "None", "a": []})));
}

#[test]
fn a_secret_is_the_same_after_a_sleep_and_never_in_the_clear() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    let kept = || vec![h.inner.perform("Seal.seal", &[Value::text("other"), secret("opened")]).unwrap()];
    assert!(matches!(run(&f, &h, &j, "w.keys", kept()), Out::Suspended(_)));
    assert_eq!(log(&h), ["Signing.newKey", "Db.put first key 1"]);
    let text = serde_json::to_string(&*j.entries.lock().unwrap()).unwrap();
    assert!(!text.contains("key 1") && !text.contains("opened"), "{text}");
    j.now.store(100, Ordering::SeqCst);
    let Out::Done(v) = run(&f, &h, &j, "w.keys", kept()) else { panic!("should finish") };
    assert_eq!(v, "true");
    assert_eq!(log(&h), ["Db.put then key 1"]);

    // A server that can't seal the key says so, before the workflow uses it.
    h.master_key.store(false, Ordering::SeqCst);
    let Out::Failed(e) = run(&f, &h, &Arc::new(Mem::default()), "w.keys", vec![Value::text("")]) else { panic!("should fail") };
    assert_eq!(e, "config: Signing.newKey gave a secret, which a workflow's journal keeps only sealed. Seal needs a master key");
    assert_eq!(log(&h), ["Signing.newKey"]);
    let Out::Failed(e) = run(&f, &h, &j, "w.keys", vec![Value::text("")]) else { panic!("should fail") };
    assert_eq!(e, "config: Seal needs a master key");
}

#[test]
fn what_a_workflow_cannot_do() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    let Out::Failed(e) = run(&f, &h, &j, "w.race", vec![]) else { panic!("race should be refused") };
    assert!(e.contains("Task.race can't run in a workflow"), "{e}");
    // A stream can't be read again from the journal.
    let Out::Failed(e) = run(&f, &h, &j, "w.stream", vec![]) else { panic!("a stream should be refused") };
    assert!(e.contains("Http.sendStream can't run in a workflow"), "{e}");

    // Code that changed under its journal is caught, not replayed wrongly.
    j.entries.lock().unwrap().insert("#1".into(), Entry { op: "Db.get".into(), ok: Some(serde_json::json!(null)), attempt: 1, ..Default::default() });
    let Out::Failed(e) = run(&f, &h, &j, "w.onboard", vec![Value::text("x")]) else { panic!("should fail") };
    assert!(e.starts_with(&format!("{REPLAY}:")) && e.contains("was Db.get, and now it is Db.put"), "{e}");

    // Outside a workflow, a server's run refuses Durable; a test's handler may answer it.
    let (defs, h2, hash) = (f.defs.clone(), h.clone(), f.ns["w.notInAWorkflow"].clone());
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler: h2.clone(), granted: Some(HashSet::new()), fuel: None });
    let e = rt.call(&hash, vec![]).err().unwrap();
    assert!(e.message().contains("Durable.sleep runs only in a workflow"), "{}", e.message());
    let rt = Runtime::new(defs, RuntimeOptions { handler: h2, granted: None, fuel: None });
    assert!(rt.call(&hash, vec![]).is_ok());
}

#[test]
fn a_workflows_own_handler_runs_again_and_only_what_it_passes_on_is_journaled() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    assert!(matches!(run(&f, &h, &j, "w.counted", vec![]), Out::Suspended(_)));
    assert_eq!(log(&h), ["Db.put a 1", "Db.get a"]);
    j.now.store(100, Ordering::SeqCst);
    match run(&f, &h, &j, "w.counted", vec![]) {
        Out::Done(v) => assert_eq!(v, "2"),
        Out::Failed(e) => panic!("{e}"),
        Out::Suspended(s) => panic!("{s:?}"),
    }
    assert_eq!(log(&h), ["Db.get a", "Db.put b 2"], "what ran before the sleep comes from the journal");
}

#[test]
fn rows_that_a_workflows_handler_passes_on_come_back_from_the_journal() {
    let f = fixture();
    let (h, j) = (counting(&f), Arc::new(Mem::default()));
    assert!(matches!(run(&f, &h, &j, "w.reads", vec![]), Out::Suspended(_)));
    j.now.store(100, Ordering::SeqCst);
    match run(&f, &h, &j, "w.reads", vec![]) {
        Out::Done(v) => assert_eq!(v, "[true,true,true,true]"),
        Out::Failed(e) => panic!("{e}"),
        Out::Suspended(s) => panic!("{s:?}"),
    }
    assert!(j.entries.lock().unwrap().values().all(|e| e.sealed.is_none()), "rows hold no secret, so the journal keeps them as they are");
}
