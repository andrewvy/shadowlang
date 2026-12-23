//! Object stores.
//!
//! Every store offers the same primitives, shaped after S3's conditional
//! writes: create-only puts (If-None-Match: *), compare-and-swap puts
//! (If-Match), reads, and listing for tools and GC. The same code then runs on
//! memory, a local directory, or a bucket.
//!
//! Built for WebAssembly there are no threads and no sockets, so only memory is
//! left: buckets, packs and the Hub's client are not compiled, and [`off_thread`] runs in place.

#[cfg(not(target_family = "wasm"))]
pub mod bucket;
#[cfg(not(target_family = "wasm"))]
pub mod cache;
#[cfg(not(target_family = "wasm"))]
pub mod check;
#[cfg_attr(target_family = "wasm", path = "http_none.rs")]
pub mod http;
pub mod latency;
pub mod nsdelta;
#[cfg(not(target_family = "wasm"))]
pub mod pack;
#[cfg(not(target_family = "wasm"))]
pub mod packed;
#[cfg(not(target_family = "wasm"))]
pub mod packhost;
pub mod recent;
#[cfg(not(target_family = "wasm"))]
pub mod sigv4;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use shadow_core::{FsStore, StoredObject, etag_of};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

/// How many reads a store makes at once for [`ObjectStore::get_bodies`]. A bucket answers one
/// in tens of milliseconds and many in about the same time, so the few hundred definitions
/// behind a page take a handful of waits.
pub const PARALLEL_READS: usize = 64;

/// How many create-only writes a store has in flight at once ([`ObjectStore::put_many`]).
pub const PUT_MANY_IN_FLIGHT: usize = 16;

/// How many threads a folder store spreads a batch of reads or writes over: each file costs a
/// few system calls (and, on Windows, a virus scanner's look), which other threads can overlap.
const FOLDER_THREADS: usize = 8;

/// Below this many objects a folder store reads or writes them on one thread.
const FOLDER_BATCH_MIN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The bucket refused the credentials.
    Auth(String),
    /// The Hub refused the request for this token (HTTP 403).
    Guard(String),
    /// Bad configuration (an address, missing credentials, plain HTTP).
    Config(String),
    /// Anything else: network, HTTP status, file system.
    Store(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Auth(m) | StoreError::Guard(m) | StoreError::Config(m) | StoreError::Store(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Store(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What a store says about itself. Only a guarded store (a hub) can host strict environments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreInfo {
    pub guarded: bool,
    pub trust_root: Option<String>,
    pub url: Option<String>,
    pub hub_key: Option<String>,
    /// The hybrid key a hub with an Ed25519-only key is ready to move to, once the project's
    /// trust log names it (`shadow trust hub --next`).
    pub next_hub_key: Option<String>,
}

/// What a store that takes whole packs offers (a Hub with pack endpoints, docs/storage.md):
/// the `packs` field of its `/v1/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackSupport {
    /// 1: the endpoints and pack format of docs/storage.md.
    pub v: u32,
    /// Dictionaries a pack may be compressed with (content names).
    #[serde(default)]
    pub dicts: Vec<String>,
    /// The largest pack it takes, in bytes as sent.
    pub max_bytes: usize,
    /// The most objects one pack may hold.
    pub max_objects: usize,
}

/// What a store that takes packs did with one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackAccepted {
    /// The pack it wrote (its own, which may also hold small packs it folded in); none if it
    /// already had every object.
    pub pack: Option<String>,
    /// Objects in the pack sent.
    pub objects: usize,
    /// Of those, the ones it did not have yet.
    pub written: usize,
    /// The index's tag after the write.
    #[serde(default)]
    pub index: Option<String>,
}

#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>>;
    /// An object's body without its etag: for content-addressed objects (a definition), which
    /// are never compared and swapped. Stores that work out an etag on every read skip it here.
    async fn get_body(&self, key: &str) -> Result<Option<String>> {
        Ok(self.get(key).await?.map(|o| o.body))
    }
    /// [`ObjectStore::get_body`] of many keys, results in order, [`PARALLEL_READS`] at a time.
    async fn get_bodies(&self, keys: &[String]) -> Vec<Result<Option<String>>> {
        read_each(self, keys).await
    }
    /// Create-only write. Returns false if the key already exists.
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool>;
    /// Compare-and-swap. `etag == None` means "only if the key does not exist".
    /// Returns the new etag, or None on a precondition failure.
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>>;
    /// The bytes of an object that need not be text: a pack or a compression dictionary
    /// (shadow_store::pack). Stores that hold only text refuse.
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Err(no_bytes(key))
    }
    /// Create-only write of bytes that need not be text. Returns false if the key already exists.
    async fn put_bytes_if_absent(&self, key: &str, _body: &[u8]) -> Result<bool> {
        Err(no_bytes(key))
    }
    /// Listing is only for tooling and GC. Nothing in the runtime discovers state by listing.
    async fn list(&self, prefix: &str) -> Result<Vec<String>>;
    /// [`ObjectStore::list`] in parts, for what may be too much to hold in memory at once: some of
    /// the keys, and what to ask for the next ones with, if there are more. A part may be empty.
    async fn list_part(&self, prefix: &str, _from: Option<&str>) -> Result<(Vec<String>, Option<String>)> {
        Ok((self.list(prefix).await?, None))
    }
    async fn describe(&self) -> Result<StoreInfo> {
        Ok(StoreInfo::default())
    }
    /// Many create-only writes in one go. Results in order: true if written.
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(items.len());
        for (k, b) in items {
            out.push(self.put_if_absent(k, b).await?);
        }
        Ok(out)
    }
    /// Remove an object (only garbage collection deletes). False if there was nothing to delete.
    async fn delete(&self, _key: &str) -> Result<bool> {
        Err(StoreError::Store("this store does not delete".into()))
    }
    /// Whether this store takes whole packs itself (a Hub that offers pack endpoints): it then
    /// checks each pack, writes it and lists it in its index (shadow_store::packhost). None for
    /// stores that keep plain objects, where a format 2 writer writes packs and the index itself.
    /// Wrappers pass it on.
    async fn pack_support(&self) -> Result<Option<PackSupport>> {
        Ok(None)
    }
    /// Hand a pack to a store whose `pack_support` is Some.
    async fn put_pack(&self, _pack: &[u8]) -> Result<PackAccepted> {
        Err(StoreError::Store("this store does not take packs".into()))
    }
    /// Forget a local copy of an object that failed its hash check, so the next read goes to the
    /// store itself. True if this store keeps such copies (a read again is worth making); stores
    /// that keep none answer false. Wrappers over a caching store pass it on.
    fn evict(&self, _key: &str) -> bool {
        false
    }
    /// Objects just handed to the store another way (inside a pack): a store that keeps local
    /// copies of immutable objects keeps these too, so reading them back costs no round trip.
    /// Wrappers over a caching store pass it on; the rest ignore it.
    async fn remember(&self, _items: &[(String, String)]) {}
}

/// [`ObjectStore::get_bodies`] for a store with no quicker way than to read each key by itself.
pub async fn read_each<S: ObjectStore + ?Sized>(store: &S, keys: &[String]) -> Vec<Result<Option<String>>> {
    // Made up front (a future does nothing until polled): a lazy map here is not `Send` for every
    // lifetime, which `async_trait` needs.
    let mut reads = Vec::with_capacity(keys.len());
    for k in keys {
        reads.push(store.get_body(k));
    }
    futures::stream::iter(reads).buffered(PARALLEL_READS).collect().await
}

/// Everything under a prefix, a part at a time ([`ObjectStore::list_part`]).
pub fn list_parts<'a>(store: &'a dyn ObjectStore, prefix: &'a str) -> impl Stream<Item = Result<Vec<String>>> + Send + 'a {
    futures::stream::try_unfold(Some(None), move |at: Option<Option<String>>| async move {
        let Some(from) = at else { return Ok(None) };
        let (keys, next) = store.list_part(prefix, from.as_deref()).await?;
        Ok(Some((keys, next.map(Some))))
    })
}

fn no_bytes(key: &str) -> StoreError {
    StoreError::Store(format!("{key}: this store holds only text objects"))
}

/// A store in memory, for tests and scratch work.
#[derive(Default)]
pub struct MemoryStore {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ObjectStore for MemoryStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        let m = self.objects.lock().unwrap();
        let Some(b) = m.get(key) else { return Ok(None) };
        let body = String::from_utf8(b.clone()).map_err(|_| StoreError::Store(format!("{key}: not text")))?;
        Ok(Some(StoredObject { etag: etag_of(&body), body }))
    }
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.objects.lock().unwrap().get(key).cloned())
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.put_bytes_if_absent(key, body.as_bytes()).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        let mut m = self.objects.lock().unwrap();
        if m.contains_key(key) {
            return Ok(false);
        }
        m.insert(key.to_string(), body.to_vec());
        Ok(true)
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        let mut m = self.objects.lock().unwrap();
        let cur = m.get(key).map(|b| etag_of(&String::from_utf8_lossy(b)));
        if cur.as_deref() != etag {
            return Ok(None);
        }
        m.insert(key.to_string(), body.as_bytes().to_vec());
        Ok(Some(etag_of(body)))
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let m = self.objects.lock().unwrap();
        let mut keys: Vec<String> = m.keys().filter(|k| k.starts_with(prefix)).cloned().collect();
        keys.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        Ok(keys)
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        Ok(self.objects.lock().unwrap().remove(key).is_some())
    }
}

/// The directory store. Writes and deletes run on the blocking pool, so a server's workers never
/// wait on another writer's lock. A read is one small file read (or, for an object read before,
/// a look at its attributes), quicker than the trip to the blocking pool and back, so it runs
/// where it is asked. A listing runs where it is asked on an evaluation thread (a single-threaded
/// runtime, where a program's `Table.rows` already does work in proportion to the rows), and on
/// the blocking pool elsewhere, where a walk of a large store must not hold up a server worker.
pub struct DirStore(pub FsStore);

/// Is this code on a single-threaded runtime (an evaluation thread), or on none at all?
fn on_own_thread() -> bool {
    tokio::runtime::Handle::try_current().map_or(true, |h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread)
}

impl DirStore {
    pub fn open(root: impl Into<std::path::PathBuf>) -> Result<Self> {
        Ok(DirStore(FsStore::open(root)?))
    }
}

/// A folder object's body, which must be text.
fn read_body(s: &FsStore, key: &str) -> Result<Option<String>> {
    match s.get_bytes(key).map_err(StoreError::from)? {
        Some(b) => String::from_utf8(b).map(Some).map_err(|_| StoreError::Store(format!("{key} is not text"))),
        None => Ok(None),
    }
}

/// `items` in at most `n` runs of nearly equal length, in order.
fn split_even<T>(items: Vec<T>, n: usize) -> Vec<Vec<T>> {
    let per = items.len().div_ceil(n.max(1)).max(1);
    let mut out = Vec::with_capacity(n);
    let mut it = items.into_iter().peekable();
    while it.peek().is_some() {
        out.push(it.by_ref().take(per).collect());
    }
    out
}

/// Percent-encode like JavaScript's encodeURIComponent.
pub fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Run `f`, which computes or blocks, on a thread where that holds up nobody else. The error says
/// that it panicked, and how. WebAssembly has one thread, so there `f` runs right here.
pub async fn off_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> std::result::Result<T, String> {
    #[cfg(not(target_family = "wasm"))]
    return tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string());
    #[cfg(target_family = "wasm")]
    Ok(f())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> Result<T> {
    off_thread(f).await.map_err(StoreError::Store)?.map_err(StoreError::from)
}

#[async_trait]
impl ObjectStore for DirStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.0.get(key).map_err(StoreError::from)
    }
    async fn get_body(&self, key: &str) -> Result<Option<String>> {
        read_body(&self.0, key)
    }
    async fn get_bodies(&self, keys: &[String]) -> Vec<Result<Option<String>>> {
        if keys.len() < FOLDER_BATCH_MIN {
            return keys.iter().map(|k| read_body(&self.0, k)).collect();
        }
        let parts = split_even(keys.to_vec(), FOLDER_THREADS);
        let tasks = parts.into_iter().map(|part| {
            let s = self.0.clone();
            off_thread(move || part.iter().map(|k| read_body(&s, k)).collect::<Vec<_>>())
        });
        let mut out = Vec::with_capacity(keys.len());
        for t in futures::future::join_all(tasks).await {
            match t {
                Ok(rs) => out.extend(rs),
                Err(e) => return keys.iter().map(|_| Err(StoreError::Store(e.clone()))).collect(),
            }
        }
        out
    }
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        if items.len() < FOLDER_BATCH_MIN {
            let (s, items) = (self.0.clone(), items.to_vec());
            return blocking(move || items.iter().map(|(k, b)| s.put_if_absent(k, b)).collect()).await;
        }
        let parts = split_even(items.to_vec(), FOLDER_THREADS);
        let tasks = parts.into_iter().map(|part| {
            let s = self.0.clone();
            blocking(move || part.iter().map(|(k, b)| s.put_if_absent(k, b)).collect::<std::io::Result<Vec<bool>>>())
        });
        let mut out = Vec::with_capacity(items.len());
        for r in futures::future::join_all(tasks).await {
            out.extend(r?);
        }
        Ok(out)
    }
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.0.get_bytes(key).map_err(StoreError::from)
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        let (s, k, b) = (self.0.clone(), key.to_string(), body.to_string());
        blocking(move || s.put_if_absent(&k, &b)).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        let (s, k, b) = (self.0.clone(), key.to_string(), body.to_vec());
        blocking(move || s.put_bytes_if_absent(&k, &b)).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        let (s, k, b, e) = (self.0.clone(), key.to_string(), body.to_string(), etag.map(str::to_string));
        blocking(move || s.put_if_match(&k, &b, e.as_deref())).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        if on_own_thread() {
            return self.0.list(prefix).map_err(StoreError::from);
        }
        let (s, p) = (self.0.clone(), prefix.to_string());
        blocking(move || s.list(&p)).await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        let (s, k) = (self.0.clone(), key.to_string());
        blocking(move || s.delete(&k)).await
    }
}
