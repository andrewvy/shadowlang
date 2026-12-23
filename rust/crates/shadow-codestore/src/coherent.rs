//! The Hub's memory of its bucket.
//!
//! When the Hub is the only thing that writes a bucket, everything it has read
//! or written is still true until it writes again, so it answers reads from
//! memory. "The only thing that writes" is made true by a lease: an object in
//! the bucket (hub/lease) one Hub holds by compare-and-swap and renews every few
//! seconds. Memory is used only while the lease is held, and a Hub without the
//! lease refuses writes, so a standby can't change data behind the holder's memory.
//!
//! Lists are remembered the same way: a folder's keys stay true until a key in it is written or
//! deleted here. A bucket's list is its slowest read (hundreds of milliseconds on Tigris), and
//! every code page lists the store's branches and environments.
//!
//! A Hub has a store for each project. What they remember has one limit for all of them, and what
//! was used last stays.

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use serde_json::json;
use shadow_core::StoredObject;
use shadow_store::PUT_MANY_IN_FLIGHT;
use shadow_store::recent::{Recent, number};
use shadow_store::{ObjectStore, StoreError, StoreInfo};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

type R<T> = std::result::Result<T, StoreError>;

pub const LEASE_KEY: &str = "hub/lease";

#[derive(Clone)]
pub struct CoherentOptions {
    pub lease_ms: i64,
    pub renew_ms: u64,
    /// Who holds the lease, as other machines see it.
    pub id: Option<String>,
    pub log: Option<crate::service::Log>,
    pub now: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
}

impl Default for CoherentOptions {
    fn default() -> Self {
        CoherentOptions { lease_ms: 15_000, renew_ms: 5_000, id: None, log: None, now: None }
    }
}

/// None: known not to exist.
type Known = Option<StoredObject>;

/// What this process remembers of objects, in bytes: all its stores together.
const OBJECTS_BYTES: usize = 32 * 1024 * 1024;
/// The same for lists.
const LISTS_BYTES: usize = 8 * 1024 * 1024;
/// Objects larger than this are not remembered.
const OBJECT_MAX_BYTES: usize = 256 * 1024;
/// Lists longer than this are not remembered.
const LIST_MAX_KEYS: usize = 10_000;
/// About what it takes to remember something, beside its text.
const ENTRY_BYTES: usize = 200;
/// Keys whose writes are counted, before the count starts over.
const VERSIONS: usize = 10_000;

/// By the number of the store, and the key or the folder.
struct Memory {
    objects: Recent<(u64, String), Known>,
    lists: Recent<(u64, String), Arc<Vec<String>>>,
}

static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(|| Mutex::new(Memory { objects: Recent::new(OBJECTS_BYTES), lists: Recent::new(LISTS_BYTES) }));

/// Where a store's own memory stands. Whoever holds this lock may lock MEMORY too, never the other
/// way around.
#[derive(Default)]
struct Mem {
    /// Goes up when a write of a key starts, and again when it ends. What is read in between may be
    /// the value before it: it is remembered only if this is the same after the read.
    version: HashMap<String, u64>,
    /// The same for a write of any key: a list is remembered only if none ran alongside it.
    writes: u64,
    /// Goes up when everything is forgotten.
    epoch: u64,
    /// The lease as it is held: its tag, and until when.
    held: Option<(String, i64)>,
    /// The leases written since the last one known to have landed, and that one: the answer to a
    /// write can get lost, so any of them may be the one in the bucket.
    wrote: Vec<String>,
}

impl Mem {
    fn version(&self, key: &str) -> (u64, u64) {
        (self.epoch, self.version.get(key).copied().unwrap_or(0))
    }

    fn lists(&self) -> (u64, u64) {
        (self.epoch, self.writes)
    }
}

pub struct CoherentStore {
    pub inner: Arc<dyn ObjectStore>,
    pub id: String,
    opts: CoherentOptions,
    /// Tells what it remembers from what other stores do.
    number: u64,
    mem: Mutex<Mem>,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// Nothing can ask for what it remembers any more.
impl Drop for CoherentStore {
    fn drop(&mut self) {
        self.clear();
    }
}

impl CoherentStore {
    pub fn new(inner: Arc<dyn ObjectStore>, opts: CoherentOptions) -> Arc<CoherentStore> {
        let id = opts.id.clone().unwrap_or_else(|| format!("gk_{}", hex::encode(rand::random::<[u8; 6]>())));
        Arc::new(CoherentStore { inner, id, opts, number: number(), mem: Mutex::new(Mem::default()), timer: Mutex::new(None) })
    }

    fn now(&self) -> i64 {
        self.opts.now.as_ref().map(|f| f()).unwrap_or_else(shadow_deploy::util::now_ms)
    }

    fn log(&self, m: &str) {
        if let Some(l) = &self.opts.log {
            l(m);
        }
    }

    /// Is this hub the bucket's only writer right now?
    pub fn leader(&self) -> bool {
        self.leads(&self.mem.lock().unwrap())
    }

    fn leads(&self, m: &Mem) -> bool {
        m.held.as_ref().is_some_and(|(_, until)| *until > self.now())
    }

    /// Try to take or renew the lease. Returns whether it is held.
    pub async fn claim(&self) -> bool {
        match self.try_claim().await {
            Ok(b) => b,
            Err(e) => {
                // The bucket is unreachable: keep memory only while the lease surely still holds.
                let expired = self.mem.lock().unwrap().held.as_ref().is_some_and(|(_, until)| *until <= self.now());
                if expired {
                    self.lose(&format!("could not renew the lease: {e}"));
                }
                self.leader()
            }
        }
    }

    /// Is this the text of a lease that this store wrote itself (see `Mem::wrote`)?
    fn wrote(&self, lease: &str) -> bool {
        self.mem.lock().unwrap().wrote.iter().any(|w| w == lease)
    }

    async fn try_claim(&self) -> R<bool> {
        let cur = self.inner.get(LEASE_KEY).await?;
        let lease = cur.as_ref().and_then(|c| serde_json::from_str::<serde_json::Value>(&c.body).ok());
        let now = self.now();
        let holder = lease.as_ref().and_then(|l| l["holder"].as_str()).map(str::to_string);
        let until = lease.as_ref().and_then(|l| l["until"].as_i64()).unwrap_or(0);
        let mine = holder.as_deref() == Some(self.id.as_str());
        // Someone else's lease is respected until it runs out, plus a margin for clocks that disagree.
        if lease.is_some() && !mine && until + 2_000 > now {
            return Ok(self.lose("another hub holds the lease"));
        }
        let held_etag = self.mem.lock().unwrap().held.as_ref().map(|h| h.0.clone());
        if mine
            && let (Some(h), Some(c)) = (&held_etag, &cur)
            && &c.etag != h
        {
            if !self.wrote(&c.body) {
                return Ok(self.lose("the lease was changed by someone else"));
            }
            self.hold(&c.etag, until);
        }
        let next_until = now + self.opts.lease_ms;
        let body = json!({ "holder": self.id, "until": next_until }).to_string();
        {
            let mut m = self.mem.lock().unwrap();
            if m.held.is_none() {
                m.wrote.clear();
            }
            m.wrote.push(body.clone());
        }
        let tag = match &cur {
            Some(c) => self.inner.put_if_match(LEASE_KEY, &body, Some(&c.etag)).await?,
            None => {
                if self.inner.put_if_absent(LEASE_KEY, &body).await? {
                    self.inner.get(LEASE_KEY).await?.map(|o| o.etag)
                } else {
                    None
                }
            }
        };
        let (tag, until) = match tag {
            Some(tag) => {
                self.mem.lock().unwrap().wrote = vec![body];
                (tag, next_until)
            }
            // The lease is not as it was read, says the bucket. That may be another hub's doing. But
            // when something on the way sends a write twice, the second is refused because of the
            // first, and a bucket with copies in several places may have looked at an old one.
            None => match self.inner.get(LEASE_KEY).await? {
                Some(l) if self.wrote(&l.body) => {
                    self.log("the bucket refused to renew the lease, but nobody else has it");
                    let until = serde_json::from_str::<serde_json::Value>(&l.body).ok().and_then(|l| l["until"].as_i64());
                    (l.etag, until.unwrap_or(0))
                }
                _ => return Ok(self.lose("lost the race for the lease")),
            },
        };
        let was_held = held_etag.is_some();
        if !was_held {
            self.clear(); // whatever was remembered from before may be stale
            self.log(&format!("holding the bucket lease as {}", self.id));
        }
        self.hold(&tag, until);
        Ok(self.leader())
    }

    /// This store has the lease with this tag, until a little before it runs out.
    fn hold(&self, tag: &str, until: i64) {
        self.mem.lock().unwrap().held = Some((tag.to_string(), until - 1_000));
    }

    fn lose(&self, why: &str) -> bool {
        let had = self.mem.lock().unwrap().held.take().is_some();
        if had {
            self.log(&format!("gave up the bucket lease: {why}"));
        }
        self.clear();
        false
    }

    /// Claim the lease and keep renewing it.
    pub async fn start(self: &Arc<Self>) -> bool {
        let ok = self.claim().await;
        let mut t = self.timer.lock().unwrap();
        if t.is_none() {
            let me = Arc::downgrade(self);
            let every = Duration::from_millis(self.opts.renew_ms);
            *t = Some(tokio::spawn(async move {
                let mut tick = tokio::time::interval(every);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    let Some(s) = me.upgrade() else { break };
                    s.claim().await;
                }
            }));
        }
        ok
    }

    /// Stop renewing and give the lease up, so a successor needn't wait for it to run out.
    pub async fn stop(&self) {
        if let Some(t) = self.timer.lock().unwrap().take() {
            t.abort();
        }
        let held = self.mem.lock().unwrap().held.clone();
        self.lose("stopped");
        if let Some((etag, _)) = held {
            let _ = self.inner.put_if_match(LEASE_KEY, &json!({ "holder": self.id, "until": 0 }).to_string(), Some(&etag)).await;
        }
    }

    fn clear(&self) {
        let mut m = self.mem.lock().unwrap();
        m.epoch += 1;
        let mut memory = MEMORY.lock().unwrap();
        memory.objects.retain(|(store, _)| *store != self.number);
        memory.lists.retain(|(store, _)| *store != self.number);
    }

    fn known(&self, key: &str) -> Option<Known> {
        let m = self.mem.lock().unwrap();
        if !self.leads(&m) {
            return None;
        }
        MEMORY.lock().unwrap().objects.get(&(self.number, key.to_string())).cloned()
    }

    fn remember(&self, m: &Mem, key: &str, v: Known) {
        let size = v.as_ref().map_or(0, |o| o.body.len());
        if self.leads(m) && key != LEASE_KEY && size <= OBJECT_MAX_BYTES {
            MEMORY.lock().unwrap().objects.put((self.number, key.to_string()), v, ENTRY_BYTES + key.len() + size);
        }
    }

    fn known_list(&self, prefix: &str) -> Option<Arc<Vec<String>>> {
        let m = self.mem.lock().unwrap();
        if !self.leads(&m) {
            return None;
        }
        MEMORY.lock().unwrap().lists.get(&(self.number, prefix.to_string())).cloned()
    }

    fn remember_list(&self, m: &Mem, prefix: &str, keys: &[String]) {
        // The lease is written around the memory: never remember a list that may hold it.
        let folder = prefix.ends_with('/') && !LEASE_KEY.starts_with(prefix);
        if self.leads(m) && folder && keys.len() <= LIST_MAX_KEYS {
            let size = ENTRY_BYTES + prefix.len() + keys.iter().map(|k| size_of::<String>() + k.len()).sum::<usize>();
            MEMORY.lock().unwrap().lists.put((self.number, prefix.to_string()), Arc::new(keys.to_vec()), size);
        }
    }

    /// A write of `key` starts or ends: from now on it may hold something else, and so may the
    /// lists of the folders that it is in.
    fn touch(&self, m: &mut Mem, key: &str) {
        m.writes += 1;
        *m.version.entry(key.to_string()).or_default() += 1;
        if m.version.len() > VERSIONS {
            m.version.clear();
            m.epoch += 1;
        }
        let mut memory = MEMORY.lock().unwrap();
        memory.objects.remove(&(self.number, key.to_string()));
        for (slash, _) in key.match_indices('/') {
            memory.lists.remove(&(self.number, key[..=slash].to_string()));
        }
    }

    fn writing<'a>(&'a self, key: &'a str) -> Writing<'a> {
        let mut m = self.mem.lock().unwrap();
        self.touch(&mut m, key);
        Writing { store: self, key, version: m.version(key), landed: None }
    }

    /// Compare-and-swap in the bucket, and remember what is there now.
    async fn swap(&self, key: &str, body: &str, etag: Option<&str>) -> R<Option<String>> {
        let mut writing = self.writing(key);
        let tag = self.inner.put_if_match(key, body, etag).await?;
        writing.landed = tag.clone().map(|etag| Some(StoredObject { body: body.into(), etag }));
        Ok(tag)
    }

    /// Writes are refused while another hub may hold the lease.
    fn may_write(&self, key: &str) -> R<()> {
        if key == LEASE_KEY {
            return Err(StoreError::Guard("the lease is the hub's own".into()));
        }
        if !self.leader() {
            return Err(StoreError::Store(UNAVAILABLE.into()));
        }
        Ok(())
    }
}

/// A write of `key` on its way to the bucket. It may land without a word: its answer gets lost, or
/// the request it is for is cut off. So nothing is known of the key until the write has ended, and
/// after it only if the bucket said what it holds now, and nobody else wrote it meanwhile.
struct Writing<'a> {
    store: &'a CoherentStore,
    key: &'a str,
    version: (u64, u64),
    landed: Option<Known>,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let mut m = self.store.mem.lock().unwrap();
        let alone = m.version(self.key) == self.version;
        self.store.touch(&mut m, self.key);
        if alone && let Some(v) = self.landed.take() {
            self.store.remember(&m, self.key, v);
        }
    }
}

/// The message a standby Hub answers writes with (HTTP 503).
pub const UNAVAILABLE: &str = "this hub is standing by: another one holds the bucket lease. Try again in a few seconds";

#[async_trait]
impl ObjectStore for CoherentStore {
    async fn get(&self, key: &str) -> R<Option<StoredObject>> {
        if let Some(k) = self.known(key) {
            return Ok(k);
        }
        let before = self.mem.lock().unwrap().version(key);
        let o = self.inner.get(key).await?;
        let m = self.mem.lock().unwrap();
        if m.version(key) == before {
            self.remember(&m, key, o.clone());
        }
        Ok(o)
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> R<bool> {
        self.may_write(key)?;
        if let Some(Some(_)) = self.known(key) {
            return Ok(false); // known to exist
        }
        // A compare-and-swap against "nothing there" is a create-only write that also gives the new tag.
        Ok(self.swap(key, body, None).await?.is_some())
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> R<Option<String>> {
        self.may_write(key)?;
        if let Some(k) = self.known(key)
            && k.as_ref().map(|o| o.etag.as_str()) != etag
        {
            return Ok(None); // memory is the truth while the lease holds
        }
        self.swap(key, body, etag).await
    }
    async fn put_many(&self, items: &[(String, String)]) -> R<Vec<bool>> {
        let writes: Vec<_> = items.iter().map(|(key, body)| self.put_if_absent(key, body)).collect();
        futures::stream::iter(writes).buffered(PUT_MANY_IN_FLIGHT).try_collect().await
    }
    // Bytes (packs, dictionaries) are named by their content and never change: nothing to remember.
    async fn get_bytes(&self, key: &str) -> R<Option<Vec<u8>>> {
        self.inner.get_bytes(key).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> R<bool> {
        self.may_write(key)?;
        let _writing = self.writing(key);
        self.inner.put_bytes_if_absent(key, body).await
    }
    async fn list(&self, prefix: &str) -> R<Vec<String>> {
        if let Some(keys) = self.known_list(prefix) {
            return Ok(keys.as_ref().clone());
        }
        let before = self.mem.lock().unwrap().lists();
        let keys = self.inner.list(prefix).await?;
        let m = self.mem.lock().unwrap();
        if m.lists() == before {
            self.remember_list(&m, prefix, &keys);
        }
        Ok(keys)
    }
    async fn list_part(&self, prefix: &str, from: Option<&str>) -> R<(Vec<String>, Option<String>)> {
        self.inner.list_part(prefix, from).await
    }
    async fn delete(&self, key: &str) -> R<bool> {
        self.may_write(key)?;
        let mut writing = self.writing(key);
        let ok = self.inner.delete(key).await?;
        writing.landed = Some(None);
        Ok(ok)
    }
    async fn describe(&self) -> R<StoreInfo> {
        self.inner.describe().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_store::MemoryStore;

    /// How many objects and lists of a store are in memory.
    fn remembered(store: u64) -> (usize, usize) {
        let counted = std::cell::Cell::new(0);
        let count = |(s, _): &(u64, String)| {
            counted.set(counted.get() + usize::from(*s == store));
            true
        };
        let mut memory = MEMORY.lock().unwrap();
        memory.objects.retain(count);
        let objects = counted.replace(0);
        memory.lists.retain(count);
        (objects, counted.get())
    }

    #[tokio::test]
    async fn what_a_store_remembers_goes_with_its_lease_and_with_the_store() {
        let bucket = Arc::new(MemoryStore::new());
        let (a, b) =
            (CoherentStore::new(bucket.clone(), CoherentOptions::default()), CoherentStore::new(Arc::new(MemoryStore::new()), CoherentOptions::default()));
        for s in [&a, &b] {
            assert!(s.start().await);
            assert!(s.put_if_absent("refs/ns/main", "1").await.unwrap());
            assert_eq!(s.get("refs/ns/none").await.unwrap(), None);
            for prefix in ["refs/", "refs/ns/", "refs/n", ""] {
                assert_eq!(s.list(prefix).await.unwrap().len(), if prefix.is_empty() { 2 } else { 1 });
            }
            assert_eq!(remembered(s.number), (2, 2), "folders only, and none that has the lease in it");
        }
        // A large object is not remembered, and its folder's list has changed.
        assert!(a.put_if_absent("refs/large", &"x".repeat(OBJECT_MAX_BYTES + 1)).await.unwrap());
        assert_eq!(remembered(a.number), (2, 1));
        a.stop().await;
        assert_eq!(remembered(a.number), (0, 0));
        assert_eq!(remembered(b.number), (2, 2));
        let was = b.number;
        drop(b);
        assert_eq!(remembered(was), (0, 0));
    }
}
