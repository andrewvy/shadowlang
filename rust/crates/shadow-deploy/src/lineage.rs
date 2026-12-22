//! Where versions stand on a branch's line of changes: which branch an environment runs, what
//! `main` has that it doesn't, and what it has that `main` doesn't.
//!
//! Each patch of a branch added changes to the branch's set, or took some out. What two branches
//! have is compared by those changes, not by patches: a branch whose request was merged has
//! nothing `main` lacks, and one that took in `main`'s newer changes is not behind them. Only
//! the patches since the two parted are read.

use crate::Result;
use crate::compare::History;
use crate::env::Environments;
use crate::requests::title_of;
use futures::future::join_all;
use serde::Serialize;
use serde_json::Value;
use shadow_codebase::{BranchPtr, Codebase, PatchObj};
use shadow_store::PARALLEL_READS;
use shadow_store::http::encode_component;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Patches of a line read at most to find the versions on it.
pub const MAX_LINE: usize = 300;
/// Patches read at most, over all other branches, to find the versions that are not.
const MAX_OTHERS: usize = 300;

/// A patch, with its hash.
pub type Step = (String, Arc<PatchObj>);

/// A branch's patches, newest first, as far back as they were read.
#[derive(Default)]
pub struct Line {
    pub branch: String,
    pub steps: Vec<Step>,
    places: HashMap<String, usize>,
    next: Option<String>,
}

/// Where a version stands beside a line.
#[derive(Debug, Clone, Default)]
pub struct Stand {
    /// The branch that has it: the line's own once it has nothing the line lacks. None when no
    /// branch within reach has it.
    pub branch: Option<String>,
    /// The place on the line of the newest change up to which it has everything. None, and so
    /// are the two below, when it parted from the line further back than what was read.
    pub at: Option<usize>,
    /// How many changes of the line it lacks.
    pub behind: Option<usize>,
    /// What it has that the line lacks, newest first.
    pub ahead: Option<Vec<Step>>,
}

/// The changes a patch added to its branch.
fn adds(s: &Step) -> Vec<&str> {
    let Some(set) = &s.1.set else { return vec![&s.0] };
    let some: Vec<&str> = set.change.iter().chain(&set.added).map(String::as_str).collect();
    if some.is_empty() && set.removed.is_empty() { vec![&s.0] } else { some }
}

fn takes_out(s: &Step) -> bool {
    s.1.set.as_ref().is_some_and(|set| !set.removed.is_empty())
}

/// Whether a patch did something that a branch with these changes doesn't have.
fn is_new(s: &Step, has: &HashSet<&str>) -> bool {
    takes_out(s) || adds(s).iter().any(|c| !has.contains(c))
}

impl Line {
    /// The line that ends in `head`. Nothing is read yet.
    pub fn new(branch: &str, head: Option<String>) -> Line {
        Line { branch: branch.into(), next: head, ..Line::default() }
    }

    /// Whether there are patches before the ones read.
    pub fn more(&self) -> bool {
        self.next.is_some()
    }

    /// Read on until it has `n` patches, or there are no more.
    pub async fn read(&mut self, cb: &Codebase, past: &mut History, n: usize) {
        while self.steps.len() < n
            && let Some(h) = self.next.take()
            && let Some(p) = past.patch(cb, &h).await
        {
            self.next = p.parent.clone();
            self.places.insert(h.clone(), self.steps.len());
            self.steps.push((h, p));
        }
    }

    /// The place of the newest patch that made `ns`, reading back to it.
    async fn find(&mut self, cb: &Codebase, past: &mut History, ns: &str) -> Option<usize> {
        let mut i = 0;
        loop {
            if i == self.steps.len() {
                self.read(cb, past, MAX_LINE.min(i + 1)).await;
            }
            if self.steps.get(i)?.1.result == ns {
                return Some(i);
            }
            i += 1;
        }
    }

    /// Where a branch with these patches of its own stands, once it parted from the line at `fork`.
    fn stand(&self, branch: &str, own: &[Step], fork: Option<usize>) -> Stand {
        let Some(fork) = fork else { return Stand { branch: Some(branch.into()), ..Stand::default() } };
        let mut has: HashSet<&str> = HashSet::new();
        for s in own.iter().rev() {
            for c in s.1.set.iter().flat_map(|set| &set.removed) {
                has.remove(c.as_str());
            }
            has.extend(adds(s));
        }
        let since = &self.steps[..fork];
        let theirs: HashSet<&str> = since.iter().flat_map(adds).collect();
        let ahead: Vec<Step> = own.iter().filter(|s| is_new(s, &theirs)).cloned().collect();
        let at = since.iter().rposition(|s| is_new(s, &has)).map_or(0, |i| i + 1);
        Stand {
            branch: Some(if ahead.is_empty() { self.branch.clone() } else { branch.into() }),
            at: Some(at),
            behind: Some(since[..at].iter().filter(|s| is_new(s, &has)).count()),
            ahead: Some(ahead),
        }
    }
}

/// A branch, and where it is now.
pub type Branch = (String, BranchPtr);

/// Every branch, by name.
pub async fn branches(cb: &Codebase) -> Result<Vec<Branch>> {
    let mut names = cb.branches().await?;
    names.sort();
    let mut out = vec![];
    for some in names.chunks(PARALLEL_READS) {
        for (b, ptr) in some.iter().zip(join_all(some.iter().map(|b| cb.get_branch(b))).await) {
            if let Some((ptr, _)) = ptr? {
                out.push((b.clone(), ptr));
            }
        }
    }
    Ok(out)
}

/// A branch's own patches, newest first, back to the one where it parted from `line`, and that
/// one's place there (None when it lies further back than either was read).
async fn own(cb: &Codebase, past: &mut History, line: &Line, head: Option<&String>, left: &mut usize) -> (Vec<Step>, Option<usize>) {
    let mut steps = vec![];
    let mut next = head.cloned();
    while let Some(h) = next {
        if let Some(i) = line.places.get(&h) {
            return (steps, Some(*i));
        }
        if *left == 0 {
            break;
        }
        *left -= 1;
        let Some(p) = past.patch(cb, &h).await else { break };
        next = p.parent.clone();
        steps.push((h, p));
    }
    (steps, None)
}

/// Where each of these versions stands beside `line`. One that several other branches have
/// belongs to the one that has moved on from it the least.
pub async fn stands(cb: &Codebase, past: &mut History, line: &mut Line, versions: &[String]) -> Result<HashMap<String, Stand>> {
    let mut out: HashMap<String, Stand> = HashMap::new();
    for ns in versions {
        let on = match line.find(cb, past, ns).await {
            Some(i) => Stand { branch: Some(line.branch.clone()), at: Some(i), behind: Some(i), ahead: Some(vec![]) },
            None => Stand::default(),
        };
        out.insert(ns.clone(), on);
    }
    let lost: Vec<&String> = versions.iter().filter(|v| out[*v].branch.is_none()).collect();
    if lost.is_empty() {
        return Ok(out);
    }
    // The branches that are at one of them now, before the ones that may have been.
    let all = past.branches(cb).await?;
    let mut others: Vec<&Branch> = all.iter().filter(|(b, _)| *b != line.branch).collect();
    others.sort_by_key(|(_, ptr)| !lost.contains(&&ptr.ns));
    let mut left = MAX_OTHERS;
    let mut since: HashMap<&String, usize> = HashMap::new();
    for (b, ptr) in others {
        if lost.iter().all(|v| since.get(v) == Some(&0)) {
            break;
        }
        let (steps, fork) = own(cb, past, line, ptr.head.as_ref(), &mut left).await;
        for v in &lost {
            if let Some(i) = steps.iter().position(|(_, p)| p.result == **v)
                && since.get(v).is_none_or(|n| i < *n)
            {
                since.insert(v, i);
                out.insert(v.to_string(), line.stand(b, &steps[i..], fork));
            }
        }
    }
    Ok(out)
}

/// Where each of these branches stands beside `line`, as it is now.
pub async fn branches_stand(cb: &Codebase, past: &mut History, line: &mut Line, some: &[Branch]) -> Vec<Stand> {
    line.read(cb, past, MAX_LINE).await;
    let mut left = MAX_OTHERS;
    let mut out = vec![];
    for (b, ptr) in some {
        let (steps, fork) = own(cb, past, line, ptr.head.as_ref(), &mut left).await;
        out.push(line.stand(b, &steps, fork));
    }
    out
}

/// A branch beside a line: what it has now, the patch that made that, and where it stands.
pub struct Beside {
    pub name: String,
    pub ns: String,
    pub newest: Option<Arc<PatchObj>>,
    pub stand: Stand,
}

/// The branches other than the line's own, the one that changed last first: `most` of them.
pub async fn beside(cb: &Codebase, past: &mut History, line: &mut Line, most: usize) -> Result<Vec<Beside>> {
    let mut others = past.branches(cb).await?.to_vec();
    others.retain(|(b, _)| *b != line.branch);
    past.read(cb, &others.iter().filter_map(|(_, ptr)| ptr.head.clone()).collect::<Vec<_>>()).await;
    let mut heads = vec![];
    for b in others {
        let newest = match &b.1.head {
            Some(h) => past.patch(cb, h).await,
            None => None,
        };
        heads.push((newest, b));
    }
    heads.sort_by(|a, b| b.0.as_ref().map(|p| &p.time).cmp(&a.0.as_ref().map(|p| &p.time)));
    heads.truncate(most);
    let (newest, some): (Vec<_>, Vec<Branch>) = heads.into_iter().unzip();
    let stands = branches_stand(cb, past, line, &some).await;
    let all = some.into_iter().zip(newest).zip(stands);
    Ok(all.map(|(((name, ptr), newest), stand)| Beside { name, ns: ptr.ns, newest, stand }).collect())
}

/// Where an environment or a branch stands beside a line, as a list shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Place {
    /// The version that the environment serves, or that the branch has. None: nothing yet.
    pub ns: Option<String>,
    /// The branch that has it, as in [`Stand`].
    pub branch: Option<String>,
    /// How many changes it has that the line lacks.
    pub ahead: Option<usize>,
    /// How many of the line's it lacks.
    pub behind: Option<usize>,
    /// What the newest change it has does.
    pub change: Option<String>,
}

impl Place {
    fn new(ns: &str, s: &Stand, newest: Option<&PatchObj>) -> Place {
        Place {
            ns: Some(ns.into()),
            branch: s.branch.clone(),
            ahead: s.ahead.as_ref().map(Vec::len),
            behind: s.behind,
            change: newest.map(|p| title_of(&p.intent).to_string()),
        }
    }

    /// One of the `envs` or `branches` of a Hub's `/v1/deploy/line`, and the newest change it has.
    fn told(v: &Value, newest: Option<&Value>) -> Place {
        let text = |k: &str| v[k].as_str().map(String::from);
        let many = |k: &str| v[k].as_u64().map(|n| n as usize);
        Place {
            ns: text("ns"),
            branch: text("branch"),
            ahead: many("ahead"),
            behind: many("behind"),
            change: newest.and_then(|c| c["intent"].as_str()).map(|i| title_of(i).to_string()),
        }
    }

    /// `up to date`, `3 behind` or `2 ahead, 1 behind`. None when that isn't known.
    pub fn stands(&self) -> Option<String> {
        let some = |n: usize, word: &str| (n > 0).then(|| format!("{n} {word}"));
        let how: Vec<String> = some(self.ahead?, "ahead").into_iter().chain(some(self.behind?, "behind")).collect();
        Some(if how.is_empty() { "up to date".into() } else { how.join(", ") })
    }
}

impl Environments {
    /// Where every environment stands beside `branch`, by name.
    pub async fn places(&mut self, branch: &str) -> Result<Vec<(String, Place)>> {
        if let Some(v) = self.line_of(branch, "").await {
            let list = |k: &str| v[k].as_array().map(Vec::as_slice).unwrap_or_default();
            let newest = |e: &Value| e["changes"].get(0).cloned().or_else(|| list("changes").iter().find(|c| c["id"] == e["at"]).cloned());
            return Ok(list("envs").iter().filter_map(|e| Some((e["env"].as_str()?.into(), Place::told(e, newest(e).as_ref())))).collect());
        }
        let mut served = vec![];
        for env in self.list().await? {
            if let Some((rec, _)) = self.get(&env).await? {
                served.push((env, rec.ns.clone().filter(|ns| !ns.is_empty())));
            }
        }
        let mut line = Line::new(branch, self.cb.get_branch(branch).await?.and_then(|(ptr, _)| ptr.head));
        let versions: Vec<String> = served.iter().filter_map(|(_, ns)| ns.clone()).collect::<HashSet<_>>().into_iter().collect();
        let on = stands(&self.cb, &mut History::default(), &mut line, &versions).await?;
        let place = |ns: &String| {
            let s = &on[ns];
            let newest = s.ahead.iter().flatten().next().or(s.at.and_then(|i| line.steps.get(i)));
            Place::new(ns, s, newest.map(|(_, p)| &**p))
        };
        Ok(served.into_iter().map(|(env, ns)| (env, ns.as_ref().map(place).unwrap_or_default())).collect())
    }

    /// Where every branch stands beside `branch`: that one first, then the one that changed last.
    pub async fn branch_places(&self, branch: &str) -> Result<Vec<(String, Place)>> {
        let all = branches(&self.cb).await?;
        let this = all.iter().find(|(b, _)| b == branch).map(|(_, ptr)| ptr);
        let (newest, others) = if let Some(v) = self.line_of(branch, "&branches=1").await {
            let others = v["branches"].as_array().into_iter().flatten();
            (Place::told(&v, v["changes"].get(0)).change, others.filter_map(|b| Some((b["name"].as_str()?.into(), Place::told(b, b.get("change"))))).collect())
        } else {
            let mut line = Line::new(branch, this.and_then(|ptr| ptr.head.clone()));
            let others = beside(&self.cb, &mut History::default(), &mut line, usize::MAX).await?;
            let others: Vec<(String, Place)> = others.into_iter().map(|b| (b.name, Place::new(&b.ns, &b.stand, b.newest.as_deref()))).collect();
            (line.steps.first().map(|(_, p)| title_of(&p.intent).to_string()), others)
        };
        let mut out: Vec<(String, Place)> = vec![];
        if let Some(ptr) = this {
            let place = Place { ns: Some(ptr.ns.clone()), branch: Some(branch.into()), ahead: Some(0), behind: Some(0), change: newest };
            out.push((branch.into(), place));
        }
        out.extend(others);
        // A Hub leaves out the ones that haven't changed for long.
        let told: HashSet<String> = out.iter().map(|(b, _)| b.clone()).collect();
        out.extend(all.into_iter().filter(|(b, _)| !told.contains(b)).map(|(b, ptr)| (b, Place { ns: Some(ptr.ns), ..Place::default() })));
        Ok(out)
    }

    /// What a Hub says about a branch's changes and what stands beside them, in one call. None
    /// without a Hub, or from one that doesn't know the call: then it is worked out here.
    async fn line_of(&self, branch: &str, more: &str) -> Option<Value> {
        self.remote()?.ask(&format!("/v1/deploy/line?branch={}&room=1{more}", encode_component(branch))).await.ok()
    }
}
