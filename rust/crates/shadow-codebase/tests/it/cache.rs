//! The codebase half of "the local cache serves code from disk, never pointers or data, and
//! drops a copy that fails its hash": a definition read through
//! shadow_store::cache comes from disk the second time, and a cached copy someone edited is
//! refused, evicted, and read again from the store.

use async_trait::async_trait;
use serde_json::Value;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::StoredObject;
use shadow_store::cache::CachedStore;
use shadow_store::{MemoryStore, ObjectStore, Result};
use std::sync::{Arc, Mutex};

struct Counting {
    inner: Arc<MemoryStore>,
    gets: Mutex<Vec<String>>,
}

impl Counting {
    fn reads(&self, key: &str) -> usize {
        self.gets.lock().unwrap().iter().filter(|k| *k == key).count()
    }
}

#[async_trait]
impl ObjectStore for Counting {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.gets.lock().unwrap().push(key.to_string());
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.inner.list(prefix).await
    }
}

const APP: &str = r#"
fn version(): Text { "v1" }
fn greet(name: Text): Text { "hello " ++ name }
"#;

#[tokio::test]
async fn cached_definitions_come_from_disk_and_a_tampered_copy_is_evicted() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    cb.edit("main", &EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "app".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let h = ns.get("version").expect("version is defined").clone();
    let want = Codebase::new(store.clone()).get_def(&h).await.unwrap();

    let dir = std::env::temp_dir().join(format!(
        "shadow-cb-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let counting = Arc::new(Counting { inner: store.clone(), gets: Mutex::new(vec![]) });
    let cached: Arc<dyn ObjectStore> = Arc::new(CachedStore::new(counting.clone(), &dir));
    let key = format!("defs/{h}");

    Codebase::new(cached.clone()).get_def(&h).await.unwrap();
    Codebase::new(cached.clone()).get_def(&h).await.unwrap();
    assert_eq!(counting.reads(&key), 1, "second read came from disk");
    cached.get("refs/ns/main").await.unwrap();
    cached.get("refs/ns/main").await.unwrap();
    assert_eq!(counting.reads("refs/ns/main"), 2, "pointers always go to the store");

    // Someone edits the cached copy: the codebase refuses it, drops it, and reads the store's copy.
    let file = dir.join("defs").join(&h);
    let mut body: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    body["def"]["body"] = serde_json::json!({ "k": "str", "v": "evil" });
    std::fs::write(&file, body.to_string()).unwrap();
    let d = Codebase::new(cached.clone()).get_def(&h).await.unwrap();
    assert_eq!(d, want);
    assert_eq!(counting.reads(&key), 2);
    // The good copy is back on disk.
    let again: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_ne!(again, body);

    // A cached copy that is not even JSON is dropped the same way.
    std::fs::write(&file, "not json").unwrap();
    assert_eq!(Codebase::new(cached.clone()).get_def(&h).await.unwrap(), want);
    assert_eq!(counting.reads(&key), 3);

    // A store whose own copy is bad (nothing cached to drop) still refuses to load it.
    let evil = Arc::new(MemoryStore::new());
    let mut b = serde_json::from_str::<Value>(&store.get(&key).await.unwrap().unwrap().body).unwrap();
    b["def"]["body"] = serde_json::json!({ "k": "str", "v": "evil" });
    evil.put_if_absent(&key, &b.to_string()).await.unwrap();
    let e = Codebase::new(evil.clone()).get_def(&h).await.unwrap_err();
    assert_eq!(e.code, "integrity");
    let e = Codebase::new(Arc::new(CachedStore::new(evil, dir.join("other")))).get_def(&h).await.unwrap_err();
    assert_eq!(e.code, "integrity", "a bad copy in the store itself is refused after one fresh read");
    let _ = std::fs::remove_dir_all(&dir);
}
