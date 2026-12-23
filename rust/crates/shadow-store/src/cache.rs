//! A local disk copy of the store's immutable objects, for stores far away.
//!
//! Definitions and namespaces are named by the hash of what they hold, and test
//! results by the hashes they were computed from, so once read they never change.
//! Keeping them on local disk means a second `shadow promote` from a laptop, or a
//! server starting again, reads them from disk instead of making one round trip to
//! a bucket (or a Hub) per object. Nothing here is trusted more than the store
//! itself: a definition or namespace read from the cache is checked against its hash
//! by the codebase, exactly like one read from the bucket. Packs and compression
//! dictionaries (`packs/<sha256>`, `dicts/<sha256>`, shadow_store::pack) are named by
//! the sha256 of their bytes, and a copy here is checked against its name on every
//! read. Everything else (pointers, the pack index, environment records, data)
//! always goes to the store.
//!
//! The layout is `<workspace>/cache/<sha256(address)[..16]>/<prefix>/<name>`, each file holding
//! the object's body as stored, so every process and version can share a cache.

use crate::{ObjectStore, Result, StoreInfo};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use shadow_core::{StoredObject, etag_of};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Prefixes whose objects never change once written.
const IMMUTABLE: [&str; 5] = ["defs/", "ns/", "testcache/", "docs/", "docmaps/"];

/// `^[A-Za-z0-9_-]+/[A-Za-z0-9_.-]+$`: one folder and one file name, nothing that climbs out.
pub(crate) fn safe_key(key: &str) -> bool {
    let Some((dir, name)) = key.split_once('/') else { return false };
    let ok = |c: char, dot: bool| c.is_ascii_alphanumeric() || c == '_' || c == '-' || (dot && c == '.');
    !dir.is_empty() && !name.is_empty() && dir.chars().all(|c| ok(c, false)) && name.chars().all(|c| ok(c, true))
}

pub fn is_immutable_key(key: &str) -> bool {
    IMMUTABLE.iter().any(|p| key.starts_with(p)) && safe_key(key) && !key.contains("..")
}

/// Prefixes of binary objects named by their bytes (shadow_store::pack::content_name).
const BY_CONTENT: [&str; 2] = ["packs/", "dicts/"];

/// The content name a binary object's bytes must have, if its key is one (`packs/<name>`).
pub fn content_named(key: &str) -> Option<&str> {
    let (dir, name) = key.split_once('/')?;
    let named = BY_CONTENT.iter().any(|p| p.strip_suffix('/') == Some(dir)) && crate::pack::is_content_name(name);
    named.then_some(name)
}

fn matches_name(key: &str, body: &[u8]) -> bool {
    content_named(key).is_some_and(|want| crate::pack::has_content_name(want, body))
}

/// A cache directory under the workspace for one store address.
pub fn cache_dir_for(root: &Path, address: &str) -> PathBuf {
    let id = hex::encode(Sha256::digest(address.as_bytes()));
    root.join("cache").join(&id[..16])
}

pub struct CachedStore {
    pub inner: Arc<dyn ObjectStore>,
    pub dir: PathBuf,
    hits: AtomicU64,
    misses: AtomicU64,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn file_in(dir: &Path, key: &str) -> PathBuf {
    key.split('/').fold(dir.to_path_buf(), |p, part| p.join(part))
}

/// The copy in a file. An empty one is none: no object is empty, but a machine that goes down can
/// leave a file so, and older builds kept an answer that broke off.
fn read_local(f: &Path) -> Option<String> {
    std::fs::read_to_string(f).ok().filter(|body| !body.is_empty())
}

fn write_local(f: &Path, body: &str) {
    write_local_bytes(f, body.as_bytes())
}

fn write_local_bytes(f: &Path, body: &[u8]) {
    let write = || -> std::io::Result<()> {
        if let Some(parent) = f.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Write then rename, so a reader never sees half a file.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let tag = format!("{}.{:x}{:x}.tmp", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed), nanos);
        let mut name = f.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{tag}"));
        let tmp = f.with_file_name(name);
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, f).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    };
    // A cache that cannot be written is only slower.
    let _ = write();
}

async fn on_disk<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

impl CachedStore {
    /// `dir` should be specific to one store; use cache_dir_for.
    pub fn new(inner: Arc<dyn ObjectStore>, dir: impl Into<PathBuf>) -> CachedStore {
        CachedStore { inner, dir: dir.into(), hits: AtomicU64::new(0), misses: AtomicU64::new(0) }
    }

    /// Reads served from disk.
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// Immutable reads that went to the store.
    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }

    fn file(&self, key: &str) -> PathBuf {
        file_in(&self.dir, key)
    }

    async fn write_local(&self, key: &str, body: &str) {
        let (f, b) = (self.file(key), body.to_string());
        on_disk(move || write_local(&f, &b)).await;
    }

    async fn write_local_bytes(&self, key: &str, body: &[u8]) {
        let (f, b) = (self.file(key), body.to_vec());
        on_disk(move || write_local_bytes(&f, &b)).await;
    }
}

#[async_trait]
impl ObjectStore for CachedStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        if !is_immutable_key(key) {
            return self.inner.get(key).await;
        }
        let f = self.file(key);
        if let Some(local) = on_disk(move || read_local(&f)).await.flatten() {
            self.hits.fetch_add(1, Ordering::Relaxed);
            let etag = etag_of(&local);
            return Ok(Some(StoredObject { body: local, etag }));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let o = self.inner.get(key).await?;
        if let Some(o) = &o {
            self.write_local(key, &o.body).await;
        }
        Ok(o)
    }

    async fn get_body(&self, key: &str) -> Result<Option<String>> {
        if !is_immutable_key(key) {
            return self.inner.get_body(key).await;
        }
        let f = self.file(key);
        if let Some(local) = on_disk(move || read_local(&f)).await.flatten() {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Some(local));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let o = self.inner.get_body(key).await?;
        if let Some(b) = &o {
            self.write_local(key, b).await;
        }
        Ok(o)
    }

    /// A pack or dictionary from disk if the copy there still hashes to its name (one that
    /// does not is removed); anything else from the store.
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        if content_named(key).is_none() {
            return self.inner.get_bytes(key).await;
        }
        let f = self.file(key);
        if let Some(local) = on_disk(move || std::fs::read(&f).ok()).await.flatten() {
            if matches_name(key, &local) {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Ok(Some(local));
            }
            self.evict(key);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let o = self.inner.get_bytes(key).await?;
        if let Some(b) = &o
            && matches_name(key, b)
        {
            self.write_local_bytes(key, b).await;
        }
        Ok(o)
    }

    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        let ok = self.inner.put_bytes_if_absent(key, body).await?;
        if ok && matches_name(key, body) {
            self.write_local_bytes(key, body).await;
        }
        Ok(ok)
    }

    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        let ok = self.inner.put_if_absent(key, body).await?;
        // Only what this write put there is known to be there; a refused write keeps the store's copy.
        if ok && is_immutable_key(key) {
            self.write_local(key, body).await;
        }
        Ok(ok)
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.inner.put_if_match(key, body, etag).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.inner.list(prefix).await
    }

    async fn describe(&self) -> Result<StoreInfo> {
        self.inner.describe().await
    }

    async fn pack_support(&self) -> Result<Option<crate::PackSupport>> {
        self.inner.pack_support().await
    }

    async fn put_pack(&self, pack: &[u8]) -> Result<crate::PackAccepted> {
        self.inner.put_pack(pack).await
    }

    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        let ok = self.inner.put_many(items).await?;
        let keep: Vec<(PathBuf, String)> =
            items.iter().zip(&ok).filter(|((k, _), w)| **w && is_immutable_key(k)).map(|((k, b), _)| (self.file(k), b.clone())).collect();
        if !keep.is_empty() {
            on_disk(move || keep.iter().for_each(|(f, b)| write_local(f, b))).await;
        }
        Ok(ok)
    }

    async fn remember(&self, items: &[(String, String)]) {
        let keep: Vec<(PathBuf, String)> = items.iter().filter(|(k, _)| is_immutable_key(k)).map(|(k, b)| (self.file(k), b.clone())).collect();
        if !keep.is_empty() {
            on_disk(move || keep.iter().for_each(|(f, b)| write_local(f, b))).await;
        }
    }

    async fn delete(&self, key: &str) -> Result<bool> {
        if is_immutable_key(key) || content_named(key).is_some() {
            let _ = std::fs::remove_file(self.file(key));
        }
        self.inner.delete(key).await
    }

    /// Forget a cached object (one that failed its hash check).
    fn evict(&self, key: &str) -> bool {
        if is_immutable_key(key) || content_named(key).is_some() {
            let _ = std::fs::remove_file(self.file(key));
        }
        true
    }
}
