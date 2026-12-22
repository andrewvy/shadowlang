//! Where a promote's time goes (SHADOW_TIMING=1): each phase's wall time and how many store
//! requests it made, to the code store (the workspace) and to the data store (--data, often a
//! bucket across a network). SHADOW_TIMING_LATENCY_MS=<ms> also delays each data-store request,
//! to reproduce a far bucket on this machine. Off by default; nothing changes when it is off.

use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_store::{ObjectStore, Result, StoreInfo};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Requests made to the code store and to the data store, while timing is on.
pub static CODE_REQUESTS: AtomicU64 = AtomicU64::new(0);
pub static DATA_REQUESTS: AtomicU64 = AtomicU64::new(0);

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHADOW_TIMING").is_ok_and(|v| !v.is_empty() && v != "0"))
}

fn latency() -> Option<Duration> {
    std::env::var("SHADOW_TIMING_LATENCY_MS").ok().and_then(|v| v.parse::<u64>().ok()).filter(|ms| *ms > 0).map(Duration::from_millis)
}

/// Counts every request to the store it wraps (and delays each by `delay`).
pub struct Counted {
    inner: Arc<dyn ObjectStore>,
    n: &'static AtomicU64,
    delay: Option<Duration>,
}

impl Counted {
    async fn tick(&self, k: u64) {
        self.n.fetch_add(k, Ordering::Relaxed);
        if let Some(d) = self.delay {
            tokio::time::sleep(d).await;
        }
    }
}

/// The code store, counted when timing is on.
pub fn code_store(s: Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore> {
    if on() { Arc::new(Counted { inner: s, n: &CODE_REQUESTS, delay: None }) } else { s }
}

/// The data store, counted (and delayed, with SHADOW_TIMING_LATENCY_MS) when timing is on.
pub fn data_store(s: Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore> {
    if on() { Arc::new(Counted { inner: s, n: &DATA_REQUESTS, delay: latency() }) } else { s }
}

#[async_trait]
impl ObjectStore for Counted {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.tick(1).await;
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.tick(1).await;
        self.inner.put_if_absent(key, body).await
    }
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.tick(1).await;
        self.inner.get_bytes(key).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        self.tick(1).await;
        self.inner.put_bytes_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.tick(1).await;
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.tick(1).await;
        self.inner.list(prefix).await
    }
    async fn describe(&self) -> Result<StoreInfo> {
        self.inner.describe().await
    }
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        self.tick(items.len() as u64).await;
        self.inner.put_many(items).await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.tick(1).await;
        self.inner.delete(key).await
    }
    fn evict(&self, key: &str) -> bool {
        self.inner.evict(key)
    }
}

/// Logs each phase's time and requests to stderr, when timing is on.
pub struct Phases {
    what: String,
    last: Mutex<(Instant, u64, u64)>,
    start: Instant,
}

fn counts() -> (u64, u64) {
    (CODE_REQUESTS.load(Ordering::Relaxed), DATA_REQUESTS.load(Ordering::Relaxed))
}

impl Phases {
    pub fn new(what: &str) -> Phases {
        let (c, d) = counts();
        Phases { what: what.into(), last: Mutex::new((Instant::now(), c, d)), start: Instant::now() }
    }

    /// The phase that just ended.
    pub fn done(&self, phase: &str) {
        if !on() {
            return;
        }
        let (c, d) = counts();
        let mut l = self.last.lock().unwrap();
        eprintln!("timing: {} {phase}: {} ms, {} code + {} data requests", self.what, l.0.elapsed().as_millis(), c - l.1, d - l.2);
        *l = (Instant::now(), c, d);
    }

    pub fn total(&self) {
        if on() {
            let (c, d) = counts();
            eprintln!("timing: {} in all: {} ms, {c} code + {d} data requests since the process started", self.what, self.start.elapsed().as_millis());
        }
    }
}
