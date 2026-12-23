//! The bucket behind a server, as those the server serves get to see it.
//!
//! When a bucket doesn't answer, what went wrong names its address and the key that was asked for,
//! and when it refuses the server's own credentials, that reads like a refusal of the caller's.
//! Only whoever runs the server can do something about either: the reason goes to the server's log,
//! and everybody else reads [`NO_ANSWER`]. A bucket of a project's own is for its people to look
//! after, so they read the reason.

use crate::service::Log;
use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_deploy::util::now_ms;
use shadow_store::{ObjectStore, Result, StoreError, StoreInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

/// What a server says when its storage failed (HTTP 503).
pub const NO_ANSWER: &str = "this server's storage doesn't answer right now. Try again in a moment";

/// While the bucket fails, the log gets a reason this often: one page may ask for thousands of
/// objects.
const SAYS_EVERY_MS: i64 = 1_000;

pub(crate) struct Behind {
    bucket: Arc<dyn ObjectStore>,
    /// Where the reason goes. None: into the answer.
    log: Option<Log>,
    /// When the log last got one, in ms since the epoch. 0: the bucket has answered since.
    said: AtomicI64,
}

impl Behind {
    pub(crate) fn servers(bucket: Arc<dyn ObjectStore>, log: Log) -> Arc<dyn ObjectStore> {
        Arc::new(Behind { bucket, log: Some(log), said: AtomicI64::new(0) })
    }

    pub(crate) fn projects(bucket: Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore> {
        Arc::new(Behind { bucket, log: None, said: AtomicI64::new(0) })
    }

    /// Never a refusal, whatever the bucket called it: that would be the caller's.
    fn told<T>(&self, r: Result<T>) -> Result<T> {
        let Err(e) = r else {
            self.said.store(0, Ordering::Relaxed);
            return r;
        };
        let Some(log) = &self.log else { return Err(StoreError::Store(format!("this project's own bucket: {e}"))) };
        let now = now_ms();
        if now - self.said.load(Ordering::Relaxed) >= SAYS_EVERY_MS {
            self.said.store(now, Ordering::Relaxed);
            log(&format!("storage: {e}"));
        }
        Err(StoreError::Store(NO_ANSWER.into()))
    }
}

#[async_trait]
impl ObjectStore for Behind {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.told(self.bucket.get(key).await)
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.told(self.bucket.put_if_absent(key, body).await)
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.told(self.bucket.put_if_match(key, body, etag).await)
    }
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        self.told(self.bucket.put_many(items).await)
    }
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.told(self.bucket.get_bytes(key).await)
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        self.told(self.bucket.put_bytes_if_absent(key, body).await)
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.told(self.bucket.list(prefix).await)
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.told(self.bucket.delete(key).await)
    }
    async fn describe(&self) -> Result<StoreInfo> {
        self.told(self.bucket.describe().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefixed::PrefixedStore;
    use shadow_store::MemoryStore;
    use std::sync::Mutex;

    /// A bucket that refuses the key "..".
    fn bucket() -> Arc<dyn ObjectStore> {
        Arc::new(PrefixedStore::new(Arc::new(MemoryStore::new()), "p/"))
    }

    #[tokio::test]
    async fn a_projects_people_read_why_its_own_bucket_refused() {
        let Err(StoreError::Guard(why)) = bucket().get("..").await else { panic!("it has no such key") };
        assert_eq!(Behind::projects(bucket()).get("..").await, Err(StoreError::Store(format!("this project's own bucket: {why}"))));
    }

    #[tokio::test]
    async fn the_log_gets_one_reason_for_many_failures_until_the_bucket_answers() {
        let log = Arc::new(Mutex::new(vec![]));
        let l = log.clone();
        let b = Behind::servers(bucket(), Arc::new(move |m: &str| l.lock().unwrap().push(m.to_string())));
        for _ in 0..2 {
            for r in b.get_bodies(&vec!["..".to_string(); 100]).await {
                assert_eq!(r, Err(StoreError::Store(NO_ANSWER.into())));
            }
            assert_eq!(b.get("a").await, Ok(None));
        }
        assert_eq!(log.lock().unwrap().len(), 2, "{log:?}");
    }
}
