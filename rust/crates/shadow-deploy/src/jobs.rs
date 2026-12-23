//! What waiting jobs run once their environment serves another version.
//!
//! A job runs its function's current code: what its name stands for in the version served when it
//! starts. That version's own entry points may not reach that code. So a promote finds the
//! functions that the versions before it queue, writes into the environment's record what their
//! jobs run from then on ([`EnvRecord::jobs`], and a server runs nothing else for them), and
//! reviews what only they run like an entry point.

use crate::Result;
use crate::records::{Entries, EnvRecord, Jobs, align_history};
use indexmap::{IndexMap, IndexSet};
use shadow_codebase::{Codebase, NsMap, Takes, readable};
use shadow_core::ast::{Def, ExprKind, Type};
use shadow_core::hash::utf16_cmp;
use shadow_lang::core::{by_hash, direct_deps, later_args, walk_expr};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Before the name of a job's function, as the key of an entry point: `JOB members.welcome`.
const PREFIX: &str = "JOB ";

/// The function that a key is for, if it is for waiting jobs.
pub fn name_of(key: &str) -> Option<&str> {
    key.strip_prefix(PREFIX).filter(|name| !name.starts_with('/'))
}

/// These entry points, and what waiting jobs run beside them.
pub fn with(entries: &Entries, jobs: &Entries) -> Entries {
    entries.iter().chain(jobs).map(|(k, h)| (k.clone(), h.clone())).collect()
}

/// What jobs run in a version that doesn't have the function that they were queued with.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Runs {
    /// What has its name there.
    This(String),
    /// Nothing has its name, so they can't run.
    Nothing,
    /// What they were queued with, as what has its name takes another argument.
    TakesOther,
    /// What they were queued with, as what has its name doesn't say that its argument has the label
    /// which that one says.
    Unlabelled,
    /// What they were queued with. The function had several names, which stand for different code
    /// there, and a job doesn't say which of them it is for.
    Unclear,
}

/// What jobs of earlier versions run in the version after them.
#[derive(Default)]
pub struct Next {
    /// By the function that a job was queued with, where that version doesn't have it: what it may
    /// be called now, and what the job runs.
    pub jobs: IndexMap<String, (Vec<String>, Runs)>,
    /// Other code than they run now, where no entry point of that version reaches it.
    pub is: Entries,
    /// What those run now.
    pub was: Entries,
}

impl Next {
    /// The same for the environment's record. None: no version before it, as `history` says, is
    /// one that jobs may wait from.
    pub fn for_record(&self, history: &[String]) -> Option<Jobs> {
        let run = |runs: &Runs| match runs {
            Runs::This(h) => Some(Some(h.clone())),
            Runs::Nothing => Some(None),
            Runs::TakesOther | Runs::Unlabelled | Runs::Unclear => None,
        };
        (!history.is_empty()).then(|| self.jobs.iter().filter_map(|(f, (_, runs))| Some((f.clone(), run(runs)?))).collect())
    }
}

/// A version that jobs may wait from.
#[derive(Default)]
struct Version {
    ns: NsMap,
    /// The functions that its code queues.
    queues: Arc<IndexSet<String>>,
}

/// What the jobs that wait in an environment run once it goes on from what `cur` says to serve
/// `entries` of the version `ns`. `back_to`: it goes back to this place in its history instead, so
/// only the versions before that count.
pub async fn next(cb: &mut Codebase, cur: &EnvRecord, back_to: Option<usize>, (ns, entries): (&NsMap, &Entries)) -> Result<Next> {
    let Some(now) = &cur.ns else { return Ok(Next::default()) };
    let earlier = cur.history.len();
    let mut served: Vec<(&String, Option<Entries>)> = cur.history.iter().zip(align_history(earlier, cur.entry_history.as_ref())).collect();
    served.push((now, Some(cur.entries.clone())));
    let versions = versions(cb, served).await?;
    let mut out = Next { jobs: jobs_in(cb, &versions[..back_to.unwrap_or(earlier + 1)], ns).await?, ..Next::default() };
    if out.jobs.is_empty() {
        return Ok(out);
    }
    let now = jobs_in(cb, &versions[..earlier], &versions[earlier].ns).await?;
    let roots: Vec<String> = entries.values().cloned().collect();
    let reached = cb.closure(&roots).await?;
    for (f, (names, runs)) in &out.jobs {
        let was = match now.get(f) {
            Some((_, Runs::This(h))) => Some(h),
            Some((_, Runs::Nothing)) => None,
            _ => Some(f),
        };
        let Runs::This(is) = runs else { continue };
        let key = format!("{PREFIX}{}", names[0]);
        if was != Some(is) && !reached.contains(is) && !out.is.contains_key(&key) {
            out.was.extend(was.map(|was| (key.clone(), was.clone())));
            out.is.insert(key, is.clone());
        }
    }
    for of in [&mut out.is, &mut out.was] {
        of.sort_by(|a, _, b, _| utf16_cmp(a, b));
    }
    Ok(out)
}

/// What the jobs that these versions queue, the oldest first, run in the version `ns`, by function,
/// where that doesn't have it.
async fn jobs_in(cb: &mut Codebase, from: &[Version], ns: &NsMap) -> Result<IndexMap<String, (Vec<String>, Runs)>> {
    let there: HashSet<&String> = ns.values().collect();
    let queued: IndexSet<&String> = from.iter().rev().flat_map(|v| &*v.queues).filter(|f| !there.contains(f)).collect();
    // All that each may be called now. A name that is gone where the function has another one was
    // renamed, and any other still counts: the function may have had both.
    let mut called: HashMap<&String, IndexSet<&String>> = HashMap::new();
    for v in from {
        for f in queued.iter().filter(|f| v.queues.contains(**f)) {
            called.entry(f).or_default();
        }
        let mut here: HashMap<&String, Vec<&String>> = HashMap::new();
        for (name, f) in v.ns.iter().filter(|(_, f)| called.contains_key(f)) {
            here.entry(f).or_default().push(name);
        }
        for (f, here) in here {
            let names = called.entry(f).or_default();
            names.retain(|n| v.ns.contains_key(*n));
            names.extend(here);
        }
    }
    let mut out = IndexMap::new();
    for f in queued {
        let Some(names) = called.get(f).filter(|names| !names.is_empty()) else { continue };
        let run = ns.get(names[0]);
        let runs = match run {
            _ if names.iter().any(|n| ns.get(*n) != run) => Runs::Unclear,
            None => Runs::Nothing,
            Some(run) => match readable(cb.takes(f, run).await)? {
                Some(Takes::Same) => Runs::This(run.clone()),
                Some(Takes::Unlabelled) => Runs::Unlabelled,
                Some(Takes::Other) | None => Runs::TakesOther,
            },
        };
        out.insert(f.clone(), (names.iter().map(|n| n.to_string()).collect(), runs));
    }
    Ok(out)
}

/// These versions, given with their entry points. One whose code is not in this store any more has
/// nothing in it: its jobs run what they were queued with.
async fn versions(cb: &mut Codebase, served: Vec<(&String, Option<Entries>)>) -> Result<Vec<Version>> {
    let mut out = vec![];
    let mut known = HashMap::new();
    let mut read = HashMap::new();
    for (h, entries) in served {
        out.push(readable(version(cb, h, entries, &mut known, &mut read).await)?.unwrap_or_default());
    }
    Ok(out)
}

/// A definition's code: the terms it uses, and the functions it queues.
type Code = Arc<(Vec<String>, Vec<String>)>;

async fn version(
    cb: &mut Codebase,
    h: &str,
    entries: Option<Entries>,
    known: &mut HashMap<Vec<String>, Arc<IndexSet<String>>>,
    read: &mut HashMap<String, Code>,
) -> Result<Version> {
    let ns = cb.get_ns(h).await?;
    // An old record may not say what was served: that can be any of its functions.
    let mut roots: Vec<String> = entries.map_or_else(|| ns.values().cloned().collect(), |e| e.into_values().collect());
    cb.load_defs(roots.clone()).await?;
    roots.retain(|h| cb.try_def(h).is_some_and(|d| may_queue(&d)));
    roots.sort_unstable();
    roots.dedup();
    let queues = match known.get(&roots) {
        Some(queues) => queues.clone(),
        None => {
            cb.preload(roots.iter()).await?;
            let queues = Arc::new(queued_by(cb, &roots, read));
            known.insert(roots, queues.clone());
            queues
        }
    };
    Ok(Version { ns, queues })
}

/// Whether a function, or what it calls, may queue a job. Its type says so.
fn may_queue(d: &Def) -> bool {
    match d.as_term().map(|t| &t.sig) {
        Some(Type::Fn { eff, .. }) => eff.iter().any(|e| e == "Jobs" || e.starts_with("Jobs<")),
        _ => false,
    }
}

/// The functions that the code of `roots` queues, with all that it uses. All of it is loaded.
fn queued_by(cb: &Codebase, roots: &[String], read: &mut HashMap<String, Code>) -> IndexSet<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut due = roots.to_vec();
    let mut out = IndexSet::new();
    while let Some(h) = due.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let code = read.entry(h).or_insert_with_key(|h| Arc::new(code_of(cb, h)));
        due.extend(code.0.iter().filter(|h| !seen.contains(*h)).cloned());
        out.extend(code.1.iter().cloned());
    }
    out.sort_unstable();
    out
}

fn code_of(cb: &Codebase, h: &str) -> (Vec<String>, Vec<String>) {
    let Some(d) = cb.try_def(h) else { return Default::default() };
    let mut uses: Vec<String> = direct_deps(&d).0.into_iter().collect();
    let mut queues = vec![];
    if let Some(t) = d.as_term() {
        walk_expr(&by_hash(h, t).body, &mut |e| match &e.k {
            ExprKind::Ref { h, .. } => uses.push(h.clone()),
            ExprKind::Call { f, args, .. } => {
                if let ExprKind::Builtin { name, .. } = &f.k
                    && name.starts_with("Jobs.")
                {
                    let given = later_args(name).iter().filter_map(|i| args.get(*i));
                    queues.extend(given.filter_map(|f| if let ExprKind::Ref { h, .. } = &f.k { Some(h.clone()) } else { None }));
                }
            }
            _ => {}
        });
    }
    (uses, queues)
}
