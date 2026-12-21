//! One project's part of a shared bucket.
//!
//! On a Hub that serves many projects, each project's objects live under
//! p/<projectId>/ in the bucket. PrefixedStore is the only way a project's
//! service reaches the bucket, so the prefix can't be left out. Keys are checked
//! before the prefix is added: a key that could mean something else once joined
//! (an empty segment, ".", "..", a backslash, a control character) is refused, so
//! no key can climb out of its prefix, whatever store sits underneath.

use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_core::error::ShadowError;
use shadow_store::{ObjectStore, StoreError, StoreInfo};
use std::sync::Arc;

type R<T> = Result<T, Box<ShadowError>>;

fn guard(m: String) -> Box<ShadowError> {
    Box::new(ShadowError::simple("guard", m))
}

/// `JSON.stringify` of a string.
fn quoted(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// Refuse keys that are not plain relative paths. `prefix` allows a trailing "/" (or the empty prefix) for listing.
pub fn check_key(key: &str, prefix: bool) -> R<()> {
    if key.encode_utf16().count() > 1024 {
        return Err(guard("bad key".into()));
    }
    if prefix && key.is_empty() {
        return Ok(());
    }
    if key.chars().any(|c| (c as u32) <= 0x1f || c == '\u{7f}' || c == '\\') {
        return Err(guard(format!("bad key {}: control characters and backslashes are not allowed", quoted(key))));
    }
    let mut segs: Vec<&str> = key.split('/').collect();
    if prefix && segs.last() == Some(&"") {
        segs.pop();
    }
    if segs.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return Err(guard(format!(r#"bad key {}: empty, "." and ".." segments are not allowed"#, quoted(key))));
    }
    Ok(())
}

fn check(key: &str, prefix: bool) -> Result<(), StoreError> {
    check_key(key, prefix).map_err(|e| StoreError::Guard(e.message()))
}

pub struct PrefixedStore {
    pub inner: Arc<dyn ObjectStore>,
    pub prefix: String,
}

impl PrefixedStore {
    /// A store under `prefix` (one or more plain segments ending in "/"). Panics on a bad prefix,
    /// which is a programming error; see `try_new`.
    pub fn new(inner: Arc<dyn ObjectStore>, prefix: &str) -> PrefixedStore {
        match Self::try_new(inner, prefix) {
            Ok(p) => p,
            Err(e) => panic!("{}", e.message()),
        }
    }

    pub fn try_new(inner: Arc<dyn ObjectStore>, prefix: &str) -> R<PrefixedStore> {
        if !prefix.ends_with('/') {
            return Err(Box::new(ShadowError::simple("internal", "a store prefix ends with /")));
        }
        check_key(prefix, true)?;
        Ok(PrefixedStore { inner, prefix: prefix.to_string() })
    }

    fn k(&self, key: &str) -> Result<String, StoreError> {
        check(key, false)?;
        Ok(format!("{}{key}", self.prefix))
    }
}

#[async_trait]
impl ObjectStore for PrefixedStore {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        self.inner.get(&self.k(key)?).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(&self.k(key)?, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.inner.put_if_match(&self.k(key)?, body, etag).await
    }
    async fn get_bytes(&self, key: &str) -> shadow_store::Result<Option<Vec<u8>>> {
        self.inner.get_bytes(&self.k(key)?).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> shadow_store::Result<bool> {
        self.inner.put_bytes_if_absent(&self.k(key)?, body).await
    }
    async fn put_many(&self, items: &[(String, String)]) -> shadow_store::Result<Vec<bool>> {
        let mut keyed = Vec::with_capacity(items.len());
        for (k, b) in items {
            keyed.push((self.k(k)?, b.clone()));
        }
        self.inner.put_many(&keyed).await
    }
    async fn delete(&self, key: &str) -> shadow_store::Result<bool> {
        self.inner.delete(&self.k(key)?).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        check(prefix, true)?;
        let all = self.inner.list(&format!("{}{prefix}", self.prefix)).await?;
        // Strip the prefix; anything the inner store returns outside it is dropped, never passed on.
        Ok(all.into_iter().filter_map(|k| k.strip_prefix(&self.prefix).map(str::to_string)).collect())
    }
    async fn describe(&self) -> shadow_store::Result<StoreInfo> {
        self.inner.describe().await
    }
}
