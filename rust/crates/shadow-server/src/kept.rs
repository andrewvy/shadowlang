//! Pull and keep (design doc, "Taking the Hub off apps' runtime path"): a served app
//! talks to two stores. The Hub (SHADOW_STORE) holds code, versions and trust; the
//! app's own store (SHADOW_DATA) holds its data and a kept copy of everything it
//! needs to start: the signed environment record, the trust log, the code of the
//! version it serves, and the sealed secrets its record names. When the Hub cannot be reached the app keeps serving, and
//! a restarted or new machine starts from the kept copy.
//!
//! Keep only (`shadow serve --keep`): just the kept copy goes to the app's own store. Its data
//! is on the server's machine then ([`crate::Apart`]), and not asked for here.
//!
//! While the Hub is down, it is asked again at most once a second: other calls use the kept
//! copy at once instead of each waiting for the Hub to fail (a start with the Hub down took
//! one wait per read).
//!
//! Nothing kept is trusted because it was kept: every read of a record goes through
//! the same verification as a read from the Hub (Hub signature, trust root,
//! approvals), and code is checked against its hash when it loads.

use async_trait::async_trait;
use serde_json::Value;
use shadow_core::StoredObject;
use shadow_store::{ObjectStore, Result, StoreError, StoreInfo, read_each};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Keys that belong to the app, never to the Hub.
fn is_data(key: &str) -> bool {
    key.starts_with("data/") || key.starts_with("outbox/")
}

// Sealed secrets (`secrets/<env>/<digest>`) are named by their digest: keeping them means a
// server that restarts while the Hub is down still opens its secrets.
const IMMUTABLE: [&str; 9] = ["defs/", "ns/", "bundles/", "trust/", "keys/", "releases/", "secrets/", "assets/", "cache/outputs/"];

/// Content-addressed or append-only objects: safe to keep and to read from the kept copy first.
fn is_immutable(key: &str) -> bool {
    immutable_prefix(key).is_some()
}

fn immutable_prefix(key: &str) -> Option<&'static str> {
    IMMUTABLE.iter().copied().find(|p| key.starts_with(p))
}

const KEPT_HUB_KEY: &str = "kept/hub-key";

pub fn kept_record_key(env: &str) -> String {
    format!("kept/refs/env/{env}")
}

pub struct KeptStore {
    pub hub: Arc<dyn ObjectStore>,
    /// The app's own store: the kept copy, and (unless keep only) its data.
    pub data: Arc<dyn ObjectStore>,
    /// The app's data (data/, outbox/) lives in `data`; false: it stays where the code is.
    own_data: bool,
    /// When the Hub last failed to answer, in ms since the epoch; 0 while it answers.
    down_since: AtomicI64,
    /// While the Hub is down: when it was last asked, in ms since the epoch.
    tried: AtomicI64,
    /// How long to wait for the Hub before using the kept copy.
    wait: Duration,
    /// While the Hub is down, how often to ask it again.
    retry: Duration,
    /// The code store is on this machine (a workspace on disk), so immutable objects are read
    /// from it first and only kept when the kept copy lacks them (see `near`).
    near: bool,
    /// Per immutable prefix, the keys the kept copy holds: listed once, then added to as we keep.
    kept: tokio::sync::Mutex<HashMap<&'static str, Arc<Mutex<HashSet<String>>>>>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl KeptStore {
    /// The app's data and the kept copy in `data` (`shadow serve --data`).
    pub fn new(hub: Arc<dyn ObjectStore>, data: Arc<dyn ObjectStore>) -> KeptStore {
        KeptStore {
            hub,
            data,
            own_data: true,
            down_since: AtomicI64::new(0),
            tried: AtomicI64::new(0),
            wait: Duration::from_secs(5),
            retry: Duration::from_secs(1),
            near: false,
            kept: Default::default(),
        }
    }

    /// Only the kept copy in `keep`; the app's data stays where the code is.
    pub fn keep_only(hub: Arc<dyn ObjectStore>, keep: Arc<dyn ObjectStore>) -> KeptStore {
        KeptStore { own_data: false, ..KeptStore::new(hub, keep) }
    }

    /// The code store is near (a workspace on this machine's disk), the kept copy far (a bucket):
    /// read immutable objects from the code store first. They are content-addressed (or
    /// append-only) and checked when they load, so a copy from either store is as good; this
    /// only saves the kept copy's round trips. Each one read is still kept, as before, unless
    /// the kept copy already holds it (one listing per prefix finds out which it holds).
    pub fn near(mut self, near: bool) -> KeptStore {
        self.near = near;
        self
    }

    /// The keys the kept copy holds under this immutable prefix.
    async fn kept_keys(&self, prefix: &'static str) -> Arc<Mutex<HashSet<String>>> {
        let mut m = self.kept.lock().await;
        if let Some(s) = m.get(prefix) {
            return s.clone();
        }
        // A failed listing only means more create-only writes (each one a no-op if it is there).
        let keys: HashSet<String> = self.data.list(prefix).await.unwrap_or_default().into_iter().collect();
        let s = Arc::new(Mutex::new(keys));
        m.insert(prefix, s.clone());
        s
    }

    /// Keep an immutable object read from the code store, unless the kept copy holds it.
    async fn keep_missing(&self, prefix: &'static str, key: &str, body: &str) {
        let kept = self.kept_keys(prefix).await;
        if kept.lock().unwrap().contains(key) {
            return;
        }
        self.keep(key, body).await;
        kept.lock().unwrap().insert(key.to_string());
    }

    pub fn with_wait(mut self, wait: Duration) -> KeptStore {
        self.wait = wait;
        self
    }

    /// While the Hub is down, ask it again at most this often (default 1 s).
    pub fn with_retry(mut self, retry: Duration) -> KeptStore {
        self.retry = retry;
        self
    }

    /// Whether the app's data lives in its own store (false: where the code is).
    pub fn owns_data(&self) -> bool {
        self.own_data
    }

    /// A key read and written in the app's own store, never the Hub.
    fn mine(&self, key: &str) -> bool {
        self.own_data && is_data(key)
    }

    /// Since when the Hub has not answered (ms since the epoch), if it is down.
    pub fn hub_down_since(&self) -> Option<i64> {
        match self.down_since.load(Ordering::Relaxed) {
            0 => None,
            t => Some(t),
        }
    }

    fn hub_ok(&self) {
        self.down_since.store(0, Ordering::Relaxed);
    }

    fn hub_failed(&self) {
        let now = now_ms();
        if self.down_since.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            self.tried.store(now, Ordering::Relaxed);
        }
    }

    async fn via_hub<T>(&self, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        // Down: one call a second finds out whether it is back; the others don't wait for it.
        if let Some(since) = self.hub_down_since() {
            let (now, last) = (now_ms(), self.tried.load(Ordering::Relaxed));
            if now - last < self.retry.as_millis() as i64 || self.tried.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
                return Err(StoreError::Store(format!("the Hub has not answered since {}", shadow_deploy::util::iso(since))));
            }
        }
        match tokio::time::timeout(self.wait, f).await {
            Ok(Ok(v)) => {
                self.hub_ok();
                Ok(v)
            }
            Ok(Err(e @ (StoreError::Auth(_) | StoreError::Guard(_)))) => {
                // The Hub answered: it is up, and it said no.
                self.hub_ok();
                Err(e)
            }
            Ok(Err(e)) => {
                self.hub_failed();
                Err(e)
            }
            Err(_) => {
                self.hub_failed();
                Err(StoreError::Store(format!("the Hub did not answer within {} s", self.wait.as_secs())))
            }
        }
    }

    /// Keep a verified environment record, unless the kept one is as new or newer.
    pub async fn keep_record(&self, env: &str, body: &str) -> Result<()> {
        let seq = |b: &str| serde_json::from_str::<Value>(b).ok().and_then(|v| v.get("seq").and_then(Value::as_i64));
        let Some(new_seq) = seq(body) else { return Ok(()) };
        let key = kept_record_key(env);
        for _ in 0..5 {
            let cur = self.data.get(&key).await?;
            if let Some(c) = &cur
                && (c.body == body || seq(&c.body).is_some_and(|s| s >= new_seq))
            {
                return Ok(());
            }
            if self.data.put_if_match(&key, body, cur.as_ref().map(|c| c.etag.as_str())).await?.is_some() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Copy an object into the kept store. A kept object never changes, but an empty one is none.
    async fn keep(&self, key: &str, body: &str) {
        if let Ok(false) = self.data.put_if_absent(key, body).await
            && let Ok(Some(o)) = self.data.get(key).await
            && o.body.is_empty()
        {
            let _ = self.data.put_if_match(key, body, Some(&o.etag)).await;
        }
    }
}

#[async_trait]
impl ObjectStore for KeptStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        if self.mine(key) {
            return self.data.get(key).await;
        }
        if let Some(prefix) = immutable_prefix(key).filter(|_| self.near) {
            if let Ok(Some(o)) = self.hub.get(key).await {
                self.keep_missing(prefix, key, &o.body).await;
                return Ok(Some(o));
            }
            // Not in the code store (or it failed): the kept copy may still have it.
            return self.data.get(key).await;
        }
        if is_immutable(key) {
            // The kept copy first; if the app's store can't be read, the Hub still can. An empty
            // copy is what older builds kept of an answer that broke off.
            if let Ok(Some(o)) = self.data.get(key).await
                && !o.body.is_empty()
            {
                return Ok(Some(o));
            }
            let got = match self.via_hub(self.hub.get(key)).await {
                Ok(g) => g,
                // Looking for trust entries past the kept ones: none we can see until the Hub is back.
                Err(StoreError::Store(_)) if key.starts_with("trust/") => return Ok(None),
                Err(e) => return Err(e),
            };
            if let Some(o) = &got {
                self.keep(key, &o.body).await;
            }
            return Ok(got);
        }
        match self.via_hub(self.hub.get(key)).await {
            Ok(o) => Ok(o),
            Err(e @ (StoreError::Auth(_) | StoreError::Guard(_))) => Err(e),
            Err(e) => match key.strip_prefix("refs/env/") {
                // The Hub is unreachable: serve from the record kept when it last answered.
                Some(env) => match self.data.get(&kept_record_key(env)).await? {
                    Some(o) => Ok(Some(o)),
                    None => Err(e),
                },
                None => Err(e),
            },
        }
    }

    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        if self.mine(key) { self.data.put_if_absent(key, body).await } else { self.hub.put_if_absent(key, body).await }
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        if self.mine(key) { self.data.get_bytes(key).await } else { self.via_hub(self.hub.get_bytes(key)).await }
    }

    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        if self.mine(key) { self.data.put_bytes_if_absent(key, body).await } else { self.hub.put_bytes_if_absent(key, body).await }
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        if self.mine(key) { self.data.put_if_match(key, body, etag).await } else { self.hub.put_if_match(key, body, etag).await }
    }

    async fn get_body(&self, key: &str) -> Result<Option<String>> {
        if self.mine(key) { self.data.get_body(key).await } else { Ok(self.get(key).await?.map(|o| o.body)) }
    }

    async fn get_bodies(&self, keys: &[String]) -> Vec<Result<Option<String>>> {
        if keys.iter().all(|k| self.mine(k)) { self.data.get_bodies(keys).await } else { read_each(self, keys).await }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        if self.mine(prefix) { self.data.list(prefix).await } else { self.via_hub(self.hub.list(prefix)).await }
    }

    async fn list_part(&self, prefix: &str, from: Option<&str>) -> Result<(Vec<String>, Option<String>)> {
        if self.mine(prefix) { self.data.list_part(prefix, from).await } else { Ok((self.list(prefix).await?, None)) }
    }

    async fn describe(&self) -> Result<StoreInfo> {
        match self.via_hub(self.hub.describe()).await {
            Ok(info) => {
                if let Some(k) = &info.hub_key {
                    let cur = self.data.get(KEPT_HUB_KEY).await.ok().flatten();
                    if cur.as_ref().is_none_or(|c| c.body != *k) {
                        let _ = self.data.put_if_match(KEPT_HUB_KEY, k, cur.as_ref().map(|c| c.etag.as_str())).await;
                    }
                }
                Ok(info)
            }
            Err(e) => {
                // The Hub key it reported when it last answered.
                let kept = self.data.get(KEPT_HUB_KEY).await?.ok_or(e)?;
                Ok(StoreInfo { guarded: true, trust_root: None, url: None, hub_key: Some(kept.body), next_hub_key: None })
            }
        }
    }

    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        let (data, hub): (Vec<_>, Vec<_>) = items.iter().enumerate().partition(|(_, (k, _))| self.mine(k));
        let mut out = vec![false; items.len()];
        if !data.is_empty() {
            let d: Vec<(String, String)> = data.iter().map(|(_, kv)| (*kv).clone()).collect();
            for ((i, _), w) in data.iter().zip(self.data.put_many(&d).await?) {
                out[*i] = w;
            }
        }
        if !hub.is_empty() {
            let h: Vec<(String, String)> = hub.iter().map(|(_, kv)| (*kv).clone()).collect();
            for ((i, _), w) in hub.iter().zip(self.hub.put_many(&h).await?) {
                out[*i] = w;
            }
        }
        Ok(out)
    }

    async fn delete(&self, key: &str) -> Result<bool> {
        if self.mine(key) { self.data.delete(key).await } else { self.hub.delete(key).await }
    }

    /// The Hub side may read through a local cache (shadow_store::cache): let it drop a bad copy.
    fn evict(&self, key: &str) -> bool {
        !self.mine(key) && self.hub.evict(key)
    }
}
