//! A store that answers like one across a network: every request waits a fixed time before it
//! reaches the store inside, and is counted. For benchmarks and tests of how many round trips
//! an operation makes (see rust/crates/shadow-bench).
//!
//! The wait is a blocking sleep on tokio's blocking pool, not `tokio::time::sleep`: on Windows
//! tokio's timer rounds a 20 ms wait up to the next 15.6 ms tick, while the standard library's
//! sleep uses a high-resolution timer there.

use crate::{ObjectStore, Result, StoreInfo};
use async_trait::async_trait;
use shadow_core::StoredObject;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Requests made, by kind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub gets: u64,
    pub puts: u64,
    pub lists: u64,
    pub deletes: u64,
}

impl Counts {
    pub fn total(&self) -> u64 {
        self.gets + self.puts + self.lists + self.deletes
    }
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({} GET, {} PUT, {} LIST", self.total(), self.gets, self.puts, self.lists)?;
        if self.deletes > 0 {
            write!(f, ", {} DELETE", self.deletes)?;
        }
        f.write_str(")")
    }
}

pub struct LatencyStore {
    pub inner: Arc<dyn ObjectStore>,
    latency: Duration,
    gets: AtomicU64,
    puts: AtomicU64,
    lists: AtomicU64,
    deletes: AtomicU64,
}

impl LatencyStore {
    pub fn new(inner: Arc<dyn ObjectStore>, latency: Duration) -> LatencyStore {
        LatencyStore { inner, latency, gets: AtomicU64::new(0), puts: AtomicU64::new(0), lists: AtomicU64::new(0), deletes: AtomicU64::new(0) }
    }

    pub fn counts(&self) -> Counts {
        Counts {
            gets: self.gets.load(Ordering::Relaxed),
            puts: self.puts.load(Ordering::Relaxed),
            lists: self.lists.load(Ordering::Relaxed),
            deletes: self.deletes.load(Ordering::Relaxed),
        }
    }

    pub fn reset(&self) {
        for c in [&self.gets, &self.puts, &self.lists, &self.deletes] {
            c.store(0, Ordering::Relaxed);
        }
    }

    async fn wait(&self, counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
        if self.latency.is_zero() {
            return;
        }
        let d = self.latency;
        let _ = tokio::task::spawn_blocking(move || std::thread::sleep(d)).await;
    }
}

#[async_trait]
impl ObjectStore for LatencyStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.wait(&self.gets).await;
        self.inner.get(key).await
    }
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.wait(&self.gets).await;
        self.inner.get_bytes(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.wait(&self.puts).await;
        self.inner.put_if_absent(key, body).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        self.wait(&self.puts).await;
        self.inner.put_bytes_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.wait(&self.puts).await;
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.wait(&self.lists).await;
        self.inner.list(prefix).await
    }
    async fn describe(&self) -> Result<StoreInfo> {
        self.inner.describe().await
    }
    async fn pack_support(&self) -> Result<Option<crate::PackSupport>> {
        self.inner.pack_support().await
    }
    async fn put_pack(&self, pack: &[u8]) -> Result<crate::PackAccepted> {
        self.wait(&self.puts).await;
        self.inner.put_pack(pack).await
    }
    /// One request per object, 16 in flight, as BucketStore::put_many sends them.
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        use futures::{StreamExt, TryStreamExt};
        let puts: Vec<_> = items.iter().map(|(k, b)| self.put_if_absent(k, b)).collect();
        futures::stream::iter(puts).buffered(crate::bucket::PUT_MANY_IN_FLIGHT).try_collect().await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.wait(&self.deletes).await;
        self.inner.delete(key).await
    }
}
