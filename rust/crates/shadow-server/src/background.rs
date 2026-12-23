//! The background runner: schedules and jobs, run by the app's own servers.
//!
//! Every server of an environment runs this loop: once a second, when something falls due that it
//! knows of, and as soon as this server queues a job or has room for another run. Servers
//! coordinate only through
//! the environment's store (see shadow_runtime::background): a run is claimed with a
//! create-only write, held with a lease the runner renews, and taken over by another
//! server when the lease runs out. Nothing here goes through a Hub, so schedules and
//! jobs keep running on the version already loaded when the Hub can't be reached.
//!
//! Versions follow one rule: new work starts on the version that is current. A
//! schedule's run and a queued job have not started yet, so each runs the code the
//! environment serves when it starts. Like a request, if the pointer moves before
//! its first write, it starts again on the new version. A job runs the function
//! under the name its hash had when it was queued, as that name is now. The promote says in the
//! environment's record which code that is (shadow_deploy::jobs), as people reviewed it. Only if
//! it takes an argument of another type, or no version kept queues such jobs, does a job run the
//! code it was queued with: promote refuses such a change while jobs wait, but a workflow or a
//! request on the old version can queue one afterwards.

use crate::claim::{Claim, until_answered};
use crate::handler::{now_ms, rand36};
use crate::server::{Gated, Held, RESTART, State, background_runtime, error_id, failure, sig_params};
use shadow_codebase::{Takes, is_store_err, readable};
use shadow_core::StoredObject;
use shadow_core::ast::Def;
use shadow_core::hash::short_hash;
use shadow_core::log::{Level, Line};
use shadow_core::nested;
use shadow_deploy::records::EnvRecord;
use shadow_runtime::background::{
    Floor, HOLE_MS, JOB_ATTEMPTS, JobEntry, LATER_MS, LEASE_MS, READS, RunState, TICK_ATTEMPTS, active_flows, backoff_ms, counter, drop_later, end_flow,
    fill_hole, floor, flow_journal, flow_signal, flow_start, flow_state_key, get_entry, get_state, has_key, head_key, job_state_key, last_planned, list_later,
    parse_state, put_flow_entry, put_later, raise_floor, release_key, schedule_since, set_last_planned, tick_key, wake_flow,
};
use shadow_runtime::co::co_await;
use shadow_runtime::durable::{Entry, Journal};
use shadow_runtime::eval::{Defs, Error};
use shadow_runtime::schedule;
use shadow_runtime::value::{Value, from_json};
use shadow_store::{ObjectStore, StoreError};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore};

/// How often a queue is looked into that nothing the environment grants can add to.
const LEFTOVERS: Duration = Duration::from_secs(60);

/// Between being told of new work and looking for it, so that many jobs queued at once take one look.
const GATHER: Duration = Duration::from_millis(5);
/// How often at most a server says how far the queue is worked off, while it works on it.
const RAISE: Duration = Duration::from_secs(1);

/// How long the servers that ran something when the store went away have to renew their leases once
/// it is back.
const GRACE_MS: i64 = LEASE_MS / 3;

/// What this server remembers between passes (all of it can be rebuilt from the store).
pub(crate) struct Runner {
    machine: String,
    /// Schedule key -> when it was first seen.
    since: Mutex<HashMap<String, i64>>,
    /// Schedule key -> the newest planned run known to be finished.
    done_upto: Mutex<HashMap<String, i64>>,
    /// Ticks and jobs running on this server.
    running: Mutex<HashSet<String>>,
    /// Jobs that finished on this server, until the queue is told.
    finished: Mutex<HashSet<i64>>,
    /// Workflow runs that have ended, but that the store still has on its list of the others.
    ended: Mutex<HashSet<String>>,
    /// When a pass last failed, as every pass does while the store is away.
    failed: AtomicI64,
    /// Runs whose lease has run out, and since when that is known here. Kept only after a pass failed.
    late: Mutex<HashMap<String, i64>>,
    /// The effect that adds to a queue -> when nothing waited in it.
    empty: Mutex<HashMap<&'static str, Instant>>,
    permits: Arc<Semaphore>,
    /// When the first thing falls due that the last pass found waiting for its time.
    next: Mutex<Option<i64>>,
    /// Told when this server queues work or a run here ends.
    wake: Arc<Notify>,
}

impl Runner {
    fn new(machine: String, concurrency: usize, wake: Arc<Notify>) -> Runner {
        Runner {
            machine,
            since: Mutex::new(HashMap::new()),
            done_upto: Mutex::new(HashMap::new()),
            running: Mutex::new(HashSet::new()),
            finished: Mutex::new(HashSet::new()),
            ended: Mutex::new(HashSet::new()),
            failed: AtomicI64::new(0),
            late: Mutex::new(HashMap::new()),
            empty: Mutex::new(HashMap::new()),
            permits: Arc::new(Semaphore::new(concurrency.max(1))),
            next: Mutex::new(None),
            wake,
        }
    }

    /// Whether to start the run at `key` now. One that another server was at is taken over when its
    /// lease has run out. Right after the store was away that says little, since nobody could
    /// renew one, so its server gets a while to.
    fn takes(&self, key: &str, s: &RunState, now: i64) -> bool {
        if s.state != "running" || !s.claimable(now) {
            return s.claimable(now);
        }
        let mut late = self.late.lock().unwrap();
        if now - self.failed.load(Relaxed) > GRACE_MS {
            late.clear();
            return true;
        }
        now - *late.entry(key.to_string()).or_insert(now) > GRACE_MS
    }

    /// Something waits until `at`.
    fn due(&self, at: i64) {
        let mut next = self.next.lock().unwrap();
        *next = Some(next.map_or(at, |n| n.min(at)));
    }

    /// How long to wait for the next pass: until something falls due, but no longer than `every`.
    fn wait(&self, every: Duration) -> Duration {
        let next = *self.next.lock().unwrap();
        next.map_or(every, |at| Duration::from_millis((at - now_ms()).max(1) as u64).min(every))
    }

    /// Whether to look into the queue that `effect` adds to. In every pass if the environment
    /// grants it, since a request on any server may just have added something. If not, only what was
    /// left there before the grant went still has to run: once nothing waits, a look a minute will
    /// do. (A look is two or three calls of the app's store, which a bucket charges for.)
    fn looks_for(&self, effect: &'static str, held: &Held) -> bool {
        held.rec.config.grants.iter().any(|g| g == effect) || self.empty.lock().unwrap().get(effect).is_none_or(|at| at.elapsed() >= LEFTOVERS)
    }

    /// A look into the queue `effect` adds to found something waiting, or nothing.
    fn looked(&self, effect: &'static str, waits: bool) {
        let mut empty = self.empty.lock().unwrap();
        if waits {
            empty.remove(effect);
        } else {
            empty.insert(effect, Instant::now());
        }
    }
}

/// What one run of code did.
enum RunOut {
    Done(String),
    Failed {
        hash: String,
        error: String,
    },
    /// The code it would run is gone from the version served (a schedule removed, a job's function renamed).
    Gone(String),
    /// It didn't begin, because the store didn't say what to run.
    Unread(String),
}

impl RunOut {
    /// It didn't begin, because of this.
    fn without(e: Error) -> RunOut {
        if is_store_err(&e) { RunOut::Unread(e.message()) } else { RunOut::Gone(e.message()) }
    }
}

/// The record of a run that failed: tried again later, unless this was the last of its `tries`.
fn failed(claim: &RunState, tries: u32, hash: Option<String>, error: String) -> RunState {
    let now = now_ms();
    let next = RunState { hash, error: Some(error), ..claim.clone() };
    if claim.attempt < tries {
        RunState { state: "retry".into(), retry_at: Some(now + backoff_ms(claim.attempt)), ..next }
    } else {
        RunState { state: "failed".into(), finished: Some(now), ..next }
    }
}

/// The record of one that didn't begin, because the store gave no answer: that is no try.
fn waits(claim: &RunState, error: String) -> RunState {
    RunState { state: "retry".into(), attempt: claim.attempt - 1, retry_at: Some(now_ms() + backoff_ms(1)), error: Some(error), ..claim.clone() }
}

/// What to run: a schedule (by name, found in the served entries) or a job (by the hash it was queued with).
#[derive(Clone)]
enum Target {
    Schedule { name: String, planned: i64 },
    Job { entry: JobEntry, seq: i64 },
}

impl Target {
    fn label(&self) -> String {
        match self {
            Target::Schedule { name, .. } => format!("schedule {name}"),
            Target::Job { seq, .. } => format!("job {seq}"),
        }
    }

    /// The line of the log with what programs find it by.
    fn field(&self, line: Line) -> Line {
        match self {
            Target::Schedule { name, .. } => line.with("schedule", name.as_str()),
            Target::Job { seq, .. } => line.with("job", *seq),
        }
    }

    fn line(&self, level: Level, message: String) -> Line {
        self.field(Line::new(level, message))
    }
}

pub(crate) fn spawn(st: &Arc<State>, every_ms: u64, concurrency: usize) {
    if every_ms == 0 {
        return;
    }
    let machine = std::env::var("FLY_MACHINE_ID").unwrap_or_else(|_| format!("m-{}", rand36()));
    let runner = Arc::new(Runner::new(machine, concurrency, st.handler.queued.clone()));
    let weak = Arc::downgrade(st);
    let mut stop = st.stop.subscribe();
    let every = Duration::from_millis(every_ms.max(10));
    tokio::spawn(async move {
        let mut queue = Queue::default();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(runner.wait(every)) => {}
                _ = runner.wake.notified() => tokio::time::sleep(GATHER).await,
                _ = crate::server::stopped(&mut stop) => break,
            }
            let Some(st) = weak.upgrade() else { break };
            *runner.next.lock().unwrap() = None;
            if let Err(e) = pass(&st, &runner, &mut queue).await {
                runner.failed.store(now_ms(), Relaxed);
                st.log.warn(format!("background runner: {e}"));
            }
        }
    });
}

async fn pass(st: &Arc<State>, r: &Arc<Runner>, q: &mut Queue) -> Result<(), String> {
    let Some(held) = st.current() else { return Ok(()) };
    if held.rec.ns.is_none() {
        return Ok(());
    }
    schedules(st, r, &held).await.map_err(|e| e.to_string())?;
    if r.looks_for("Jobs", &held) {
        if let Err(e) = forward(st).await {
            st.log.warn(format!("background runner: jobs queued in the database: {e}"));
        }
        r.looked("Jobs", jobs(st, r, q).await.map_err(|e| e.to_string())?);
    }
    if r.looks_for("Workflows", &held) {
        r.looked("Workflows", workflows(st, r).await.map_err(|e| e.to_string())?);
    }
    Ok(())
}

// ---------- jobs queued by transactions ----------

/// Jobs that transactions queued in the SQL database, which went in with their writes: into
/// the queue, each then forgotten. A crash between the two queues the job again when this
/// runs next, unless it is still waiting (a job may run more than once, as after a retry).
async fn forward(st: &Arc<State>) -> Result<(), String> {
    let Some(sql) = st.handler.sql.clone() else { return Ok(()) };
    let s2 = sql.clone();
    let rows = st.pool.run(move || s2.queued_jobs(200)).await?.map_err(|e| e.message())?;
    for (id, job) in rows {
        match nested::from_str::<JobEntry>(&job) {
            Ok(mut entry) => {
                let now = now_ms();
                if entry.at == 0 {
                    entry.at = now;
                }
                entry.enqueued = now;
                shadow_runtime::background::enqueue(st.store.as_ref(), &st.env, &entry).await.map_err(|e| e.to_string())?;
            }
            Err(e) => st.log.error(format!("background runner: job {id} queued in the database does not read back ({e}); dropped")),
        }
        let s2 = sql.clone();
        st.pool.run(move || s2.forget_job(&id)).await?.map_err(|e| e.message())?;
    }
    Ok(())
}

// ---------- schedules ----------

async fn schedules(st: &Arc<State>, r: &Arc<Runner>, held: &Held) -> Result<(), StoreError> {
    let store = st.store.clone();
    let env = st.env.clone();
    let now = now_ms();
    for key in held.rec.entries.keys().filter(|k| schedule::is_schedule_key(k)) {
        let Some((name, when)) = schedule::split_key(key) else { continue };
        let Ok(sch) = schedule::parse(when) else { continue };
        let cached = r.since.lock().unwrap().get(key).copied();
        let since = match cached {
            Some(s) => s,
            None => {
                let s = schedule_since(store.as_ref(), &env, name, key, now).await?;
                r.since.lock().unwrap().insert(key.clone(), s);
                s
            }
        };
        let Some(due) = sch.latest_due(since, now) else { continue };
        if r.done_upto.lock().unwrap().get(key).is_some_and(|d| *d >= due) {
            continue;
        }
        let tk = tick_key(&env, name, due);
        if r.running.lock().unwrap().contains(&tk) {
            continue;
        }
        let target = Target::Schedule { name: name.to_string(), planned: due };
        match store.get(&tk).await? {
            None => {
                // One run at a time: if the run before is still going, this one is skipped.
                if let Some((last, _)) = last_planned(store.as_ref(), &env, name).await?
                    && last < due
                    && let Some((prev, _)) = get_state(store.as_ref(), &tick_key(&env, name, last)).await?
                    && prev.state == "running"
                    && prev.lease >= now
                {
                    let skipped = RunState {
                        state: "skipped".into(),
                        finished: Some(now),
                        error: Some(format!("the run planned for {} was still going", sch.local(last))),
                        ..RunState::running(&r.machine, 0, now)
                    };
                    store.put_if_absent(&tk, &skipped.to_body()).await?;
                    r.done_upto.lock().unwrap().insert(key.clone(), due);
                    continue;
                }
                let Ok(permit) = r.permits.clone().try_acquire_owned() else { return Ok(()) };
                let claim = RunState::running(&r.machine, 1, now);
                if let Some(etag) = store.put_if_match(&tk, &claim.to_body(), None).await? {
                    let noted = set_last_planned(store.as_ref(), &env, name, due).await;
                    start(st, r, tk, etag, claim, target, permit);
                    noted?;
                }
            }
            Some(o) => {
                let Some(s) = parse_state(&o.body) else { continue };
                if s.finished_state() {
                    r.done_upto.lock().unwrap().insert(key.clone(), due);
                } else if r.takes(&tk, &s, now) {
                    let Ok(permit) = r.permits.clone().try_acquire_owned() else { return Ok(()) };
                    take_over(st, r, tk, o.etag, s, TICK_ATTEMPTS, target, permit).await?;
                }
            }
        }
    }
    Ok(())
}

// ---------- jobs ----------

/// The queue, as far as this server has gone through it.
#[derive(Default)]
struct Queue {
    /// Every job up to this one has finished, or is in `open` or `later`.
    seen: i64,
    open: BTreeMap<i64, Open>,
    /// Jobs that wait for their time, with it, and that the store has on its list of those.
    later: BTreeSet<(i64, i64)>,
    /// How far the store says that the queue is worked off.
    floor: Floor,
    /// When it was told that last.
    raised: Option<Instant>,
}

/// A job that has not finished, as far as this server knows.
#[derive(Default)]
struct Open {
    /// When to look at it.
    at: i64,
    /// Left out while it waits, as it may be large.
    entry: Option<JobEntry>,
    /// What stood in the place of its state when its entry was read, for the first look at it.
    state: Option<Option<StoredObject>>,
    /// Since when nothing stands at its number.
    missing: Option<i64>,
    /// It is on the store's list, with this time.
    listed: Option<i64>,
}

impl Queue {
    /// Go on from where the servers have got to, if that is further than this one.
    async fn catch_up(&mut self, store: &dyn ObjectStore, env: &str) -> Result<(), StoreError> {
        // The floor first: what it has passed by now is on the list.
        let (floor, _) = floor(store, env).await?;
        if floor.past > self.seen {
            let waits = list_later(store, env).await?.into_iter().filter(|(seq, _)| (self.seen + 1..=floor.past).contains(seq));
            self.later.extend(waits.map(|(seq, at)| (at, seq)));
            self.seen = floor.past;
        }
        self.floor = floor;
        Ok(())
    }

    /// Read the jobs that come next.
    async fn read_on(&mut self, store: &dyn ObjectStore, env: &str, head: i64) -> Result<(), StoreError> {
        let read = async |seq: i64| {
            let sk = job_state_key(env, seq);
            let (entry, state) = futures::try_join!(get_entry(store, env, seq), store.get(&sk))?;
            Ok::<_, StoreError>((seq, Open { entry, state: Some(state), ..Open::default() }))
        };
        for (seq, job) in futures::future::try_join_all((self.seen + 1..=head).take(READS).map(read)).await? {
            self.open.insert(seq, job);
            self.seen = seq;
        }
        Ok(())
    }

    /// Put jobs that wait long on the store's list, some at a time. Answers whether that was all.
    async fn put_aside(&mut self, store: &dyn ObjectStore, env: &str) -> Result<bool, StoreError> {
        let far = now_ms() + LATER_MS;
        let long = |(seq, job): (&i64, &Open)| (job.at > far && job.listed.is_none()).then_some((job.at, *seq));
        let mut waits: Vec<(i64, i64)> = self.open.iter().filter_map(long).collect();
        let all = waits.len() <= READS;
        waits.truncate(READS);
        futures::future::try_join_all(waits.iter().map(|(at, seq)| put_later(store, env, *seq, *at))).await?;
        for (at, seq) in waits {
            self.open.remove(&seq);
            self.later.insert((at, seq));
        }
        Ok(all)
    }

    /// Tell the store how far the queue is worked off, if that is further than it says.
    async fn raise(&mut self, store: &dyn ObjectStore, env: &str) -> Result<(), StoreError> {
        let before = |seq: Option<i64>| seq.map_or(self.seen, |seq| seq - 1);
        let past = before(self.open.iter().find(|(_, job)| job.listed.is_none()).map(|(seq, _)| *seq));
        // Looking through all that wait is not worth it for nothing but them.
        if past == self.floor.past && !self.later.is_empty() {
            return Ok(());
        }
        // Only a server that starts reads it, so it can wait while there is more to do.
        if !self.open.is_empty() && self.raised.is_some_and(|at| at.elapsed() < RAISE) {
            return Ok(());
        }
        let first = self.later.iter().map(|(_, seq)| *seq).chain(self.open.keys().next().copied()).min();
        let to = Floor { seq: before(first), past };
        if to != self.floor {
            raise_floor(store, env, to).await?;
            self.floor = to;
            self.raised = Some(Instant::now());
        }
        Ok(())
    }
}

/// Start the jobs that are due. Answers whether any is left that has not finished.
async fn jobs(st: &Arc<State>, r: &Arc<Runner>, q: &mut Queue) -> Result<bool, StoreError> {
    let (store, env) = (st.store.as_ref(), st.env.as_str());
    let (head, _) = counter(store, &head_key(env)).await?;
    if head < q.seen {
        // The store has been put back to what it held before.
        *q = Queue::default();
        r.finished.lock().unwrap().clear();
    }
    if head - q.seen > READS as i64 {
        q.catch_up(store, env).await?;
    }
    let now = now_ms();
    while let Some((at, seq)) = q.later.first().copied() {
        if at > now {
            r.due(at);
            break;
        }
        q.later.pop_first();
        q.open.insert(seq, Open { listed: Some(at), ..Open::default() });
    }
    let mut last = 0;
    loop {
        // Several at once, as a bucket answers each call after a round trip.
        let room = r.permits.available_permits().clamp(1, READS);
        let next = q.open.range_mut(last + 1..).take(room);
        let looks = futures::future::join_all(next.map(|(seq, job)| async { (*seq, look_at(st, r, *seq, job).await) })).await;
        if looks.is_empty() {
            if q.seen >= head {
                break;
            }
            q.read_on(store, env, head).await?;
            continue;
        }
        let mut full = false;
        for (seq, look) in looks {
            match look? {
                Look::Waits => {}
                Look::Over => _ = q.open.remove(&seq),
                Look::Full => full = true,
            }
            last = seq;
        }
        if full {
            break;
        }
    }
    if !q.put_aside(store, env).await? {
        r.due(now);
    }
    q.raise(store, env).await?;
    Ok(q.seen < head || !q.open.is_empty() || !q.later.is_empty())
}

/// What a look at a job came to.
enum Look {
    /// It has not finished.
    Waits,
    Over,
    /// It is due, but there is no room for another run.
    Full,
}

/// Look at the open job `seq`, and start it if it is due.
async fn look_at(st: &Arc<State>, r: &Arc<Runner>, seq: i64, job: &mut Open) -> Result<Look, StoreError> {
    let (store, env, now) = (st.store.as_ref(), st.env.as_str(), now_ms());
    let sk = job_state_key(env, seq);
    if r.running.lock().unwrap().contains(&sk) {
        return Ok(Look::Waits);
    }
    if r.finished.lock().unwrap().remove(&seq) {
        return Ok(over(store, env, seq, job).await);
    }
    if job.at <= now && job.entry.is_none() {
        job.entry = get_entry(store, env, seq).await?;
    }
    // Before its time nothing has run it, and nothing has to be read to know that.
    job.at = job.entry.as_ref().map_or(job.at, |entry| job.at.max(entry.at));
    if job.at > now {
        job.entry = None;
        r.due(job.at);
        return Ok(Look::Waits);
    }
    let Some(entry) = &job.entry else {
        // Whoever queued it has yet to write it, or has stopped.
        if now - *job.missing.get_or_insert(now) > HOLE_MS {
            fill_hole(store, env, seq).await?;
        }
        return Ok(Look::Waits);
    };
    if entry.hole == Some(true) {
        return Ok(Look::Over);
    }
    let state = match job.state.take() {
        Some(state) => state,
        None => store.get(&sk).await?,
    };
    let Some(o) = state else {
        let Ok(permit) = r.permits.clone().try_acquire_owned() else { return Ok(Look::Full) };
        if has_key(store, env, entry, seq).await? {
            let claim = RunState::running(&r.machine, 1, now);
            if let Some(etag) = store.put_if_match(&sk, &claim.to_body(), None).await? {
                start(st, r, sk, etag, claim, Target::Job { entry: entry.clone(), seq }, permit);
            }
        }
        return Ok(Look::Waits);
    };
    let Some(s) = parse_state(&o.body) else { return Ok(Look::Waits) };
    if s.finished_state() {
        return Ok(over(store, env, seq, job).await);
    }
    if r.takes(&sk, &s, now) {
        let Ok(permit) = r.permits.clone().try_acquire_owned() else { return Ok(Look::Full) };
        if has_key(store, env, entry, seq).await? {
            take_over(st, r, sk, o.etag, s, JOB_ATTEMPTS, Target::Job { entry: entry.clone(), seq }, permit).await?;
        }
    } else {
        // It is tried again later, or another server is at it until then.
        job.at = if s.state == "retry" { s.retry_at.unwrap_or(0) } else { s.lease };
        if job.at > now {
            job.entry = None;
            r.due(job.at);
        }
    }
    Ok(Look::Waits)
}

/// A job has finished: it goes off the store's list.
async fn over(store: &dyn ObjectStore, env: &str, seq: i64, job: &Open) -> Look {
    if let Some(at) = job.listed {
        // If this fails, the next server that starts finds it there, and that it has finished. The key
        // of a bucket may not allow deletes at all.
        let _ = drop_later(store, env, seq, at).await;
    }
    Look::Over
}

// ---------- running ----------

/// Start a run whose earlier attempt failed or whose server stopped (its lease ran out).
#[allow(clippy::too_many_arguments)]
async fn take_over(
    st: &Arc<State>,
    r: &Arc<Runner>,
    key: String,
    etag: String,
    s: RunState,
    attempts: u32,
    target: Target,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<(), StoreError> {
    let now = now_ms();
    if s.state == "running" && s.attempt >= attempts {
        // The last try's server stopped mid-run: that try counts.
        let failed = RunState {
            state: "failed".into(),
            finished: Some(now),
            error: Some(s.error.clone().unwrap_or_else(|| "the server running it stopped before it finished".into())),
            ..s
        };
        st.store.put_if_match(&key, &failed.to_body(), Some(&etag)).await?;
        return Ok(());
    }
    let claim = RunState { hash: s.hash.clone(), error: s.error.clone(), ..RunState::running(&r.machine, s.attempt + 1, now) };
    if let Some(etag) = st.store.put_if_match(&key, &claim.to_body(), Some(&etag)).await? {
        start(st, r, key, etag, claim, target, permit);
    }
    Ok(())
}

/// What this server wrote at `key` (etag `etag`) to claim a run.
fn hold(st: &State, key: &str, etag: String, claim: &RunState) -> Claim {
    Claim::hold(st.store.clone(), key.into(), etag, claim.clone(), st.log.clone(), st.stop.subscribe())
}

/// Run `target` under the claim at `key` (etag `etag`), renewing its lease until it ends.
fn start(st: &Arc<State>, r: &Arc<Runner>, key: String, etag: String, claim: RunState, target: Target, permit: tokio::sync::OwnedSemaphorePermit) {
    r.running.lock().unwrap().insert(key.clone());
    let (st, r) = (st.clone(), r.clone());
    tokio::spawn(async move {
        let held = hold(&st, &key, etag, &claim);
        let next = match run(&st, &target).await {
            RunOut::Done(h) => RunState { state: "done".into(), finished: Some(now_ms()), hash: Some(h), error: None, ..claim },
            RunOut::Gone(why) => {
                st.log.write(target.line(Level::Error, format!("{} not run: {why}", target.label())));
                let state = if matches!(target, Target::Job { .. }) { "failed" } else { "skipped" };
                RunState { state: state.into(), finished: Some(now_ms()), error: Some(why), ..claim }
            }
            RunOut::Unread(why) => {
                st.log.write(target.line(Level::Warn, format!("{} waits, because the store didn't say what to run: {why}", target.label())));
                waits(&claim, why)
            }
            RunOut::Failed { hash, error } => {
                let tries = if matches!(target, Target::Schedule { .. }) { TICK_ATTEMPTS } else { JOB_ATTEMPTS };
                failed(&claim, tries, Some(hash), error)
            }
        };
        if let Target::Job { entry, seq } = &target
            && next.finished_state()
        {
            // If this fails, the record is left behind, but a job that has finished has no key.
            let _ = release_key(st.store.as_ref(), &st.env, entry, *seq).await;
        }
        if held.end(&target.label(), &next).await
            && next.finished_state()
            && let Target::Job { seq, .. } = target
        {
            r.finished.lock().unwrap().insert(seq);
        }
        r.running.lock().unwrap().remove(&key);
        drop(permit);
        r.wake.notify_one();
    });
}

/// The hash to run for a target in a version, or what comes of the run without one.
async fn resolve(st: &Arc<State>, rec: &EnvRecord, target: &Target) -> Result<String, RunOut> {
    match target {
        Target::Schedule { name, .. } => rec
            .entries
            .iter()
            .find(|(k, _)| schedule::split_key(k).is_some_and(|(n, _)| n == name))
            .map(|(_, h)| h.clone())
            .ok_or_else(|| RunOut::Gone(format!("schedule {name} is no longer configured"))),
        Target::Job { entry: JobEntry { f, .. }, .. } => {
            let Some(ns) = &rec.ns else { return Err(RunOut::Gone("nothing is promoted".into())) };
            let gone = |name: &str| RunOut::Gone(format!("{name}, the job's function, is not in the version served"));
            // The promote wrote down what it runs that an older version queued, and nothing else
            // was reviewed for that.
            let instead = rec.jobs.as_ref().map(|jobs| jobs.get(f));
            if let Some(None) = instead {
                return Ok(f.clone());
            }
            let mut envs = st.envs.lock().await;
            let cur = envs.cb.get_ns(ns).await.map_err(RunOut::without)?;
            let served = |h: &String| cur.values().any(|x| x == h);
            if served(f) {
                return Ok(f.clone());
            }
            if let Some(Some(now)) = instead {
                // People approve a version, and nothing that isn't in it.
                let mut takes = Takes::Other;
                if let Some(now) = now.as_ref().filter(|now| served(now)) {
                    takes = envs.cb.takes(f, now).await.map_err(RunOut::without)?;
                    if takes == Takes::Same {
                        return Ok(now.clone());
                    }
                }
                drop(envs);
                let name = name_of(st, rec, f).await.unwrap_or_else(|| short_hash(f));
                return Err(match takes {
                    Takes::Unlabelled => RunOut::Gone(format!("what it gives to {name} has a label, and {name} doesn't say so in the version served")),
                    _ => gone(&name),
                });
            }
            // An older build promoted this: run what its name is now, if that takes the argument.
            for old in rec.history.iter().rev() {
                let Some(m) = readable(envs.cb.get_ns(old).await).map_err(RunOut::without)? else { continue };
                let names = m.names_of(f);
                let Some(name) = names.first() else { continue };
                // Names that shared this code and have parted since: the job doesn't say which
                // of them it is, so it runs the code it was queued with.
                if names.iter().any(|n| cur.get(*n) != cur.get(*name)) {
                    return Ok(f.clone());
                }
                let now = cur.get(*name).ok_or_else(|| gone(name))?;
                let same = envs.cb.takes(f, now).await.map_err(RunOut::without)? == Takes::Same;
                return Ok(if same { now } else { f }.clone());
            }
            // A function with no name in any version kept (a library's, say): run it as queued.
            Ok(f.clone())
        }
    }
}

/// What the last version before this one that had the function `f` called it.
async fn name_of(st: &State, rec: &EnvRecord, f: &str) -> Option<String> {
    let mut envs = st.envs.lock().await;
    for old in rec.history.iter().rev() {
        if let Ok(ns) = envs.cb.get_ns(old).await
            && let Some(name) = ns.names_of(f).first()
        {
            return Some(name.to_string());
        }
    }
    None
}

/// The newest version that has the function `f`: a workflow's run stays on the code it began with.
async fn version_with(st: &State, rec: &EnvRecord, f: &str) -> String {
    let mut envs = st.envs.lock().await;
    for ns in rec.ns.iter().chain(rec.history.iter().rev()) {
        if envs.cb.get_ns(ns).await.is_ok_and(|names| !names.names_of(f).is_empty()) {
            return ns.clone();
        }
    }
    rec.ns.clone().unwrap_or_default()
}

fn arity(st: &State, h: &str) -> Result<usize, Error> {
    let d = st.defs.get(h)?;
    Ok(match &*d {
        Def::Fn(_) => sig_params(&d).map(|p| p.len()).unwrap_or(0),
        _ => 0,
    })
}

enum Eval {
    Ok,
    Err(Error),
    /// The function itself could not be loaded.
    Unread(Error),
    Restart(Held),
}

/// Run a target on the version served now, starting again on a newer one if the
/// pointer moves before its first write.
async fn run(st: &Arc<State>, target: &Target) -> RunOut {
    let arrived = Instant::now();
    let Some(mut held) = st.current() else { return RunOut::Gone("nothing is served".into()) };
    for attempt in 0..4u32 {
        let h = match resolve(st, &held.rec, target).await {
            Ok(h) => h,
            Err(out) => return out,
        };
        let (st2, rec, h2, target2, pin) = (st.clone(), held.rec.clone(), h.clone(), target.clone(), held.etag.clone());
        let out = st
            .pool
            .run(move || {
                let n = match arity(&st2, &h2) {
                    Ok(n) => n,
                    Err(e) if is_store_err(&e) => return Eval::Unread(e),
                    Err(e) => return Eval::Err(e),
                };
                let args = match &target2 {
                    Target::Schedule { planned, .. } => {
                        if n == 1 {
                            vec![Value::Int(*planned)]
                        } else {
                            vec![]
                        }
                    }
                    Target::Job { entry, .. } => match from_json(&entry.arg) {
                        Ok(v) => vec![v],
                        Err(e) => return Eval::Err(shadow_runtime::eval::rt_error("runtime", format!("the job's argument does not read back: {e}"))),
                    },
                };
                let gated = Arc::new(Gated {
                    st: st2.clone(),
                    pinned: pin,
                    arrived,
                    attempt,
                    fresh: Mutex::new(None),
                    checked: AtomicBool::new(false),
                    moved: Mutex::new(None),
                    waits: None,
                });
                let rt = background_runtime(&st2, gated.clone(), &rec);
                match rt.call(&h2, args) {
                    // What it says stays out of the log and the job's record: it may be personal.
                    Ok(Value::Ctor(c)) if &*c.c == "Err" => Eval::Err(shadow_runtime::eval::rt_error("runtime", "it answered Err")),
                    Ok(_) => Eval::Ok,
                    Err(e) => {
                        if e.code == RESTART
                            && let Some(now) = gated.moved.lock().unwrap().take()
                        {
                            return Eval::Restart(now);
                        }
                        Eval::Err(e)
                    }
                }
            })
            .await;
        match out {
            Ok(Eval::Ok) => return RunOut::Done(h),
            Ok(Eval::Restart(now)) => held = now,
            Ok(Eval::Unread(e)) => return RunOut::Unread(e.message()),
            Ok(Eval::Err(e)) => {
                let id = error_id();
                let ns = held.rec.ns.as_deref().unwrap_or_default();
                let at = st.defs.places(ns, &e).await;
                st.log.write(target.field(failure(target.label(), &id, ns, Some(&h), &e, &at)));
                return RunOut::Failed { hash: h, error: format!("error {id}: {}", e.text) };
            }
            Err(e) => return RunOut::Failed { hash: h, error: e },
        }
    }
    RunOut::Failed { hash: String::new(), error: "the environment kept moving to new versions".into() }
}

// ---------- workflows ----------
//
// A workflow run is pinned to the hash it started on: it is never looked up by name again, so
// promotes and rollbacks don't move it. It still runs with the environment's grants as they are
// now. Each time it is claimed it runs from the start with its journal (shadow_runtime::durable),
// until it finishes, fails, or suspends to sleep or wait.

/// How one claim of a workflow run ended.
enum FlowOut {
    Done(serde_json::Value),
    Suspended(shadow_runtime::durable::Suspended),
    Failed(String),
    /// It didn't begin, because the store didn't say what the run is.
    Unread(String),
}

/// Go on with the workflow runs that can. Answers whether any had not ended.
async fn workflows(st: &Arc<State>, r: &Arc<Runner>) -> Result<bool, StoreError> {
    let store = st.store.clone();
    let env = st.env.clone();
    let mut any = false;
    for id in active_flows(store.as_ref(), &env).await? {
        if r.ended.lock().unwrap().contains(&id) {
            continue;
        }
        any = true;
        let sk = flow_state_key(&env, &id);
        if r.running.lock().unwrap().contains(&sk) {
            continue;
        }
        let Some((s, etag)) = get_state(store.as_ref(), &sk).await? else { continue };
        let now = now_ms();
        if s.finished_state() {
            flow_over(st, r, &id).await;
            continue;
        }
        if !r.takes(&sk, &s, now) {
            match s.state.as_str() {
                "retry" => s.retry_at.into_iter().for_each(|at| r.due(at)),
                "sleeping" => s.wake.into_iter().for_each(|at| r.due(at)),
                _ => {}
            }
            continue;
        }
        let Ok(permit) = r.permits.clone().try_acquire_owned() else { return Ok(any) };
        // A run whose server stopped mid-run, or whose last try failed, is a new attempt;
        // one that slept or was just started is not.
        let again = s.state == "retry" || s.state == "running";
        if again && s.attempt >= JOB_ATTEMPTS && s.state == "running" {
            let failed = RunState {
                state: "failed".into(),
                finished: Some(now),
                error: Some(s.error.clone().unwrap_or_else(|| "the server running it stopped before it finished".into())),
                ..s
            };
            if store.put_if_match(&sk, &failed.to_body(), Some(&etag)).await?.is_some() {
                flow_over(st, r, &id).await;
            }
            continue;
        }
        let attempt = if again { s.attempt + 1 } else { s.attempt.max(1) };
        let claim = RunState {
            hash: s.hash.clone(),
            error: s.error.clone(),
            started: if s.started > 0 { s.started } else { now },
            ..RunState::running(&r.machine, attempt, now)
        };
        if let Some(etag) = store.put_if_match(&sk, &claim.to_body(), Some(&etag)).await? {
            start_flow_run(st, r, id, sk, etag, claim, permit);
        }
    }
    Ok(any)
}

/// A workflow run has ended: it goes off the store's list. If that fails, this server remembers it.
async fn flow_over(st: &State, r: &Runner, id: &str) {
    if end_flow(st.store.as_ref(), &st.env, id).await.is_err() {
        r.ended.lock().unwrap().insert(id.to_string());
    }
}

/// Run a claimed workflow, renewing its lease, then record how it went.
fn start_flow_run(st: &Arc<State>, r: &Arc<Runner>, id: String, key: String, etag: String, claim: RunState, permit: tokio::sync::OwnedSemaphorePermit) {
    r.running.lock().unwrap().insert(key.clone());
    let (st, r) = (st.clone(), r.clone());
    tokio::spawn(async move {
        let held = hold(&st, &key, etag, &claim);
        let (hash, out) = run_flow(&st, &id, claim.attempt).await;
        let hash = hash.or(claim.hash.clone());
        let next = match &out {
            FlowOut::Done(v) => RunState { state: "done".into(), finished: Some(now_ms()), hash, error: None, result: Some(v.clone()), ..claim },
            FlowOut::Suspended(s) => RunState { state: "sleeping".into(), wake: s.until, waits: s.waits.clone(), hash, ..claim },
            FlowOut::Unread(why) => {
                let line = Line::new(Level::Warn, format!("workflow {id} waits, because the store didn't say what to run: {why}"));
                st.log.write(line.with("workflow", id.as_str()));
                waits(&claim, why.clone())
            }
            FlowOut::Failed(error) => failed(&claim, JOB_ATTEMPTS, hash, error.clone()),
        };
        let stands = held.end(&format!("workflow {id}"), &next).await;
        if stands && next.finished_state() {
            flow_over(&st, &r, &id).await;
        }
        if let FlowOut::Suspended(s) = &out
            && stands
        {
            until_answered(st.stop.subscribe(), || wake_if_sent(&st, &id, &s.waits)).await;
        }
        r.running.lock().unwrap().remove(&key);
        drop(permit);
        r.wake.notify_one();
    });
}

/// Wake a run that went to sleep if it waits for a signal that has come. One sent while it ran is
/// found here: it was written before the run went to sleep, and whoever sent it saw the run going
/// and left it alone.
async fn wake_if_sent(st: &State, id: &str, waits: &[(String, u32)]) -> Result<(), StoreError> {
    for (name, n) in waits {
        if flow_signal(st.store.as_ref(), &st.env, id, name, *n).await?.is_some() {
            wake_flow(st.store.as_ref(), &st.env, id, |_| true).await?;
            break;
        }
    }
    Ok(())
}

/// Run a workflow once from the start, with its journal: the hash it ran, and how it ended.
async fn run_flow(st: &Arc<State>, id: &str, attempt: u32) -> (Option<String>, FlowOut) {
    let store = st.store.clone();
    let start = match flow_start(store.as_ref(), &st.env, id).await {
        Ok(Some(s)) => s,
        Ok(None) => return (None, FlowOut::Failed("the run's start record is missing".into())),
        Err(e) => return (None, FlowOut::Unread(e.to_string())),
    };
    let Some(held) = st.current() else { return (Some(start.f), FlowOut::Failed("nothing is served".into())) };
    let entries = match flow_journal(store.as_ref(), &st.env, id).await {
        Ok(e) => e,
        Err(e) => return (Some(start.f), FlowOut::Unread(e.to_string())),
    };
    let journal = Arc::new(StoreJournal {
        store: store.clone(),
        env: st.env.clone(),
        id: id.to_string(),
        attempt,
        nests: start.nests,
        entries: Mutex::new(entries.into_iter().collect()),
    });
    let (st2, rec, h, arg) = (st.clone(), held.rec.clone(), start.f.clone(), start.arg.clone());
    let out = st
        .pool
        .run(move || {
            let arg = match from_json(&arg) {
                Ok(v) => v,
                Err(e) => return Err(shadow_runtime::eval::rt_error("runtime", format!("the workflow's argument does not read back: {e}"))),
            };
            // The live handler itself, not a request's gate: a pinned run doesn't restart when the pointer moves.
            let rt = background_runtime(&st2, st2.handler.clone(), &rec).with_journal(journal);
            let v = rt.call(&h, vec![arg])?;
            shadow_runtime::eval::check_kept(&v, "the workflow's result")?;
            Ok(shadow_runtime::value::to_json(&v))
        })
        .await;
    let out = match out {
        Ok(Ok(v)) => FlowOut::Done(v),
        Ok(Err(e)) => match shadow_runtime::durable::suspended(&e) {
            Some(s) => FlowOut::Suspended(s),
            None => {
                let eid = error_id();
                let ns = version_with(st, &held.rec, &start.f).await;
                let at = st.defs.places(&ns, &e).await;
                st.log.write(failure(format!("workflow {id}"), &eid, &ns, Some(&start.f), &e, &at).with("workflow", id));
                FlowOut::Failed(format!("error {eid}: {}", e.text))
            }
        },
        Err(e) => FlowOut::Failed(e),
    };
    (Some(start.f), out)
}

/// A run's journal in the environment's store, read once when the run is claimed.
struct StoreJournal {
    store: Arc<dyn ObjectStore>,
    env: String,
    id: String,
    attempt: u32,
    nests: bool,
    entries: Mutex<HashMap<String, Entry>>,
}

impl Journal for StoreJournal {
    fn run(&self) -> &str {
        &self.id
    }
    fn attempt(&self) -> u32 {
        self.attempt
    }
    fn get(&self, pos: &str) -> Option<Entry> {
        self.entries.lock().unwrap().get(pos).cloned()
    }
    fn put(&self, pos: &str, e: Entry, replace: bool) -> Result<Entry, Error> {
        let before = self.entries.lock().unwrap().insert(pos.to_string(), e.clone());
        let (store, env, id, p) = (self.store.clone(), self.env.clone(), self.id.clone(), pos.to_string());
        let stood = co_await(async move { put_flow_entry(store.as_ref(), &env, &id, &p, &e, replace).await });
        let mut entries = self.entries.lock().unwrap();
        match (&stood, before) {
            (Ok(e), _) => _ = entries.insert(pos.to_string(), e.clone()),
            (Err(_), Some(e)) => _ = entries.insert(pos.to_string(), e),
            (Err(_), None) => _ = entries.remove(pos),
        }
        stood.map_err(|e| shadow_runtime::eval::rt_error("store", e.to_string()))
    }
    fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
    fn next_index(&self, signal: &str) -> u32 {
        shadow_runtime::durable::next_send(self.entries.lock().unwrap().values(), signal)
    }
    fn signal(&self, signal: &str, index: u32) -> Result<Option<serde_json::Value>, Error> {
        let (store, env, id, name) = (self.store.clone(), self.env.clone(), self.id.clone(), signal.to_string());
        co_await(async move { flow_signal(store.as_ref(), &env, &id, &name, index).await }).map_err(|e| shadow_runtime::eval::rt_error("store", e.to_string()))
    }
    fn now(&self) -> i64 {
        now_ms()
    }
    fn nests(&self) -> bool {
        self.nests
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_left_to_its_server_for_a_while_after_the_store_was_away() {
        let r = Runner::new("m-1".into(), 1, Arc::new(Notify::new()));
        let theirs = RunState::running("m-2", 1, 0);
        let takes = |now: i64| r.takes("job", &theirs, now);
        // Its lease goes on, then it has run out, and nothing says that the store was away.
        assert_eq!([LEASE_MS, LEASE_MS + 1].map(takes), [false, true]);

        // The store was away until now.
        let back = 10 * LEASE_MS;
        r.failed.store(back, Relaxed);
        assert_eq!([back + 100, back + GRACE_MS, back + GRACE_MS + 101].map(takes), [false, false, true]);
        // What waits for its time is nobody's.
        assert!(r.takes("job", &RunState { state: "retry".into(), retry_at: Some(back), ..theirs.clone() }, back + 100));

        // A pass that always fails, for whatever reason, doesn't leave a run to a server that is gone.
        let at = |now: i64| {
            r.failed.store(now, Relaxed);
            r.takes("other", &theirs, now)
        };
        assert_eq!([back, back + 5_000, back + GRACE_MS, back + GRACE_MS + 1].map(at), [false, false, false, true]);
    }
}
