//! The store service's isolation between projects: one
//! process, many projects' stores in one bucket, each under its own prefix, behind the CodeStore
//! effect's [StoreHost]. A stand-in door (tests/door/mod.rs) plays the program in front, which
//! keeps accounts, projects and tokens.

use crate::common;
use crate::door;

use common::{get, post, tmp};
use door::{Door, Shared};
use indexmap::IndexMap;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::behind::NO_ANSWER;
use shadow_codestore::coherent::LEASE_KEY;
use shadow_codestore::limits::UsageRecord;
use shadow_codestore::tenancy::{HubOptions, StoreCaller, StoreProject, import_project, open_control};
use shadow_codestore::{ServeStoreOptions, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::records::EnvRecord;
use shadow_deploy::util::now_ms;
use shadow_deploy::{Keyring, verify_hub};
use shadow_server::KeptStore;
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore, StoreError};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn quiet() -> Option<shadow_codestore::control::LogFn> {
    Some(Arc::new(|_: &str| {}))
}

fn routes() -> IndexMap<String, String> {
    [("GET /".to_string(), "hello".to_string())].into_iter().collect()
}

fn hub_opts(dir: &Path, bucket: Arc<MemoryStore>) -> HubOptions {
    HubOptions { dir: dir.to_path_buf(), objects: Some(bucket), log: quiet(), ..Default::default() }
}

/// The store service with two projects in one shared bucket, acme/app and beta/app (free plan).
struct World {
    bucket: Arc<MemoryStore>,
    hub: Door,
    a: (StoreProject, String),
    b: (StoreProject, String),
}

async fn hub_world(dir: Option<PathBuf>, bucket: Option<Arc<MemoryStore>>) -> World {
    let dir = dir.unwrap_or_else(tmp);
    let bucket = bucket.unwrap_or_else(|| Arc::new(MemoryStore::new()));
    let hub = Door::open(hub_opts(&dir, bucket.clone()), Shared::default()).await.unwrap();
    let a = hub.project("acme/app", "free").await;
    let b = hub.project("beta/app", "free").await;
    World { bucket, hub, a, b }
}

impl World {
    fn a_tok(&self) -> String {
        self.a.1.clone()
    }
    fn b_tok(&self) -> String {
        self.b.1.clone()
    }
    fn client(&self, slug: &str, token: &str) -> Client {
        client_at(&format!("{}/p/{slug}", self.hub.url), token)
    }
}

struct Client {
    store: Arc<HttpStore>,
    envs: Environments,
}

fn client_at(url: &str, token: &str) -> Client {
    let store = Arc::new(HttpStore::new(url, Some(token.into()), true).unwrap());
    let s: Arc<dyn ObjectStore> = store.clone();
    let envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions::default());
    Client { store, envs }
}

fn edit(src: &str, author: &str, intent: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: author.into(), intent: intent.into(), ..Default::default() }
}

async fn promote(c: &mut Client, src: &str) -> EnvRecord {
    let _ = c.envs.cb.init().await;
    c.envs.cb.edit("main", &edit(src, "agent:a", "x")).await.unwrap();
    if c.envs.get("prod").await.unwrap().is_none() {
        c.envs.create("prod", Some(routes()), None, None, "agent:a").await.unwrap();
    }
    let ns = c.envs.cb.ns_hash_of("main").await.unwrap();
    c.envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.unwrap().record
}

fn err_of<T, E: std::fmt::Display>(r: Result<T, E>) -> String {
    match r {
        Ok(_) => panic!("expected an error"),
        Err(e) => e.to_string(),
    }
}

fn has(s: &str, re: &str) -> bool {
    regex::Regex::new(re).unwrap().is_match(s)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_project_is_a_whole_store_kept_under_its_own_prefix() {
    let w = hub_world(None, None).await;
    let mut a = w.client("acme/app", &w.a_tok());
    let mut b = w.client("beta/app", &w.b_tok());
    let ra = promote(&mut a, r#"fn hello(): Text { "a" }"#).await;
    let rb = promote(&mut b, r#"fn hello(): Text { "b" }"#).await;
    assert_ne!(ra.ns, rb.ns);
    // Every object in the bucket sits under one project's prefix, and the two prefixes split them.
    let all = w.bucket.list("").await.unwrap();
    let pa = format!("p/{}/", w.a.0.id);
    let pb = format!("p/{}/", w.b.0.id);
    assert!(all.len() > 10);
    // The Hub's own control state sits under c/; nothing a project stores goes there.
    for k in &all {
        assert!(k.starts_with(&pa) || k.starts_with(&pb) || k.starts_with("c/"), "{k}");
    }
    // The same definition stored by both is kept twice: nothing is shared by hash.
    let defs_a = a.store.list("defs/").await.unwrap();
    let defs_b = b.store.list("defs/").await.unwrap();
    for d in defs_a.iter().filter(|x| defs_b.contains(x)) {
        assert!(w.bucket.get(&format!("{pa}{d}")).await.unwrap().is_some());
        assert!(w.bucket.get(&format!("{pb}{d}")).await.unwrap().is_some());
    }
    // Each project's records carry its own Hub key.
    let ia = a.store.describe().await.unwrap().hub_key.expect("a hub key");
    let ib = b.store.describe().await.unwrap().hub_key.expect("a hub key");
    assert_ne!(ia, ib);
    assert_eq!(a.envs.get("prod").await.unwrap().unwrap().0.hub.unwrap()["key"], json!(ia));
    assert_eq!(b.envs.get("prod").await.unwrap().unwrap().0.hub.unwrap()["key"], json!(ib));
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_key_in_two_projects_never_mixes_in_memory_or_in_the_bucket() {
    let w = hub_world(None, None).await;
    let a = w.client("acme/app", &w.a_tok());
    let b = w.client("beta/app", &w.b_tok());
    a.store.put_if_absent("data/prod/kv/k", "from a").await.unwrap();
    // Creating something that exists only in A, from B, behaves as if A didn't exist.
    assert!(b.store.put_if_absent("data/prod/kv/k", "from b").await.unwrap());
    for _ in 0..20 {
        assert_eq!(a.store.get("data/prod/kv/k").await.unwrap().unwrap().body, "from a");
        assert_eq!(b.store.get("data/prod/kv/k").await.unwrap().unwrap().body, "from b");
    }
    // A compare-and-swap with A's tag doesn't touch B's copy.
    let ta = a.store.get("data/prod/kv/k").await.unwrap().unwrap().etag;
    let tb = b.store.get("data/prod/kv/k").await.unwrap().unwrap().etag;
    let tag = if ta == tb { "nope".to_string() } else { ta };
    assert_eq!(b.store.put_if_match("data/prod/kv/k", "b2", Some(&tag)).await.unwrap(), None);
    assert_eq!(b.store.get("data/prod/kv/k").await.unwrap().unwrap().body, "from b");
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_signed_for_one_project_is_refused_in_another() {
    let dir = tmp();
    let bucket = Arc::new(MemoryStore::new());
    let w = hub_world(Some(dir.clone()), Some(bucket.clone())).await;
    let mut a = w.client("acme/app", &w.a_tok());
    let mut b = w.client("beta/app", &w.b_tok());
    promote(&mut a, r#"fn hello(): Text { "a" }"#).await;
    promote(&mut b, r#"fn hello(): Text { "b" }"#).await;
    let a_tok = w.a_tok();
    let a_id = w.a.0.id.clone();
    let b_id = w.b.0.id.clone();
    let projects = w.hub.dir.clone();
    w.hub.close().await;
    // Someone with the bucket key copies B's signed prod record over A's.
    let rec_b = bucket.get(&format!("p/{b_id}/refs/env/prod")).await.unwrap().unwrap().body;
    let cur = bucket.get(&format!("p/{a_id}/refs/env/prod")).await.unwrap().unwrap();
    bucket.put_if_match(&format!("p/{a_id}/refs/env/prod"), &rec_b, Some(&cur.etag)).await.unwrap();
    let hub = Door::open(hub_opts(&dir, bucket.clone()), projects).await.unwrap();
    let mut a2 = client_at(&format!("{}/p/acme/app", hub.url), &a_tok);
    let _ = &mut a2;
    let w = World { bucket, hub, a: w.a, b: w.b };
    let mut a2 = w.client("acme/app", &a_tok);
    let Err(e) = a2.envs.get("prod").await else { panic!("refused") };
    let e = e.message();
    assert!(has(&e, "(?i)hub|signed|key"), "{e}");
    let e = err_of(a2.store.get("refs/env/prod").await);
    assert!(has(&e, "(?i)hub|signed|key"), "{e}");
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_a_test_that_loops_or_grows_without_end_fails_its_promote_and_nobody_else_waits() {
    // Beta reads as fast as it can for as long as A's promote runs, which is longer on a slower
    // machine: on the free plan its burst runs out (HTTP 429) and the test would measure that.
    // This test is about CPU isolation, so beta is on the pro plan.
    let w = hub_world(None, None).await;
    w.hub.set_plan("beta/app", "pro");
    let mut a = w.client("acme/app", &w.a_tok());
    let mut b = w.client("beta/app", &w.b_tok());
    promote(&mut b, r#"fn hello(): Text { "b" }"#).await;
    b.store.put_if_absent("data/prod/kv/x", "1").await.unwrap();
    let _ = a.envs.cb.init().await;
    let src = r#"fn hello(): Text { "a" }
fn spin(n: Int): Bool { spin(n + 1) }
fn grow(s: Text, n: Int): Text { if n == 0 { s } else { grow(s ++ s, n - 1) } }
test spins { spin(0) }
test grows { Text.length(grow("ab", 60)) > 0 }"#;
    a.envs.cb.edit("main", &edit(src, "agent:a", "x")).await.unwrap();
    a.envs.create("prod", Some(routes()), None, None, "agent:a").await.unwrap();
    let ns = a.envs.cb.ns_hash_of("main").await.unwrap();
    // While A's promote runs its tests on the Hub, B's reads stay quick.
    let done = Arc::new(AtomicBool::new(false));
    let bs = b.store.clone();
    let d2 = done.clone();
    let reads = tokio::spawn(async move {
        let mut slow: Vec<f64> = vec![];
        while !d2.load(Ordering::SeqCst) {
            let t = Instant::now();
            assert_eq!(bs.get("data/prod/kv/x").await.unwrap().unwrap().body, "1");
            slow.push(t.elapsed().as_secs_f64() * 1000.0);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        slow
    });
    let r = post(&format!("{}/p/acme/app/v1/envs/prod/promote", w.hub.url), Some(&w.a_tok()), json!({ "ns": ns, "signer": "agent:a" })).await;
    done.store(true, Ordering::SeqCst);
    let slow = reads.await.unwrap();
    assert_ne!(r.status, 200, "{}", r.text);
    assert!(has(&r.text, "spins|grows"), "{}", r.text);
    assert!(slow.len() >= 3, "only {} reads ran during the promote", slow.len());
    let max = slow.iter().cloned().fold(0.0, f64::max);
    assert!(max < 500.0, "a read took {max:.0} ms during another project's promote");
    // The Hub is still fine afterwards.
    assert_eq!(b.store.get("data/prod/kv/x").await.unwrap().unwrap().body, "1");
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_the_stream_limit_stored_bytes_for_the_hubs_code_and_usage() {
    let dir = tmp();
    let bucket = Arc::new(MemoryStore::new());
    let records: Arc<Mutex<Vec<UsageRecord>>> = Arc::new(Mutex::new(vec![]));
    let rec2 = records.clone();
    let hub = Door::open(
        HubOptions { on_usage: Some(Arc::new(move |r: &UsageRecord| rec2.lock().unwrap().push(r.clone()))), ..hub_opts(&dir, bucket.clone()) },
        Shared::default(),
    )
    .await
    .unwrap();
    let (pa, a) = hub.project("acme/app", "tiny").await;
    let (_, b) = hub.project("beta/app", "tiny").await;
    let u = hub.url.clone();
    let sa = HttpStore::new(&format!("{u}/p/acme/app"), Some(a.clone()), true).unwrap();
    let sb = HttpStore::new(&format!("{u}/p/beta/app"), Some(b.clone()), true).unwrap();
    // The store counts what an org stores and tells the Hub's code (CodeStore.usage), which
    // refuses writes past the plan's storage; the store itself refuses none (nor any request rate).
    assert!(sa.put_if_absent("data/dev/kv/a", &"x".repeat(200)).await.unwrap());
    assert!(sa.put_if_absent("data/dev/kv/b", &"x".repeat(200)).await.unwrap());
    assert!(sa.put_if_absent("data/dev/kv/c", "x").await.unwrap());
    let (stored, own) = hub.host.usage(&pa.store()).await.unwrap();
    assert!(stored >= 400 && !own, "{stored}");
    for _ in 0..10 {
        assert_eq!(sa.get("data/dev/kv/a").await.unwrap().unwrap().body.len(), 200);
    }
    assert!(sb.put_if_absent("data/dev/kv/z", "1").await.unwrap());
    // One stream at a time on this plan.
    let s1 = reqwest::Client::new().get(format!("{u}/p/beta/app/v1/watch?env=dev")).bearer_auth(&b).send().await.unwrap();
    assert_eq!(s1.status().as_u16(), 200);
    let s2 = get(&format!("{u}/p/beta/app/v1/watch?env=dev"), Some(&b)).await;
    assert_eq!(s2.status, 429);
    drop(s1);
    hub.close().await;
    let ctl = open_control(&dir, Some(bucket.clone()), None, None, None).unwrap();
    // Usage, written as create-only records and handed to the hook.
    let records = records.lock().unwrap().clone();
    let acme: Vec<&UsageRecord> = records.iter().filter(|r| r.org == "acme").collect();
    assert!(!acme.is_empty());
    assert!(acme.iter().map(|r| r.counts.writes).sum::<i64>() >= 2);
    assert!(acme.iter().map(|r| r.counts.bytes_in).sum::<i64>() >= 400);
    let files: Vec<String> = ctl.list("usage/acme/").await.unwrap().into_iter().filter(|f| f.ends_with(".json")).collect();
    assert!(!files.is_empty());
    for f in &files {
        assert!(f.starts_with("usage/acme/"));
    }
    assert!(records.iter().any(|r| r.org == "beta" && r.counts.stream_seconds >= 0));
}

/// Projects of a Hub that keeps few of them loaded.
struct Few {
    bucket: Arc<dyn ObjectStore>,
    hub: Door,
    projects: Vec<(String, String, StoreProject)>,
}

impl Few {
    async fn open(o: HubOptions) -> Few {
        let bucket = o.objects.clone().unwrap_or_else(|| Arc::new(MemoryStore::new()));
        let o = HubOptions { objects: Some(bucket.clone()), log: o.log.clone().or_else(quiet), dir: tmp(), ..o };
        let hub = Door::open(o, Shared::default()).await.unwrap();
        let mut projects = vec![];
        for slug in ["acme/one", "acme/two", "acme/three"] {
            let (p, token) = hub.project(slug, "free").await;
            projects.push((format!("{}/p/{slug}", hub.url), token, p));
        }
        Few { bucket, hub, projects }
    }

    /// Ask for a project: its Hub key.
    async fn ask(&self, i: usize) -> String {
        let (url, token, _) = &self.projects[i];
        let r = get(&format!("{url}/v1/info"), Some(token)).await;
        assert_eq!(r.status, 200, "{}", r.text);
        r.json()["hubKey"].as_str().unwrap().to_string()
    }

    async fn watch(&self, i: usize) -> reqwest::Response {
        let (url, token, _) = &self.projects[i];
        let mut r = common::client().get(format!("{url}/v1/watch?env=dev")).bearer_auth(token).send().await.unwrap();
        assert_eq!(r.chunk().await.unwrap().unwrap(), ": watching\n\n");
        r
    }

    /// The projects that are loaded: they hold their leases.
    async fn loaded(&self) -> Vec<usize> {
        let mut loaded = vec![];
        for (i, (_, _, p)) in self.projects.iter().enumerate() {
            let lease = self.bucket.get(&format!("p/{}/{LEASE_KEY}", p.id)).await.unwrap();
            if lease.is_some_and(|l| serde_json::from_str::<Value>(&l.body).unwrap()["until"].as_i64().unwrap() > now_ms()) {
                loaded.push(i);
            }
        }
        loaded
    }

    /// Projects stop on their own, after the request that made them.
    async fn until_loaded(&self, want: &[usize]) {
        let end = Instant::now() + Duration::from_secs(20);
        while self.loaded().await != want {
            assert!(Instant::now() < end, "{:?} are loaded, not {want:?}", self.loaded().await);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn past_the_limit_the_project_used_longest_ago_is_stopped_but_none_in_use() {
    let w = Few::open(HubOptions { max_loaded: Some(2), ..Default::default() }).await;
    let one = w.ask(0).await;
    let two = w.ask(1).await;
    w.ask(0).await;
    assert_eq!(w.loaded().await, [0, 1]);
    w.ask(2).await;
    w.until_loaded(&[0, 2]).await;
    // Somebody listens to the first one from here on: it stays, though the others are used later.
    let mut watch = w.watch(0).await;
    assert_eq!(w.ask(1).await, two);
    w.until_loaded(&[0, 1]).await;
    w.ask(2).await;
    w.until_loaded(&[0, 2]).await;
    assert!(tokio::time::timeout(Duration::from_millis(50), watch.chunk()).await.is_err(), "it still listens");
    drop(watch);
    let end = Instant::now() + Duration::from_secs(20);
    while w.loaded().await.contains(&0) {
        assert!(Instant::now() < end, "the first one stays without a listener");
        w.ask(1).await;
        w.ask(2).await;
    }
    assert_eq!(w.ask(0).await, one);
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_nobody_asks_for_is_stopped_but_none_in_use() {
    let w = Few::open(HubOptions { idle_ms: Some(100), ..Default::default() }).await;
    w.ask(0).await;
    w.ask(1).await;
    let _watch = w.watch(1).await;
    w.until_loaded(&[1]).await;
    w.ask(0).await;
    w.hub.close().await;
}

/// A bucket that takes a moment to write that a lease is given up. Counts the projects that start,
/// and those that start before they have stopped.
#[derive(Default)]
struct Leaving {
    inner: MemoryStore,
    leaving: Mutex<HashSet<String>>,
    starts: AtomicUsize,
    early: AtomicUsize,
}

#[async_trait::async_trait]
impl ObjectStore for Leaving {
    async fn get(&self, k: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
        // What a project reads first when it starts.
        if let Some(id) = k.strip_prefix("c/projects/").and_then(|k| k.strip_suffix("/files")) {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.early.fetch_add(self.leaving.lock().unwrap().contains(id) as usize, Ordering::SeqCst);
        }
        self.inner.get(k).await
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(k, b).await
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> shadow_store::Result<Option<String>> {
        let Some(id) = k.strip_prefix("p/").and_then(|k| k.strip_suffix("/hub/lease")).filter(|_| b.contains("\"until\":0")) else {
            return self.inner.put_if_match(k, b, e).await;
        };
        self.leaving.lock().unwrap().insert(id.into());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let r = self.inner.put_if_match(k, b, e).await;
        self.leaving.lock().unwrap().remove(id);
        r
    }
    async fn list(&self, p: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(p).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_starts_again_only_when_it_has_stopped_and_keeps_what_is_its() {
    let bucket = Arc::new(Leaving::default());
    let w = Few::open(HubOptions { objects: Some(bucket.clone()), max_loaded: Some(1), ..Default::default() }).await;
    let mut clients = vec![];
    for (i, (url, token, _)) in w.projects.iter().take(2).enumerate() {
        let mut c = client_at(url, token);
        promote(&mut c, &format!("fn hello(): Text {{ \"{i}\" }}")).await;
        clients.push((w.ask(i).await, c));
    }
    bucket.starts.store(0, Ordering::SeqCst);
    // The first request to one of them stops the other, and that one is asked for right after.
    for round in 0..10 {
        let (key, c) = &clients[round % 2];
        futures::future::join_all((0..4).map(async |n| {
            let k = format!("data/prod/kv/{round}-{n}");
            assert!(c.store.put_if_absent(&k, key).await.unwrap());
            assert_eq!(c.store.get(&k).await.unwrap().unwrap().body, *key);
            assert_eq!(w.ask(round % 2).await, *key);
        }))
        .await;
    }
    assert_eq!((bucket.starts.load(Ordering::SeqCst), bucket.early.load(Ordering::SeqCst)), (10, 0));
    for (key, c) in &mut clients {
        let (rec, _) = c.envs.get("prod").await.unwrap().unwrap();
        assert_eq!(rec.hub.unwrap()["key"], json!(*key));
        assert_eq!(c.store.list("data/prod/kv/").await.unwrap().len(), 20);
    }
    w.hub.host.close().await;
    assert!(w.loaded().await.is_empty());
    w.hub.close().await;
}

/// A bucket that fails, when told to, as it is told to.
#[derive(Default)]
struct Failing {
    inner: MemoryStore,
    why: Mutex<Option<StoreError>>,
}

impl Failing {
    fn fails(&self) -> shadow_store::Result<()> {
        self.why.lock().unwrap().clone().map_or(Ok(()), Err)
    }
}

#[async_trait::async_trait]
impl ObjectStore for Failing {
    async fn get(&self, k: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
        self.fails()?;
        self.inner.get(k).await
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> shadow_store::Result<bool> {
        self.fails()?;
        self.inner.put_if_absent(k, b).await
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.fails()?;
        self.inner.put_if_match(k, b, e).await
    }
    async fn list(&self, p: &str) -> shadow_store::Result<Vec<String>> {
        self.fails()?;
        self.inner.list(p).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_whose_storage_fails_says_that_and_only_its_log_says_why() {
    let bucket = Arc::new(Failing::default());
    let log = Arc::new(Mutex::new(vec![]));
    let l = log.clone();
    let o = HubOptions {
        objects: Some(bucket.clone()),
        log: Some(Arc::new(move |m: &str| l.lock().unwrap().push(m.to_string()))),
        max_loaded: Some(1),
        ..Default::default()
    };
    let w = Few::open(o).await;
    let (url, token, _) = &w.projects[0];
    promote(&mut client_at(url, token), r#"fn hello(): Text { "hi" }"#).await;
    // A server of its environment keeps a copy of what it serves.
    let kept = KeptStore::new(Arc::new(HttpStore::new(url, Some(token.clone()), true).unwrap()), Arc::new(MemoryStore::new()));
    let served = kept.get("refs/env/prod").await.unwrap().unwrap().body;
    kept.keep_record("prod", &served).await.unwrap();

    for why in [
        StoreError::Store("GET /shared/p/1: error sending request for url (https://bucket.example/shared/p/1)".into()),
        StoreError::Auth("GET p/1: the bucket refused the credentials (InvalidAccessKeyId)".into()),
    ] {
        // The first project has to start again for its next request, the second one is running.
        w.ask(1).await;
        w.until_loaded(&[1]).await;
        log.lock().unwrap().clear();
        *bucket.why.lock().unwrap() = Some(why.clone());
        for i in [0, 1] {
            let (url, token, _) = &w.projects[i];
            let failed = json!({ "error": { "code": "store", "message": NO_ANSWER } });
            for path in ["/v1/o/evidence%2Fnone", "/v1/list?prefix=evidence%2F", "/v1/requests", "/v1/code/names", "/v1/deploy/envs"] {
                let r = get(&format!("{url}{path}"), Some(token)).await;
                assert_eq!((r.status, r.json()), (503, failed.clone()), "{path} of project {i}: {why}");
            }
            let e = client_at(url, token).store.put_if_absent("data/dev/kv/a", "1").await.unwrap_err();
            assert_eq!(e, StoreError::Store(format!("PUT data/dev/kv/a: HTTP 503 {NO_ANSWER}")));
        }
        assert!(log.lock().unwrap().iter().any(|l| *l == format!("storage: {why}")), "{log:?}");
        // The server goes on with its copy, also when a refusal is what went wrong.
        assert_eq!(kept.get("refs/env/prod").await.unwrap().unwrap().body, served);
        *bucket.why.lock().unwrap() = None;
        w.ask(0).await;
    }
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_that_could_not_start_starts_again_for_the_next_request() {
    let w = Few::open(HubOptions::default()).await;
    let slug = "acme/late";
    let (url, late) = (format!("{}/p/{slug}/v1/info", w.hub.url), StoreProject { id: "ab".repeat(16), name: "late".into(), ..w.projects[0].2.clone() });
    w.hub.dir.lock().unwrap().projects.insert(slug.into(), late.clone());
    let token = w.hub.token(slug, "admin", &["read"]);
    // Its keys aren't there yet.
    let early = futures::future::join_all((0..4).map(|_| get(&url, Some(&token)))).await;
    assert!(early.iter().all(|r| r.status == 500), "{}", early[0].text);
    w.hub.host.create(&late.store()).await.unwrap();
    assert_eq!(get(&url, Some(&token)).await.status, 200);
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_a_single_project_hubs_store_moves_in_with_its_history_hub_key_high_water_marks_and_tokens() {
    // The old world: one Hub, one bucket, an app's runtime token, two promotions.
    let old_dir = tmp();
    let old_bucket = Arc::new(MemoryStore::new());
    let old =
        serve_store(ServeStoreOptions { dir: old_dir.clone(), port: 0, objects: Some(old_bucket.clone()), log: quiet(), ..Default::default() }).await.unwrap();
    let agent = add_token(&old_dir, "agent:a", &["write".into()], None).unwrap();
    let runtime = add_token(&old_dir, "runtime:app", &["runtime".into()], None).unwrap();
    let hub_key = HttpStore::new(&old.url, Some(agent.clone()), true).unwrap().describe().await.unwrap().hub_key.unwrap();
    let mut c0 = client_at(&old.url, &agent);
    let r1 = promote(&mut c0, "fn hello(): Text { \"one\" }").await;
    let r2 = promote(&mut c0, "fn hello(): Text { \"two\" }").await;
    assert!(r2.seq > r1.seq);

    let dir = tmp();
    let bucket = Arc::new(MemoryStore::new());
    let ctl = open_control(&dir, Some(bucket.clone()), Some(vec![7u8; 32]), None, None).unwrap();
    let quiet_log = |_: &str| {};
    // A running old Hub holds its lease: the import refuses rather than copy a store that is still changing.
    let e = err_of(import_project(&ctl, "acme/bugboard", &old_dir, old_bucket.clone(), bucket.clone(), false, &quiet_log).await.map(|_| ()));
    assert!(e.contains("stop it first"), "{e}");
    old.close().await;
    let lease: Value = serde_json::from_str(&old_bucket.get(LEASE_KEY).await.unwrap().unwrap().body).unwrap();
    assert!(lease["until"].as_f64().unwrap() <= now_ms() as f64, "{lease}");
    let r = import_project(&ctl, "acme/bugboard", &old_dir, old_bucket.clone(), bucket.clone(), false, &quiet_log).await.unwrap();
    assert!(r.objects > 5);
    assert_eq!(r.tokens, 3); // the agent's, the app's, and the admin token the old Hub made
    // A second import of the same name is the program in front's to refuse, before anything is
    // copied.
    // A fresh setup token, never one the old Hub may have shown in its logs.
    let key = format!("projects/{}/files", r.project.id);
    let sealed = ctl.read::<Value>(&key).await.unwrap().unwrap();
    let moved: Value = ctl.unseal(&key, sealed["sealed"].as_str().unwrap()).unwrap();
    let setup = moved["files"]["setup-token"].as_str().unwrap();
    assert!(has(setup, r"^[A-Za-z0-9_-]{24}$"), "{setup}");
    assert_eq!(moved["files"]["hub-key.pem"].as_str().unwrap(), std::fs::read_to_string(old_dir.join("hub-key.pem")).unwrap());

    // The program in front lists it with the tokens it already has: here, the door.
    let projects = Shared::default();
    let p = StoreProject { id: r.project.id.clone(), org: "acme".into(), name: "bugboard".into(), plan: door::plan_of("free"), members: vec![] };
    projects.lock().unwrap().projects.insert("acme/bugboard".into(), p);
    for (t, principal, scopes) in [(&agent, "agent:a", vec!["write".to_string()]), (&runtime, "runtime:app", vec!["runtime".to_string()])] {
        let caller = StoreCaller { principal: principal.into(), scopes, envs: None, by: None, token: Some(t.chars().take(24).collect()) };
        projects.lock().unwrap().tokens.insert(t.clone(), ("acme/bugboard".into(), caller));
    }
    let hub = Door::open(HubOptions { master_key: Some(vec![7u8; 32]), ..hub_opts(&dir, bucket.clone()) }, projects).await.unwrap();
    let url = format!("{}/p/acme/bugboard", hub.url);
    // The same Hub key, the same tokens, the same history.
    let mut c = client_at(&url, &agent);
    assert_eq!(c.store.describe().await.unwrap().hub_key.as_deref(), Some(hub_key.as_str()));
    let now = c.envs.get("prod").await.unwrap().unwrap().0;
    assert_eq!(now.seq, r2.seq);
    assert_eq!(now.ns, r2.ns);
    assert!(verify_hub(&now.to_value(), &hub_key).is_ok());
    let mut rt = client_at(&url, &runtime);
    assert_eq!(rt.envs.get("prod").await.unwrap().unwrap().0.ns, r2.ns);
    // A runtime token still can't write.
    assert!(rt.store.put_if_absent("defs/x", "{}").await.is_err());
    // New promotions carry on from the old counter, signed by the same key.
    let r3 = promote(&mut c, "fn hello(): Text { \"three\" }").await;
    assert_eq!(r3.seq, r2.seq + 1);
    assert!(verify_hub(&c.envs.get("prod").await.unwrap().unwrap().0.to_value(), &hub_key).is_ok());
    hub.close().await;
}
