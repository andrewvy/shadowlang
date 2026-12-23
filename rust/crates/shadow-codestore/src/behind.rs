//! The bucket behind a server, as those the server serves get to see it.
//!
//! When a bucket doesn't answer, what went wrong names its address and the key that was asked for,
//! and when it refuses the server's own credentials, that reads like a refusal of the caller's.
//! Only whoever runs the server can do something about either: the reason goes to the server's log,
//! and everybody else reads [`NO_ANSWER`]. A bucket of a project's own is for its people to look
//! after, so they read the reason.
//!
//! An answer passes over what can't be read, as it does with docs that aren't in the store any more.
//! When it is the bucket that doesn't answer, nobody would see that something is missing, so the
//! answer is that the storage failed ([`whole`]).

use crate::service::{Log, R, store_fail};
use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_deploy::util::now_ms;
use shadow_store::{ObjectStore, Result, StoreError, StoreInfo};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

/// What a server says when its storage failed (HTTP 503).
pub const NO_ANSWER: &str = "this server's storage doesn't answer right now. Try again in a moment";

/// While the bucket fails, the log gets a reason this often: one page may ask for thousands of
/// objects.
const SAYS_EVERY_MS: i64 = 1_000;

tokio::task_local! {
    /// Why a read failed, while an answer is made.
    static FAILED: RefCell<Option<StoreError>>;
}

/// An answer with all that was read for it, or that the storage failed. The bucket is asked for
/// nothing more once a read has failed: thousands could be left, and each is tried for a while.
pub(crate) async fn whole<T>(answer: impl Future<Output = R<T>>) -> R<T> {
    let answer = async {
        let answer = answer.await;
        all_read()?;
        answer
    };
    FAILED.scope(RefCell::default(), answer).await
}

/// Did every read for the answer that is being made get through?
pub(crate) fn all_read() -> R<()> {
    failed().map_err(store_fail)
}

fn failed() -> Result<()> {
    FAILED.try_with(|f| f.borrow().clone()).ok().flatten().map_or(Ok(()), Err)
}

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

    async fn ask<T>(&self, asked: impl Future<Output = Result<T>> + Send) -> Result<T> {
        failed()?;
        self.told(asked.await)
    }

    async fn read<T>(&self, asked: impl Future<Output = Result<T>> + Send) -> Result<T> {
        let read = self.ask(asked).await;
        if let Err(e) = &read {
            // Nothing keeps it while something is changed: a change stops where it fails.
            let _ = FAILED.try_with(|f| *f.borrow_mut() = Some(e.clone()));
        }
        read
    }
}

#[async_trait]
impl ObjectStore for Behind {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.read(self.bucket.get(key)).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.ask(self.bucket.put_if_absent(key, body)).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.ask(self.bucket.put_if_match(key, body, etag)).await
    }
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        self.ask(self.bucket.put_many(items)).await
    }
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.read(self.bucket.get_bytes(key)).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        self.ask(self.bucket.put_bytes_if_absent(key, body)).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.read(self.bucket.list(prefix)).await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.ask(self.bucket.delete(key)).await
    }
    async fn describe(&self) -> Result<StoreInfo> {
        self.ask(self.bucket.describe()).await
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

    #[tokio::test]
    async fn an_answer_ends_with_the_first_read_that_fails() {
        let b = &Behind::servers(bucket(), Arc::new(|_: &str| {}));
        // It passes over what it can't read.
        let could_read = async |keys: &[&str]| {
            let mut read = vec![];
            for k in keys {
                read.push(b.get(k).await.is_ok());
            }
            read
        };
        assert_eq!(whole(async { Ok(could_read(&["a", "b"]).await) }).await.unwrap(), [true, true]);
        let failed = whole(async {
            assert_eq!(could_read(&["a", "..", "b"]).await, [true, false, false]);
            Ok(())
        });
        let e = failed.await.unwrap_err();
        assert_eq!((e.code.as_str(), e.message().as_str()), ("store", NO_ANSWER));
        // The next one starts anew. What it couldn't write is not missing in it.
        let wrote = whole(async {
            assert!(b.put_if_absent("..", "1").await.is_err());
            Ok(could_read(&["a"]).await)
        });
        assert_eq!(wrote.await.unwrap(), [true]);
    }
}
