//! Durable workflows, run by the app's own servers: a run sleeps and waits for a signal
//! across claims, effects before a sleep happen once however many times it runs again, a
//! run stays on the code it started on after a promote, and promote refuses Durable outside
//! workflows.

use crate::away::Away;
use async_trait::async_trait;
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::StoredObject;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_runtime::background as bg;
use shadow_runtime::durable::signal_parts;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::latency::LatencyStore;
use shadow_store::{MemoryStore, ObjectStore, StoreError};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const V1: &str = r#"
signal approved: Bool

origin mail = "http://127.0.0.1:PORT"

fn onboard(id: Text): Text / {Db, Net<mail>, Durable} {
  Db.put("started-" ++ id, "yes");
  Http.send(mail, Request.new("POST", "/send", id ++ ": welcome"));
  Durable.sleep(300);
  Db.put("slept-" ++ id, "yes");
  match Durable.wait(approved, 60000) {
    Some(true) => {
      Http.send(mail, Request.new("POST", "/send", id ++ ": activated"));
      Db.put("done-" ++ id, "v1");
      "activated v1"
    },
    _ => "not approved",
  }
}

fn begin(id: Text, body: Text): Response / {Db, Net<mail>, Workflows} {
  let run = Workflows.start(onboard, id);
  Db.put("run-" ++ id, run);
  Response.created(run)
}

fn approve(run: Text, body: Text): Response / {Workflows} {
  if Workflows.signal(run, approved, true) { Response.ok("sent") } else { Response.notFound("no such run") }
}

signal vote: Text

fn elect(place: Text): Unit / {Db, Durable} {
  let one = fn() => Option.withDefault(Durable.wait(vote, 60000), "nobody");
  Db.put(place, Text.join(Durable.all([one, one]), " and "))
}
fn poll(place: Text, body: Text): Response / {Db, Workflows} { Response.created(Workflows.start(elect, place)) }
fn cast(run: Text, who: Text, body: Text): Response / {Workflows} { Response.ok("${Workflows.signal(run, vote, who)}") }

type Nest = End | In(Nest)
type Kept = { nest: Nest }
table kept: Table<Text, Kept>

fn nest(levels: Int, held: Nest): Nest {
  if levels == 0 { held } else { nest(levels - 1, In(held)) }
}

fn levels(n: Nest, seen: Int): Int {
  match n { End => seen, In(held) => levels(held, seen + 1) }
}

fn measure(given: Nest): Unit / {Db, Durable} {
  Table.put(kept, "it", Kept { nest: given });
  let read = Table.get(kept, "it");
  Table.put(kept, "it", Kept { nest: End });
  Durable.sleep(100);
  let was = match read { Some(k) => levels(k.nest, 0), None => 0 };
  Db.put("measured", "${levels(given, 0)} given, ${was} read")
}

fn deep(body: Text): Response / {Db, Workflows} {
  Response.created(Workflows.start(measure, nest(400, End)))
}

type Stock = { left: Int }
type Packed = { order: Text }
table stock: Table<Text, Stock>
table packed: Table<Int, Packed>

fn pack(order: Text): Unit / {Db, Random} { Table.put(packed, Random.int(1000000000), Packed { order: order }) }
fn left(): Int / {Db} { match Table.get(stock, "tea") { Some(s) => s.left, None => 10 } }
fn names(a: Secret<Text>, b: Option<Secret<Text>>): Text {
  let of = fn(key: Secret<Text>) => match Signing.publicKey(key) { Ok(k) => Text.substring(k, 0, 40), Err(e) => e };
  match b { Some(b) => of(a) ++ " " ++ of(b), None => "none" }
}

fn sell(id: Text): Unit / {Db, Durable, Jobs, Random} {
  Table.put(stock, "tea", Stock { left: left() - 1 });
  Jobs.enqueue(pack, id);
  let a = Signing.newKey();
  let b = Table.atomic(fn() => { Table.put(stock, "keys", Stock { left: 1 }); Signing.newKey() });
  Db.put("keys", names(a, b));
  Durable.sleep(300);
  Durable.sleep(300);
  Db.put("keys-then", names(a, b))
}

fn sale(id: Text, body: Text): Response / {Db, Jobs, Random, Workflows} { Response.created(Workflows.start(sell, id)) }
fn restock(body: Text): Response / {Db} { Table.put(stock, "tea", Stock { left: 100 }); Response.ok("${left()}") }
fn see(body: Text): Response / {Db} { Response.ok("${left()} left, ${Table.count(packed)} to pack") }
"#;

fn routes() -> IndexMap<String, String> {
    let own = ["begin/:id", "approve/:run", "poll/:place", "cast/:run/:who", "deep", "sale/:id", "restock", "see"];
    own.iter().map(|path| (format!("POST /{path}"), path.split('/').next().unwrap().to_string())).collect()
}

async fn edit(envs: &mut Environments, source: &str) -> String {
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    envs.cb.ns_hash_of("main").await.unwrap()
}

/// A mail API stand-in: it answers 200 to anything and keeps each request's body and
/// `Idempotency-Key`, once per key, as an API that honours the header would act once.
#[derive(Clone, Default)]
struct MailApi {
    sent: Arc<Mutex<Vec<(String, String)>>>,
    port: u16,
}

impl MailApi {
    async fn start() -> MailApi {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = MailApi { sent: Default::default(), port: listener.local_addr().unwrap().port() };
        let sent = api.sent.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let sent = sent.clone();
                tokio::spawn(async move {
                    let mut buf = vec![];
                    let mut chunk = [0u8; 4096];
                    let (head, body_at) = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break (String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase(), i + 4);
                        }
                    };
                    let header = |name: &str| head.lines().find_map(|l| l.strip_prefix(&format!("{name}: ")).map(str::to_string));
                    let len: usize = header("content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
                    while buf.len() < body_at + len {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let body = String::from_utf8_lossy(&buf[body_at..]).to_string();
                    let key = header("idempotency-key").unwrap_or_default();
                    {
                        let mut s = sent.lock().unwrap();
                        if !s.iter().any(|(k, _)| *k == key) {
                            s.push((key, body));
                        }
                    }
                    let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok").await;
                });
            }
        });
        api
    }

    fn sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

/// The workflow app, sending to `api`.
fn v1(api: &MailApi) -> String {
    V1.replace("PORT", &api.port.to_string())
}

fn grants(api: &MailApi) -> Vec<String> {
    vec!["Db".into(), "Jobs".into(), format!("Net<http://127.0.0.1:{}>", api.port), "Random".into(), "Workflows".into()]
}

struct Fx {
    api: MailApi,
    store: Arc<dyn ObjectStore>,
    envs: Environments,
    servers: Vec<Server>,
    logs: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

async fn setup(n: usize) -> Fx {
    setup_with(n, Duration::ZERO).await
}

/// The same, where the servers wait so long for each answer of the store.
async fn setup_with(n: usize, latency: Duration) -> Fx {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    setup_on(n, store.clone(), Arc::new(LatencyStore::new(store, latency))).await
}

/// The same with this store, which the servers reach as `served`.
async fn setup_on(n: usize, store: Arc<dyn ObjectStore>, served: Arc<dyn ObjectStore>) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let api = MailApi::start().await;
    let h = edit(&mut envs, &v1(&api)).await;
    envs.create("prod", Some(routes()), Some(grants(&api)), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let logs = Arc::new(Mutex::new(vec![]));
    let mut servers = vec![];
    for i in 0..n {
        let server_envs = Environments::new(
            Codebase::new(served.clone()),
            Keyring::new(dir.path().join(format!("server-keys-{i}")), served.clone()).unwrap(),
            EnvOptions::default(),
        );
        let l2 = logs.clone();
        let master_key = Some(shadow_runtime::seal::MasterKey::fixed([7; 32]));
        let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, background_ms: 40, master_key, ..Default::default() };
        servers
            .push(serve(Codebase::new(served.clone()), server_envs, "prod", opts, Log::new(move |line| l2.lock().unwrap().push(line.said()))).await.unwrap());
    }
    Fx { api, store, envs, servers, logs, _dir: dir }
}

async fn kv(store: &Arc<dyn ObjectStore>, k: &str) -> Option<String> {
    store.get(&format!("data/prod/kv/{k}")).await.unwrap().map(|o| o.body)
}

async fn until<T, F: std::future::Future<Output = Option<T>>>(mut f: impl FnMut() -> F) -> T {
    for _ in 0..500 {
        if let Some(x) = f().await {
            return x;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out")
}

async fn post(srv: &Server, path: &str) -> (u16, String) {
    let r = reqwest::Client::new().post(format!("http://{}{path}", srv.addr)).body("").send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

async fn state(fx: &Fx, run: &str) -> bg::RunState {
    bg::get_state(fx.store.as_ref(), &bg::flow_state_key("prod", run)).await.unwrap().unwrap().0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_sleeps_waits_for_a_signal_and_finishes_once() {
    let fx = setup(2).await;
    let (status, run) = post(&fx.servers[0], "/begin/ann").await;
    assert_eq!(status, 201, "{run}");
    assert!(bg::run_id_ok(&run), "{run}");

    // It sleeps 300 ms, then waits for the signal.
    until(|| async { kv(&fx.store, "slept-ann").await }).await;
    let s = until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "sleeping" && !s.waits.is_empty()) }).await;
    assert_eq!(s.waits.len(), 1);
    assert_eq!((signal_parts(&s.waits[0].0).0, s.waits[0].1), ("approved", 1));
    // Two servers ran it several times over (start, after the sleep): the welcome went once.
    assert_eq!(fx.api.sent().len(), 1, "{:?}", fx.api.sent());

    assert_eq!(post(&fx.servers[1], &format!("/approve/{run}")).await, (200, "sent".into()));
    assert_eq!(until(|| async { kv(&fx.store, "done-ann").await }).await, "v1");
    let s = until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "done") }).await;
    assert_eq!(s.result, Some(serde_json::json!("activated v1")));
    // Each send carries the run's idempotency key, one per call.
    let sent = fx.api.sent();
    assert_eq!(sent.iter().map(|(_, b)| b.as_str()).collect::<Vec<_>>(), ["ann: welcome", "ann: activated"], "{sent:?}");
    assert!(sent.iter().all(|(k, _)| k.starts_with(&format!("{run}:"))), "{sent:?}");
    assert!(bg::active_flows(fx.store.as_ref(), "prod").await.unwrap().is_empty());
    // An ended run takes no more signals.
    assert_eq!(post(&fx.servers[0], &format!("/approve/{run}")).await.0, 404);
    assert_eq!(post(&fx.servers[0], "/approve/wf_nope").await.0, 404);
    for s in fx.servers {
        s.stop().await;
    }
}

/// A store where the signal that a run waits for comes just as the run goes to sleep, and which
/// gives no answer when it is first asked for one after that.
struct JustThen {
    inner: Arc<dyn ObjectStore>,
    came: AtomicBool,
    silent: AtomicBool,
}

#[async_trait]
impl ObjectStore for JustThen {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        if key.contains("/signals/") && self.silent.swap(false, SeqCst) {
            return Err(StoreError::Store("no answer".into()));
        }
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        let put = self.inner.put_if_match(key, body, etag).await?;
        if let Some((name, n)) = bg::parse_state(body).filter(|s| s.state == "sleeping").and_then(|s| s.waits.first().cloned())
            && !self.came.swap(true, SeqCst)
        {
            let run = key.split('/').rev().nth(1).unwrap();
            self.inner.put_if_absent(&bg::signal_key("prod", run, &name, n), r#"{"v":true}"#).await?;
            self.silent.store(true, SeqCst);
        }
        Ok(put)
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> shadow_store::Result<bool> {
        self.inner.delete(key).await
    }
}

/// Whoever sent it saw the run going and didn't wake it, so nobody else would.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_that_came_as_a_run_went_to_sleep_wakes_it() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let served = Arc::new(JustThen { inner: store.clone(), came: AtomicBool::new(false), silent: AtomicBool::new(false) });
    let fx = setup_on(1, store, served.clone()).await;
    let (_, run) = post(&fx.servers[0], "/begin/ann").await;
    assert_eq!(until(|| async { kv(&fx.store, "done-ann").await }).await, "v1");
    assert!(served.came.load(SeqCst) && !served.silent.load(SeqCst));
    until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "done") }).await;
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_that_wait_at_once_need_a_signal_each() {
    let fx = setup_with(1, Duration::from_millis(2)).await;
    let (_, run) = post(&fx.servers[0], "/poll/paris").await;
    let waits_for =
        async |n: u32| until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "sleeping" && s.waits.iter().all(|(_, m)| *m == n)) }).await;
    waits_for(1).await;
    assert_eq!(post(&fx.servers[0], &format!("/cast/{run}/ann")).await.1, "true");
    waits_for(2).await;
    assert_eq!(kv(&fx.store, "paris").await, None);
    assert_eq!(post(&fx.servers[0], &format!("/cast/{run}/bo")).await.1, "true");
    // Either of the two may take the first one.
    let both = until(|| async { kv(&fx.store, "paris").await }).await;
    assert!(["ann and bo", "bo and ann"].contains(&&*both), "{both}");
    for s in fx.servers {
        s.stop().await;
    }
}

/// A run wakes twice here. What it did is not done again, also where it gave no answer (a write,
/// a job) or a secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_does_everything_once() {
    let fx = setup(1).await;
    let (status, run) = post(&fx.servers[0], "/sale/order-1").await;
    assert_eq!(status, 201, "{run}");
    let keys = until(|| async { kv(&fx.store, "keys").await }).await;
    assert_eq!(keys.split(' ').filter(|k| k.starts_with("ed25519+mldsa65:")).count(), 2, "{keys}");
    until(|| async { Some(post(&fx.servers[0], "/see").await.1).filter(|s| s == "9 left, 1 to pack") }).await;
    // Someone else changes the row while it sleeps.
    assert_eq!(post(&fx.servers[0], "/restock").await.1, "100");
    assert_eq!(until(|| async { kv(&fx.store, "keys-then").await }).await, keys);
    let s = until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "done") }).await;
    assert_eq!(s.result, Some(serde_json::json!(null)));
    // Time for a second job, if there were one.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(post(&fx.servers[0], "/see").await.1, "100 left, 1 to pack");
    for k in fx.store.list("data/prod/workflows/").await.unwrap() {
        let text = fx.store.get(&k).await.unwrap().map(|o| o.body).unwrap_or_default();
        assert!(!text.contains("PRIVATE KEY"), "{k}: {text}");
    }
    for s in fx.servers {
        s.stop().await;
    }
}

/// What a run is given, and what its journal keeps of a step, may nest deeper than JSON readers go
/// by themselves. After the sleep both are read again; the row that was read is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_keeps_deep_values() {
    let fx = setup(1).await;
    let (status, run) = post(&fx.servers[0], "/deep").await;
    assert_eq!(status, 201, "{run}");
    assert_eq!(until(|| async { kv(&fx.store, "measured").await }).await, "400 given, 400 read");
    for s in fx.servers {
        s.stop().await;
    }
}

/// It stays on the list of those that go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_has_ended_is_left_alone_when_nothing_can_be_deleted() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let served = Away::new(store.clone());
    served.keeps_all();
    let fx = setup_on(1, store.clone(), served.clone()).await;
    let (_, run) = post(&fx.servers[0], "/deep").await;
    until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "done") }).await;
    // A look at it would fail from now on, and the log would say so.
    served.goes(&bg::flow_state_key("prod", &run));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let logs = fx.logs.lock().unwrap().join("\n");
    assert!(!logs.contains("background runner"), "{logs}");
    assert_eq!(bg::active_flows(&*store, "prod").await.unwrap(), [run]);
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_workflow_stays_on_the_code_it_started_on() {
    let mut fx = setup(1).await;
    let (_, run) = post(&fx.servers[0], "/begin/bo").await;
    until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "sleeping") }).await;
    // A new version changes the workflow; the run keeps the old one, which its journal matches.
    let v1 = v1(&fx.api);
    let v2 = v1.replace("Db.put(\"done-\" ++ id, \"v1\");\n      \"activated v1\"", "Db.put(\"done-\" ++ id, \"v2\");\n      \"activated v2\"");
    assert_ne!(v2, v1);
    let h2 = edit(&mut fx.envs, &v2).await;
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "sleeping" && !s.waits.is_empty()) }).await;
    assert_eq!(post(&fx.servers[0], &format!("/approve/{run}")).await.1, "sent");
    assert_eq!(until(|| async { kv(&fx.store, "done-bo").await }).await, "v1");
    // A run started now is on the new code.
    let (_, run2) = post(&fx.servers[0], "/begin/cy").await;
    until(|| async { Some(state(&fx, &run2).await).filter(|s| s.state == "sleeping" && !s.waits.is_empty()) }).await;
    post(&fx.servers[0], &format!("/approve/{run2}")).await;
    assert_eq!(until(|| async { kv(&fx.store, "done-cy").await }).await, "v2");
    for s in fx.servers {
        s.stop().await;
    }
}

/// What is sent with a signal has the type that the code which waits for it was written with. When a
/// new version declares it with another type, that is another signal, also under the same name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_with_another_type_is_another_signal() {
    let mut fx = setup(1).await;
    let waits = async |fx: &Fx, run: &str| until(|| async { Some(state(fx, run).await).filter(|s| s.state == "sleeping" && !s.waits.is_empty()) }).await;
    let promote = async |fx: &mut Fx, source: &str| {
        let h = edit(&mut fx.envs, source).await;
        fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    let (_, old) = post(&fx.servers[0], "/begin/dee").await;
    waits(&fx, &old).await;

    let v1 = v1(&fx.api);
    let v2 = v1
        .replace("signal approved: Bool", "type Yes = { by: Text }\nsignal approved: Yes")
        .replace("Some(true) =>", "Some(yes) =>")
        .replace("Db.put(\"done-\" ++ id, \"v1\")", "Db.put(\"done-\" ++ id, yes.by)")
        .replace("Workflows.signal(run, approved, true)", "Workflows.signal(run, approved, Yes { by: \"eve\" })");
    let ns = fx.envs.cb.ns_hash_of("main").await.unwrap();
    let declared = fx.envs.cb.get_ns(&ns).await.unwrap()["approved"].clone();
    promote(&mut fx, &v2).await;
    // The run that started before isn't sent it, and the server says why.
    assert_eq!(post(&fx.servers[0], &format!("/approve/{old}")).await.0, 404);
    let said = fx.logs.lock().unwrap().iter().any(|l| l.contains(&format!("workflow {old} can't take the signal approved")));
    assert!(said, "{:?}", fx.logs.lock().unwrap());
    // One on the new code is.
    let (_, new) = post(&fx.servers[0], "/begin/eli").await;
    waits(&fx, &new).await;
    assert_eq!(post(&fx.servers[0], &format!("/approve/{new}")).await.0, 200);
    assert_eq!(until(|| async { kv(&fx.store, "done-eli").await }).await, "eve");

    // The signal it had, named again, still reaches the old run.
    let req = EditRequest { renames: vec![(declared, "approvedV1".into())], author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    fx.envs.cb.edit("main", &req).await.unwrap();
    promote(&mut fx, "fn approve(run: Text, body: Text): Response / {Workflows} {\n  let sent = Workflows.signal(run, approved, Yes { by: \"eve\" }) || Workflows.signal(run, approvedV1, true);\n  if sent { Response.ok(\"sent\") } else { Response.notFound(\"no such run\") }\n}").await;
    assert_eq!(state(&fx, &old).await.state, "sleeping");
    assert_eq!(post(&fx.servers[0], &format!("/approve/{old}")).await.0, 200);
    assert_eq!(until(|| async { kv(&fx.store, "done-dee").await }).await, "v1");
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn durable_is_only_for_workflows() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    // A workflow must be a named function.
    let bad = "fn w(x: Text): Unit / {Durable} { Durable.sleep(1) }\nfn go(id: Text): Response / {Workflows} {\n  Workflows.start(fn(x: Text) => w(x), id);\n  Response.ok(id)\n}\n";
    let req = EditRequest { source: Some(bad.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let e = format!("{:?}", envs.cb.edit("main", &req).await);
    assert!(e.contains("S0406") && e.contains("Workflows.start"), "{e}");
    // No environment grants Durable, so a route that sleeps can't be promoted.
    let e = envs.create("prod", Some(routes()), Some(vec!["Durable".into()]), None, "human:morgan").await;
    assert!(format!("{e:?}").contains("Durable is never granted"), "{e:?}");
    let api = MailApi::default();
    let src = format!("{}\nfn nap(id: Text, body: Text): Response / {{Durable}} {{\n  Durable.sleep(5);\n  Response.ok(id)\n}}\n", v1(&api));
    let h = edit(&mut envs, &src).await;
    let mut r = routes();
    r.insert("POST /nap/:id".into(), "nap".into());
    envs.create("prod", Some(r), Some(grants(&api)), None, "human:morgan").await.unwrap();
    let blocked = format!("{:?}", envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err());
    assert!(blocked.contains("POST /nap/:id needs Durable"), "{blocked}");
}

/// The guide's workflow example (docs/getting-started.md, "Work that takes days") checks.
#[tokio::test]
async fn the_guides_workflow_example_checks() {
    let guide = include_str!("../../../../../docs/getting-started.md");
    let at = guide.find("### Work that takes days: workflows").expect("the guide's workflows section");
    let rest = &guide[at..];
    let start = rest.find("```shadow\n").unwrap() + "```shadow\n".len();
    let code = &rest[start..start + rest[start..].find("```").unwrap()];
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store);
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(code.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map_err(|e| format!("{}: {:?}", e.text, e.pos)).unwrap();
}
