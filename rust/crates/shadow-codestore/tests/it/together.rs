//! What a page about code reads from the bucket the first time. A bucket takes tens of
//! milliseconds to answer, so a page asks for all it shows at once.

use serde_json::Value;
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, add_token, serve_store};
use shadow_core::StoredObject;
use shadow_store::{MemoryStore, ObjectStore, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

/// A bucket that takes a moment over each doc, and counts the times someone began to wait:
/// reads that wait together count once.
#[derive(Default)]
struct Waits {
    inner: MemoryStore,
    waiting: AtomicUsize,
    waits: AtomicUsize,
}

#[async_trait::async_trait]
impl ObjectStore for Waits {
    async fn get(&self, k: &str) -> Result<Option<StoredObject>> {
        if !k.starts_with("docs/") {
            return self.inner.get(k).await;
        }
        if self.waiting.fetch_add(1, SeqCst) == 0 {
            self.waits.fetch_add(1, SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.waiting.fetch_sub(1, SeqCst);
        self.inner.get(k).await
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> Result<bool> {
        self.inner.put_if_absent(k, b).await
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> Result<Option<String>> {
        self.inner.put_if_match(k, b, e).await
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
