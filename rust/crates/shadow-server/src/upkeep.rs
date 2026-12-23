//! What an app's servers clear away by themselves, so that its store doesn't fill up with what is
//! over: what is left of jobs, schedules' runs and workflows (shadow_runtime::ended), and old
//! events (shadow_deploy::gc). Files wait for `shadow gc`, which reads all code and rows to see
//! which of them are in use.
//!
//! One of an environment's servers does it once a day: the first to move the record
//! `data/<env>/upkeep` on, which says when it was done last. A round that is cut off, as its server
//! stops, or that two servers do at the same time does no harm.

use crate::handler::now_ms;
use crate::server::State;
use serde_json::{Value, json};
use shadow_deploy::gc::{GcOptions, collect_events};
use shadow_runtime::ended;
use std::sync::Arc;
use std::time::Duration;

/// How often a server looks whether it is time for a round.
const LOOK_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * LOOK_MS;

/// Begin to look after `first`. Events stay for `events_ms`.
pub(crate) fn spawn(st: &Arc<State>, first: Duration, events_ms: i64) {
    let weak = Arc::downgrade(st);
    let mut stop = st.stop.subscribe();
    tokio::spawn(async move {
        let looks = async {
            tokio::time::sleep(first).await;
            while let Some(st) = weak.upgrade() {
                let next = look(&st, events_ms).await;
                drop(st);
                tokio::time::sleep(Duration::from_millis(next as u64)).await;
            }
        };
        tokio::select! {
            _ = looks => {}
            _ = crate::server::stopped(&mut stop) => {}
        }
    });
}

/// Do a round if it is time for one. Answers in how many ms to look again.
async fn look(st: &State, events_ms: i64) -> i64 {
    if st.current().is_none() {
        return LOOK_MS;
    }
    let every = events_ms.clamp(LOOK_MS, DAY_MS);
    match wait(st, every).await {
        Ok(0) => {
            round(st, events_ms).await;
            LOOK_MS
        }
        Ok(ms) => ms.min(LOOK_MS),
        Err(e) => {
            (st.log)(&format!("{}: clearing away what is over: {e}", st.env));
            LOOK_MS
        }
    }
}

/// How long until the next round. 0: it is time, and this server does it.
async fn wait(st: &State, every: i64) -> Result<i64, String> {
    let (key, now) = (format!("data/{}/upkeep", st.env), now_ms());
    let last = st.store.get(&key).await.map_err(|e| e.to_string())?;
    let at = last.as_ref().and_then(|o| serde_json::from_str::<Value>(&o.body).ok()?.get("at")?.as_i64());
    // A time that is far ahead is one of a clock that was wrong.
    if let Some(ms) = at.map(|at| at + every - now).filter(|ms| (1..=every + LOOK_MS).contains(ms)) {
        return Ok(ms);
    }
    match st.store.put_if_match(&key, &json!({ "at": now }).to_string(), last.as_ref().map(|o| o.etag.as_str())).await {
        // Another server was quicker.
        Ok(None) => Ok(every),
        // A disk that is full takes no record, but that is what the round is for.
        Ok(Some(_)) | Err(_) => Ok(0),
    }
}

async fn round(st: &State, events_ms: i64) {
    let (store, env) = (st.store.as_ref(), st.env.as_str());
    let failed = |e: String| (st.log)(&format!("{env}: clearing away what is over: {e}"));
    let work = ended::clear(store, env, now_ms(), false).await.unwrap_or_else(|e| {
        failed(e.to_string());
        Default::default()
    });
    let old = GcOptions { events_older_than_ms: Some(events_ms as f64), ..Default::default() };
    let topics = collect_events(store, env, &old).await.unwrap_or_else(|e| {
        failed(e.message());
        vec![]
    });
    let events: usize = topics.iter().map(|t| t.removed).sum();
    if events > 0 || work != Default::default() {
        let s = if events == 1 { "" } else { "s" };
        (st.log)(&format!("{env}: cleared away {events} old event{s}, and what was left of {work}"));
    }
}
