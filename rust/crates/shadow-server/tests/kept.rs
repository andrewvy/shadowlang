//! Pull and keep: an app keeps serving, and a new machine starts, while its Hub is down.
//! Its data lives only in its own store; a tampered kept record is never served.

use async_trait::async_trait;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::StoredObject;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{KeptStore, ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore, Result, StoreError, StoreInfo};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A Hub that can be switched off: every call fails as an unreachable one would
/// (at once, or with `hang` after a long wait, as an address that drops packets does).
struct Flaky {
    inner: Arc<MemoryStore>,
    down: AtomicBool,
    hang: AtomicBool,
    /// Calls made while down.
    tried: AtomicUsize,
}

impl Flaky {
    fn new(inner: Arc<MemoryStore>) -> Flaky {
        Flaky { inner, down: AtomicBool::new(false), hang: AtomicBool::new(false), tried: AtomicUsize::new(0) }
    }

    async fn check(&self) -> Result<()> {
        if !self.down.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.tried.fetch_add(1, Ordering::SeqCst);
        if self.hang.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
        Err(StoreError::Store("connection refused".into()))
    }
}

#[async_trait]
impl ObjectStore for Flaky {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.check().await?;
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.check().await?;
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.check().await?;
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.check().await?;
        self.inner.list(prefix).await
    }
    async fn describe(&self) -> Result<StoreInfo> {
        self.check().await?;
        Ok(StoreInfo::default())
    }
}

fn corpus() -> serde_json::Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/serve.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

async fn start(hub: Arc<Flaky>, data: Arc<MemoryStore>, keys: &std::path::Path) -> (Server, Arc<KeptStore>, Arc<Mutex<Vec<String>>>) {
    start_with(KeptStore::new(hub, data).with_wait(Duration::from_millis(500)), keys).await
}

async fn start_with(kept: KeptStore, keys: &std::path::Path) -> (Server, Arc<KeptStore>, Arc<Mutex<Vec<String>>>) {
    let kept = Arc::new(kept);
    let store: Arc<dyn ObjectStore> = kept.clone();
    let envs = Environments::new(Codebase::new(store.clone()), Keyring::new(keys, store.clone()).unwrap(), EnvOptions::default());
    let logs = Arc::new(Mutex::new(Vec::new()));
    let l2 = logs.clone();
    // The machines of one test share a database file, as a server's volume outlives a restart.
    let url = format!("sqlite:{}", keys.parent().unwrap().join("app.db").display());
    let db = shadow_db::open_database(&url, &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, kept: Some(kept.clone()), db: Some(db), ..Default::default() };
    let srv = serve(Codebase::new(store), envs, "live", opts, Log::new(move |line| l2.lock().unwrap().push(line.said()))).await.unwrap();
    (srv, kept, logs)
}

async fn get(c: &reqwest::Client, url: String) -> (u16, String) {
    let r = c.get(url).send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serves_and_starts_while_the_hub_is_down() {
    // Edits a store recorded with sh1 hashes; a mixed version would not promote.
    shadow_core::hash::set_write_version("sh1").unwrap();
    let c = corpus();
    let mem = Arc::new(MemoryStore::new());
    for (k, v) in c["store"].as_object().unwrap() {
        mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    let hub = Arc::new(Flaky::new(mem.clone()));
    let data = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let client = reqwest::Client::new();

    let (srv, _kept, _) = start(hub.clone(), data.clone(), &dir.path().join("a")).await;
    let base = format!("http://{}", srv.addr);
    let r = client
        .post(format!("{base}/signup"))
        .header("content-type", "application/json")
        .body(r#"{"email":"ada@example.com","name":"Ada","password":"password123"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);
    // The app's data went to its own store, and none of it to the Hub.
    assert!(!data.list("data/live/").await.unwrap().is_empty());
    assert!(mem.list("data/").await.unwrap().is_empty());
    // The verified record and the served code are kept.
    assert!(data.get("kept/refs/env/live").await.unwrap().is_some());
    assert!(!data.list("bundles/").await.unwrap().is_empty() || !data.list("defs/").await.unwrap().is_empty());
    let (s, h) = get(&client, format!("{base}/.well-known/shadow/health")).await;
    assert_eq!(s, 200);
    assert!(h.contains("\"reachable\":true"), "{h}");

    // The Hub goes down: requests keep working, and health says so.
    hub.down.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(get(&client, format!("{base}/chat/whoami")).await, (200, "guest".to_string()));
    let (s, ok) = get(&client, format!("{base}/users/1")).await;
    assert_eq!(s, 200, "{ok}");
    let (_, h) = get(&client, format!("{base}/.well-known/shadow/health")).await;
    assert!(h.contains("Hub unreachable since"), "{h}");
    srv.stop().await;

    // A new machine starts while the Hub is still down: from the kept copy.
    let (srv2, _, _) = start(hub.clone(), data.clone(), &dir.path().join("b")).await;
    let base2 = format!("http://{}", srv2.addr);
    assert_eq!(get(&client, format!("{base2}/chat/whoami")).await, (200, "guest".to_string()));
    let (s, body) = get(&client, format!("{base2}/users/1")).await;
    assert_eq!(s, 200, "{body}");
    assert!(body.contains("Ada"), "{body}");

    // The Hub comes back with a new version: the server follows it and keeps the new record.
    hub.down.store(false, Ordering::SeqCst);
    let store: Arc<dyn ObjectStore> = mem.clone();
    let mut other = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("c"), store).unwrap(), EnvOptions::default());
    let req = EditRequest {
        source: Some(r#"fn chat.whoami(req: Request): Text { Option.withDefault(Request.cookie(req, "name"), "visitor") }"#.into()),
        author: "agent:a".into(),
        intent: "visitor".into(),
        ..Default::default()
    };
    other.cb.edit("main", &req).await.unwrap();
    let ns2 = other.cb.ns_hash_of("main").await.unwrap();
    other.promote("live", &ns2, "agent:a", PromoteOptions::default()).await.unwrap();
    let mut body = String::new();
    for _ in 0..100 {
        body = get(&client, format!("{base2}/chat/whoami")).await.1;
        if body == "visitor" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(body, "visitor");
    let kept: serde_json::Value = serde_json::from_str(&data.get("kept/refs/env/live").await.unwrap().unwrap().body).unwrap();
    assert_eq!(kept["ns"].as_str(), Some(ns2.as_str()));
    let (_, h) = get(&client, format!("{base2}/.well-known/shadow/health")).await;
    assert!(h.contains("\"reachable\":true"), "{h}");
    srv2.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_serves_a_tampered_kept_record() {
    let c = corpus();
    let mem = Arc::new(MemoryStore::new());
    for (k, v) in c["store"].as_object().unwrap() {
        mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    let hub = Arc::new(Flaky::new(mem.clone()));
    let data = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let (srv, _, _) = start(hub.clone(), data.clone(), &dir.path().join("a")).await;
    srv.stop().await;
    // Someone with the app's data key points the kept record at other routes.
    let cur = data.get("kept/refs/env/live").await.unwrap().unwrap();
    let mut rec: serde_json::Value = serde_json::from_str(&cur.body).unwrap();
    rec["entries"]["GET /chat/whoami"] = rec["entries"]["GET /me"].clone();
    rec["seq"] = serde_json::json!(rec["seq"].as_i64().unwrap() + 100);
    data.put_if_match("kept/refs/env/live", &rec.to_string(), Some(&cur.etag)).await.unwrap().unwrap();
    hub.down.store(true, Ordering::SeqCst);
    let (srv2, _, logs) = start(hub.clone(), data.clone(), &dir.path().join("b")).await;
    let client = reqwest::Client::new();
    let (s, body) = get(&client, format!("http://{}/chat/whoami", srv2.addr)).await;
    assert_ne!((s, body.as_str()), (401, "sign in first"), "served a tampered record");
    assert_ne!(s, 200);
    assert!(logs.lock().unwrap().iter().any(|l| l.contains("reading the pointer failed")), "{:?}", logs.lock().unwrap());
    srv2.stop().await;
}

async fn hub_with_corpus() -> (Arc<MemoryStore>, Arc<Flaky>) {
    let mem = Arc::new(MemoryStore::new());
    for (k, v) in corpus()["store"].as_object().unwrap() {
        mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    let hub = Arc::new(Flaky::new(mem.clone()));
    (mem, hub)
}

/// Keep only (`shadow serve --keep`): the kept copy goes to the app's store, its data stays in
/// the Hub. Code keeps serving and a new machine starts while the Hub is down; routes that
/// read rows fail until it is back, then everything answers and new versions are followed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_only_leaves_the_data_in_the_hub() {
    // Edits a store recorded with sh1 hashes, as serves_and_starts_while_the_hub_is_down does:
    // set here too, since a test can run on its own (as cargo-nextest runs each one).
    shadow_core::hash::set_write_version("sh1").unwrap();
    let (mem, hub) = hub_with_corpus().await;
    let keep = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let client = reqwest::Client::new();
    let only = |hub: &Arc<Flaky>| KeptStore::keep_only(hub.clone(), keep.clone()).with_wait(Duration::from_millis(500));

    let (srv, kept, _) = start_with(only(&hub), &dir.path().join("a")).await;
    assert!(!kept.owns_data());
    let base = format!("http://{}", srv.addr);
    let r = client
        .post(format!("{base}/signup"))
        .header("content-type", "application/json")
        .body(r#"{"email":"ada@example.com","name":"Ada","password":"password123"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);
    // The data store's objects went to the Hub, as without a kept copy; only the kept copy is in
    // the app's store. The rows are in the server's own database.
    assert!(!mem.list("data/live/").await.unwrap().is_empty());
    assert!(keep.list("data/").await.unwrap().is_empty());
    assert!(keep.get("kept/refs/env/live").await.unwrap().is_some());
    assert_eq!(get(&client, format!("{base}/users/1")).await.0, 200);

    // The Hub goes down: code keeps serving, and so do the rows.
    hub.down.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(get(&client, format!("{base}/chat/whoami")).await, (200, "guest".to_string()));
    assert_eq!(get(&client, format!("{base}/users/1")).await.0, 200);
    srv.stop().await;

    // A new machine starts while the Hub is still down, from the kept copy.
    let (srv2, _, _) = start_with(only(&hub), &dir.path().join("b")).await;
    let base2 = format!("http://{}", srv2.addr);
    assert_eq!(get(&client, format!("{base2}/chat/whoami")).await, (200, "guest".to_string()));

    // The Hub is back: rows answer again, and a new version is followed and kept.
    hub.down.store(false, Ordering::SeqCst);
    let store: Arc<dyn ObjectStore> = mem.clone();
    let mut other = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("c"), store).unwrap(), EnvOptions::default());
    let req = EditRequest {
        source: Some(r#"fn chat.whoami(req: Request): Text { Option.withDefault(Request.cookie(req, "name"), "visitor") }"#.into()),
        author: "agent:a".into(),
        intent: "visitor".into(),
        ..Default::default()
    };
    other.cb.edit("main", &req).await.unwrap();
    let ns2 = other.cb.ns_hash_of("main").await.unwrap();
    other.promote("live", &ns2, "agent:a", PromoteOptions::default()).await.unwrap();
    let mut body = String::new();
    for _ in 0..100 {
        body = get(&client, format!("{base2}/chat/whoami")).await.1;
        if body == "visitor" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(body, "visitor");
    let (s, b) = get(&client, format!("{base2}/users/1")).await;
    assert_eq!(s, 200, "{b}");
    assert!(b.contains("Ada"), "{b}");
    let rec: serde_json::Value = serde_json::from_str(&keep.get("kept/refs/env/live").await.unwrap().unwrap().body).unwrap();
    assert_eq!(rec["ns"].as_str(), Some(ns2.as_str()));
    assert!(keep.list("data/").await.unwrap().is_empty());
    srv2.stop().await;
}

/// A Hub that doesn't answer at all (each call waits out the full wait): a machine still starts
/// in about one wait, not one per read, requests don't wait for it, and while it stays down the
/// Hub is asked about once a second.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_that_never_answers_costs_one_wait() {
    let (_mem, hub) = hub_with_corpus().await;
    let data = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let client = reqwest::Client::new();
    let wait = Duration::from_millis(1500);
    let (srv, _, _) = start_with(KeptStore::new(hub.clone(), data.clone()).with_wait(wait), &dir.path().join("a")).await;
    let r = client
        .post(format!("http://{}/signup", srv.addr))
        .header("content-type", "application/json")
        .body(r#"{"email":"ada@example.com","name":"Ada","password":"password123"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);
    srv.stop().await;

    hub.down.store(true, Ordering::SeqCst);
    hub.hang.store(true, Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    let (srv2, kept, _) = start_with(KeptStore::new(hub.clone(), data.clone()).with_wait(wait), &dir.path().join("b")).await;
    let started = t0.elapsed();
    assert!(started < wait * 2 + Duration::from_millis(500), "started in {started:?}");
    assert!(kept.hub_down_since().is_some());
    let base = format!("http://{}", srv2.addr);
    let t1 = std::time::Instant::now();
    for _ in 0..20 {
        assert_eq!(get(&client, format!("{base}/chat/whoami")).await, (200, "guest".to_string()));
        let (s, b) = get(&client, format!("{base}/users/1")).await;
        assert_eq!(s, 200, "{b}");
    }
    assert!(t1.elapsed() < Duration::from_secs(1), "40 requests took {:?}", t1.elapsed());
    let before = hub.tried.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let asked = hub.tried.load(Ordering::SeqCst) - before;
    assert!(asked <= 4, "asked the Hub {asked} times in 3 s");
    srv2.stop().await;
}

/// An app's store that can't be read or written (a bucket that is down, or wrong credentials).
struct Broken;

#[async_trait]
impl ObjectStore for Broken {
    async fn get(&self, _: &str) -> Result<Option<StoredObject>> {
        Err(StoreError::Store("bucket unreachable".into()))
    }
    async fn put_if_absent(&self, _: &str, _: &str) -> Result<bool> {
        Err(StoreError::Store("bucket unreachable".into()))
    }
    async fn put_if_match(&self, _: &str, _: &str, _: Option<&str>) -> Result<Option<String>> {
        Err(StoreError::Store("bucket unreachable".into()))
    }
    async fn list(&self, _: &str) -> Result<Vec<String>> {
        Err(StoreError::Store("bucket unreachable".into()))
    }
}

/// With the Hub up, a kept copy that can't be read or written costs nothing: code loads from the Hub.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serves_from_the_hub_when_the_kept_copy_is_unreachable() {
    let (_mem, hub) = hub_with_corpus().await;
    let dir = tempfile::tempdir().unwrap();
    let (srv, _, logs) = start_with(KeptStore::keep_only(hub.clone(), Arc::new(Broken)).with_wait(Duration::from_millis(500)), &dir.path().join("a")).await;
    let client = reqwest::Client::new();
    assert_eq!(get(&client, format!("http://{}/chat/whoami", srv.addr)).await, (200, "guest".to_string()));
    assert!(logs.lock().unwrap().iter().any(|l| l.contains("keeping the record in the app's own store failed")), "{:?}", logs.lock().unwrap());
    srv.stop().await;
}

/// What an older build kept of an answer that broke off.
#[tokio::test]
async fn an_empty_kept_copy_is_read_again_and_replaced() {
    const KEY: &str = "trust/00000001";
    let (mem, data) = (Arc::new(MemoryStore::new()), Arc::new(MemoryStore::new()));
    mem.put_if_absent(KEY, "the first entry").await.unwrap();
    data.put_if_absent(KEY, "").await.unwrap();
    let hub = Arc::new(Flaky::new(mem));
    let kept = KeptStore::new(hub.clone(), data.clone());
    assert_eq!(kept.get(KEY).await.unwrap().unwrap().body, "the first entry");
    hub.down.store(true, Ordering::SeqCst);
    assert_eq!(kept.get(KEY).await.unwrap().unwrap().body, "the first entry");
    assert_eq!(hub.tried.load(Ordering::SeqCst), 0, "the kept copy answers now");
}
