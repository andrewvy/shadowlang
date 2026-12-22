//! One bucket per environment.
//!
//! The Hub can keep each environment's own keys (its pointer, data, pending
//! requests, approvals and outbox) in a bucket of its own, and everything shared
//! (code, the trust log, published keys, evidence) in a code bucket. Which bucket
//! a key goes to is decided by env_of_key, the rule that limits tokens to environments.

use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_deploy::{KeyEnv, env_of_key};
use shadow_store::{ObjectStore, StoreError, StoreInfo};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

type R<T> = std::result::Result<T, StoreError>;

pub struct RoutedStore {
    pub shared: Arc<dyn ObjectStore>,
    pub by_env: HashMap<String, Arc<dyn ObjectStore>>,
}

impl RoutedStore {
    /// The store a key lives in.
    pub fn store_for(&self, key: &str) -> &Arc<dyn ObjectStore> {
        match env_of_key(key) {
            KeyEnv::Env(e) => self.by_env.get(&e).unwrap_or(&self.shared),
            _ => &self.shared,
        }
    }
}

#[async_trait]
impl ObjectStore for RoutedStore {
    async fn get(&self, key: &str) -> R<Option<StoredObject>> {
        self.store_for(key).get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> R<bool> {
        self.store_for(key).put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> R<Option<String>> {
        self.store_for(key).put_if_match(key, body, etag).await
    }
    async fn put_many(&self, items: &[(String, String)]) -> R<Vec<bool>> {
        // Code comes in numbers, and all of it lives in the shared store.
        if items.iter().all(|(key, _)| Arc::ptr_eq(self.store_for(key), &self.shared)) {
            return self.shared.put_many(items).await;
        }
        let mut out = Vec::with_capacity(items.len());
        for (key, body) in items {
            out.push(self.put_if_absent(key, body).await?);
        }
        Ok(out)
    }
    async fn get_bytes(&self, key: &str) -> R<Option<Vec<u8>>> {
        self.store_for(key).get_bytes(key).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> R<bool> {
        self.store_for(key).put_bytes_if_absent(key, body).await
    }
    async fn delete(&self, key: &str) -> R<bool> {
        self.store_for(key).delete(key).await
    }
    async fn list(&self, prefix: &str) -> R<Vec<String>> {
        // A prefix that spans environments ("refs/env/", "data/") is the union of every bucket's keys under it.
        if !matches!(env_of_key(prefix), KeyEnv::Any) {
            return self.store_for(prefix).list(prefix).await;
        }
        let mut all = BTreeSet::new();
        for s in std::iter::once(&self.shared).chain(self.by_env.values()) {
            all.extend(s.list(prefix).await?);
        }
        let mut v: Vec<String> = all.into_iter().collect();
        v.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        Ok(v)
    }
    async fn describe(&self) -> R<StoreInfo> {
        self.shared.describe().await
    }
}

/// Credentials for one environment's bucket: SHADOW_BUCKET_<ENV>_ACCESS_KEY_ID and
/// SHADOW_BUCKET_<ENV>_SECRET_ACCESS_KEY. Without them the shared AWS_* keys are used.
pub fn bucket_env_for(env: &str, base: &HashMap<String, String>) -> (HashMap<String, String>, bool) {
    let tag: String = env.to_uppercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let id = base.get(&format!("SHADOW_BUCKET_{tag}_ACCESS_KEY_ID")).filter(|v| !v.is_empty());
    let secret = base.get(&format!("SHADOW_BUCKET_{tag}_SECRET_ACCESS_KEY")).filter(|v| !v.is_empty());
    let (Some(id), Some(secret)) = (id, secret) else { return (base.clone(), false) };
    let mut env = base.clone();
    env.insert("AWS_ACCESS_KEY_ID".into(), id.clone());
    env.insert("AWS_SECRET_ACCESS_KEY".into(), secret.clone());
    env.remove("AWS_SESSION_TOKEN");
    (env, true)
}
