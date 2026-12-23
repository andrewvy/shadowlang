//! Schedules and jobs, run by the app's own servers: a schedule's run happens once
//! however many servers serve the environment, a queued job runs outside the request
//! and on the code current when it runs, enqueueOnce keeps one job per key, failures
//! are retried, and promote checks schedules like routes.

use crate::away::Away;
use async_trait::async_trait;
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::StoredObject;
use shadow_core::log::Log;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::records::{EnvRecord, NS_RECORD};
use shadow_deploy::{Keyring, Sign, signed_bytes};
use shadow_runtime::background as bg;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const V1: &str = r#"
type Count = { n: Int }
table counts: Table<Text, Count>

fn bump(name: Text): Option<Count> / {Db} {
  Table.update(counts, name, fn(c: Option<Count>) => match c {
    Some(x) => Some(Count { n: x.n + 1 }),
    None => Some(Count { n: 1 })
  })
}

fn tick(at: Int): Unit / {Db} {
  bump("ticks");
  Db.put("planned", Int.toText(at))
}

fn welcome(id: Text): Unit / {Db} {
  Db.put("welcomed-" ++ id, "v1")
}

fn boom(id: Text): Unit / {Db} {
  bump("boom");
  Db.put("boom", Int.toText(1 / 0))
}

// It can't do its work now, and says so.
fn busy(id: Text): Result<Unit, Text> / {Db} {
  bump("busy");
  if id == "late" { Err("private words about ${id}") } else { Ok(()) }
}

fn ask(id: Text, body: Text): Response / {Db, Jobs} {
  Jobs.enqueue(busy, id);
  Response.created(id)
}

fn signup(id: Text, body: Text): Response / {Db, Jobs} {
  Jobs.enqueue(welcome, id);
  Response.created(id)
}

fn later(id: Text, body: Text): Response / {Db, Jobs} {
  Jobs.enqueueAt(1, welcome, id);
  Response.created(id)
}

fn once(id: Text, body: Text): Response / {Db, Jobs} {
  if Jobs.enqueueOnce("welcome:" ++ id, welcome, id) { Response.created("queued") } else { Response.ok("already") }
}

fn explode(id: Text, body: Text): Response / {Db, Jobs} {
  Jobs.enqueue(boom, id);
  Response.created(id)
}
"#;

fn routes() -> IndexMap<String, String> {
    [
        ("POST /signup/:id", "signup"),
        ("POST /later/:id", "later"),
        ("POST /once/:id", "once"),
        ("POST /explode/:id", "explode"),
        ("POST /ask/:id", "ask"),
        ("SCHEDULE ticker every minute", "tick"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

async fn edit(envs: &mut Environments, source: &str) -> String {
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    envs.cb.ns_hash_of("main").await.unwrap()
}

struct Fx {
    store: Arc<dyn ObjectStore>,
    envs: Environments,
    servers: Vec<Server>,
    logs: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

/// An environment `prod` with V1 promoted, its schedule already seen ten minutes ago
/// (so a run is due at once), served by `n` servers.
async fn setup(n: usize) -> Fx {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    setup_on(n, store.clone(), store).await
}

/// The same with this store, which the servers reach as `served`.
async fn setup_on(n: usize, store: Arc<dyn ObjectStore>, served: Arc<dyn ObjectStore>) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let h = edit(&mut envs, V1).await;
    envs.create("prod", Some(routes()), Some(vec!["Db".into(), "Jobs".into()]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let ago = bg::LEASE_MS * 20;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let key = "SCHEDULE ticker every minute";
    store.put_if_absent(&bg::since_key("prod", "ticker", key), &serde_json::json!({ "since": now - ago, "key": key }).to_string()).await.unwrap();
    let mut fx = Fx { store, envs, servers: vec![], logs: Arc::default(), _dir: dir };
    for _ in 0..n {
        fx.serve(served.clone()).await;
    }
    fx
}

impl Fx {
    /// One more server, which reaches the store as `served`.
    async fn serve(&mut self, served: Arc<dyn ObjectStore>) {
        let keys = self._dir.path().join(format!("server-keys-{}", self.servers.len()));
        let envs = Environments::new(Codebase::new(served.clone()), Keyring::new(keys, served.clone()).unwrap(), EnvOptions::default());
        let logs = self.logs.clone();
        // The servers share one database, as servers of one environment do.
        let db = shadow_db::open_database(&db_url(&self._dir), &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
        let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, background_ms: 40, db: Some(db), ..Default::default() };
        let log = Log::new(move |line| logs.lock().unwrap().push(line.said()));
        self.servers.push(serve(Codebase::new(served), envs, "prod", opts, log).await.unwrap());
    }

    /// The hash of a function of `main`.
    async fn hash(&mut self, name: &str) -> String {
        let h = self.envs.cb.ns_hash_of("main").await.unwrap();
        self.envs.cb.get_ns(&h).await.unwrap()[name].clone()
    }
}

fn db_url(dir: &tempfile::TempDir) -> String {
    format!("sqlite:{}", dir.path().join("prod.db").display())
}

/// Every row of the environment's database, as text.
async fn rows(fx: &Fx) -> Vec<String> {
    let db = shadow_db::open_database(&db_url(&fx._dir), &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
    let store = fx.store.clone();
    let defs = shadow_runtime::CodebaseDefs::new(Codebase::new(store.clone()));
    tokio::task::spawn_blocking(move || shadow_db::SqlTables::open(db, defs, "prod", Some(store)).unwrap().texts().unwrap()).await.unwrap()
}

async fn kv(store: &Arc<dyn ObjectStore>, k: &str) -> Option<String> {
    store.get(&format!("data/prod/kv/{k}")).await.unwrap().map(|o| o.body)
}

/// Wait up to 10 s for `f` to give Some.
async fn until<T, F: std::future::Future<Output = Option<T>>>(mut f: impl FnMut() -> F) -> T {
    for _ in 0..500 {
        if let Some(x) = f().await {
            return x;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out")
}

/// The first try of job `seq` didn't begin, since the store didn't say what to run. The store is
/// back now, and another server doesn't wait for the time of the next try.
async fn tries_again(fx: &mut Fx, seq: i64, store: &Away) {
    let key = bg::job_state_key("prod", seq);
    let waits = until(|| async { bg::get_state(fx.store.as_ref(), &key).await.unwrap().map(|(s, _)| s).filter(|s| s.state != "running") }).await;
    assert_eq!((waits.state.as_str(), waits.attempt, waits.error.as_deref()), ("retry", 0, Some("no answer")));
    store.is_back();
    assert!(bg::set_job_state(fx.store.as_ref(), "prod", seq, |s| Some(bg::RunState { retry_at: Some(0), ..s? })).await.unwrap());
    fx.serve(fx.store.clone()).await;
}

async fn post(srv: &Server, path: &str) -> (u16, String) {
    let r = reqwest::Client::new().post(format!("http://{}{path}", srv.addr)).body("").send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_run_happens_once_across_servers() {
    // A minute that turns during the test makes a second run due.
    let into_minute = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 % 60_000;
    if into_minute > 45_000 {
        tokio::time::sleep(Duration::from_millis(60_000 - into_minute)).await;
    }
    let fx = setup(3).await;
    let planned: i64 = until(|| async { kv(&fx.store, "planned").await.and_then(|p| p.parse().ok()) }).await;
    // The planned time is the latest minute boundary: only the last missed run happens.
    assert_eq!(planned % 60_000, 0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    assert!(now - planned < 60_000 + 5_000, "the run is the newest one due");
    let st = until(|| async { bg::get_state(fx.store.as_ref(), &bg::tick_key("prod", "ticker", planned)).await.unwrap().filter(|(s, _)| s.state == "done") })
        .await
        .0;
    assert_eq!(st.attempt, 1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Three servers, one run.
    let rows = rows(&fx).await;
    let ticks: Vec<&String> = rows.iter().filter(|r| r.contains("\"ticks\"")).collect();
    assert_eq!(ticks.len(), 1, "one counts row: {rows:?}");
    assert!(ticks[0].contains("\"n\":1"), "ran once: {}", ticks[0]);
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_run_outside_the_request_on_current_code() {
    let mut fx = setup(2).await;
    let (status, _) = post(&fx.servers[0], "/signup/ada").await;
    assert_eq!(status, 201);
    assert_eq!(until(|| async { kv(&fx.store, "welcomed-ada").await }).await, "v1");

    // enqueueAt with a time already past runs at once.
    let (status, _) = post(&fx.servers[1], "/later/bob").await;
    assert_eq!(status, 201);
    assert_eq!(until(|| async { kv(&fx.store, "welcomed-bob").await }).await, "v1");
    let v2 = V1.replace("Db.put(\"welcomed-\" ++ id, \"v1\")", "Db.put(\"welcomed-\" ++ id, \"v2\")");
    let h2 = edit(&mut fx.envs, &v2).await;
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (status, _) = post(&fx.servers[0], "/signup/cy").await;
    assert_eq!(status, 201);
    assert_eq!(until(|| async { kv(&fx.store, "welcomed-cy").await }).await, "v2");
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_waits_until_the_store_says_what_to_run() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let away = Away::new(store.clone());
    let mut fx = setup_on(1, store, away.clone()).await;
    away.goes("ns/");
    assert_eq!(post(&fx.servers[0], "/signup/ada").await.0, 201);
    tries_again(&mut fx, 1, &away).await;
    assert_eq!(until(|| async { kv(&fx.store, "welcomed-ada").await }).await, "v1");
    let done = until(|| async { bg::get_state(fx.store.as_ref(), &bg::job_state_key("prod", 1)).await.unwrap().filter(|(s, _)| s.state == "done") }).await.0;
    assert_eq!((done.attempt, done.error), (1, None));
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_queued_by_an_old_version_runs_under_its_name_now() {
    let mut fx = setup(1).await;
    // Queue straight into the store, as v1 would, with v1's hash and a time in the future.
    let ns = fx.envs.cb.ns_hash_of("main").await.unwrap();
    let m = fx.envs.cb.get_ns(&ns).await.unwrap();
    let old = m.get("welcome").unwrap().clone();
    let v2 = V1.replace("Db.put(\"welcomed-\" ++ id, \"v1\")", "Db.put(\"welcomed-\" ++ id, \"v2\")");
    let h2 = edit(&mut fx.envs, &v2).await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    bg::enqueue(
        fx.store.as_ref(),
        "prod",
        &bg::JobEntry { f: old.clone(), arg: serde_json::json!("dee"), at: now + 2000, key: None, enqueued: now, hole: None },
    )
    .await
    .unwrap();
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    assert_eq!(until(|| async { kv(&fx.store, "welcomed-dee").await }).await, "v2");
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_whose_code_had_two_names_never_runs_as_the_other() {
    let mut fx = setup(1).await;
    // `farewell` starts out as a copy of `welcome`, and both change after a job is queued.
    let both = |w: &str, f: &str| {
        let job = |name: &str, says: &str| format!("fn {name}(id: Text): Unit / {{Db}} {{ Db.put(\"told-\" ++ id, \"{says}\") }}\n");
        let queues = "fn ask(id: Text, body: Text): Response / {Db, Jobs} { Jobs.enqueue(greet, id); Jobs.enqueue(farewell, id); Response.ok(id) }\n";
        job("greet", w) + &job("farewell", f) + queues
    };
    let h = edit(&mut fx.envs, &both("tbd", "tbd")).await;
    fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let queued = fx.envs.cb.get_ns(&h).await.unwrap()["farewell"].clone();
    let queue = |arg: &str, at: i64| bg::JobEntry { f: queued.clone(), arg: serde_json::json!(arg), at, key: None, enqueued: at, hole: None };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    bg::enqueue(fx.store.as_ref(), "prod", &queue("ada", now + 2000)).await.unwrap();
    let h = edit(&mut fx.envs, &both("hello", "goodbye")).await;
    fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    // Which of the two it was queued as isn't known: it runs the code it was queued with.
    assert_eq!(until(|| async { kv(&fx.store, "told-ada").await }).await, "tbd");
    // Where both names have the same code still, it is that.
    let h = edit(&mut fx.envs, &both("hi", "hi")).await;
    fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    bg::enqueue(fx.store.as_ref(), "prod", &queue("bob", now)).await.unwrap();
    assert_eq!(until(|| async { kv(&fx.store, "told-bob").await }).await, "hi");
    for s in fx.servers {
        s.stop().await;
    }
}

/// The next record of `prod`, as another build could write it.
async fn rewrite(fx: &mut Fx, change: impl FnOnce(&mut EnvRecord)) {
    let (mut rec, etag) = fx.envs.get("prod").await.unwrap().unwrap();
    change(&mut rec);
    rec.seq += 1;
    rec.hub = None;
    rec.sig = serde_json::Value::Null;
    let keys = Keyring::new(fx._dir.path().join("keys"), fx.store.clone()).unwrap();
    let signed = keys.ensure("human:morgan").await.unwrap().sign(&signed_bytes(&rec.unsigned()), NS_RECORD).unwrap();
    rec.sig = signed.to_value();
    let body = serde_json::to_string(&rec).unwrap();
    assert!(fx.store.put_if_match("refs/env/prod", &body, Some(&etag)).await.unwrap().is_some());
}

/// A job runs what the record says, which is what the promote showed. A record that an older build
/// wrote says nothing of that, so there it goes by the names in the history, once they can be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_runs_what_the_record_says_it_runs() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let away = Away::new(store.clone());
    let mut fx = setup_on(1, store, away.clone()).await;
    let told = |says: &str| format!("fn tell(id: Text): Unit / {{Db}} {{ Db.put(\"told-\" ++ id, \"{says}\") }}\n");
    // No route queues `tell`, so no review of a new one says that a job would run it.
    let h = edit(&mut fx.envs, &told("v1")).await;
    fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let f = fx.envs.cb.get_ns(&h).await.unwrap()["tell"].clone();
    let h = edit(&mut fx.envs, &told("v2")).await;
    fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    assert_eq!(fx.envs.get("prod").await.unwrap().unwrap().0.jobs, Some(Default::default()));
    let queue = |arg: &str| bg::JobEntry { f: f.clone(), arg: serde_json::json!(arg), at: 0, key: None, enqueued: 0, hole: None };
    bg::enqueue(fx.store.as_ref(), "prod", &queue("ada")).await.unwrap();
    assert_eq!(until(|| async { kv(&fx.store, "told-ada").await }).await, "v1");

    rewrite(&mut fx, |rec| rec.jobs = None).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(post(&fx.servers[0], "/signup/bob").await.0, 201);
    until(|| async { kv(&fx.store, "welcomed-bob").await }).await;
    away.goes("ns/");
    let cy = bg::enqueue(fx.store.as_ref(), "prod", &queue("cy")).await.unwrap().unwrap();
    tries_again(&mut fx, cy, &away).await;
    assert_eq!(until(|| async { kv(&fx.store, "told-cy").await }).await, "v2");
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_whose_argument_changed_type_runs_the_code_that_queued_it() {
    let mut fx = setup(1).await;
    let v1 = "type Hello = { to: Int }\nfn greet(h: Hello): Unit / {Db} { Db.put(\"greeted\", \"v1 ${h.to + 1}\") }
              fn mail(to: Text @Personal): Unit / {Db} { let _to = to; Db.put(\"mailed\", \"v1\") }\n";
    let h1 = edit(&mut fx.envs, v1).await;
    let had = fx.envs.cb.get_ns(&h1).await.unwrap();
    let (old, labelled) = (had["greet"].clone(), had["mail"].clone());
    fx.envs.promote("prod", &h1, "human:morgan", PromoteOptions::default()).await.unwrap();
    // `greet` itself is written as before: what it takes changes with the record.
    let v2 = V1.replace("\"v1\"", "\"v2\"")
        + "type Hello = { to: Text }\nfn greet(h: Hello): Unit / {Db} { Db.put(\"greeted\", \"v2 ${h.to}\") }
           fn mail(to: Text): Unit / {Db} { Db.put(\"mailed\", \"v2 ${to}\") }\n";
    let h2 = edit(&mut fx.envs, &v2).await;
    let new = fx.envs.cb.get_ns(&h2).await.unwrap().get("greet").unwrap().clone();
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    // The server is on v2 once a job of a request says so.
    let mut n = 0;
    while kv(&fx.store, &format!("welcomed-x{n}")).await.as_deref() != Some("v2") {
        n += 1;
        assert!(n < 50, "the server stays on v1");
        assert_eq!(post(&fx.servers[0], &format!("/signup/x{n}")).await.0, 201);
        until(|| async { kv(&fx.store, &format!("welcomed-x{n}")).await }).await;
    }
    // Only now does a workflow of v1 wake up and queue its job.
    for (f, to, want) in [(old, serde_json::json!(41), "v1 42"), (new, serde_json::json!("ada"), "v2 ada")] {
        let arg = serde_json::json!({"$": "rec", "f": {"to": to}});
        bg::enqueue(fx.store.as_ref(), "prod", &bg::JobEntry { f, arg, at: 0, key: None, enqueued: 0, hole: None }).await.unwrap();
        until(|| async { kv(&fx.store, "greeted").await.filter(|g| g == want) }).await;
    }
    // An argument with a label that `mail` doesn't say any more is another one, too.
    let queue = || bg::JobEntry { f: labelled.clone(), arg: serde_json::json!("ada@example.com"), at: 0, key: None, enqueued: 0, hole: None };
    bg::enqueue(fx.store.as_ref(), "prod", &queue()).await.unwrap();
    assert_eq!(until(|| async { kv(&fx.store, "mailed").await }).await, "v1");
    // An older build could write that such a job runs the new `mail`.
    let now = fx.envs.cb.get_ns(&h2).await.unwrap()["mail"].clone();
    rewrite(&mut fx, |rec| rec.jobs = Some([(labelled.clone(), Some(now))].into_iter().collect())).await;
    let mut n = 0;
    let why = loop {
        let seq = bg::enqueue(fx.store.as_ref(), "prod", &queue()).await.unwrap().unwrap();
        let ended = async || bg::get_state(fx.store.as_ref(), &bg::job_state_key("prod", seq)).await.unwrap().map(|(s, _)| s).filter(|s| s.state != "running");
        let s = until(&ended).await;
        if s.state == "failed" {
            break s.error.unwrap();
        }
        // The server had not seen that record yet.
        n += 1;
        assert!(n < 50, "the server stays on the record before");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(why, "what it gives to mail has a label, and mail doesn't say so in the version served");
    assert_eq!(kv(&fx.store, "mailed").await.unwrap(), "v1");
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enqueue_once_and_failures() {
    let fx = setup(1).await;
    assert_eq!(post(&fx.servers[0], "/once/eve").await, (201, "queued".into()));
    let second = post(&fx.servers[0], "/once/eve").await;
    // Either still queued (already), or done and released (queued again): never two at once.
    assert!(second == (200, "already".into()) || second == (201, "queued".into()), "{second:?}");
    until(|| async { kv(&fx.store, "welcomed-eve").await }).await;

    post(&fx.servers[0], "/explode/x").await;
    let (pending, _) = until(|| async {
        let (p, f) = bg::scan(fx.store.as_ref(), "prod").await.unwrap();
        p.iter().any(|j| j.state.as_ref().is_some_and(|s| s.state == "retry")).then_some((p, f))
    })
    .await;
    let s = pending.iter().find_map(|j| j.state.clone().filter(|s| s.state == "retry")).unwrap();
    assert_eq!(s.attempt, 1);
    assert!(s.error.as_deref().unwrap_or("").contains("error "), "{s:?}");
    assert!(s.retry_at.unwrap() > s.started);
    assert!(fx.logs.lock().unwrap().iter().any(|l| l.contains("job ") && l.contains("failed (error")));
    for s in fx.servers {
        s.stop().await;
    }
}

/// A job to queue.
fn job(f: &str, arg: &str, key: Option<&str>) -> bg::JobEntry {
    bg::JobEntry { f: f.into(), arg: serde_json::json!(arg), at: 0, key: key.map(Into::into), enqueued: 0, hole: None }
}

#[tokio::test]
async fn a_key_is_free_if_its_job_did_not_go_in() {
    let store = Away::new(Arc::new(MemoryStore::new()));
    let queue = || async { bg::enqueue(&*store, "prod", &job("f", "ada", Some("k"))).await };
    for part in ["once/", "head", "q/"] {
        store.goes(&format!("data/prod/jobs/{part}"));
        assert!(queue().await.is_err(), "{part}");
    }
    store.is_back();
    assert!(queue().await.unwrap().is_some());
    assert_eq!(queue().await.unwrap(), None);
}

/// Readers give up on a number whose entry isn't there after a while.
#[tokio::test]
async fn a_job_that_was_written_slowly_takes_another_number() {
    let inner: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let store = Away::new(inner.clone());
    store.hangs("data/prod/jobs/q/");
    let slow = store.clone();
    let queued = tokio::spawn(async move { bg::enqueue(&*slow, "prod", &job("f", "ada", Some("k"))).await });
    until(|| async { (bg::counter(&*inner, &bg::head_key("prod")).await.unwrap().0 == 1).then_some(()) }).await;
    bg::fill_hole(&*inner, "prod", 1).await.unwrap();
    store.is_back();
    assert_eq!(queued.await.unwrap().unwrap(), Some(2));
    assert_eq!(bg::get_entry(&*inner, "prod", 2).await.unwrap(), Some(job("f", "ada", Some("k"))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_of_many_jobs_gets_a_key() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let queue = |arg: i32| {
        let store = store.clone();
        tokio::spawn(async move { bg::enqueue(&*store, "prod", &job("f", &arg.to_string(), Some("k"))).await.unwrap() })
    };
    let told: Vec<_> = futures::future::join_all((0..20).map(queue)).await.into_iter().filter_map(Result::unwrap).collect();
    let (waiting, _) = bg::scan(&*store, "prod").await.unwrap();
    assert_eq!((told.len(), told), (1, waiting.iter().map(|p| p.seq).collect()));
}

/// An older job may let go of the key late, or more than once.
#[tokio::test]
async fn a_key_is_taken_only_from_the_job_that_has_it() {
    let store = MemoryStore::new();
    let job = job("f", "ada", Some("k"));
    let queue = || async { bg::enqueue(&store, "prod", &job).await.unwrap() };
    assert_eq!((queue().await, queue().await), (Some(1), None));
    assert!(bg::set_job_state(&store, "prod", 1, |_| Some(bg::RunState { state: "done".into(), ..bg::RunState::running("m", 1, 0) })).await.unwrap());
    assert_eq!(queue().await, Some(2));
    bg::release_key(&store, "prod", &job, 1).await.unwrap();
    assert_eq!(queue().await, None);
    bg::release_key(&store, "prod", &job, 2).await.unwrap();
    assert_eq!(store.get(&bg::once_key("prod", "k")).await.unwrap().map(|o| o.body), None);
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// The state of a job that has run.
fn done() -> String {
    bg::RunState { state: "done".into(), ..bg::RunState::running("m", 1, 0) }.to_body()
}

/// A job waits for a time next month, and thousands are queued after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_set_for_later_holds_up_no_other() {
    let mut fx = setup(1).await;
    let f = fx.hash("welcome").await;
    let (store, at) = (fx.store.clone(), now() + 30 * 24 * 3_600_000);
    bg::enqueue(&*store, "prod", &bg::JobEntry { at, ..job(&f, "eve", None) }).await.unwrap();
    for seq in 2..3_000 {
        store.put_if_absent(&bg::job_state_key("prod", seq), &done()).await.unwrap();
        bg::enqueue(&*store, "prod", &job(&f, "bob", None)).await.unwrap();
    }
    assert_eq!(post(&fx.servers[0], "/signup/ada").await.0, 201);
    until(|| async { kv(&store, "welcomed-ada").await }).await;
    // The queue is worked off, but for that job.
    until(|| async { (bg::floor(&*store, "prod").await.unwrap().0 == bg::Floor { seq: 0, past: 3_000 }).then_some(()) }).await;
    assert_eq!(bg::list_later(&*store, "prod").await.unwrap(), [(1, at)]);
    assert_eq!(bg::pending(&*store, "prod").await.unwrap().iter().map(|p| p.seq).collect::<Vec<_>>(), [1]);
    for s in fx.servers {
        s.stop().await;
    }
}

/// A server that starts reads none of the jobs that have finished, and runs those that wait on time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_goes_on_where_the_queue_is() {
    let mut fx = setup(0).await;
    let f = fx.hash("welcome").await;
    let (store, at) = (fx.store.clone(), now() + 1_500);
    bg::enqueue(&*store, "prod", &bg::JobEntry { at, ..job(&f, "eve", None) }).await.unwrap();
    bg::put_later(&*store, "prod", 1, at).await.unwrap();
    for seq in 2..=60 {
        store.put_if_absent(&bg::job_state_key("prod", seq), &done()).await.unwrap();
        bg::enqueue(&*store, "prod", &job(&f, "bob", None)).await.unwrap();
    }
    bg::raise_floor(&*store, "prod", bg::Floor { seq: 0, past: 60 }).await.unwrap();
    // Were the entry of one that has finished read, the queue would wait for it.
    let served = Away::new(store.clone());
    served.goes(&bg::entry_key("prod", 2));
    fx.serve(served).await;
    until(|| async { kv(&store, "welcomed-eve").await }).await;
    assert!(now() >= at);
    until(|| async { (bg::floor(&*store, "prod").await.unwrap().0 == bg::Floor { seq: 60, past: 60 }).then_some(()) }).await;
    assert_eq!(bg::list_later(&*store, "prod").await.unwrap(), []);
    for s in fx.servers {
        s.stop().await;
    }
}

/// A job that has finished stays on the list of those that wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_queue_goes_on_when_nothing_can_be_deleted() {
    let mut fx = setup(0).await;
    let f = fx.hash("welcome").await;
    let (store, at) = (fx.store.clone(), now() + 300);
    bg::enqueue(&*store, "prod", &bg::JobEntry { at, ..job(&f, "eve", None) }).await.unwrap();
    bg::put_later(&*store, "prod", 1, at).await.unwrap();
    bg::raise_floor(&*store, "prod", bg::Floor { seq: 0, past: 1 }).await.unwrap();
    for seq in 2..=60 {
        store.put_if_absent(&bg::job_state_key("prod", seq), &done()).await.unwrap();
        bg::enqueue(&*store, "prod", &job(&f, "bob", None)).await.unwrap();
    }
    let served = Away::new(store.clone());
    served.keeps_all();
    fx.serve(served).await;
    until(|| async { kv(&store, "welcomed-eve").await }).await;
    assert_eq!(post(&fx.servers[0], "/signup/ada").await.0, 201);
    until(|| async { kv(&store, "welcomed-ada").await }).await;
    until(|| async { (bg::floor(&*store, "prod").await.unwrap().0 == bg::Floor { seq: 61, past: 61 }).then_some(()) }).await;
    assert_eq!(bg::list_later(&*store, "prod").await.unwrap(), [(1, at)]);
    for s in fx.servers {
        s.stop().await;
    }
}

/// Three servers work on one queue, and one of them starts later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_job_runs_once_across_servers() {
    let mut fx = setup(2).await;
    let f = fx.hash("bump").await;
    let (store, now) = (fx.store.clone(), now());
    for i in 0..200 {
        let at = if i % 5 == 0 { now + i * 10 } else { 0 };
        bg::enqueue(&*store, "prod", &bg::JobEntry { at, ..job(&f, &format!("job-{i}"), None) }).await.unwrap();
        if i == 100 {
            fx.serve(store.clone()).await;
        }
    }
    until(|| async { bg::pending(&*store, "prod").await.unwrap().is_empty().then_some(()) }).await;
    let ran: Vec<String> = rows(&fx).await.into_iter().filter(|r| r.contains("job-")).collect();
    assert_eq!(ran.len(), 200);
    assert!(ran.iter().all(|r| r.contains("\"n\":1")), "{ran:?}");
    for s in fx.servers {
        s.stop().await;
    }
}

/// Each call of a bucket takes a while, so a server doesn't start one job after the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_jobs_start_at_once() {
    let store = Arc::new(Watched::default());
    let mut fx = setup_on(0, store.clone(), store.clone()).await;
    let f = fx.hash("bump").await;
    for i in 0..40 {
        bg::enqueue(&*store, "prod", &job(&f, &format!("job-{i}"), None)).await.unwrap();
    }
    fx.serve(store.clone()).await;
    until(|| async { bg::pending(&*store, "prod").await.unwrap().is_empty().then_some(()) }).await;
    // 16 may run at a time, and one of them can be the schedule's.
    let at_once = store.at_once.load(Relaxed);
    assert!((8..=16).contains(&at_once), "{at_once}");
    fx.servers.remove(0).stop().await;
}

/// Two jobs with one key are in the queue, as whoever queued the second stopped before it could
/// see that the first has the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_with_one_key_run_one_after_the_other() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let served = Away::new(store.clone());
    let mut fx = setup_on(2, store.clone(), served.clone()).await;
    let f = fx.hash("welcome").await;
    served.hangs("data/prod/kv/welcomed-ada");
    for (seq, arg) in [(1, "ada"), (2, "bob")] {
        let entry = serde_json::to_string(&job(&f, arg, Some("k"))).unwrap();
        assert!(store.put_if_absent(&bg::entry_key("prod", seq), &entry).await.unwrap());
    }
    assert!(store.put_if_absent(&bg::head_key("prod"), r#"{"seq":2}"#).await.unwrap());
    let state = async |seq| bg::get_state(&*store, &bg::job_state_key("prod", seq)).await.unwrap().map(|(s, _)| s);
    until(async || state(1).await).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!((state(1).await.unwrap().state.as_str(), state(2).await), ("running", None));
    served.is_back();
    let done = async |seq| state(seq).await.filter(|s| s.state == "done");
    let (first, second) = (until(async || done(1).await).await, until(async || done(2).await).await);
    assert!(first.finished.unwrap() <= second.started, "{first:?} {second:?}");
    for s in fx.servers {
        s.stop().await;
    }
}

/// A job that answers `Err` failed and is tried again; one that answers `Ok` is done. What the
/// `Err` holds is in neither the job's record nor the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_that_answers_err_is_tried_again() {
    let fx = setup(1).await;
    post(&fx.servers[0], "/ask/ready").await;
    post(&fx.servers[0], "/ask/late").await;
    let pending = until(|| async {
        let (p, _) = bg::scan(fx.store.as_ref(), "prod").await.unwrap();
        (p.len() == 1 && p[0].state.as_ref().is_some_and(|s| s.state == "retry")).then_some(p)
    })
    .await;
    let s = pending[0].state.clone().unwrap();
    assert!(s.attempt == 1 && s.error.as_deref().is_some_and(|e| e.ends_with("it answered Err")), "{s:?}");
    let logs = fx.logs.lock().unwrap().join("\n");
    assert!(logs.contains("it answered Err") && !logs.contains("private words"), "{logs}");
    for s in fx.servers {
        s.stop().await;
    }
}

/// A store that counts how often the queues are looked into, and how many jobs are started at once.
#[derive(Default)]
struct Watched {
    inner: MemoryStore,
    jobs: AtomicUsize,
    workflows: AtomicUsize,
    starting: AtomicUsize,
    at_once: AtomicUsize,
}

#[async_trait]
impl ObjectStore for Watched {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        if key == bg::head_key("prod") {
            self.jobs.fetch_add(1, Relaxed);
        }
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        if etag.is_none() && key.contains("/jobs/s/") {
            self.at_once.fetch_max(self.starting.fetch_add(1, Relaxed) + 1, Relaxed);
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.starting.fetch_sub(1, Relaxed);
        }
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        if prefix.ends_with("/workflows/active/") {
            self.workflows.fetch_add(1, Relaxed);
        }
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> shadow_store::Result<bool> {
        self.inner.delete(key).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queue_nothing_can_add_to_is_left_alone_once_it_is_empty() {
    let watched = Arc::new(Watched::default());
    let store: Arc<dyn ObjectStore> = watched.clone();
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let h = edit(&mut envs, V1).await;
    // It grants neither Jobs nor Workflows, and one job is left from when it did.
    let only: IndexMap<String, String> = [("SCHEDULE ticker every minute".to_string(), "tick".to_string())].into();
    envs.create("prod", Some(only), Some(vec!["Db".into()]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let f = envs.cb.get_ns(&h).await.unwrap()["welcome"].clone();
    bg::enqueue(store.as_ref(), "prod", &bg::JobEntry { f, arg: serde_json::json!("ada"), at: 0, key: None, enqueued: 0, hole: None }).await.unwrap();
    let server_envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server"), store.clone()).unwrap(), EnvOptions::default());
    let db = shadow_db::open_database(&db_url(&dir), &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 50, background_ms: 10, db: Some(db), ..Default::default() };
    let server = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Log::none()).await.unwrap();
    // The job still runs. Once it is finished nobody asks for more.
    until(|| async { kv(&store, "welcomed-ada").await }).await;
    until(|| async { (bg::counter(store.as_ref(), &bg::floor_key("prod")).await.unwrap().0 == 1).then_some(()) }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let asked = || (watched.jobs.load(Relaxed), watched.workflows.load(Relaxed));
    let before = asked();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(asked(), before);
    // Granted, each pass looks: a request on any server may have added something.
    envs.configure("prod", None, Some(vec!["Db".into(), "Jobs".into(), "Workflows".into()]), None, "human:morgan", None).await.unwrap();
    until(|| async { (asked().0 > before.0 + 5 && asked().1 > before.1 + 5).then_some(()) }).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_and_schedules_are_checked() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    // A job must be a named function.
    let bad = "fn go(id: Text): Response / {Jobs} {\n  Jobs.enqueue(fn(x: Text) => (), id);\n  Response.ok(id)\n}\n";
    let req = EditRequest { source: Some(bad.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let e = envs.cb.edit("main", &req).await;
    let text = format!("{e:?}");
    assert!(text.contains("S0406"), "{text}");
    // A job's effects count as the caller's.
    let h = edit(&mut envs, V1).await;
    let mut r = routes();
    envs.create("prod", Some(r.clone()), Some(vec!["Jobs".into()]), None, "human:morgan").await.unwrap();
    let blocked = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await;
    let blocked = format!("{:?}", blocked.err());
    assert!(blocked.contains("Db"), "{blocked}");
    // Schedules must read as schedules, and their functions must fit.
    r.insert("SCHEDULE nightly daily at 03:00".into(), "tick".into());
    let e = envs.create("staging", Some(r.clone()), Some(vec!["Db".into(), "Jobs".into()]), None, "human:morgan").await;
    assert!(format!("{e:?}").contains("time zone"), "{e:?}");
    r.shift_remove("SCHEDULE nightly daily at 03:00");
    r.insert("SCHEDULE nightly daily at 03:00 UTC".into(), "welcome".into());
    envs.create("staging", Some(r), Some(vec!["Db".into(), "Jobs".into()]), None, "human:morgan").await.unwrap();
    let blocked = envs.promote("staging", &h, "human:morgan", PromoteOptions::default()).await;
    let blocked = format!("{:?}", blocked.err());
    assert!(blocked.contains("schedule nightly needs a function that takes nothing, or one Int"), "{blocked}");
}
