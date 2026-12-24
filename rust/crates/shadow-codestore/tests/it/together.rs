//! What a page about code reads from the bucket the first time, and what a merge writes there. A
//! bucket takes tens of milliseconds to answer, so a page asks for all it shows at once, and a
//! merge writes all it makes at once. When it doesn't answer, the page says that.

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::behind::NO_ANSWER;
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::StoredObject;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::requests::{self, Opening};
use shadow_libs::manage::{PublishOptions, Registry, publish_library};
use shadow_store::http::HttpStore;
use shadow_store::packed::packed;
use shadow_store::{MemoryStore, ObjectStore, Result, StoreError};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::sync::RwLock;

/// A bucket that takes a moment to read what is under `slow` or to write a definition or a pack,
/// and counts the times someone began to wait: those who wait together count once.
#[derive(Default)]
struct Waits {
    inner: Arc<MemoryStore>,
    slow: &'static [&'static str],
    /// While a test holds this, the results of tests can't be read.
    results: RwLock<()>,
    /// What is slow doesn't answer at all now.
    away: AtomicBool,
    waiting: AtomicUsize,
    waits: AtomicUsize,
}

impl Waits {
    async fn wait(&self, moment: impl Future<Output = ()>) {
        if self.waiting.fetch_add(1, SeqCst) == 0 {
            self.waits.fetch_add(1, SeqCst);
        }
        moment.await;
        self.waiting.fetch_sub(1, SeqCst);
    }

    async fn wait_to_write(&self, k: &str) {
        if k.starts_with("defs/") || k.starts_with("packs/") {
            self.wait(tokio::task::yield_now()).await;
        }
    }
}

#[async_trait::async_trait]
impl ObjectStore for Waits {
    async fn get(&self, k: &str) -> Result<Option<StoredObject>> {
        if self.slow.iter().any(|p| k.starts_with(p)) {
            self.wait(tokio::time::sleep(Duration::from_millis(20))).await;
            if self.away.load(SeqCst) {
                return Err(StoreError::Store(format!("GET {k}: connection refused")));
            }
        }
        if k.starts_with("testcache/") {
            self.wait(async { drop(self.results.read().await) }).await;
        }
        self.inner.get(k).await
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> Result<bool> {
        self.wait_to_write(k).await;
        self.inner.put_if_absent(k, b).await
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> Result<Option<String>> {
        self.wait_to_write(k).await;
        self.inner.put_if_match(k, b, e).await
    }
    async fn get_bytes(&self, k: &str) -> Result<Option<Vec<u8>>> {
        self.inner.get_bytes(k).await
    }
    async fn put_bytes_if_absent(&self, k: &str, b: &[u8]) -> Result<bool> {
        self.wait_to_write(k).await;
        self.inner.put_bytes_if_absent(k, b).await
    }
    async fn list(&self, p: &str) -> Result<Vec<String>> {
        self.inner.list(p).await
    }
    async fn delete(&self, k: &str) -> Result<bool> {
        self.inner.delete(k).await
    }
}

#[tokio::test]
async fn a_page_reads_its_docs_together() {
    let bucket = Arc::new(Waits { slow: &["docs/"], ..Default::default() });
    let mut cb = Codebase::new(bucket.clone());
    cb.init().await.unwrap();
    let source = (0..40).map(|i| format!("/// Adds {i} to it.\nfn add{i}(n: Int): Int {{ n + {i} }}\n\n")).collect::<String>();
    let guides = vec![("README".into(), "# Sums\n\nThings to add.\n".into()), ("start".into(), "# Start here\n\nCall [add1].\n".into())];
    cb.edit("main", &EditRequest { source: Some(source), guides, author: "agent:a".into(), intent: "sums".into(), ..Default::default() }).await.unwrap();

    // The names and the search show each doc's first sentence, llms.txt every page's.
    let dir = tempfile::tempdir().unwrap();
    for page in ["code/names", "code/find?q=to%20it", "code/llms"] {
        let (said, waits) = first_view(&bucket, dir.path(), page).await;
        assert!((0..40).all(|i| said.contains(&format!("Adds {i} to it"))), "{page}: {said}");
        assert_eq!(waits, 1, "{page} waited for the bucket once");
    }
}

/// What a store service that has just started answers, and how often that waited for the bucket.
async fn first_view(bucket: &Arc<Waits>, dir: &Path, page: &str) -> (String, usize) {
    let (svc, token) = started(bucket, dir).await;
    bucket.waits.store(0, SeqCst);
    let said = get(&svc, &token, page).await.1;
    let waits = bucket.waits.load(SeqCst);
    svc.close().await;
    (said, waits)
}

async fn started(bucket: &Arc<Waits>, dir: &Path) -> (Served, String) {
    let o = ServeStoreOptions { dir: dir.into(), port: 0, objects: Some(bucket.clone()), log: Some(Log::none()), ..Default::default() };
    let svc = serve_store(o).await.unwrap();
    (svc, add_token(dir, "agent:r", &["read".into()], None).unwrap())
}

async fn get(svc: &Served, token: &str, page: &str) -> (u16, String) {
    let r = reqwest::Client::new().get(format!("{}/v1/{page}", svc.url)).bearer_auth(token).send().await.unwrap();
    let status = r.status().as_u16();
    (status, serde_json::from_str::<Value>(&r.text().await.unwrap()).unwrap().to_string())
}

/// Code whose docs aren't there any more is shown without them. While the bucket doesn't answer,
/// nobody would see that they are missing, and what is said of a release is kept.
#[tokio::test]
async fn a_page_misses_nothing_while_the_bucket_doesnt_answer() {
    let bucket = Arc::new(Waits { slow: &["docs/", "patches/"], ..Default::default() });
    let mut cb = Codebase::new(bucket.inner.clone());
    cb.init().await.unwrap();
    let source = (0..40).map(|i| format!("/// Adds {i} to it.\npub fn add{i}(n: Int): Int {{ n + {i} }}\n\n")).collect::<String>();
    let guides = vec![("README".into(), "# Sums\n\nThings to add.\n".into())];
    let before = cb.ns_hash_of("main").await.unwrap();
    cb.edit("main", &EditRequest { source: Some(source), guides, author: "agent:a".into(), intent: "sums".into(), ..Default::default() }).await.unwrap();
    let after = cb.ns_hash_of("main").await.unwrap();
    let release = publish(&mut cb, bucket.inner.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let mut pages = vec![(format!("compare?from={before}&to={after}&outline=0"), "\"author\":\"agent:a\"")];
    for at in ["main", &format!("release:{release}")] {
        pages.extend(
            ["names?", "tree?kind=fn", "find?q=to%20it&", "llms?", "def?name=add1&", "doc?name=add1&", "md?name=add1&"]
                .map(|p| (format!("code/{p}&at={at}"), "Adds 1 to it")),
        );
    }
    for (page, shows) in pages {
        let (svc, token) = started(&bucket, dir.path()).await;
        bucket.away.store(true, SeqCst);
        bucket.waits.store(0, SeqCst);
        let (status, said) = get(&svc, &token, &page).await;
        assert!(status == 503 && said.contains(NO_ANSWER), "{page}: {status} {said}");
        assert_eq!(bucket.waits.load(SeqCst), 1, "{page} didn't ask for the rest");
        bucket.away.store(false, SeqCst);
        let (status, said) = get(&svc, &token, &page).await;
        assert!(status == 200 && said.contains(shows), "{page}: {status} {said}");
        svc.close().await;
    }
}

async fn publish(cb: &mut Codebase, store: Arc<dyn ObjectStore>) -> String {
    let keys = tempfile::tempdir().unwrap();
    let signer = Keyring::new(keys.path(), Arc::new(MemoryStore::new())).unwrap().ensure("agent:acme").await.unwrap();
    let o = PublishOptions {
        branch: "main",
        name: "acme/sums",
        version: "1.0.0",
        registry: &Registry::new(store, "this registry"),
        signer: &signer,
        handoff: None,
        time: None,
        notes: None,
    };
    publish_library(cb, o).await.unwrap().hash
}

/// A project with a branch for each of many tasks, as agents make them.
#[tokio::test]
async fn a_page_about_environments_reads_the_branches_together() {
    let bucket = Arc::new(Waits { slow: &["refs/", "patches/"], ..Default::default() });
    let s: Arc<dyn ObjectStore> = bucket.inner.clone();
    let (dir, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(keys.path(), s).unwrap(), EnvOptions::default());
    envs.cb.init().await.unwrap();
    for env in ["dev", "live"] {
        edit(&mut envs.cb, "main", &format!("fn {env}1(): Int {{ 1 }}")).await;
        envs.create(env, None, None, None, "agent:a").await.unwrap();
        let main = envs.cb.ns_hash_of("main").await.unwrap();
        envs.promote(env, &main, "agent:a", PromoteOptions::default()).await.unwrap();
        edit(&mut envs.cb, "main", &format!("fn {env}2(): Int {{ 2 }}")).await;
    }
    for i in 0..40 {
        envs.cb.fork("main", &format!("task{i}")).await.unwrap();
        edit(&mut envs.cb, &format!("task{i}"), &format!("fn task{i}(): Int {{ {i} }}")).await;
    }
    // One wait for the environments, one for main, one for each of its changes, and with the
    // branches one for them and one for what each did last.
    for (page, most) in [("deploy/envs", 6), ("deploy/line?room=3", 6), ("deploy/line?branches=1", 8)] {
        let (said, waits) = first_view(&bucket, dir.path(), page).await;
        assert!(said.contains("live") && !said.contains("error"), "{page}: {said}");
        assert!((3..=most).contains(&waits), "{page} waited for the bucket {waits} times");
    }
}

/// A request that brings a change for each of many functions, as an agent writes them.
#[tokio::test]
async fn a_request_reads_its_changes_together() {
    let bucket = Arc::new(Waits { slow: &["patches/"], ..Default::default() });
    let mut cb = Codebase::new(bucket.inner.clone());
    cb.init().await.unwrap();
    edit(&mut cb, "main", "fn base(): Int { 0 }").await;
    cb.fork("main", "more").await.unwrap();
    for i in 0..60 {
        edit(&mut cb, "more", &format!("fn step{i}(): Int {{ {i} }}")).await;
    }
    let more = Opening { source: "more".into(), target: "main".into(), title: "More".into(), description: String::new() };
    requests::open(&mut cb, &more, "agent:a", None).await.unwrap();
    let before = cb.ns_hash_of("main").await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let shows = async |page: &str| {
        let (said, waits) = first_view(&bucket, dir.path(), page).await;
        assert!((0..60).all(|i| said.contains(&format!("\"step{i}\""))), "{page}: {said}");
        // One wait for the changes, and one for the patch that has them.
        assert!((1..=3).contains(&waits), "{page} waited for the bucket {waits} times");
    };
    shows("requests/1?outline=0").await;
    requests::merge(&mut cb, None, 1, "agent:a").await.unwrap();
    let after = cb.ns_hash_of("main").await.unwrap();
    shows("requests/1?outline=0").await;
    shows(&format!("compare?from={before}&to={after}&outline=0")).await;
}

/// A request in conflict over many functions: once its page has shown the rest, all that it takes to
/// ask about them is there.
#[tokio::test]
async fn a_request_reads_its_conflicts_together() {
    let bucket = Arc::new(Waits { slow: &["patches/", "defs/"], ..Default::default() });
    let mut cb = Codebase::new(bucket.inner.clone());
    cb.init().await.unwrap();
    let steps = |v: usize| (0..30).map(|i| format!("fn step{i}(): Int {{ {v} + {i} }}\n")).collect::<String>();
    edit(&mut cb, "main", &steps(0)).await;
    cb.fork("main", "more").await.unwrap();
    edit(&mut cb, "more", &steps(1)).await;
    edit(&mut cb, "main", &steps(2)).await;
    let more = Opening { source: "more".into(), target: "main".into(), title: "More".into(), description: String::new() };
    requests::open(&mut cb, &more, "agent:a", None).await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (svc, token) = started(&bucket, dir.path()).await;
    for (page, most) in [("requests/1?outline=0", 6), ("requests/1/conflicts", 0)] {
        bucket.waits.store(0, SeqCst);
        let said = get(&svc, &token, page).await.1;
        assert!((0..30).all(|i| said.contains(&format!("\"step{i}\""))), "{page}: {said}");
        let waits = bucket.waits.load(SeqCst);
        assert!(waits <= most, "{page} waited for the bucket {waits} times");
    }
    svc.close().await;
}

/// Tests can take seconds, and a page asks for the rest of what it shows in the meantime.
#[tokio::test]
async fn a_request_is_read_while_its_tests_run() {
    let bucket = Arc::new(Waits::default());
    let mut cb = Codebase::new(bucket.inner.clone());
    cb.init().await.unwrap();
    edit(&mut cb, "main", "fn price(): Int { 5 }\ntest priceIsFive { price() == 5 }").await;
    cb.fork("main", "six").await.unwrap();
    edit(&mut cb, "six", "fn price(): Int { 6 }").await;
    let six = Opening { source: "six".into(), target: "main".into(), title: "Six".into(), description: String::new() };
    requests::open(&mut cb, &six, "agent:a", None).await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let o = ServeStoreOptions { dir: dir.path().into(), port: 0, objects: Some(bucket.clone()), log: Some(Log::none()), ..Default::default() };
    let svc = serve_store(o).await.unwrap();
    let token = add_token(dir.path(), "agent:r", &["read".into()], None).unwrap();
    let get = |part: &str| {
        let r = reqwest::Client::new().get(format!("{}/v1/requests/1/{part}", svc.url)).bearer_auth(&token).send();
        async { serde_json::from_str::<Value>(&r.await.unwrap().text().await.unwrap()).unwrap() }
    };
    // The page itself never waits for them.
    assert_eq!(get("?outline=10").await.get("checks"), None);
    let held = bucket.results.write().await;
    let checks = tokio::spawn(get("checks"));
    while bucket.waiting.load(SeqCst) == 0 {
        assert!(!checks.is_finished());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let names = tokio::time::timeout(Duration::from_secs(10), get("names?of=price")).await.expect("it waits for the tests");
    assert_eq!(names["names"][0]["name"], "price", "{names}");
    drop(held);
    let c = &checks.await.unwrap()["checks"];
    let fails = json!([{ "name": "priceIsFive", "error": "`price() == 5` is false\n`price()` is 6", "new": true }]);
    assert_eq!((&c["tests"], &c["passed"], &c["ran"], &c["left"], &c["failing"]), (&json!(1), &json!(0), &json!(1), &json!(0), &fails), "{c}");
    let page = &get("?outline=10").await["checks"];
    assert_eq!((&page["ran"], &page["failing"]), (&json!(0), &fails), "{page}");
    svc.close().await;
}

async fn edit(cb: &mut Codebase, branch: &str, source: &str) {
    cb.edit(branch, &EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "sums".into(), ..Default::default() }).await.unwrap();
}

/// Where both sides changed what a function calls, the merge makes it anew: neither side has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_writes_all_it_makes_together() {
    let callers = (0..60).map(|i| format!("fn sum{i}(): Int {{ one() * {i} + two() }}\n")).collect::<String>();
    for packs in [false, true] {
        let bucket = Arc::new(Waits::default());
        let dir = tempfile::tempdir().unwrap();
        let o = ServeStoreOptions { dir: dir.path().into(), port: 0, objects: Some(bucket.clone()), packs, log: Some(Log::none()), ..Default::default() };
        let svc = serve_store(o).await.unwrap();
        let token = add_token(dir.path(), "agent:a", &["write".into()], None).unwrap();
        let client = || packed(Arc::new(HttpStore::new(&svc.url, Some(token.clone()), true).unwrap()));
        let post = async |path: &str, body: Value| {
            let r = reqwest::Client::new().post(format!("{}{path}", svc.url)).bearer_auth(&token).body(body.to_string()).send().await.unwrap();
            assert_eq!(r.status(), 200, "{path}: {}", r.text().await.unwrap());
        };
        let mut cb = Codebase::new(client());
        cb.init().await.unwrap();
        edit(&mut cb, "main", &format!("fn one(): Int {{ 1 }}\nfn two(): Int {{ 2 }}\n{callers}")).await;
        cb.fork("main", "more").await.unwrap();
        edit(&mut cb, "more", "fn one(): Int { 10 }").await;
        edit(&mut cb, "main", "fn two(): Int { 20 }").await;
        post("/v1/requests", json!({ "source": "more", "title": "Ten" })).await;

        bucket.waits.store(0, SeqCst);
        post("/v1/requests/1/merge", json!({})).await;
        let waits = bucket.waits.load(SeqCst);
        assert!((1..=5).contains(&waits), "packs {packs}: waited {waits} times");

        // All of it is there for someone who has none of it yet.
        let mut cb = Codebase::new(client());
        let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        cb.preload(main.values()).await.unwrap();
        let (one, two) = (main.get("one").unwrap(), main.get("two").unwrap());
        for i in 0..60 {
            let sum = serde_json::to_string(&*cb.def(main.get(&format!("sum{i}")).unwrap())).unwrap();
            assert!(sum.contains(one) && sum.contains(two), "{sum}");
        }
        svc.close().await;
    }
}
