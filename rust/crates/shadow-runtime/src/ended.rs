//! What is left of work that has ended, and when it goes.
//!
//! The records of jobs, schedules and workflows (background.rs) say what has happened, so that no
//! server does it again. Once a day one of an environment's servers removes those of work that ended
//! a while ago, with what the work was given and what it answered. So does `shadow gc`.
//!
//! A record that isn't there often means that nothing has happened yet. A server that begins, or one
//! that stood still for days, must not take it for that:
//! - A job goes once the queue's floor (`Floor::past`) has passed it, where servers begin. First its
//!   entry goes, without which nobody starts it, then its state, which says that it has ended.
//! - A schedule's runs have a floor as well. It is raised before they go.
//! - A workflow's run goes off the list of those that go on first, and its state goes last.

use crate::background::{
    READS, Result, RunState, active_flows, active_key, entry_key, floor, flow_state_key, flows_dir, job_state_key, jobs_dir, parse_state, raise_ticks_floor,
    run_dir, schedules_dir, tick_key,
};
use futures::TryStreamExt;
use futures::future::try_join_all;
use serde::{Deserialize, Serialize};
use shadow_store::{ObjectStore, PARALLEL_READS, list_parts};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::pin::pin;

/// How long a job or a workflow's run stays after its end, if it went well or somebody stopped it,
/// and a schedule's run after its time.
pub const ENDED_MS: i64 = 24 * 3_600_000;
/// How long one that failed stays, to be looked at and tried again.
pub const FAILED_MS: i64 = 30 * ENDED_MS;
/// How many runs of each schedule stay, however old they are.
pub const RUNS: usize = 100;

/// How many of each were removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cleared {
    pub jobs: usize,
    pub runs: usize,
    pub workflows: usize,
}

impl fmt::Display for Cleared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = |n: usize| if n == 1 { "" } else { "s" };
        let Cleared { jobs, runs, workflows } = *self;
        write!(f, "{jobs} job{}, {runs} schedule run{} and {workflows} workflow run{}", s(jobs), s(runs), s(workflows))
    }
}

/// Remove what is left of work that ended a while before `now`. With `dry_run`, only count it.
pub async fn clear(store: &dyn ObjectStore, env: &str, now: i64, dry_run: bool) -> Result<Cleared> {
    let c = Clearing { store, env, now, dry_run };
    Ok(Cleared { jobs: c.jobs().await?, runs: c.runs().await?, workflows: c.workflows().await? })
}

struct Clearing<'a> {
    store: &'a dyn ObjectStore,
    env: &'a str,
    now: i64,
    dry_run: bool,
}

impl Clearing<'_> {
    fn is_old(&self, s: &RunState) -> bool {
        let stays = if s.state == "failed" { FAILED_MS } else { ENDED_MS };
        s.finished_state() && s.finished.unwrap_or(s.started) < self.now - stays
    }

    async fn states(&self, keys: &[String]) -> Result<Vec<Option<RunState>>> {
        self.store.get_bodies(keys).await.into_iter().map(|b| Ok(b?.as_deref().and_then(parse_state))).collect()
    }

    async fn remove(&self, keys: &[String]) -> Result<()> {
        if !self.dry_run {
            for some in keys.chunks(READS) {
                try_join_all(some.iter().map(|k| self.store.delete(k))).await?;
            }
        }
        Ok(())
    }

    async fn jobs(&self) -> Result<usize> {
        let (floor, _) = floor(self.store, self.env).await?;
        let dir = format!("{}s/", jobs_dir(self.env));
        let mut parts = pin!(list_parts(self.store, &dir));
        let mut gone = 0;
        while let Some(keys) = parts.try_next().await? {
            let below = |k: &String| k.strip_prefix(&dir)?.parse().ok().filter(|seq| *seq <= floor.past);
            let seqs: Vec<i64> = keys.iter().filter_map(below).collect();
            for some in seqs.chunks(PARALLEL_READS) {
                let states: Vec<String> = some.iter().map(|seq| job_state_key(self.env, *seq)).collect();
                let read = self.states(&states).await?;
                let old = states.into_iter().zip(some).zip(read).filter(|(_, s)| s.as_ref().is_some_and(|s| self.is_old(s)));
                let (states, entries): (Vec<String>, Vec<String>) = old.map(|((state, seq), _)| (state, entry_key(self.env, *seq))).unzip();
                self.remove(&entries).await?;
                self.remove(&states).await?;
                gone += states.len();
            }
        }
        Ok(gone)
    }

    async fn runs(&self) -> Result<usize> {
        let dir = schedules_dir(self.env);
        let mut parts = pin!(list_parts(self.store, &dir));
        // The newest runs of each schedule, of those that were listed so far.
        let mut newest: HashMap<String, BTreeSet<i64>> = HashMap::new();
        let mut gone = 0;
        while let Some(keys) = parts.try_next().await? {
            let mut old: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
            for k in &keys {
                let Some((name, planned)) = k[dir.len()..].split_once("/ticks/") else { continue };
                let Ok(planned) = planned.parse() else { continue };
                let newest = newest.entry(name.to_string()).or_default();
                newest.insert(planned);
                if newest.len() > RUNS
                    && let Some(planned) = newest.pop_first()
                    && planned < self.now - ENDED_MS
                {
                    old.entry(name).or_default().insert(planned);
                }
            }
            for (name, old) in old {
                if let Some(to) = old.last().filter(|_| !self.dry_run) {
                    raise_ticks_floor(self.store, self.env, name, *to).await?;
                }
                self.remove(&old.iter().map(|at| tick_key(self.env, name, *at)).collect::<Vec<_>>()).await?;
                gone += old.len();
            }
        }
        Ok(gone)
    }

    async fn workflows(&self) -> Result<usize> {
        let go_on: BTreeSet<String> = active_flows(self.store, self.env).await?.into_iter().collect();
        let dir = format!("{}runs/", flows_dir(self.env));
        let mut parts = pin!(list_parts(self.store, &dir));
        let (mut gone, mut last) = (0, String::new());
        while let Some(keys) = parts.try_next().await? {
            // Each run has several records. The next part may have more of the last one's.
            let mut ids: BTreeSet<String> = keys.iter().filter_map(|k| Some(k[dir.len()..].split_once('/')?.0.to_string())).collect();
            ids.remove(&last);
            last = ids.last().cloned().unwrap_or(last);
            for some in ids.into_iter().collect::<Vec<_>>().chunks(PARALLEL_READS) {
                let states: Vec<String> = some.iter().map(|id| flow_state_key(self.env, id)).collect();
                let read = self.states(&states).await?;
                let over = some.iter().zip(read).filter(|(id, s)| match s {
                    Some(s) if s.finished_state() => self.is_old(s),
                    // Whoever started it stopped before it was on the list.
                    _ => !go_on.contains(*id) && started(id).is_some_and(|at| at < self.now - ENDED_MS),
                });
                let over: Vec<&String> = over.map(|(id, _)| id).collect();
                self.remove_flows(&over, &go_on).await?;
                gone += over.len();
            }
        }
        Ok(gone)
    }

    async fn remove_flows(&self, ids: &[&String], go_on: &BTreeSet<String>) -> Result<()> {
        let listed: Vec<String> = ids.iter().filter(|id| go_on.contains(**id)).map(|id| active_key(self.env, id)).collect();
        self.remove(&listed).await?;
        let dirs: Vec<String> = ids.iter().map(|id| run_dir(self.env, id)).collect();
        let states: Vec<String> = ids.iter().map(|id| flow_state_key(self.env, id)).collect();
        for (dirs, states) in dirs.chunks(READS).zip(states.chunks(READS)) {
            let mut others = try_join_all(dirs.iter().map(|dir| self.store.list(dir))).await?.concat();
            others.retain(|k| !states.contains(k));
            self.remove(&others).await?;
            self.remove(states).await?;
        }
        Ok(())
    }
}

/// When a workflow's run was started, as its id says.
fn started(id: &str) -> Option<i64> {
    id.strip_prefix("wf_")?.split_once('_')?.0.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::{
        Floor, FlowStart, JobEntry, end_flow, enqueue, get_entry, has_key, put_flow_entry, put_later, raise_floor, set_last_planned, start_flow, ticks_floor,
    };
    use async_trait::async_trait;
    use serde_json::json;
    use shadow_core::StoredObject;
    use shadow_store::MemoryStore;

    const NOW: i64 = 100 * ENDED_MS;

    /// A store that lists three keys at a time, from the key after the last one.
    #[derive(Default)]
    struct Paged(MemoryStore);

    #[async_trait]
    impl ObjectStore for Paged {
        async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
            self.0.get(key).await
        }
        async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
            self.0.put_if_absent(key, body).await
        }
        async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
            self.0.put_if_match(key, body, etag).await
        }
        async fn list(&self, prefix: &str) -> Result<Vec<String>> {
            self.0.list(prefix).await
        }
        async fn list_part(&self, prefix: &str, from: Option<&str>) -> Result<(Vec<String>, Option<String>)> {
            let mut keys = self.list(prefix).await?;
            keys.retain(|k| from.is_none_or(|from| k.as_str() > from));
            let more = keys.len() > 3;
            keys.truncate(3);
            let next = keys.last().filter(|_| more).cloned();
            Ok((keys, next))
        }
        async fn delete(&self, key: &str) -> Result<bool> {
            self.0.delete(key).await
        }
    }

    fn job(key: Option<&str>) -> JobEntry {
        JobEntry { f: "sh1_x".into(), arg: json!("ada@example.com"), at: 0, key: key.map(Into::into), enqueued: 0, hole: None }
    }

    /// A state that began long ago and ended `ago` before now.
    fn ended(state: &str, ago: i64) -> String {
        RunState { state: state.into(), finished: Some(NOW - ago), ..RunState::running("m", 1, 0) }.to_body()
    }

    async fn cleared(s: &dyn ObjectStore) -> Cleared {
        clear(s, "dev", NOW, false).await.unwrap()
    }

    #[tokio::test]
    async fn a_job_goes_a_day_after_its_end_and_a_failed_one_after_a_month() {
        let s = Paged::default();
        let day = ENDED_MS;
        let states = [
            Some(ended("done", day + 1)),
            Some(ended("done", day - 1)),
            Some(ended("dropped", day + 1)),
            Some(ended("failed", 29 * day)),
            Some(ended("failed", 30 * day + 1)),
            // It is tried again, for the second month.
            Some(RunState { state: "retry".into(), ..RunState::running("m", 3, 0) }.to_body()),
            // It waits for its time.
            None,
            // One before it has not ended as far as the servers know.
            Some(ended("done", day + 1)),
        ];
        for (seq, state) in (1..).zip(&states) {
            assert_eq!(enqueue(&s, "dev", &job(None)).await.unwrap(), Some(seq));
            if let Some(state) = state {
                s.put_if_absent(&job_state_key("dev", seq), state).await.unwrap();
            }
        }
        raise_floor(&s, "dev", Floor { seq: 5, past: 7 }).await.unwrap();
        let all = s.list("").await.unwrap();
        assert_eq!(clear(&s, "dev", NOW, true).await.unwrap(), Cleared { jobs: 3, ..Cleared::default() });
        assert_eq!(s.list("").await.unwrap(), all);
        assert_eq!(cleared(&s).await, Cleared { jobs: 3, ..Cleared::default() });
        for (seq, was) in (1..).zip(states) {
            let state = s.get(&job_state_key("dev", seq)).await.unwrap().map(|o| o.body);
            let kept = get_entry(&s, "dev", seq).await.unwrap().is_some();
            assert_eq!((kept, state), if [1, 3, 5].contains(&seq) { (false, None) } else { (true, was) }, "{seq}");
        }
        assert_eq!(cleared(&s).await, Cleared::default());
    }

    /// The record of a key may stay behind when its job lets go of it.
    #[tokio::test]
    async fn a_key_is_free_once_its_job_is_gone() {
        let s = MemoryStore::new();
        // It waits for its time, so the floor says nothing more of the one after it than that a
        // server has seen to it.
        enqueue(&s, "dev", &job(None)).await.unwrap();
        put_later(&s, "dev", 1, 9 * NOW).await.unwrap();
        assert_eq!(enqueue(&s, "dev", &job(Some("k"))).await.unwrap(), Some(2));
        s.put_if_absent(&job_state_key("dev", 2), &ended("done", 2 * ENDED_MS)).await.unwrap();
        raise_floor(&s, "dev", Floor { seq: 0, past: 2 }).await.unwrap();
        assert_eq!(cleared(&s).await.jobs, 1);
        assert_eq!(enqueue(&s, "dev", &job(Some("k"))).await.unwrap(), Some(3));
        assert_eq!(enqueue(&s, "dev", &job(Some("k"))).await.unwrap(), None);
        assert!(has_key(&s, "dev", &job(Some("k")), 3).await.unwrap());
    }

    #[tokio::test]
    async fn the_newest_runs_of_a_schedule_stay_and_those_of_the_last_day() {
        let s = Paged::default();
        let minute = 60_000;
        let ticks = async |name: &str, from: i64, n: i64| {
            for i in 0..n {
                s.put_if_absent(&tick_key("dev", name, from + i * minute), &ended("done", 0)).await.unwrap();
            }
        };
        ticks("a/b", 0, 130).await;
        ticks("c", 0, 40).await;
        ticks("often", NOW - ENDED_MS - 20 * minute, 150).await;
        for name in ["a/b", "c", "often"] {
            set_last_planned(&s, "dev", name, 1).await.unwrap();
        }
        assert_eq!(cleared(&s).await, Cleared { runs: 30 + 20, ..Cleared::default() });
        let left = s.list(&schedules_dir("dev")).await.unwrap();
        assert_eq!(left.iter().filter(|k| k.contains("/ticks/")).count(), RUNS + 40 + 130);
        for (name, floor) in [("a/b", 29 * minute), ("often", NOW - ENDED_MS - minute)] {
            assert_eq!(ticks_floor(&s, "dev", name).await.unwrap(), Some(floor));
            assert!(!left.contains(&tick_key("dev", name, floor)) && left.contains(&tick_key("dev", name, floor + minute)));
        }
        assert_eq!(ticks_floor(&s, "dev", "c").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_workflow_goes_only_once_it_has_ended() {
        let s = Paged::default();
        let start = FlowStart { f: "sh1_f".into(), arg: json!("ada@example.com"), started: 0, signals: Default::default(), nests: true };
        let young = format!("wf_{}_starts", NOW - 1);
        let runs = [
            ("wf_1_done", Some(ended("done", ENDED_MS + 1))),
            ("wf_1_failed", Some(ended("failed", ENDED_MS + 1))),
            // Whoever ended it could not take it off the list.
            ("wf_1_listed", Some(ended("cancelled", ENDED_MS + 1))),
            // Whoever started it stopped before it was on the list.
            ("wf_1_never", None),
            ("wf_1_sleeps", None),
            (&young, None),
        ];
        for (id, state) in &runs {
            start_flow(&s, "dev", id, &start).await.unwrap();
            for pos in ["1", "2"] {
                let e = crate::durable::Entry { op: "Db.get".into(), ..Default::default() };
                put_flow_entry(&s, "dev", id, pos, &e, false).await.unwrap();
            }
            if let Some(state) = state {
                let k = flow_state_key("dev", id);
                let etag = s.get(&k).await.unwrap().unwrap().etag;
                s.put_if_match(&k, state, Some(&etag)).await.unwrap().unwrap();
            }
            if !["wf_1_listed", "wf_1_sleeps"].contains(id) {
                end_flow(&s, "dev", id).await.unwrap();
            }
        }
        let left = async || {
            let ids: BTreeSet<String> = s.list(&flows_dir("dev")).await.unwrap().iter().filter_map(|k| Some(k.split('/').nth(4)?.to_string())).collect();
            ids.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(cleared(&s).await, Cleared { workflows: 3, ..Cleared::default() });
        assert_eq!(left().await, ["wf_1_failed", "wf_1_sleeps", &young]);
        assert_eq!(clear(&s, "dev", NOW + FAILED_MS, false).await.unwrap(), Cleared { workflows: 2, ..Cleared::default() });
        assert_eq!(left().await, ["wf_1_sleeps"]);
        assert_eq!(s.list("").await.unwrap().len(), 5);
    }
}
