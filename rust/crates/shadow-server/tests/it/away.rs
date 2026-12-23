//! A store that gives no answer for a while, for the tests of what a server does meanwhile: nothing
//! is taken for gone, and everything goes on once the store is back.

use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_store::{ObjectStore, Result, StoreError};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use tokio::sync::watch;

/// What the store does with a call.
#[derive(Clone)]
enum Mood {
    Answers,
    /// For the keys that begin with this it says that it failed ..
    Fails(String),
    /// .. or doesn't get to it until it is back.
    Hangs(String),
}

pub struct Away {
    inner: Arc<dyn ObjectStore>,
    mood: watch::Sender<Mood>,
    keeps: AtomicBool,
    full: AtomicBool,
}

impl Away {
    pub fn new(inner: Arc<dyn ObjectStore>) -> Arc<Away> {
        Arc::new(Away { inner, mood: watch::Sender::new(Mood::Answers), keeps: AtomicBool::new(false), full: AtomicBool::new(false) })
    }

    /// From now on it refuses every delete, as a bucket does if the key doesn't allow any.
    pub fn keeps_all(&self) {
        self.keeps.store(true, Relaxed);
    }

    /// From now on it takes nothing new, as a disk with no room left.
    pub fn is_full(&self) {
        self.full.store(true, Relaxed);
    }

    pub fn goes(&self, prefix: &str) {
        self.mood.send_replace(Mood::Fails(prefix.into()));
    }

    pub fn hangs(&self, prefix: &str) {
        self.mood.send_replace(Mood::Hangs(prefix.into()));
    }

    pub fn is_back(&self) {
        self.mood.send_replace(Mood::Answers);
    }

    async fn answers(&self, key: &str) -> Result<()> {
        let mut mood = self.mood.subscribe();
        let mood = mood.wait_for(|m| !matches!(m, Mood::Hangs(of) if key.starts_with(of.as_str()))).await;
        match mood.as_deref() {
            Ok(Mood::Fails(of)) if key.starts_with(of.as_str()) => Err(StoreError::Store("no answer".into())),
            _ => Ok(()),
        }
    }

    async fn takes(&self, key: &str) -> Result<()> {
        self.answers(key).await?;
        if self.full.load(Relaxed) { Err(StoreError::Store("no space left on device".into())) } else { Ok(()) }
    }
}

#[async_trait]
impl ObjectStore for Away {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.answers(key).await?;
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.takes(key).await?;
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.takes(key).await?;
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.answers(prefix).await?;
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.answers(key).await?;
        if self.keeps.load(Relaxed) {
            return Err(StoreError::Store(format!("{key}: AccessDenied")));
        }
        self.inner.delete(key).await
    }
}
