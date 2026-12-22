//! The Hub's memory of its bucket.
//!
//! When the Hub is the only thing that writes a bucket, everything it has read
//! or written is still true until it writes again, so it answers reads from
//! memory. "The only thing that writes" is made true by a lease: an object in
//! the bucket (hub/lease) one Hub holds by compare-and-swap and renews every few
//! seconds. Memory is used only while the lease is held, and a Hub without the
//! lease refuses writes, so a standby can't change data behind the holder's memory.
//!
//! Lists are remembered the same way: a prefix's keys stay true until a key under it is
//! written or deleted here. A bucket's list is its slowest read (hundreds of milliseconds on
//! Tigris), and every code page lists the store's branches and environments.

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use indexmap::IndexMap;
use serde_json::json;
use shadow_core::StoredObject;
use shadow_store::bucket::PUT_MANY_IN_FLIGHT;
use shadow_store::{ObjectStore, StoreError, StoreInfo};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type R<T> = std::result::Result<T, StoreError>;

pub const LEASE_KEY: &str = "hub/lease";

#[derive(Clone)]
pub struct CoherentOptions {
    pub lease_ms: i64,
    pub renew_ms: u64,
    pub max_entries: usize,
    pub max_bytes: usize,
    /// Who holds the lease, as other machines see it.
    pub id: Option<String>,
    pub log: Option<crate::service::Log>,
    pub now: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
}

impl Default for CoherentOptions {
    fn default() -> Self {
        CoherentOptions { lease_ms: 15_000, renew_ms: 5_000, max_entries: 50_000, max_bytes: 64 * 1024 * 1024, id: None, log: None, now: None }
    }
}

/// None: known not to exist.
type Known = Option<StoredObject>;

/// Lists longer than this are not remembered.
const LIST_MAX_KEYS: usize = 10_000;
/// Remembered lists, at most this many bytes of keys in all (the least recently used go first).
const LISTS_MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Mem {
    /// Oldest first; a hit moves an entry to the end.
    map: IndexMap<String, Known>,
    bytes: usize,
    /// Bumped by every write of a key, so a read that started before it doesn't put an old value back.
    version: HashMap<String, u64>,
    epoch: u64,
    /// The lease as it is held: its tag, and until when.
    held: Option<(String, i64)>,
    /// The leases written since the last one known to have landed, and that one: the answer to a
    /// write can get lost, so any of them may be the one in the bucket.
    wrote: Vec<String>,
    /// Lists by prefix, oldest use first, and the bytes of their keys.
    lists: IndexMap<String, Arc<Vec<String>>>,
    list_bytes: usize,
    /// Bumped by every write (before and after it reaches the bucket), so a list that ran
    /// alongside a write isn't remembered.
    writes: u64,
}

impl Mem {
    /// Forget every list a write of `key` changes.
    fn wrote(&mut self, key: &str) {
        self.writes += 1;
        let mut freed = 0;
        self.lists.retain(|prefix, keys| {
            let keep = !key.starts_with(prefix.as_str());
            if !keep {
                freed += list_size(prefix, keys);
            }
            keep
        });
        self.list_bytes -= freed;
    }
}

fn list_size(prefix: &str, keys: &[String]) -> usize {
    prefix.len() + keys.iter().map(|k| k.len() + 16).sum::<usize>()
}

pub struct CoherentStore {
    pub inner: Arc<dyn ObjectStore>,
    pub id: String,
    opts: CoherentOptions,
    mem: Mutex<Mem>,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl CoherentStore {
    pub fn new(inner: Arc<dyn ObjectStore>, opts: CoherentOptions) -> Arc<CoherentStore> {
        let id = opts.id.clone().unwrap_or_else(|| format!("gk_{}", hex::encode(rand::random::<[u8; 6]>())));
        Arc::new(CoherentStore { inner, id, opts, mem: Mutex::new(Mem::default()), timer: Mutex::new(None) })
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
        let now = self.now();
        self.mem.lock().unwrap().held.as_ref().is_some_and(|(_, until)| *until > now)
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
        m.map.clear();
        m.bytes = 0;
        m.lists.clear();
        m.list_bytes = 0;
        m.epoch += 1;
    }

    /// Before a write of `key`: reads that ran alongside it aren't remembered.
    fn bump(&self, key: &str) {
        let mut m = self.mem.lock().unwrap();
        m.wrote(key);
        *m.version.entry(key.to_string()).or_default() += 1;
        if m.version.len() > 4 * self.opts.max_entries {
            m.version.clear();
            m.map.clear();
            m.bytes = 0;
            m.epoch += 1;
        }
    }

    fn remember(&self, key: &str, v: Known) {
        if !self.leader() || key == LEASE_KEY {
            return;
        }
        let size = v.as_ref().map(|o| o.body.len()).unwrap_or(0);
        let mut m = self.mem.lock().unwrap();
        if let Some(old) = m.map.shift_remove(key) {
            m.bytes -= old.map(|o| o.body.len()).unwrap_or(0);
        }
        if size > 256 * 1024 {
            return;
        }
        m.map.insert(key.to_string(), v);
        m.bytes += size;
        while m.map.len() > self.opts.max_entries || m.bytes > self.opts.max_bytes {
            let Some((_, old)) = m.map.shift_remove_index(0) else { break };
            m.bytes -= old.map(|o| o.body.len()).unwrap_or(0);
        }
    }

    fn forget(&self, key: &str) {
        let mut m = self.mem.lock().unwrap();
        if let Some(old) = m.map.shift_remove(key) {
            m.bytes -= old.map(|o| o.body.len()).unwrap_or(0);
        }
    }

    /// Start a write of `key`.
    fn writing<'a>(&'a self, key: &'a str) -> Writing<'a> {
        self.bump(key);
        self.forget(key);
        Writing { store: self, key }
    }

    /// Compare-and-swap in the bucket, and remember what is there now.
    async fn swap(&self, key: &str, body: &str, etag: Option<&str>) -> R<Option<String>> {
        let writing = self.writing(key);
        let tag = self.inner.put_if_match(key, body, etag).await;
        drop(writing);
        let tag = tag?;
        if let Some(t) = &tag {
            self.remember(key, Some(StoredObject { body: body.into(), etag: t.clone() }));
        }
        Ok(tag)
    }

    fn known_list(&self, prefix: &str) -> Option<Arc<Vec<String>>> {
        if !self.leader() {
            return None;
        }
        let mut m = self.mem.lock().unwrap();
        let v = m.lists.shift_remove(prefix)?;
        m.lists.insert(prefix.to_string(), v.clone());
        Some(v)
    }

    fn remember_list(&self, prefix: &str, keys: Arc<Vec<String>>) {
        // The lease is written around the memory: never remember a list that may hold it.
        if !self.leader() || LEASE_KEY.starts_with(prefix) || keys.len() > LIST_MAX_KEYS {
            return;
        }
        let size = list_size(prefix, &keys);
        let mut m = self.mem.lock().unwrap();
        if let Some(old) = m.lists.shift_remove(prefix) {
            m.list_bytes -= list_size(prefix, &old);
        }
        m.lists.insert(prefix.to_string(), keys);
        m.list_bytes += size;
        while m.list_bytes > LISTS_MAX_BYTES {
            let Some((p, old)) = m.lists.shift_remove_index(0) else { break };
            m.list_bytes -= list_size(&p, &old);
        }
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

    fn known(&self, key: &str) -> Option<Known> {
        if !self.leader() {
            return None;
        }
        let mut m = self.mem.lock().unwrap();
        let v = m.map.shift_remove(key)?;
        m.map.insert(key.to_string(), v.clone());
        Some(v)
    }
}

/// A write of `key` on its way to the bucket. It may land without a word: its answer gets lost, or
/// the request it is for is cut off. So what was remembered of the key goes when the write starts.
/// Reads and lists that ran alongside it, which may have seen the bucket as it was before, are not
/// remembered.
struct Writing<'a> {
    store: &'a CoherentStore,
    key: &'a str,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        self.store.bump(self.key);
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
        let (v, e) = {
            let m = self.mem.lock().unwrap();
            (m.version.get(key).copied().unwrap_or(0), m.epoch)
        };
        let o = self.inner.get(key).await?;
        let same = {
            let m = self.mem.lock().unwrap();
            m.epoch == e && m.version.get(key).copied().unwrap_or(0) == v
        };
        if same {
            self.remember(key, o.clone());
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
        let (w, e) = {
            let m = self.mem.lock().unwrap();
            (m.writes, m.epoch)
        };
        let keys = self.inner.list(prefix).await?;
        let same = {
            let m = self.mem.lock().unwrap();
            m.writes == w && m.epoch == e
        };
        if same {
            self.remember_list(prefix, Arc::new(keys.clone()));
        }
        Ok(keys)
    }
    async fn delete(&self, key: &str) -> R<bool> {
        self.may_write(key)?;
        let writing = self.writing(key);
        let ok = self.inner.delete(key).await;
        drop(writing);
        let ok = ok?;
        self.remember(key, None);
        Ok(ok)
    }
    async fn describe(&self) -> R<StoreInfo> {
        self.inner.describe().await
    }
}
