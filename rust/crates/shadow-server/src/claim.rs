//! What a server holds while it runs a job, a schedule's run or a workflow: the run's record in the
//! environment's store, which says who is at it and until when (shadow_runtime::background).
//!
//! The lease is renewed while the run goes on, and in the end the record says what came of it. A
//! store that gives no answer says nothing about either, so it is asked again. Taken for a no, a
//! short outage would have another server do the same beside this one, or once more after it.

use crate::handler::{Log, now_ms};
use crate::server::stopped;
use shadow_runtime::background::{LEASE_MS, RunState, parse_state};
use shadow_store::{ObjectStore, StoreError};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;

/// How long to wait before a store that gave no answer is asked again.
const ASK_AGAIN: Duration = Duration::from_secs(1);

/// How often in a row a store may refuse to write how a run went, while it answers otherwise.
const REFUSALS: u32 = 5;

/// A run's record, as this server claimed it.
struct Record {
    store: Arc<dyn ObjectStore>,
    key: String,
    /// Renewing the claim moves the lease, and nothing else.
    claimed: RunState,
    /// The record's tag, as far as this server knows. Whoever writes the record holds this.
    etag: Mutex<String>,
    log: Log,
}

impl Record {
    /// Write the record, unless it is somebody else's by now: false.
    async fn write(&self, etag: &mut String, next: &RunState) -> Result<bool, StoreError> {
        let body = next.to_body();
        loop {
            if let Some(now) = self.store.put_if_match(&self.key, &body, Some(etag)).await? {
                *etag = now;
                return Ok(true);
            }
            // An earlier write that got no answer may have gone in.
            let Some(now) = self.store.get(&self.key).await? else { return Ok(false) };
            if now.body == body {
                *etag = now.etag;
                return Ok(true);
            }
            if now.etag == *etag || !self.is_ours(&now.body) {
                return Ok(false);
            }
            *etag = now.etag;
        }
    }

    fn is_ours(&self, body: &str) -> bool {
        parse_state(body).is_some_and(|now| RunState { lease: self.claimed.lease, ..now } == self.claimed)
    }

    /// Renew the lease every third of it, for as long as the claim stands.
    async fn renew(&self) {
        let third = Duration::from_millis((LEASE_MS / 3) as u64);
        let mut wait = third;
        loop {
            tokio::time::sleep(wait).await;
            let mut etag = self.etag.lock().await;
            let next = RunState { lease: now_ms() + LEASE_MS, ..self.claimed.clone() };
            match self.write(&mut etag, &next).await {
                Ok(true) => wait = third,
                Ok(false) => return self.log.warn(format!("lost the claim on {} while it ran; another server may run it again", self.key)),
                Err(e) => {
                    if wait == third {
                        self.log.warn(format!("renewing the claim on {} failed, so it is tried again: {e}", self.key));
                    }
                    wait = ASK_AGAIN;
                }
            }
        }
    }
}

/// A run that this server claimed. Its lease is renewed until this ends, or is dropped.
pub(crate) struct Claim {
    record: Arc<Record>,
    renews: JoinHandle<()>,
    stop: watch::Receiver<bool>,
}

impl Claim {
    /// `claimed` is what stands at `key`, under the tag `etag`.
    pub(crate) fn hold(store: Arc<dyn ObjectStore>, key: String, etag: String, claimed: RunState, log: Log, stop: watch::Receiver<bool>) -> Claim {
        let record = Arc::new(Record { store, key, claimed, etag: Mutex::new(etag), log });
        let renews = tokio::spawn({
            let record = record.clone();
            async move { record.renew().await }
        });
        Claim { record, renews, stop }
    }

    /// Write down how the run went, and whether that stands: not if the claim has moved on, or if
    /// this server stops before the store answers. `what` is the run, for the log.
    pub(crate) async fn end(mut self, what: &str, next: &RunState) -> bool {
        let r = self.record.clone();
        // A renewal under way has this until the store has answered.
        let mut etag = r.etag.lock().await;
        self.renews.abort();
        let (mut told, mut refused) = (false, 0);
        loop {
            let e = match r.write(&mut etag, next).await {
                Ok(true) => return true,
                Ok(false) => {
                    r.log.warn(format!("{what} ended, but its claim had moved on; how it went was not recorded"));
                    return false;
                }
                Err(e) => e,
            };
            if !told {
                r.log.warn(format!("recording how {what} went failed, so it is tried again: {e}"));
                told = true;
            }
            // It may have gone in all the same. If not, and the store answers, it is this that it refuses.
            match r.store.get(&r.key).await {
                Ok(Some(now)) if now.body == next.to_body() => return true,
                Ok(_) => refused += 1,
                Err(_) => refused = 0,
            }
            if refused == REFUSALS {
                r.log.error(format!("how {what} went was not recorded: {e}"));
                return false;
            }
            if !waited(&mut self.stop).await {
                return false;
            }
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.renews.abort();
    }
}

/// Wait before the store is asked again. False: this server stops.
async fn waited(stop: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(ASK_AGAIN) => true,
        _ = stopped(stop) => false,
    }
}

/// Ask a store until it answers. None: this server stops.
pub(crate) async fn until_answered<T, F>(mut stop: watch::Receiver<bool>, ask: impl Fn() -> F) -> Option<T>
where
    F: Future<Output = Result<T, StoreError>>,
{
    loop {
        if let Ok(answer) = ask().await {
            return Some(answer);
        }
        if !waited(&mut stop).await {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use shadow_core::StoredObject;
    use shadow_runtime::background::get_state;
    use shadow_store::MemoryStore;
    use std::sync::Mutex as Sync;

    const KEY: &str = "data/prod/jobs/s/1";

    /// How a store answers.
    #[derive(Clone, Copy, PartialEq)]
    enum Mood {
        Well,
        /// Not at all, and it does nothing.
        Away,
        /// It writes, and doesn't say so.
        Mute,
        /// It reads, and writes nothing.
        Full,
    }

    struct Moody {
        inner: MemoryStore,
        mood: Sync<Mood>,
    }

    impl Moody {
        fn is(&self, mood: Mood) {
            *self.mood.lock().unwrap() = mood;
        }
        fn fails(&self, moods: &[Mood]) -> Result<(), StoreError> {
            if moods.contains(&self.mood.lock().unwrap()) { Err(StoreError::Store("no answer".into())) } else { Ok(()) }
        }
    }

    #[async_trait]
    impl ObjectStore for Moody {
        async fn get(&self, key: &str) -> Result<Option<StoredObject>, StoreError> {
            self.fails(&[Mood::Away])?;
            self.inner.get(key).await
        }
        async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool, StoreError> {
            self.inner.put_if_absent(key, body).await
        }
        async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>, StoreError> {
            self.fails(&[Mood::Away, Mood::Full])?;
            let put = self.inner.put_if_match(key, body, etag).await;
            self.fails(&[Mood::Mute])?;
            put
        }
        async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
            self.inner.list(prefix).await
        }
    }

    struct Fx {
        store: Arc<Moody>,
        claimed: RunState,
        logs: Arc<Sync<Vec<String>>>,
        stop: watch::Sender<bool>,
    }

    impl Fx {
        /// The first try of a job, claimed 20 s ago.
        async fn new() -> (Fx, Claim) {
            let store = Arc::new(Moody { inner: MemoryStore::new(), mood: Sync::new(Mood::Well) });
            let claimed = RunState::running("m-1", 1, now_ms() - 20_000);
            let etag = store.put_if_match(KEY, &claimed.to_body(), None).await.unwrap().unwrap();
            let logs = Arc::new(Sync::new(vec![]));
            let to = logs.clone();
            let (stop, stops) = watch::channel(false);
            let log = Log::new(move |line| to.lock().unwrap().push(line.said()));
            let claim = Claim::hold(store.clone(), KEY.into(), etag, claimed.clone(), log, stops);
            (Fx { store, claimed, logs, stop }, claim)
        }
        async fn stands(&self) -> RunState {
            get_state(&self.store.inner, KEY).await.unwrap().unwrap().0
        }
        fn done(&self) -> RunState {
            RunState { state: "done".into(), finished: Some(now_ms()), ..self.claimed.clone() }
        }
    }

    async fn seconds(n: u64) {
        tokio::time::sleep(Duration::from_secs(n)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_claim_outlives_a_store_that_is_away() {
        let (fx, claim) = Fx::new().await;
        fx.store.is(Mood::Away);
        seconds(120).await;
        assert_eq!(fx.stands().await, fx.claimed);
        fx.store.is(Mood::Well);
        seconds(2).await;
        let renewed = fx.stands().await;
        assert!(renewed.lease > fx.claimed.lease && renewed.state == "running", "{renewed:?}");
        assert!(claim.end("job 1", &fx.done()).await);
        assert_eq!(fx.stands().await.state, "done");
        assert_eq!(*fx.logs.lock().unwrap(), [format!("renewing the claim on {KEY} failed, so it is tried again: no answer")]);
    }

    #[tokio::test(start_paused = true)]
    async fn what_got_no_answer_may_have_gone_in() {
        for (renewed, ended) in [(Mood::Mute, Mood::Well), (Mood::Well, Mood::Mute)] {
            let (fx, claim) = Fx::new().await;
            fx.store.is(renewed);
            seconds(11).await;
            assert!(fx.stands().await.lease > fx.claimed.lease);
            fx.store.is(ended);
            assert!(claim.end("job 1", &fx.done()).await);
            assert_eq!(fx.stands().await.state, "done");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn how_a_run_went_is_recorded_once_the_store_answers() {
        let (fx, claim) = Fx::new().await;
        fx.store.is(Mood::Away);
        let done = fx.done();
        let ends = tokio::spawn(async move { claim.end("job 1", &done).await });
        seconds(300).await;
        assert!(!ends.is_finished());
        fx.store.is(Mood::Well);
        assert!(ends.await.unwrap());
        assert_eq!(fx.stands().await.state, "done");
        assert_eq!(*fx.logs.lock().unwrap(), ["recording how job 1 went failed, so it is tried again: no answer"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_claim_that_moved_on_is_left_alone() {
        let (fx, claim) = Fx::new().await;
        let theirs = RunState::running("m-2", 2, now_ms());
        let (_, etag) = get_state(&fx.store.inner, KEY).await.unwrap().unwrap();
        fx.store.put_if_match(KEY, &theirs.to_body(), Some(&etag)).await.unwrap().unwrap();
        seconds(11).await;
        assert!(!claim.end("job 1", &fx.done()).await);
        assert_eq!(fx.stands().await, theirs);
        let logs = fx.logs.lock().unwrap().join("\n");
        assert!(logs.contains("lost the claim on") && logs.ends_with("job 1 ended, but its claim had moved on; how it went was not recorded"), "{logs}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_that_refuses_the_end_of_a_run_is_not_asked_for_ever() {
        let (fx, claim) = Fx::new().await;
        fx.store.is(Mood::Full);
        assert!(!claim.end("job 1", &fx.done()).await);
        assert_eq!(fx.stands().await, fx.claimed);
        assert_eq!(fx.logs.lock().unwrap().last().unwrap(), "how job 1 went was not recorded: no answer");
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_stops_waits_for_no_store() {
        let (fx, claim) = Fx::new().await;
        fx.store.is(Mood::Away);
        let done = fx.done();
        let ends = tokio::spawn(async move { claim.end("job 1", &done).await });
        seconds(3).await;
        fx.stop.send(true).unwrap();
        assert!(!ends.await.unwrap());
        fx.store.is(Mood::Well);
        seconds(60).await;
        assert_eq!(fx.stands().await, fx.claimed, "nothing renews it any more");
    }
}
