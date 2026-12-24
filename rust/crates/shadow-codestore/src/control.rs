//! Shadow Hub's control state: projects, plans,
//! operators, tokens, accounts, organizations, sessions, sign-in challenges,
//! usage, and each project's own small files.
//!
//! On one machine it lives in the Hub's directory (<dir>/control). With many
//! machines it lives in the shared bucket under c/. Every object is JSON, written
//! by compare-and-swap. Secrets are sealed with AES-256-GCM under the Hub's master
//! key, bound to their key: base64(iv(12) | tag(16) | ciphertext), additional data
//! "shadowlang-control\n<key>".
//!
//! Reads go through a small cache. Every write that could make a cached answer
//! wrong bumps an epoch object; each machine checks the epoch every poll_ms and
//! drops its cache when it moves.

use crate::prefixed::PrefixedStore;
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use indexmap::IndexMap;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use shadow_core::error::ShadowError;
use shadow_core::log::Log;
use shadow_deploy::util::{b64, b64_decode_lenient, now_ms};
use shadow_store::{DirStore, ObjectStore, StoreError};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub type R<T> = Result<T, Box<ShadowError>>;
pub type MasterKeyFn = Arc<dyn Fn() -> R<Vec<u8>> + Send + Sync>;

pub(crate) fn err(code: &str, m: impl Into<String>) -> Box<ShadowError> {
    Box::new(ShadowError::simple(code, m))
}

/// A store's error as a ShadowError, with the codes stores have always used.
pub(crate) fn store_err(e: StoreError) -> Box<ShadowError> {
    match e {
        StoreError::Guard(m) => err("guard", m),
        StoreError::Auth(m) => err("auth", m),
        StoreError::Config(m) => err("config", m),
        StoreError::Store(m) => err("store", m),
    }
}

fn json_err(e: serde_json::Error) -> Box<ShadowError> {
    err("internal", format!("control state: {e}"))
}

#[derive(Clone, Default)]
pub struct ControlOptions {
    /// The key that seals secrets. Needed only by calls that seal or open one.
    pub master_key: Option<MasterKeyFn>,
    /// How often to check whether another machine changed something (default 1000 ms).
    pub poll_ms: Option<u64>,
    pub log: Option<Log>,
}

/// None: known not to exist.
type Cached = Option<(Value, String)>;

/// What was read, and how often something may have changed since the start.
#[derive(Default)]
struct Cache {
    values: IndexMap<String, Cached>,
    changes: u64,
}

impl Cache {
    /// Remembers what the store holds, as somebody learned it who went there when there were
    /// `changes`. By now it may hold something else, if there are more. Then it is asked again.
    fn remember(&mut self, key: &str, c: Cached, changes: u64) {
        if self.changes != changes {
            self.values.shift_remove(key);
            return;
        }
        // A Map keeps the first insertion's place; set() on an existing key doesn't move it.
        self.values.insert(key.to_string(), c);
        if self.values.len() > CACHE_MAX {
            self.values.shift_remove_index(0);
        }
    }

    fn clear(&mut self) {
        self.values.clear();
        self.changes += 1;
    }
}

const EPOCH: &str = "epoch";
const MASTER_CHECK: &str = "master-check";
const CACHE_MAX: usize = 20_000;

pub struct Control {
    pub store: Arc<dyn ObjectStore>,
    /// Whether other machines may share this state (it is in a bucket).
    pub shared: bool,
    master_key: Mutex<Option<MasterKeyFn>>,
    poll_ms: u64,
    log: Option<Log>,
    cache: Mutex<Cache>,
    epoch: Mutex<Option<String>>,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for Control {
    fn drop(&mut self) {
        if let Some(t) = self.timer.lock().unwrap().take() {
            t.abort();
        }
    }
}

impl Control {
    pub fn new(store: Arc<dyn ObjectStore>, shared: bool, opts: ControlOptions) -> Arc<Control> {
        Arc::new(Control {
            store,
            shared,
            master_key: Mutex::new(opts.master_key),
            poll_ms: opts.poll_ms.unwrap_or(1000).max(1),
            log: opts.log,
            cache: Mutex::default(),
            epoch: Mutex::new(None),
            timer: Mutex::new(None),
        })
    }

    /// The control state of a Hub: in the shared bucket when there is one (under c/), else in <dir>/control.
    pub fn open(dir: &Path, objects: Option<Arc<dyn ObjectStore>>, opts: ControlOptions) -> R<Arc<Control>> {
        Ok(match objects {
            Some(o) => Control::new(Arc::new(PrefixedStore::try_new(o, "c/")?), true, opts),
            None => Control::new(Arc::new(DirStore::open(dir.join("control")).map_err(store_err)?), false, opts),
        })
    }

    /// Replace how the master key is found (the host swaps in a lazy loader after opening).
    pub fn set_master_key(&self, f: Option<MasterKeyFn>) {
        *self.master_key.lock().unwrap() = f;
    }

    async fn get(&self, key: &str) -> R<Option<shadow_core::StoredObject>> {
        self.store.get(key).await.map_err(store_err)
    }

    /// Start watching for other machines' changes.
    pub async fn start(self: &Arc<Self>) {
        let e = self.get(EPOCH).await.ok().flatten().map(|o| o.etag);
        *self.epoch.lock().unwrap() = e;
        let mut t = self.timer.lock().unwrap();
        if t.is_some() {
            return;
        }
        let me = Arc::downgrade(self);
        let every = Duration::from_millis(self.poll_ms);
        *t = Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.tick().await;
            loop {
                tick.tick().await;
                let Some(c) = me.upgrade() else { break };
                c.poll().await;
            }
        }));
    }

    pub fn stop(&self) {
        if let Some(t) = self.timer.lock().unwrap().take() {
            t.abort();
        }
    }

    /// Drop the cache if another machine changed anything since the last look.
    pub async fn poll(&self) {
        match self.get(EPOCH).await {
            Ok(o) => {
                let e = o.map(|o| o.etag);
                let mut cur = self.epoch.lock().unwrap();
                if *cur != e {
                    *cur = e;
                    self.cache.lock().unwrap().clear();
                }
            }
            Err(e) => {
                if let Some(log) = &self.log {
                    log.warn(format!("control: could not check for changes: {}", e.message()));
                }
            }
        }
    }

    async fn bump(&self) -> R<()> {
        for _ in 0..50 {
            let cur = self.get(EPOCH).await?;
            let n = match &cur {
                Some(c) => serde_json::from_str::<Value>(&c.body).ok().and_then(|v| v["n"].as_f64()).unwrap_or(f64::NAN) + 1.0,
                None => 1.0,
            };
            // Something unreadable is not a number: written as null.
            let n = if n.is_finite() { json!(n as i64) } else { Value::Null };
            let body = json!({ "n": n, "at": now_ms() }).to_string();
            let tag = self.store.put_if_match(EPOCH, &body, cur.as_ref().map(|c| c.etag.as_str())).await.map_err(store_err)?;
            if let Some(tag) = tag {
                // Our own change is already in our cache; only other machines need to look again. If
                // it follows a change of theirs that we didn't know of, so do we.
                let known = self.epoch.lock().unwrap().replace(tag);
                if known != cur.map(|c| c.etag) {
                    self.cache.lock().unwrap().clear();
                }
                return Ok(());
            }
        }
        Err(err("unavailable", "the Hub's control state is too busy; try again"))
    }

    fn changes(&self) -> u64 {
        self.cache.lock().unwrap().changes
    }

    /// Remembers what we just wrote. What others are reading may be from before.
    fn wrote(&self, key: &str, c: Cached, changes: u64) {
        let mut cache = self.cache.lock().unwrap();
        cache.remember(key, c, changes);
        cache.changes += 1;
    }

    /// Read through the cache.
    pub async fn read<T: DeserializeOwned>(&self, key: &str) -> R<Option<T>> {
        let hit = self.cache.lock().unwrap().values.get(key).cloned();
        let v = match hit {
            Some(c) => c.map(|(v, _)| v),
            None => self.fresh_value(key).await?.map(|(v, _)| v),
        };
        match v {
            Some(v) if !v.is_null() => Ok(Some(serde_json::from_value(v).map_err(json_err)?)),
            _ => Ok(None),
        }
    }

    async fn fresh_value(&self, key: &str) -> R<Cached> {
        let changes = self.changes();
        let o = self.get(key).await?;
        let c: Cached = match o {
            Some(o) => Some((serde_json::from_str(&o.body).map_err(json_err)?, o.etag)),
            None => None,
        };
        self.cache.lock().unwrap().remember(key, c.clone(), changes);
        Ok(c)
    }

    /// Read from the store, and remember it: (value, etag).
    pub async fn fresh<T: DeserializeOwned>(&self, key: &str) -> R<Option<(T, String)>> {
        match self.fresh_value(key).await? {
            Some((v, tag)) => Ok(Some((serde_json::from_value(v).map_err(json_err)?, tag))),
            None => Ok(None),
        }
    }

    /// Create an object that must not exist yet.
    pub async fn create<T: Serialize>(&self, key: &str, value: &T, bump: bool) -> R<bool> {
        let (v, changes) = (serde_json::to_value(value).map_err(json_err)?, self.changes());
        let Some(tag) = self.store.put_if_match(key, &v.to_string(), None).await.map_err(store_err)? else { return Ok(false) };
        self.wrote(key, Some((v, tag)), changes);
        if bump {
            self.bump().await?;
        }
        Ok(true)
    }

    /// Change an object by compare-and-swap, retrying when someone else changed it first.
    /// `f` gets the current value (None if none) and returns the new one, or Ok(None) to leave it;
    /// an error from `f` stops the change. bump: tell other machines to drop what they cached.
    /// Returns the new value, or the current one if `f` left it.
    pub async fn update<T, F>(&self, key: &str, mut f: F, bump: bool) -> R<Option<T>>
    where
        T: Serialize + DeserializeOwned + Clone,
        F: FnMut(Option<T>) -> R<Option<T>>,
    {
        for i in 0..50u64 {
            let cur = self.fresh::<T>(key).await?;
            let next = f(cur.as_ref().map(|c| c.0.clone()))?;
            let Some(next) = next else { return Ok(cur.map(|c| c.0)) };
            let (v, changes) = (serde_json::to_value(&next).map_err(json_err)?, self.changes());
            let tag = self.store.put_if_match(key, &v.to_string(), cur.as_ref().map(|c| c.1.as_str())).await.map_err(store_err)?;
            if let Some(tag) = tag {
                self.wrote(key, Some((v, tag)), changes);
                if bump {
                    self.bump().await?;
                }
                return Ok(Some(next));
            }
            let wait = rand::random::<f64>() * 20.0 * (i + 1) as f64;
            tokio::time::sleep(Duration::from_micros((wait * 1000.0) as u64)).await;
        }
        Err(err("unavailable", "the Hub's control state is too busy; try again"))
    }

    pub async fn remove(&self, key: &str, bump: bool) -> R<()> {
        let changes = self.changes();
        self.store.delete(key).await.map_err(store_err)?;
        self.wrote(key, None, changes);
        if bump {
            self.bump().await?;
        }
        Ok(())
    }

    pub async fn list(&self, prefix: &str) -> R<Vec<String>> {
        self.store.list(prefix).await.map_err(store_err)
    }

    // ----- secrets -----

    fn cipher(&self) -> R<Aes256Gcm> {
        let f = self.master_key.lock().unwrap().clone();
        let Some(f) = f else { return Err(err("config", "this Hub has no master key")) };
        let k = f()?;
        Aes256Gcm::new_from_slice(&k).map_err(|_| err("config", "the Hub's master key must be 32 bytes"))
    }

    pub fn seal<T: Serialize>(&self, key: &str, value: &T) -> R<String> {
        let c = self.cipher()?;
        let plain = serde_json::to_string(value).map_err(json_err)?;
        Ok(seal_with(&c, format!("shadowlang-control\n{key}").as_bytes(), plain.as_bytes()))
    }

    pub fn unseal<T: DeserializeOwned>(&self, key: &str, sealed: &str) -> R<T> {
        let c = self.cipher()?;
        let bad = || err("internal", format!("{key} does not open with this Hub's master key"));
        let plain = open_with(&c, format!("shadowlang-control\n{key}").as_bytes(), sealed).ok_or_else(bad)?;
        serde_json::from_slice(&plain).map_err(|_| bad())
    }

    /// Every machine of a Hub must have the same master key. The first machine leaves a sealed
    /// marker; a machine whose key can't open it refuses to start, instead of failing later.
    pub async fn check_master_key(&self) -> R<()> {
        let sealed = self.seal(MASTER_CHECK, &"ok")?;
        if !self.create(MASTER_CHECK, &json!({ "sealed": sealed }), false).await? {
            let got = self.fresh::<Value>(MASTER_CHECK).await?;
            let s = got.as_ref().and_then(|(v, _)| v["sealed"].as_str()).unwrap_or("");
            if self.unseal::<Value>(MASTER_CHECK, s).is_err() {
                return Err(err(
                    "config",
                    "this machine's master key differs from the one the Hub's control state was sealed with: give every machine the same SHADOW_HUB_MASTER_KEY",
                ));
            }
        }
        Ok(())
    }
}

/// base64(iv(12) | tag(16) | ciphertext) under AES-256-GCM with this additional data.
pub(crate) fn seal_with(c: &Aes256Gcm, aad: &[u8], plain: &[u8]) -> String {
    let iv: [u8; 12] = rand::random();
    let ct_tag = c.encrypt(Nonce::from_slice(&iv), Payload { msg: plain, aad }).expect("AES-GCM encryption");
    let (ct, tag) = ct_tag.split_at(ct_tag.len() - 16);
    let mut out = Vec::with_capacity(28 + ct.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(tag);
    out.extend_from_slice(ct);
    b64(&out)
}

/// The plaintext of a sealed value, or None if it doesn't open (damaged, wrong key, wrong additional data).
pub(crate) fn open_with(c: &Aes256Gcm, aad: &[u8], sealed: &str) -> Option<Vec<u8>> {
    let b = b64_decode_lenient(sealed);
    if b.len() < 28 {
        return None;
    }
    let mut ct_tag = b[28..].to_vec();
    ct_tag.extend_from_slice(&b[12..28]);
    c.decrypt(Nonce::from_slice(&b[..12]), Payload { msg: &ct_tag, aad }).ok()
}
