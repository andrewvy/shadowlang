//! The codebase half of "the local cache serves code from disk, never pointers or data, and
//! drops a copy that fails its hash": a definition read through
//! shadow_store::cache comes from disk the second time, and a cached copy someone edited is
//! refused, evicted, and read again from the store.

use async_trait::async_trait;
use serde_json::Value;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::ast::Def;
use shadow_core::{StoredObject, hash_of};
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

/// The memory for namespaces has a limit. One that is not held any more, as one this long never
/// is, comes from the store, and before it is written from what waits to be.
#[tokio::test]
async fn a_namespace_that_is_not_held_is_read_again() {
    let counting = Arc::new(Counting { inner: Arc::new(MemoryStore::new()), gets: Mutex::new(vec![]) });
    let mut cb = Codebase::new(counting.clone());
    let hash = hash_of(&Value::Null);
    let ns: NsMap = (0..10_000).map(|n| (format!("{n:01000}"), hash.clone())).collect();
    let h = cb.put_ns(&ns);
    assert_eq!(cb.get_ns(&h).await.unwrap(), ns);
    assert_eq!(counting.reads(&format!("ns/{h}")), 0);
    cb.flush().await.unwrap();
    for n in 1..3 {
        assert_eq!(cb.get_ns(&h).await.unwrap(), ns);
        assert_eq!(counting.reads(&format!("ns/{h}")), n);
    }
}

/// Codebases share that memory, not what is in it: each finds only what its own store has.
#[tokio::test]
async fn a_namespace_in_memory_is_not_there_for_another_store() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    let h = cb.put_ns(&[("f".to_string(), hash_of(&Value::Null))].into());
    cb.flush().await.unwrap();
    assert!(cb.get_ns(&h).await.unwrap().contains_key("f"));
    let e = Codebase::new(Arc::new(MemoryStore::new())).get_ns(&h).await.unwrap_err();
    assert_eq!(e.code, "missing");
}

/// What `preload` has loaded with everything it reaches is not walked again, and nothing is taken
/// for whole that isn't: a definition read alone, or one whose closure failed to load.
#[tokio::test]
async fn a_closure_is_loaded_whole_and_only_once() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let app = "fn low(): Int { 1 }\nfn mid(): Int { low() + 1 }\nfn top(): Int { mid() + 1 }\nfn other(): Int { mid() + 2 }";
    cb.edit("main", &EditRequest { source: Some(app.into()), author: "agent:a".into(), intent: "app".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let h = |n: &str| ns.get(n).unwrap().clone();
    let (low, mid, top, other) = (h("low"), h("mid"), h("top"), h("other"));

    // Read alone, then with what it reaches.
    let mut cb = Codebase::new(store.clone());
    cb.get_def(&top).await.unwrap();
    assert!(!cb.is_loaded(&mid));
    cb.preload([&top]).await.unwrap();
    assert!(cb.is_loaded(&mid) && cb.is_loaded(&low));

    // A second definition that reaches loaded ones loads only what is new.
    let counting = Arc::new(Counting { inner: store.clone(), gets: Mutex::new(vec![]) });
    let mut cb = Codebase::new(counting.clone());
    cb.preload([&top]).await.unwrap();
    cb.preload([&other, &top]).await.unwrap();
    assert!(cb.is_loaded(&other));
    for x in [&low, &mid, &top, &other] {
        assert_eq!(counting.reads(&format!("defs/{x}")), 1);
    }
    // The keys of a closure are still all of them.
    let keys = cb.storage_closure([&top]).await.unwrap();
    assert!([&low, &mid, &top].iter().all(|x| keys.contains(*x)), "{keys:?}");

    // Something it reaches is missing: that fails, and loads once it is there.
    let part = Arc::new(MemoryStore::new());
    let key = |x: &str| format!("defs/{x}");
    for x in [&mid, &top] {
        part.put_if_absent(&key(x), &store.get(&key(x)).await.unwrap().unwrap().body).await.unwrap();
    }
    let mut cb = Codebase::new(part.clone());
    assert!(cb.preload([&top]).await.is_err());
    assert!(cb.preload([&top]).await.is_err());
    part.put_if_absent(&key(&low), &store.get(&key(&low)).await.unwrap().unwrap().body).await.unwrap();
    cb.preload([&top]).await.unwrap();
    assert!(cb.is_loaded(&low));
}

/// A server has a codebase for each of the programs it serves, and more than one for some.
#[tokio::test]
async fn codebases_share_the_definitions_that_they_read() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let app = "fn half(n: Int): Int { n / 2 }\ntype Pair = { a: Int, b: Int }\ntable pairs: Table<Text, Pair>\n";
    cb.edit("main", &EditRequest { source: Some(app.into()), author: "agent:a".into(), intent: "app".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let (mut a, mut b) = (Codebase::new(store.clone()), Codebase::new(store));
    a.preload(ns.values()).await.unwrap();
    b.preload(ns.values()).await.unwrap();
    for (name, h) in &ns {
        let same = match (&*a.def(h), &*b.def(h)) {
            (Def::Fn(a), Def::Fn(b)) => Arc::ptr_eq(a, b),
            (Def::Type(a), Def::Type(b)) => Arc::ptr_eq(a, b),
            (Def::Table(a), Def::Table(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        assert!(same, "{name} is in memory twice");
    }
    assert_eq!(ns.len(), 3);
}
