//! The Hub's memory of its bucket.
//!
//! When the Hub is the only thing that writes a bucket, everything it has read
//! or written is still true until it writes again, so it answers reads from
//! memory. "The only thing that writes" is made true by a lease: an object in
//! the bucket (hub/lease) one Hub holds by compare-and-swap and renews every few
//! seconds. Memory is used only while the lease is held, and a Hub without the
//! lease refuses writes, so a standby can't change data behind the holder's memory.

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::json;
use shadow_core::StoredObject;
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

#[derive(Default)]
struct Mem {
    /// Oldest first; a hit moves an entry to the end.
    map: IndexMap<String, Known>,
    bytes: usize,
    /// Bumped by every write of a key, so a read that started before it doesn't put an old value back.
    version: HashMap<String, u64>,
    epoch: u64,
    held: Option<(String, i64)>,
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
            return Ok(self.lose("the lease was changed by someone else"));
        }
        let next_until = now + self.opts.lease_ms;
        let body = json!({ "holder": self.id, "until": next_until }).to_string();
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
        let Some(tag) = tag else { return Ok(self.lose("lost the race for the lease")) };
        let was_held = held_etag.is_some();
        if !was_held {
            self.clear(); // whatever was remembered from before may be stale
            self.log(&format!("holding the bucket lease as {}", self.id));
        }
        self.mem.lock().unwrap().held = Some((tag, next_until - 1_000));
        Ok(true)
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
        m.epoch += 1;
    }

    fn bump(&self, key: &str) {
        let mut m = self.mem.lock().unwrap();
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
        self.bump(key);
        // A compare-and-swap against "nothing there" is a create-only write that also gives the new tag.
        let tag = self.inner.put_if_match(key, body, None).await?;
        match &tag {
            Some(t) => self.remember(key, Some(StoredObject { body: body.into(), etag: t.clone() })),
            None => self.forget(key),
        }
        Ok(tag.is_some())
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> R<Option<String>> {
        self.may_write(key)?;
        if let Some(k) = self.known(key)
            && k.as_ref().map(|o| o.etag.as_str()) != etag
        {
            return Ok(None); // memory is the truth while the lease holds
        }
        self.bump(key);
        let tag = self.inner.put_if_match(key, body, etag).await?;
        match &tag {
            Some(t) => self.remember(key, Some(StoredObject { body: body.into(), etag: t.clone() })),
            None => self.forget(key),
        }
        Ok(tag)
    }
    // Bytes (packs, dictionaries) are named by their content and never change: nothing to remember.
    async fn get_bytes(&self, key: &str) -> R<Option<Vec<u8>>> {
        self.inner.get_bytes(key).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> R<bool> {
        self.may_write(key)?;
        self.bump(key);
        let ok = self.inner.put_bytes_if_absent(key, body).await?;
        self.forget(key);
        Ok(ok)
    }
    async fn list(&self, prefix: &str) -> R<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> R<bool> {
        self.may_write(key)?;
        self.bump(key);
        let ok = self.inner.delete(key).await?;
        self.remember(key, None);
        Ok(ok)
    }
    async fn describe(&self) -> R<StoreInfo> {
        self.inner.describe().await
    }
}
