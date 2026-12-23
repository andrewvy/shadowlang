//! The local cache of immutable objects (the codebase half, a cached definition that fails its
//! hash, is in shadow-codebase/tests/it/cache.rs).

use async_trait::async_trait;
use shadow_core::{StoredObject, etag_of};
use shadow_store::cache::{CachedStore, cache_dir_for, content_named, is_immutable_key};
use shadow_store::{MemoryStore, ObjectStore, Result};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A store that records every read.
struct Counting {
    inner: MemoryStore,
    gets: Mutex<Vec<String>>,
}

impl Counting {
    fn new() -> Arc<Counting> {
        Arc::new(Counting { inner: MemoryStore::new(), gets: Mutex::new(vec![]) })
    }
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
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.gets.lock().unwrap().push(key.to_string());
        self.inner.get_bytes(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        self.inner.put_bytes_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.inner.delete(key).await
    }
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "shadow-cache-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn which_keys_are_cached() {
    assert!(is_immutable_key("defs/sh1_abc"));
    assert!(is_immutable_key("ns/sh1_abc"));
    assert!(is_immutable_key("testcache/sh1_abc--h1_x"));
    assert!(!is_immutable_key("refs/env/prod"));
    assert!(!is_immutable_key("refs/ns/main"));
    assert!(!is_immutable_key("data/prod/t/x/ka"));
    assert!(!is_immutable_key("defs/../x"));
    assert!(!is_immutable_key("defs/a/b"));
    assert!(!is_immutable_key("defs/"));
    assert!(!is_immutable_key("defs/a b"));
    assert!(!is_immutable_key("defs/..x"));
    assert!(!is_immutable_key("bundles/x"));
    assert!(!is_immutable_key("envs/prod"));
}

#[test]
fn the_cache_folder_layout_is_stable() {
    // The first 16 hex digits of sha256("https://hub.example/p/acme/app").
    let root = PathBuf::from("ws");
    let d = cache_dir_for(&root, "https://hub.example/p/acme/app");
    let id = d.file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(id.len(), 16);
    assert_eq!(d.parent().unwrap(), root.join("cache"));
    assert_eq!(id, "fa02eaee02101d8a", "sha256 prefix of the address");
}

#[tokio::test]
async fn a_second_read_comes_from_disk_and_pointers_always_go_to_the_store() {
    let remote = Counting::new();
    remote.inner.put_if_absent("defs/sh1_a", "{\"v\":1}").await.unwrap();
    remote.inner.put_if_absent("refs/env/prod", "{\"seq\":1}").await.unwrap();
    remote.inner.put_if_absent("data/prod/t/x/ka", "1").await.unwrap();
    let dir = tmp("hit");
    let cached = CachedStore::new(remote.clone(), &dir);

    let a = cached.get("defs/sh1_a").await.unwrap().unwrap();
    let b = cached.get("defs/sh1_a").await.unwrap().unwrap();
    assert_eq!(a, b);
    assert_eq!(b.etag, etag_of("{\"v\":1}"));
    assert_eq!(remote.reads("defs/sh1_a"), 1, "second read came from disk");
    assert_eq!((cached.hits(), cached.misses()), (1, 1));
    // The shared layout: <dir>/defs/<name>, the body as stored.
    assert_eq!(std::fs::read_to_string(dir.join("defs").join("sh1_a")).unwrap(), "{\"v\":1}");

    // Another process reading the same folder needs no request either.
    let again = CachedStore::new(remote.clone(), &dir);
    assert_eq!(again.get("defs/sh1_a").await.unwrap(), Some(a));
    assert_eq!(remote.reads("defs/sh1_a"), 1);

    for k in ["refs/env/prod", "data/prod/t/x/ka"] {
        cached.get(k).await.unwrap();
        cached.get(k).await.unwrap();
        assert_eq!(remote.reads(k), 2, "{k} always goes to the store");
        assert!(!dir.join(k.split('/').next().unwrap()).exists());
    }

    // Missing objects are not remembered.
    assert_eq!(cached.get("defs/sh1_none").await.unwrap(), None);
    assert_eq!(cached.get("defs/sh1_none").await.unwrap(), None);
    assert_eq!(remote.reads("defs/sh1_none"), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn writes_go_through_and_fill_the_cache() {
    let remote = Counting::new();
    let dir = tmp("write");
    let cached = CachedStore::new(remote.clone(), &dir);

    assert!(cached.put_if_absent("defs/sh1_w", "mine").await.unwrap());
    assert_eq!(remote.inner.get("defs/sh1_w").await.unwrap().unwrap().body, "mine");
    assert_eq!(cached.get("defs/sh1_w").await.unwrap().unwrap().body, "mine");
    assert_eq!(remote.reads("defs/sh1_w"), 0, "written here, read from disk");

    // A refused write keeps the store's copy, and the cache learns nothing from it.
    remote.inner.put_if_absent("ns/sh1_theirs", "theirs").await.unwrap();
    assert!(!cached.put_if_absent("ns/sh1_theirs", "mine").await.unwrap());
    assert!(!dir.join("ns").join("sh1_theirs").exists());
    assert_eq!(cached.get("ns/sh1_theirs").await.unwrap().unwrap().body, "theirs");

    let items: Vec<(String, String)> = vec![("defs/sh1_m1".into(), "m1".into()), ("defs/sh1_w".into(), "again".into()), ("refs/ns/main".into(), "ptr".into())];
    assert_eq!(cached.put_many(&items).await.unwrap(), vec![true, false, true]);
    assert_eq!(std::fs::read_to_string(dir.join("defs").join("sh1_m1")).unwrap(), "m1");
    assert_eq!(std::fs::read_to_string(dir.join("defs").join("sh1_w")).unwrap(), "mine");
    assert!(!dir.join("refs").exists(), "pointers are never cached");

    // Compare-and-swap goes straight to the store.
    let e = cached.put_if_match("refs/env/dev", "one", None).await.unwrap().unwrap();
    assert_eq!(cached.get("refs/env/dev").await.unwrap().unwrap().etag, e);
    assert_eq!(cached.list("defs/").await.unwrap(), vec!["defs/sh1_m1".to_string(), "defs/sh1_w".to_string()]);

    // Deleting (garbage collection) removes both copies.
    assert!(cached.delete("defs/sh1_m1").await.unwrap());
    assert!(!dir.join("defs").join("sh1_m1").exists());
    assert_eq!(cached.get("defs/sh1_m1").await.unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_evicted_copy_is_read_again_from_the_store() {
    let remote = Counting::new();
    remote.inner.put_if_absent("defs/sh1_e", "good").await.unwrap();
    let dir = tmp("evict");
    let cached = CachedStore::new(remote.clone(), &dir);
    cached.get("defs/sh1_e").await.unwrap();
    std::fs::write(dir.join("defs").join("sh1_e"), "evil").unwrap();
    assert_eq!(cached.get("defs/sh1_e").await.unwrap().unwrap().body, "evil");
    assert!(cached.evict("defs/sh1_e"));
    assert_eq!(cached.get("defs/sh1_e").await.unwrap().unwrap().body, "good");
    assert_eq!(remote.reads("defs/sh1_e"), 2);
    // Keys outside the cache are never touched on disk.
    assert!(cached.evict("refs/env/prod"));
    assert!(!MemoryStore::new().evict("defs/sh1_e"), "a store with no copies has nothing to drop");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_empty_file_is_no_copy() {
    let remote = Counting::new();
    remote.inner.put_if_absent("ns/sh1_e", "{}").await.unwrap();
    let dir = tmp("empty");
    std::fs::create_dir_all(dir.join("ns")).unwrap();
    std::fs::write(dir.join("ns").join("sh1_e"), "").unwrap();
    let cached = CachedStore::new(remote.clone(), &dir);
    assert_eq!(cached.get("ns/sh1_e").await.unwrap().unwrap().body, "{}");
    assert_eq!(cached.get_body("ns/sh1_e").await.unwrap().as_deref(), Some("{}"));
    assert_eq!(remote.reads("ns/sh1_e"), 1, "the file holds it now");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pack's or dictionary's name: sh2_ and the sha256 of its bytes.
fn sha(b: &[u8]) -> String {
    shadow_store::pack::content_name(b)
}

#[test]
fn which_binary_keys_are_cached() {
    let h = sha(b"x");
    assert_eq!(content_named(&format!("packs/{h}")), Some(h.as_str()));
    assert_eq!(content_named(&format!("dicts/{h}")), Some(h.as_str()));
    assert_eq!(content_named("packs/index"), None, "the pack index changes: never cached");
    assert_eq!(content_named(&format!("packs/{}", h.to_uppercase())), None);
    assert_eq!(content_named(&format!("defs/{h}")), None);
    assert_eq!(content_named(&format!("packs/{h}/x")), None);
}

#[tokio::test]
async fn packs_come_from_disk_only_while_they_match_their_name() {
    let remote = Counting::new();
    let body: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    let key = format!("packs/{}", sha(&body));
    let dir = tmp("packs");
    let cached = CachedStore::new(remote.clone(), &dir);
    assert!(cached.put_bytes_if_absent(&key, &body).await.unwrap());
    assert_eq!(cached.get_bytes(&key).await.unwrap().as_deref(), Some(&body[..]));
    assert_eq!(remote.reads(&key), 0, "written here, read from disk");

    // A copy on disk that no longer hashes to its name is dropped and read again from the store.
    let file = dir.join("packs").join(sha(&body));
    std::fs::write(&file, b"tampered").unwrap();
    assert_eq!(cached.get_bytes(&key).await.unwrap().as_deref(), Some(&body[..]));
    assert_eq!(remote.reads(&key), 1);
    assert_eq!(std::fs::read(&file).unwrap(), body, "the good copy is back on disk");

    // A store answering with bytes that do not match the name: passed on (the reader checks
    // too), never kept.
    let other = format!("packs/{}", sha(b"other"));
    remote.inner.put_bytes_if_absent(&other, b"not other").await.unwrap();
    assert_eq!(cached.get_bytes(&other).await.unwrap().as_deref(), Some(&b"not other"[..]));
    assert!(!dir.join("packs").join(sha(b"other")).exists());

    // The pack index is not named by its bytes: it always goes to the store.
    remote.inner.put_if_absent("packs/index", "{}").await.unwrap();
    cached.get("packs/index").await.unwrap();
    cached.get("packs/index").await.unwrap();
    assert_eq!(remote.reads("packs/index"), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
