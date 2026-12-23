//! A store that gives no answer for a while. Nobody may take that for what is in it.

use crate::live::Live;
use async_trait::async_trait;
use ed25519_dalek::SigningKey;
use shadow_core::StoredObject;
use shadow_deploy::HubKey;
use shadow_store::{ObjectStore, Result, StoreError, StoreInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// A store that gives no answer when asked for what is under a prefix, or for its `info`, until it
/// is back.
pub struct Away {
    inner: Arc<dyn ObjectStore>,
    prefix: String,
    info: StoreInfo,
    away: AtomicBool,
}

impl Away {
    pub fn new(inner: Arc<dyn ObjectStore>, prefix: &str) -> Away {
        Away { inner, prefix: prefix.into(), info: StoreInfo::default(), away: AtomicBool::new(true) }
    }

    pub fn is_back(&self) {
        self.away.store(false, SeqCst);
    }

    fn answers(&self) -> Result<()> {
        if self.away.load(SeqCst) { Err(StoreError::Store("no answer".into())) } else { Ok(()) }
    }
}

#[async_trait]
impl ObjectStore for Away {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        if key.starts_with(&self.prefix) {
            self.answers()?;
        }
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn describe(&self) -> Result<StoreInfo> {
        self.answers().map(|()| self.info.clone())
    }
}

/// The error that says that a store gave no answer.
pub fn no_answer<T>(r: shadow_deploy::Result<T>) -> bool {
    r.is_err_and(|e| (e.code.as_str(), e.message().as_str()) == ("store", "no answer"))
}

#[tokio::test]
async fn an_environment_is_not_missing_while_nobody_can_read_it() {
    let mut live = Live::new(&[]).await;
    live.edit("fn one(): Int { 1 }").await;
    live.promote().await;
    let store = Arc::new(Away::new(live.store.clone(), "refs/env/"));
    let mut envs = live.on(store.clone());
    assert!(no_answer(envs.version_of("live").await));
    store.is_back();
    assert_eq!(envs.version_of("live").await.unwrap().0, live.envs.cb.ns_hash_of("main").await.unwrap());
}

#[tokio::test]
async fn a_hub_signs_the_records_as_soon_as_the_store_says_so() {
    let live = Live::new(&[]).await;
    let info = StoreInfo { hub_key: Some(HubKey::from_key(SigningKey::from_bytes(&[7; 32])).public), ..Default::default() };
    let store = Arc::new(Away { info, ..Away::new(live.store.clone(), "nothing/") });
    let mut envs = live.on(store.clone());
    assert!(envs.get("live").await.unwrap().is_some(), "nobody knows of a Hub yet");
    store.is_back();
    let e = envs.get("live").await.unwrap_err();
    assert_eq!(e.message(), "environment record for live is not trusted: it was not written through the hub (no hub signature)");
}
