//! Work that runs outside requests, as kept in the environment's store:
//! schedule ticks and the job queue. The servers of an environment share nothing
//! but the store, so every claim is a create-only write or a compare-and-swap, and
//! a run holds a lease that another server takes over once it runs out.
//!
//! Schedules
//!   data/<env>/schedules/<name>/since/<key hash>  when this schedule (name and when) was first seen;
//!                                                 runs planned before it never happen
//!   data/<env>/schedules/<name>/ticks/<planned>   one run: its RunState (create-only claim, then CAS)
//!   data/<env>/schedules/<name>/last              the planned time of the newest claimed run
//!   data/<env>/schedules/<name>/floor             the planned time up to which nothing may be left of
//!                                                 its runs: they are over (ended.rs)
//!
//! Jobs: a log, like event topics.
//!   data/<env>/jobs/head        the last sequence number (compare-and-swap)
//!   data/<env>/jobs/q/<seq>     the job: function, argument, when (create-only)
//!   data/<env>/jobs/s/<seq>     its RunState (create-only claim, then CAS)
//!   data/<env>/jobs/floor       how far the queue is worked off ([`Floor`], compare-and-swap)
//!   data/<env>/jobs/later/<at>-<seq>  a job that waits for its time, so that the floor can pass it
//!                               (create-only, removed once it has finished)
//!   data/<env>/jobs/once/<sha>  a key given to Jobs.enqueueOnce: which job has it (compare-and-swap)
//! Enqueueing bumps head, then writes the entry. A writer that dies in between
//! leaves a hole; after HOLE_MS a reader fills it with a create-only hole entry. One that
//! was only slow finds that in the place of its entry, and takes another number.
//!
//! A job has its key until it has finished, and starts only if it has it. The key is
//! written after the entry, so nothing that goes wrong in between leaves it with a job
//! that isn't there. Of several jobs that were queued with one key at the same time, one
//! gets it and the others are dropped by whoever queued them. If that can't be done, they
//! wait until it is free.
//!
//! Workflows (durable.rs): a run is pinned to the hash of the function it started.
//!   data/<env>/workflows/active/<id>                  a run that has not ended (removed when it does)
//!   data/<env>/workflows/runs/<id>/start              its function and argument (create-only)
//!   data/<env>/workflows/runs/<id>/state              its RunState: ready, running, sleeping, retry, done, failed, cancelled (CAS)
//!   data/<env>/workflows/runs/<id>/j/<position>       its journal (create-only, but for a failure retried or a wait answered)
//!   data/<env>/workflows/runs/<id>/signals/<name>/<n> the nth send of a signal (create-only)
//! Sending a signal writes it, then wakes a sleeping run; a run that suspends writes
//! `sleeping`, then looks for the signals it waits on again: one of the two sees the other.
//!
//! What is left of all these goes a while after they have ended (ended.rs).

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use shadow_core::nested;
use shadow_store::{ObjectStore, StoreError};
use std::collections::BTreeSet;

/// How long a claim lasts without being renewed. A running server renews it every third of this.
pub const LEASE_MS: i64 = 30_000;
/// Tries a schedule's run gets before it is recorded as failed.
pub const TICK_ATTEMPTS: u32 = 3;
/// Tries a job gets before it moves to the failed list.
pub const JOB_ATTEMPTS: u32 = 5;
/// How long a missing entry below head may stay missing before readers fill it.
pub const HOLE_MS: i64 = 10_000;
/// The largest argument a job may carry, as JSON.
pub const MAX_JOB_ARG: usize = 256 * 1024;
/// A job that waits longer than this doesn't hold the floor of the queue down.
pub const LATER_MS: i64 = 60_000;

pub type Result<T> = std::result::Result<T, StoreError>;

/// Wait before try `attempt + 1`: 10 s, 20 s, 40 s, ... at most an hour.
pub fn backoff_ms(attempt: u32) -> i64 {
    (10_000i64 << attempt.saturating_sub(1).min(20)).min(3_600_000)
}

fn sha(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

// ---------- run state (ticks and jobs) ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RunState {
    /// running | retry | done | failed | skipped | dropped
    pub state: String,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// While running: the claim is good until this time.
    #[serde(default)]
    pub lease: i64,
    #[serde(default)]
    pub started: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<i64>,
    /// What went wrong last (also in the server log, under the same error id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The code that ran last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// A sleeping workflow: when it wakes, and the signals (name and which send) that wake it sooner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<(String, u32)>,
    /// A finished workflow's answer, as JSON.
    #[serde(default, deserialize_with = "crate::durable::present", skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

impl RunState {
    pub fn running(by: &str, attempt: u32, now: i64) -> RunState {
        RunState {
            state: "running".into(),
            attempt,
            by: Some(by.into()),
            lease: now + LEASE_MS,
            started: now,
            retry_at: None,
            finished: None,
            error: None,
            hash: None,
            wake: None,
            waits: vec![],
            result: None,
        }
    }
    pub fn finished_state(&self) -> bool {
        matches!(self.state.as_str(), "done" | "failed" | "skipped" | "dropped" | "cancelled")
    }
    /// Can a server start this run (again) now?
    pub fn claimable(&self, now: i64) -> bool {
        match self.state.as_str() {
            "running" => self.lease < now,
            "retry" => self.retry_at.unwrap_or(0) <= now,
            "ready" => true,
            "sleeping" => self.wake.is_some_and(|w| w <= now),
            _ => false,
        }
    }
    pub fn to_body(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

pub fn parse_state(body: &str) -> Option<RunState> {
    nested::from_str(body).ok()
}

/// Read a run state with its etag.
pub async fn get_state(store: &dyn ObjectStore, key: &str) -> Result<Option<(RunState, String)>> {
    Ok(store.get(key).await?.and_then(|o| parse_state(&o.body).map(|s| (s, o.etag))))
}

// ---------- schedules ----------

fn seg(s: &str) -> String {
    s.replace('/', "%2F")
}

pub fn schedules_dir(env: &str) -> String {
    format!("data/{env}/schedules/")
}
pub fn schedule_dir(env: &str, name: &str) -> String {
    format!("{}{}/", schedules_dir(env), seg(name))
}
pub fn since_key(env: &str, name: &str, key: &str) -> String {
    format!("{}since/{}", schedule_dir(env, name), &sha(key)[..16])
}
/// Planned times are zero-padded so a listing sorts by time.
pub fn tick_key(env: &str, name: &str, planned: i64) -> String {
    format!("{}ticks/{planned:015}", schedule_dir(env, name))
}
pub fn last_key(env: &str, name: &str) -> String {
    format!("{}last", schedule_dir(env, name))
}

/// When this schedule (its key: name and when) was first seen; recorded now if never.
pub async fn schedule_since(store: &dyn ObjectStore, env: &str, name: &str, key: &str, now: i64) -> Result<i64> {
    let k = since_key(env, name, key);
    if let Some(o) = store.get(&k).await? {
        return Ok(serde_json::from_str::<serde_json::Value>(&o.body).ok().and_then(|v| v.get("since").and_then(|s| s.as_i64())).unwrap_or(now));
    }
    store.put_if_absent(&k, &json!({ "since": now, "key": key }).to_string()).await?;
    // Another server may have won: read what stands.
    Ok(store
        .get(&k)
        .await?
        .and_then(|o| serde_json::from_str::<serde_json::Value>(&o.body).ok())
        .and_then(|v| v.get("since").and_then(|s| s.as_i64()))
        .unwrap_or(now))
}

fn ticks_floor_key(env: &str, name: &str) -> String {
    format!("{}floor", schedule_dir(env, name))
}

/// A record of a planned time, which only goes forward.
async fn planned(store: &dyn ObjectStore, key: &str) -> Result<(Option<i64>, Option<String>)> {
    let Some(o) = store.get(key).await? else { return Ok((None, None)) };
    let at = serde_json::from_str::<serde_json::Value>(&o.body).ok().and_then(|v| v.get("planned")?.as_i64());
    Ok((at, Some(o.etag)))
}

/// Move such a record forward to `to` (never back).
async fn set_planned(store: &dyn ObjectStore, key: &str, to: i64) -> Result<()> {
    for _ in 0..20 {
        let (at, etag) = planned(store, key).await?;
        if at.is_some_and(|at| at >= to) || store.put_if_match(key, &json!({ "planned": to }).to_string(), etag.as_deref()).await?.is_some() {
            return Ok(());
        }
    }
    Ok(())
}

/// The planned time of a schedule's newest claimed run.
pub async fn last_planned(store: &dyn ObjectStore, env: &str, name: &str) -> Result<Option<i64>> {
    Ok(planned(store, &last_key(env, name)).await?.0)
}

pub async fn set_last_planned(store: &dyn ObjectStore, env: &str, name: &str, to: i64) -> Result<()> {
    set_planned(store, &last_key(env, name), to).await
}

/// The planned time up to which a schedule's runs are over, whether or not anything is left of them.
pub async fn ticks_floor(store: &dyn ObjectStore, env: &str, name: &str) -> Result<Option<i64>> {
    Ok(planned(store, &ticks_floor_key(env, name)).await?.0)
}

pub async fn raise_ticks_floor(store: &dyn ObjectStore, env: &str, name: &str, to: i64) -> Result<()> {
    set_planned(store, &ticks_floor_key(env, name), to).await
}

/// The newest runs of a schedule, newest first (for tooling: it lists the store).
pub async fn recent_ticks(store: &dyn ObjectStore, env: &str, name: &str, n: usize) -> Result<Vec<(i64, RunState)>> {
    let prefix = format!("{}ticks/", schedule_dir(env, name));
    let mut keys = store.list(&prefix).await?;
    keys.sort();
    keys.reverse();
    let mut out = vec![];
    for k in keys.into_iter().take(n) {
        let planned = k[prefix.len()..].trim_start_matches('0').parse::<i64>().unwrap_or(0);
        if let Some((s, _)) = get_state(store, &k).await? {
            out.push((planned, s));
        }
    }
    Ok(out)
}

// ---------- jobs ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct JobEntry {
    /// The function's hash when it was queued. It runs under the name this hash has, in
    /// the version current when it runs (see the server's background runner).
    #[serde(default)]
    pub f: String,
    #[serde(default)]
    pub arg: serde_json::Value,
    /// Not before this time.
    #[serde(default)]
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default)]
    pub enqueued: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hole: Option<bool>,
}

pub fn jobs_dir(env: &str) -> String {
    format!("data/{env}/jobs/")
}
pub fn head_key(env: &str) -> String {
    format!("{}head", jobs_dir(env))
}
pub fn floor_key(env: &str) -> String {
    format!("{}floor", jobs_dir(env))
}
fn later_dir(env: &str) -> String {
    format!("{}later/", jobs_dir(env))
}
fn later_key(env: &str, seq: i64, at: i64) -> String {
    format!("{}{at:015}-{seq}", later_dir(env))
}
pub fn entry_key(env: &str, seq: i64) -> String {
    format!("{}q/{seq}", jobs_dir(env))
}
pub fn job_state_key(env: &str, seq: i64) -> String {
    format!("{}s/{seq}", jobs_dir(env))
}
pub fn once_key(env: &str, key: &str) -> String {
    format!("{}once/{}", jobs_dir(env), sha(key))
}

/// The number in a record that only goes up, such as `head`, and its etag.
pub async fn counter(store: &dyn ObjectStore, key: &str) -> Result<(i64, Option<String>)> {
    Ok(match store.get(key).await? {
        Some(o) => (serde_json::from_str::<serde_json::Value>(&o.body).ok().and_then(|v| v.get("seq").and_then(|s| s.as_i64())).unwrap_or(0), Some(o.etag)),
        None => (0, None),
    })
}

/// Queue a job. The answer is its number, or None if another job that waits or runs has its key.
pub async fn enqueue(store: &dyn ObjectStore, env: &str, entry: &JobEntry) -> Result<Option<i64>> {
    let Some(key) = &entry.key else { return append(store, env, entry).await.map(Some) };
    let has = who_has(store, env, key).await?;
    if has.job.is_some() {
        return Ok(None);
    }
    let seq = append(store, env, entry).await?;
    if give_key(store, env, key, has, seq).await? {
        return Ok(Some(seq));
    }
    let dropped = RunState {
        state: "dropped".into(),
        by: None,
        lease: 0,
        finished: Some(entry.enqueued),
        error: Some("another job has its key".into()),
        ..RunState::running("", 0, entry.enqueued)
    };
    let sk = job_state_key(env, seq);
    let runs = !store.put_if_absent(&sk, &dropped.to_body()).await? && get_state(store, &sk).await?.is_some_and(|(s, _)| s.state != "dropped");
    // One that a server has started already did have the key in between.
    Ok(runs.then_some(seq))
}

/// Put a job at the end of the queue. The answer is its number.
async fn append(store: &dyn ObjectStore, env: &str, entry: &JobEntry) -> Result<i64> {
    let (hk, body) = (head_key(env), serde_json::to_string(entry).unwrap_or_default());
    loop {
        let (n, etag) = counter(store, &hk).await?;
        if store.put_if_match(&hk, &json!({ "seq": n + 1 }).to_string(), etag.as_deref()).await?.is_none() {
            continue;
        }
        // If something stands there, it is this entry, as the store's answer to an earlier try got
        // lost, or a hole.
        let k = entry_key(env, n + 1);
        if store.put_if_absent(&k, &body).await? || store.get(&k).await?.is_some_and(|o| o.body == body) {
            return Ok(n + 1);
        }
    }
}

/// A key's record.
struct Holder {
    /// The job that has the key: one that has not finished.
    job: Option<i64>,
    etag: Option<String>,
}

async fn who_has(store: &dyn ObjectStore, env: &str, key: &str) -> Result<Holder> {
    let Some(o) = store.get(&once_key(env, key)).await? else { return Ok(Holder { job: None, etag: None }) };
    // Older builds didn't write which job it is, and sometimes left the record behind.
    let job = serde_json::from_str::<serde_json::Value>(&o.body).ok().and_then(|v| v.get("job")?.as_i64());
    let job = match job {
        Some(seq) if !has_finished(store, env, seq).await? => Some(seq),
        _ => None,
    };
    Ok(Holder { job, etag: Some(o.etag) })
}

async fn has_finished(store: &dyn ObjectStore, env: &str, seq: i64) -> Result<bool> {
    let (sk, ek) = (job_state_key(env, seq), entry_key(env, seq));
    let (state, entry, (floor, _)) = futures::try_join!(get_state(store, &sk), store.get(&ek), floor(store, env))?;
    // Nothing is left of a job that finished a while ago (ended.rs).
    Ok(state.is_some_and(|(s, _)| s.finished_state()) || floor.seq >= seq || (floor.past >= seq && entry.is_none()))
}

/// Give a key to the job `seq`, unless another one has it: false. `has` is its record, as just read.
async fn give_key(store: &dyn ObjectStore, env: &str, key: &str, mut has: Holder, seq: i64) -> Result<bool> {
    let (k, body) = (once_key(env, key), json!({ "job": seq }).to_string());
    while has.job.is_none() {
        if store.put_if_match(&k, &body, has.etag.as_deref()).await?.is_some() {
            return Ok(true);
        }
        has = who_has(store, env, key).await?;
    }
    Ok(has.job == Some(seq))
}

/// Whether a job may start: it has its key, or none was given. A key that nobody has goes to it.
pub async fn has_key(store: &dyn ObjectStore, env: &str, entry: &JobEntry, seq: i64) -> Result<bool> {
    let Some(key) = &entry.key else { return Ok(true) };
    give_key(store, env, key, who_has(store, env, key).await?, seq).await
}

/// Take a job's key from it: before the job is recorded as finished, as another job can have the
/// key from then on.
pub async fn release_key(store: &dyn ObjectStore, env: &str, entry: &JobEntry, seq: i64) -> Result<()> {
    if let Some(key) = &entry.key
        && who_has(store, env, key).await?.job == Some(seq)
    {
        store.delete(&once_key(env, key)).await?;
    }
    Ok(())
}

pub async fn get_entry(store: &dyn ObjectStore, env: &str, seq: i64) -> Result<Option<JobEntry>> {
    Ok(store.get(&entry_key(env, seq)).await?.and_then(|o| nested::from_str(&o.body).ok()))
}

/// Fill a hole a writer left (create-only: the real entry and the filler cannot both land).
pub async fn fill_hole(store: &dyn ObjectStore, env: &str, seq: i64) -> Result<()> {
    store.put_if_absent(&entry_key(env, seq), &json!({ "hole": true }).to_string()).await?;
    Ok(())
}

/// How far the queue is worked off, for a server that begins with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Floor {
    /// Every job up to this one has finished.
    #[serde(default)]
    pub seq: i64,
    /// Every job up to this one has finished, or is on the list of those that wait for their time.
    #[serde(default)]
    pub past: i64,
}

/// The floor and its etag.
pub async fn floor(store: &dyn ObjectStore, env: &str) -> Result<(Floor, Option<String>)> {
    let Some(o) = store.get(&floor_key(env)).await? else { return Ok((Floor::default(), None)) };
    let floor: Floor = serde_json::from_str(&o.body).unwrap_or_default();
    // Older builds have no such list, and write `seq` alone.
    Ok((Floor { past: floor.past.max(floor.seq), ..floor }, Some(o.etag)))
}

/// Move the floor up to `to` (never down).
pub async fn raise_floor(store: &dyn ObjectStore, env: &str, to: Floor) -> Result<()> {
    let k = floor_key(env);
    for _ in 0..20 {
        let (now, etag) = floor(store, env).await?;
        let next = Floor { seq: now.seq.max(to.seq), past: now.past.max(to.past) };
        if next == now || store.put_if_match(&k, &serde_json::to_string(&next).unwrap_or_default(), etag.as_deref()).await?.is_some() {
            return Ok(());
        }
    }
    Ok(())
}

/// Put a job on the list of those that wait for their time.
pub async fn put_later(store: &dyn ObjectStore, env: &str, seq: i64, at: i64) -> Result<()> {
    store.put_if_absent(&later_key(env, seq, at), "{}").await?;
    Ok(())
}

/// Take a job that has finished off that list.
pub async fn drop_later(store: &dyn ObjectStore, env: &str, seq: i64, at: i64) -> Result<()> {
    store.delete(&later_key(env, seq, at)).await?;
    Ok(())
}

/// That list: the number of each job, and its time. Some may have finished.
pub async fn list_later(store: &dyn ObjectStore, env: &str) -> Result<Vec<(i64, i64)>> {
    let dir = later_dir(env);
    let read = |k: &String| {
        let (at, seq) = k.strip_prefix(&dir)?.split_once('-')?;
        Some((seq.parse().ok()?, at.parse().ok()?))
    };
    Ok(store.list(&dir).await?.iter().filter_map(read).collect())
}

/// A job that has not finished, for tooling and promote's checks.
#[derive(Clone, Debug)]
pub struct Pending {
    pub seq: i64,
    pub entry: JobEntry,
    pub state: Option<RunState>,
}

/// How many jobs are read at once (a bucket answers each read after a round trip).
pub const READS: usize = 32;

/// A queued job's entry and state; None for a missing entry or a hole.
async fn read_job(store: &dyn ObjectStore, env: &str, seq: i64) -> Result<Option<Pending>> {
    // The state first: of a job that has finished the entry goes before it (ended.rs), and one that
    // has an entry and no state waits.
    let state = get_state(store, &job_state_key(env, seq)).await?.map(|(s, _)| s);
    let entry = get_entry(store, env, seq).await?.filter(|e| e.hole != Some(true));
    Ok(entry.map(|entry| Pending { seq, entry, state }))
}

/// Every job that has not finished, oldest first.
pub async fn pending(store: &dyn ObjectStore, env: &str) -> Result<Vec<Pending>> {
    // The floor first: what it has passed by now is on the list.
    let (floor, _) = floor(store, env).await?;
    let hk = head_key(env);
    let ((head, _), later) = futures::try_join!(counter(store, &hk), list_later(store, env))?;
    let mut seqs: Vec<i64> = later.into_iter().map(|(seq, _)| seq).filter(|seq| *seq <= floor.past).collect();
    seqs.sort_unstable();
    seqs.extend(floor.past + 1..=head);
    let mut out = vec![];
    for chunk in seqs.chunks(READS) {
        let jobs = futures::future::try_join_all(chunk.iter().map(|seq| read_job(store, env, *seq))).await?;
        out.extend(jobs.into_iter().flatten().filter(|p| !p.state.as_ref().is_some_and(RunState::finished_state)));
    }
    Ok(out)
}

/// A job, if it failed.
async fn read_failed(store: &dyn ObjectStore, env: &str, seq: i64) -> Result<Option<Pending>> {
    if let Some((s, _)) = get_state(store, &job_state_key(env, seq)).await?
        && s.state == "failed"
        && let Some(entry) = get_entry(store, env, seq).await?
    {
        return Ok(Some(Pending { seq, entry, state: Some(s) }));
    }
    Ok(None)
}

/// Every job that failed and was neither dropped nor retried, oldest first. It reads the state of
/// every job of which anything is left.
async fn failed(store: &dyn ObjectStore, env: &str) -> Result<Vec<Pending>> {
    let keys = store.list(&format!("{}s/", jobs_dir(env))).await?;
    let mut seqs: Vec<i64> = keys.iter().filter_map(|k| k.rsplit('/').next()?.parse().ok()).collect();
    seqs.sort_unstable();
    let mut out = vec![];
    for chunk in seqs.chunks(READS) {
        out.extend(futures::future::try_join_all(chunk.iter().map(|seq| read_failed(store, env, *seq))).await?.into_iter().flatten());
    }
    Ok(out)
}

/// Every job that has not finished, and the failed ones, oldest first.
pub async fn scan(store: &dyn ObjectStore, env: &str) -> Result<(Vec<Pending>, Vec<Pending>)> {
    futures::try_join!(pending(store, env), failed(store, env))
}

/// Change a job's state with a compare-and-swap (for `shadow jobs retry|drop`). False if it changed under us.
pub async fn set_job_state(store: &dyn ObjectStore, env: &str, seq: i64, f: impl Fn(Option<RunState>) -> Option<RunState>) -> Result<bool> {
    let k = job_state_key(env, seq);
    for _ in 0..20 {
        let cur = store.get(&k).await?;
        let before = cur.as_ref().and_then(|o| parse_state(&o.body));
        let Some(next) = f(before) else { return Ok(false) };
        if store.put_if_match(&k, &next.to_body(), cur.as_ref().map(|o| o.etag.as_str())).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

// ---------- workflows ----------

/// What a workflow run started with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FlowStart {
    /// The function's hash: the run stays on it (it is never looked up by name again).
    pub f: String,
    pub arg: serde_json::Value,
    pub started: i64,
    /// The signals that its code can wait for ([`crate::durable::signals_of`]).
    #[serde(default)]
    pub signals: BTreeSet<String>,
    /// Set in every new run ([`crate::durable::Journal::nests`]).
    #[serde(default)]
    pub nests: bool,
}

pub fn flows_dir(env: &str) -> String {
    format!("data/{env}/workflows/")
}
pub fn active_key(env: &str, id: &str) -> String {
    format!("{}active/{id}", flows_dir(env))
}
pub fn run_dir(env: &str, id: &str) -> String {
    format!("{}runs/{id}/", flows_dir(env))
}
pub fn flow_start_key(env: &str, id: &str) -> String {
    format!("{}start", run_dir(env, id))
}
pub fn flow_state_key(env: &str, id: &str) -> String {
    format!("{}state", run_dir(env, id))
}
pub fn entry_pos_key(env: &str, id: &str, pos: &str) -> String {
    format!("{}j/{}", run_dir(env, id), seg(pos))
}
pub fn signal_key(env: &str, id: &str, name: &str, n: u32) -> String {
    format!("{}signals/{}/{n:09}", run_dir(env, id), seg(name))
}

/// Whether a run id is one this runtime makes (so it can name a store key).
pub fn run_id_ok(id: &str) -> bool {
    id.len() <= 64 && id.starts_with("wf_") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Start a run: its start record, its state (ready), and its place in the active list.
pub async fn start_flow(store: &dyn ObjectStore, env: &str, id: &str, start: &FlowStart) -> Result<()> {
    store.put_if_absent(&flow_start_key(env, id), &serde_json::to_string(start).unwrap_or_default()).await?;
    let ready = RunState { state: "ready".into(), attempt: 0, by: None, lease: 0, started: start.started, ..RunState::running("", 0, start.started) };
    store.put_if_absent(&flow_state_key(env, id), &ready.to_body()).await?;
    store.put_if_absent(&active_key(env, id), &json!({ "started": start.started }).to_string()).await?;
    Ok(())
}

pub async fn flow_start(store: &dyn ObjectStore, env: &str, id: &str) -> Result<Option<FlowStart>> {
    Ok(store.get(&flow_start_key(env, id)).await?.and_then(|o| nested::from_str(&o.body).ok()))
}

/// Runs that have not ended.
pub async fn active_flows(store: &dyn ObjectStore, env: &str) -> Result<Vec<String>> {
    let prefix = format!("{}active/", flows_dir(env));
    let mut ids: Vec<String> = store.list(&prefix).await?.into_iter().filter_map(|k| k.strip_prefix(&prefix).map(str::to_string)).collect();
    ids.sort();
    Ok(ids)
}

/// Take a run off the active list (it ended).
pub async fn end_flow(store: &dyn ObjectStore, env: &str, id: &str) -> Result<()> {
    store.delete(&active_key(env, id)).await?;
    Ok(())
}

/// A run's journal so far, by position.
pub async fn flow_journal(store: &dyn ObjectStore, env: &str, id: &str) -> Result<Vec<(String, crate::durable::Entry)>> {
    let prefix = format!("{}j/", run_dir(env, id));
    let keys = store.list(&prefix).await?;
    let mut out = Vec::with_capacity(keys.len());
    for chunk in keys.chunks(READS) {
        let got = futures::future::join_all(chunk.iter().map(|k| store.get(k))).await;
        for (k, o) in chunk.iter().zip(got) {
            if let Some(o) = o?
                && let Ok(e) = nested::from_str::<crate::durable::Entry>(&o.body)
            {
                let pos = k[prefix.len()..].replace("%2F", "/");
                out.push((pos, e));
            }
        }
    }
    Ok(out)
}

/// Record a journal entry; create-only unless `replace`. The entry that stands is returned.
pub async fn put_flow_entry(
    store: &dyn ObjectStore,
    env: &str,
    id: &str,
    pos: &str,
    e: &crate::durable::Entry,
    replace: bool,
) -> Result<crate::durable::Entry> {
    let k = entry_pos_key(env, id, pos);
    let body = serde_json::to_string(e).unwrap_or_default();
    if replace {
        for _ in 0..20 {
            let cur = store.get(&k).await?;
            if store.put_if_match(&k, &body, cur.as_ref().map(|o| o.etag.as_str())).await?.is_some() {
                return Ok(e.clone());
            }
        }
        return Err(StoreError::Store(format!("{k} kept changing")));
    }
    if store.put_if_absent(&k, &body).await? {
        return Ok(e.clone());
    }
    Ok(store.get(&k).await?.and_then(|o| nested::from_str(&o.body).ok()).unwrap_or_else(|| e.clone()))
}

/// The nth send of a signal to a run, if it has come.
pub async fn flow_signal(store: &dyn ObjectStore, env: &str, id: &str, name: &str, n: u32) -> Result<Option<serde_json::Value>> {
    Ok(store.get(&signal_key(env, id, name, n)).await?.and_then(|o| nested::from_str::<serde_json::Value>(&o.body).ok()).and_then(|v| v.get("v").cloned()))
}

/// What came of sending a signal to a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Yes,
    /// There is no such run, or it has ended.
    NoRun,
    /// The code that the run started on has no such signal, or sends something else with it.
    NotForIt,
}

/// Send a signal to a run. A sleeping run that waits for it is woken.
pub async fn send_flow_signal(store: &dyn ObjectStore, env: &str, id: &str, name: &str, value: &serde_json::Value, now: i64) -> Result<Sent> {
    let sk = flow_state_key(env, id);
    let (state, start) = futures::try_join!(get_state(store, &sk), flow_start(store, env, id))?;
    match (state, start) {
        (Some((s, _)), Some(start)) if !s.finished_state() => {
            if !start.signals.contains(name) {
                return Ok(Sent::NotForIt);
            }
        }
        _ => return Ok(Sent::NoRun),
    }
    let prefix = format!("{}signals/{}/", run_dir(env, id), seg(name));
    let mut n = store.list(&prefix).await?.len() as u32 + 1;
    let body = json!({ "v": value, "at": now }).to_string();
    while !store.put_if_absent(&signal_key(env, id, name, n), &body).await? {
        n += 1;
    }
    wake_flow(store, env, id, |s| s.waits.iter().any(|(w, _)| w == name)).await?;
    Ok(Sent::Yes)
}

/// Move a sleeping run to ready if `wakes` says so.
pub async fn wake_flow(store: &dyn ObjectStore, env: &str, id: &str, wakes: impl Fn(&RunState) -> bool) -> Result<bool> {
    let sk = flow_state_key(env, id);
    for _ in 0..20 {
        let Some((s, etag)) = get_state(store, &sk).await? else { return Ok(false) };
        if s.state != "sleeping" || !wakes(&s) {
            return Ok(false);
        }
        let ready = RunState { state: "ready".into(), ..s };
        if store.put_if_match(&sk, &ready.to_body(), Some(&etag)).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_store::MemoryStore;

    #[tokio::test]
    async fn enqueue_once_and_scan() {
        let s = MemoryStore::new();
        let e = |key: Option<&str>| JobEntry { f: "sh1_x".into(), arg: json!(1), at: 0, key: key.map(str::to_string), enqueued: 5, hole: None };
        assert_eq!(enqueue(&s, "dev", &e(None)).await.unwrap(), Some(1));
        assert_eq!(enqueue(&s, "dev", &e(Some("k"))).await.unwrap(), Some(2));
        assert_eq!(enqueue(&s, "dev", &e(Some("k"))).await.unwrap(), None);
        let (p, f) = scan(&s, "dev").await.unwrap();
        assert_eq!(p.len(), 2);
        assert!(f.is_empty());
        assert!(set_job_state(&s, "dev", 1, |_| Some(RunState { state: "failed".into(), ..RunState::running("m", 5, 0) })).await.unwrap());
        let (p, f) = scan(&s, "dev").await.unwrap();
        assert_eq!((p.len(), f.len()), (1, 1));
        assert_eq!(backoff_ms(1), 10_000);
        assert_eq!(backoff_ms(3), 40_000);
        assert_eq!(backoff_ms(40), 3_600_000);
    }

    #[tokio::test]
    async fn workflow_signals_wake_a_sleeping_run() {
        let s = MemoryStore::new();
        let id = "wf_1_abc";
        assert!(run_id_ok(id) && !run_id_ok("wf_../x") && !run_id_ok("job_1"));
        let signals = ["ok".to_string(), "other".to_string()].into();
        start_flow(&s, "dev", id, &FlowStart { f: "sh1_f".into(), arg: json!("x"), started: 5, signals, nests: true }).await.unwrap();
        assert_eq!(active_flows(&s, "dev").await.unwrap(), vec![id.to_string()]);
        let (st, _) = get_state(&s, &flow_state_key("dev", id)).await.unwrap().unwrap();
        assert!(st.claimable(0));
        // Sleeping on "ok": a send of another signal doesn't wake it; one of "ok" does.
        set_job_state_at(&s, &flow_state_key("dev", id), RunState { state: "sleeping".into(), wake: Some(1000), waits: vec![("ok".into(), 1)], ..st }).await;
        let send = |id: &'static str, name: &'static str, value, now| {
            let s = &s;
            async move { send_flow_signal(s, "dev", id, name, &value, now).await.unwrap() }
        };
        assert_eq!(send(id, "other", json!(1), 6).await, Sent::Yes);
        assert_eq!(get_state(&s, &flow_state_key("dev", id)).await.unwrap().unwrap().0.state, "sleeping");
        // One that its code doesn't have is not kept for it.
        assert_eq!(send(id, "new", json!(1), 6).await, Sent::NotForIt);
        assert_eq!(flow_signal(&s, "dev", id, "new", 1).await.unwrap(), None);
        assert_eq!(send(id, "ok", json!(true), 7).await, Sent::Yes);
        assert_eq!(send(id, "ok", json!(false), 8).await, Sent::Yes);
        assert_eq!(get_state(&s, &flow_state_key("dev", id)).await.unwrap().unwrap().0.state, "ready");
        assert_eq!(flow_signal(&s, "dev", id, "ok", 1).await.unwrap(), Some(json!(true)));
        assert_eq!(flow_signal(&s, "dev", id, "ok", 2).await.unwrap(), Some(json!(false)));
        assert_eq!(flow_signal(&s, "dev", id, "ok", 3).await.unwrap(), None);
        // A journal entry: create-only, the first stands.
        let e = |op: &str| crate::durable::Entry { op: op.into(), ..Default::default() };
        assert_eq!(put_flow_entry(&s, "dev", id, "1.2#3", &e("Db.put"), false).await.unwrap().op, "Db.put");
        assert_eq!(put_flow_entry(&s, "dev", id, "1.2#3", &e("Db.get"), false).await.unwrap().op, "Db.put");
        assert_eq!(flow_journal(&s, "dev", id).await.unwrap(), vec![("1.2#3".to_string(), e("Db.put"))]);
        // An ended run takes no signals.
        end_flow(&s, "dev", id).await.unwrap();
        set_job_state_at(&s, &flow_state_key("dev", id), RunState { state: "done".into(), ..RunState::running("m", 1, 0) }).await;
        assert_eq!(send(id, "ok", json!(true), 9).await, Sent::NoRun);
        assert!(active_flows(&s, "dev").await.unwrap().is_empty());
        assert_eq!(send("wf_none", "ok", json!(true), 9).await, Sent::NoRun);
    }

    async fn set_job_state_at(s: &MemoryStore, k: &str, next: RunState) {
        let cur = s.get(k).await.unwrap();
        s.put_if_match(k, &next.to_body(), cur.as_ref().map(|o| o.etag.as_str())).await.unwrap().unwrap();
    }
}
