//! A store that gives no answer for a while, for the tests of what a server does meanwhile: nothing
//! is taken for gone, and everything goes on once the store is back.

use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_store::{ObjectStore, Result, StoreError};
use std::sync::{Arc, Mutex};

pub struct Away {
    inner: Arc<dyn ObjectStore>,
    /// What it doesn't answer for: the keys that begin with this.
    of: Mutex<Option<String>>,
}

impl Away {
    pub fn new(inner: Arc<dyn ObjectStore>) -> Arc<Away> {
        Arc::new(Away { inner, of: Mutex::new(None) })
    }

    pub fn goes(&self, prefix: &str) {
        *self.of.lock().unwrap() = Some(prefix.into());
    }

    pub fn is_back(&self) {
        *self.of.lock().unwrap() = None;
    }

    fn answers(&self, key: &str) -> Result<()> {
        match &*self.of.lock().unwrap() {
            Some(of) if key.starts_with(of) => Err(StoreError::Store("no answer".into())),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl ObjectStore for Away {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.answers(key)?;
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.answers(key)?;
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.answers(key)?;
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.answers(prefix)?;
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.answers(key)?;
        self.inner.delete(key).await
    }
}
