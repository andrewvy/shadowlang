//! What a page about code reads from the bucket the first time, and what a merge writes there. A
//! bucket takes tens of milliseconds to answer, so a page asks for all it shows at once, and a
//! merge writes all it makes at once.

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, add_token, serve_store};
use shadow_core::StoredObject;
use shadow_store::http::HttpStore;
use shadow_store::packed::packed;
use shadow_store::{MemoryStore, ObjectStore, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

/// A bucket that takes a moment to read a doc or to write a definition or a pack, and counts the
/// times someone began to wait: those who wait together count once.
#[derive(Default)]
struct Waits {
    inner: MemoryStore,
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
        if k.starts_with("docs/") {
            self.wait(tokio::time::sleep(Duration::from_millis(20))).await;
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
    let bucket = Arc::new(Waits::default());
    let mut cb = Codebase::new(bucket.clone());
    cb.init().await.unwrap();
    let source = (0..40).map(|i| format!("/// Adds {i} to it.\nfn add{i}(n: Int): Int {{ n + {i} }}\n\n")).collect::<String>();
    let guides = vec![("README".into(), "# Sums\n\nThings to add.\n".into()), ("start".into(), "# Start here\n\nCall [add1].\n".into())];
    cb.edit("main", &EditRequest { source: Some(source), guides, author: "agent:a".into(), intent: "sums".into(), ..Default::default() }).await.unwrap();

    // The names and the search show each doc's first sentence, llms.txt every page's.
    for page in ["names", "find?q=to%20it", "llms"] {
        let dir = tempfile::tempdir().unwrap();
        let o = ServeStoreOptions { dir: dir.path().into(), port: 0, objects: Some(bucket.clone()), log: Some(Arc::new(|_: &str| {})), ..Default::default() };
        let svc = serve_store(o).await.unwrap();
        let token = add_token(dir.path(), "agent:r", &["read".into()], None).unwrap();
        bucket.waits.store(0, SeqCst);
        let r = reqwest::Client::new().get(format!("{}/v1/code/{page}", svc.url)).bearer_auth(token).send().await.unwrap();
        let v: Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
        let said = v.to_string();
        assert!((0..40).all(|i| said.contains(&format!("Adds {i} to it"))), "{page}: {said}");
        assert_eq!(bucket.waits.load(SeqCst), 1, "{page} waited for the bucket once");
        svc.close().await;
    }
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
        let o = ServeStoreOptions {
            dir: dir.path().into(),
            port: 0,
            objects: Some(bucket.clone()),
            packs,
            log: Some(Arc::new(|_: &str| {})),
            ..Default::default()
        };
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
