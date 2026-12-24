//! Where versions stand on a branch's line of changes: which branch an environment runs, what
//! `main` has that it doesn't, and what it has that `main` doesn't. And what going from one
//! version to another brings and takes back.
//!
//! Each patch of a branch added changes to the branch's set, or took some out. What two branches
//! have is compared by those changes, not by patches: a branch whose request was merged has
//! nothing `main` lacks, and one that took in `main`'s newer changes is not behind them. Only
//! the patches since the two parted are read.

use crate::compare::History;
use crate::env::Environments;
use crate::records::{PendingRequest, find_version};
use crate::requests::title_of;
use crate::{Result, err};
use futures::StreamExt;
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_codebase::{BranchPtr, Codebase, NameHistory, PatchObj};
use shadow_core::version::is_name;
use shadow_store::PARALLEL_READS;
use shadow_store::http::encode_component;
use std::borrow::Cow;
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
    /// That branch was deleted.
    pub gone: bool,
    /// The place on the line of the newest change up to which it has everything. None, and so
    /// are the two below, when it parted from the line further back than what was read.
    pub at: Option<usize>,
    /// What the line has that it lacks, newest first.
    pub lacks: Option<Vec<Step>>,
    /// What it has that the line lacks, newest first.
    pub ahead: Option<Vec<Step>>,
}

impl Stand {
    /// How many changes of the line it lacks.
    pub fn behind(&self) -> Option<usize> {
        self.lacks.as_ref().map(Vec::len)
    }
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

    /// The changes that a list of the first `room` shows, each with how many it leaves out before
    /// it: one further back that some version stands on is there as well. And whether there are
    /// older ones than the last.
    pub fn shown(&self, stands: &HashMap<String, Stand>, room: usize) -> (Vec<(usize, &Step)>, bool) {
        let mut at: Vec<usize> = (0..self.steps.len().min(room)).chain(stands.values().filter_map(|s| s.at)).collect();
        at.sort_unstable();
        at.dedup();
        let skipped = |i: usize| at[i] - if i == 0 { 0 } else { at[i - 1] + 1 };
        let more = self.more() || at.last().is_some_and(|last| last + 1 < self.steps.len());
        ((0..at.len()).map(|i| (skipped(i), &self.steps[at[i]])).collect(), more)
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
            gone: false,
            at: Some(at),
            lacks: Some(since[..at].iter().filter(|s| is_new(s, &has)).cloned().collect()),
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
/// one's place there (None when it lies further back than either is read). Hardly more is read of
/// the two than what was done since. `left`: how many more may be a branch's own.
async fn own(cb: &Codebase, past: &mut History, line: &mut Line, head: Option<&String>, left: &mut usize) -> (Vec<Step>, Option<usize>) {
    let mut n = 8;
    loop {
        line.read(cb, past, n).await;
        let (mut steps, mut fork, mut next) = (vec![], None, head.cloned());
        while let Some(h) = next.take() {
            fork = line.places.get(&h).copied();
            if fork.is_some() || steps.len() == n.min(*left) {
                break;
            }
            let Some(p) = past.patch(cb, &h).await else { break };
            next = p.parent.clone();
            steps.push((h, p));
        }
        if fork.is_some() || n == MAX_LINE {
            *left -= steps.len();
            return (steps, fork);
        }
        n = MAX_LINE.min(4 * n);
    }
}

/// Where each of these versions stands beside `line`. One that several other branches have
/// belongs to the one that has moved on from it the least, and to one that was deleted if no other
/// has it.
pub async fn stands(cb: &Codebase, past: &mut History, line: &mut Line, versions: &[String]) -> Result<HashMap<String, Stand>> {
    let mut out: HashMap<String, Stand> = HashMap::new();
    for ns in versions {
        let on = match line.find(cb, past, ns).await {
            Some(i) => Stand { branch: Some(line.branch.clone()), gone: false, at: Some(i), lacks: Some(line.steps[..i].to_vec()), ahead: Some(vec![]) },
            None => Stand::default(),
        };
        out.insert(ns.clone(), on);
    }
    let lost: Vec<&String> = versions.iter().filter(|v| out[*v].branch.is_none()).collect();
    if lost.is_empty() {
        return Ok(out);
    }
    let mut left = MAX_OTHERS;
    let mut since: HashMap<&String, usize> = HashMap::new();
    for gone in [false, true] {
        // One that was deleted has a version only if none of those that are there does.
        let lost: Vec<&String> = lost.iter().filter(|v| !since.contains_key(**v)).copied().collect();
        if lost.is_empty() {
            break;
        }
        // The branches that are at one of them now, before the ones that may have been.
        let all = if gone { past.gone(cb).await? } else { past.branches(cb).await? };
        let mut others: Vec<&Branch> = all.iter().filter(|(b, _)| gone || *b != line.branch).collect();
        others.sort_by_key(|(_, ptr)| !lost.contains(&&ptr.ns));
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
                    let stand = line.stand(b, &steps[i..], fork);
                    // What the line has as well is on the line, wherever it was made.
                    out.insert(v.to_string(), Stand { gone: gone && stand.branch.as_ref() != Some(&line.branch), ..stand });
                }
            }
        }
    }
    Ok(out)
}

/// Where each of these branches stands beside `line`, as it is now.
pub async fn branches_stand(cb: &Codebase, past: &mut History, line: &mut Line, some: &[Branch]) -> Vec<Stand> {
    let mut left = MAX_OTHERS;
    let mut out = vec![];
    for (b, ptr) in some {
        let (steps, fork) = own(cb, past, line, ptr.head.as_ref(), &mut left).await;
        out.push(line.stand(b, &steps, fork));
    }
    out
}

/// Where one branch stands beside `line`, as it is now.
pub async fn branch_stands(cb: &Codebase, past: &mut History, line: &mut Line, b: &Branch) -> Stand {
    branches_stand(cb, past, line, std::slice::from_ref(b)).await.remove(0)
}

/// A branch beside a line: what it has now, the patch that made that, and where it stands.
pub struct Beside {
    pub name: String,
    pub ns: String,
    pub newest: Option<Arc<PatchObj>>,
    pub stand: Stand,
    pub left: Left,
}

/// What a branch has and another lacks.
#[derive(Debug, Clone, Default)]
pub struct Left {
    /// The changes, newest first.
    pub changes: Vec<Said>,
    /// When it has no such change: the names and pages whose docs would be others.
    pub docs: Vec<String>,
    /// Nobody has done anything on it yet.
    pub is_new: bool,
}

impl Left {
    /// Whether it has done what it was for: all that was done on it is on the other as well.
    pub fn is_merged(&self) -> bool {
        self.changes.is_empty() && self.docs.is_empty() && !self.is_new
    }
}

/// What a branch that stands so has and the branch `into` lacks.
pub async fn left(cb: &mut Codebase, into: &str, (name, ptr): &Branch, stand: &Stand) -> Result<Left> {
    let changes = ahead(cb, into, ptr, stand).await?;
    if !changes.is_empty() {
        return Ok(Left { changes, ..Left::default() });
    }
    let docs = cb.docs_alone(name, into).await?;
    let is_new = docs.is_empty() && ptr.seq == 0 && cb.docs_ptr(name).await?.is_none_or(|(docs, _)| docs.seq == 0);
    Ok(Left { changes, docs, is_new })
}

async fn ahead(cb: &mut Codebase, into: &str, ptr: &BranchPtr, stand: &Stand) -> Result<Vec<Said>> {
    if let Some(ahead) = &stand.ahead {
        return Ok(ahead.iter().map(|(_, p)| Said::of(p)).collect());
    }
    // The two parted further back than their patches were read.
    let new = if cb.get_branch(into).await?.is_some() {
        let heads = cb.branch_heads(ptr).await?;
        cb.incoming(into, &heads).await?
    } else {
        cb.landing(None, ptr).await?
    };
    Ok(new.into_iter().rev().map(|c| Said { author: c.author, intent: c.intent, time: c.time }).collect())
}

/// The branches other than the line's own, the one that changed last first: `most` of them.
pub async fn beside(cb: &mut Codebase, past: &mut History, line: &mut Line, most: usize) -> Result<Vec<Beside>> {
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
    let mut out = vec![];
    for ((b, newest), stand) in some.into_iter().zip(newest).zip(stands) {
        let left = left(cb, &line.branch, &b, &stand).await?;
        out.push(Beside { name: b.0, ns: b.1.ns, newest, stand, left });
    }
    Ok(out)
}

/// What going from one version to another does, by the changes that only one of the two has, newest
/// first.
#[derive(Debug, Clone, Default)]
pub struct Moves {
    /// The ones that come.
    pub brings: Vec<Step>,
    /// The ones that go: the other version is older, or its branch never had them.
    pub takes_back: Vec<Step>,
}

/// What going from one version to another does. None when no branch within reach has what the two
/// have in common.
pub async fn moves(cb: &Codebase, past: &mut History, from: Option<&str>, to: &str) -> Option<Moves> {
    if let Some(brings) = past.between(cb, from, to).await {
        return Some(Moves { brings: newest_first(brings), ..Moves::default() });
    }
    let from = from?;
    if let Some(back) = past.between(cb, Some(to), from).await {
        return Some(Moves { takes_back: newest_first(back), ..Moves::default() });
    }
    let (made, _) = past.newest(cb, to).await?;
    let mut line = Line::new("", Some(made));
    let stand = stands(cb, past, &mut line, &[from.to_string()]).await.ok()?.remove(from)?;
    Some(Moves { brings: stand.lacks?, takes_back: stand.ahead? })
}

fn newest_first(mut some: Vec<Step>) -> Vec<Step> {
    some.reverse();
    some
}

impl Moves {
    /// The changes that come and those that go.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.brings.iter().chain(&self.takes_back).map(|(id, _)| id.as_str())
    }

    /// What a request does to the version its environment serves. When nothing is known of the way
    /// there, a promotion brings what made its version. A roll back says only what it takes back.
    pub async fn of(cb: &Codebase, past: &mut History, r: &PendingRequest) -> Moves {
        let Some(to) = r.ns.as_deref() else { return Moves::default() };
        let from = r.from.as_deref();
        match r.kind.as_str() {
            "promote" => match moves(cb, past, from, to).await {
                Some(m) => m,
                None => Moves { brings: past.newest(cb, to).await.into_iter().collect(), ..Moves::default() },
            },
            "rollback" => {
                // What takes a change back out can make the version from before it again: the way
                // there is still back.
                let back = match from {
                    Some(from) => past.between(cb, Some(to), from).await,
                    None => None,
                };
                let takes_back = match back {
                    Some(back) => newest_first(back),
                    None => moves(cb, past, from, to).await.unwrap_or_default().takes_back,
                };
                Moves { takes_back, ..Moves::default() }
            }
            _ => Moves::default(),
        }
    }
}

/// Who made each of these changes, what for and when.
pub fn said(some: &[Step]) -> Vec<Value> {
    some.iter().map(|(_, p)| json!({ "author": p.author, "intent": p.intent, "time": p.time })).collect()
}

/// Whether someone may mean a version by this: its name, or the first digits of its hash.
fn names_a_version(said: &str) -> bool {
    let digits = said.trim_start_matches('#');
    is_name(said) || (digits.len() >= 4 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What a change says: who made it, what for and when.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Said {
    pub author: String,
    pub intent: String,
    pub time: String,
}

impl Said {
    pub(crate) fn of(p: &PatchObj) -> Said {
        Said { author: p.author.clone(), intent: p.intent.clone(), time: p.time.clone() }
    }

    /// What it does, in a line.
    pub fn title(&self) -> Cow<'_, str> {
        title_of(&self.intent)
    }
}

/// A change of a branch, as a list of them shows it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Shown {
    pub id: String,
    /// The version that it made.
    pub ns: String,
    #[serde(flatten)]
    pub said: Said,
    /// How many changes the list leaves out right before it.
    #[serde(default)]
    pub skipped: usize,
}

/// The changes that going from one version to another brings, and those that it takes back, newest
/// first.
pub type Way = (Vec<Said>, Vec<Said>);

/// A branch's changes, newest first, and every environment beside them, by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lined {
    pub changes: Vec<Shown>,
    /// Whether there are older ones than the last.
    pub more: bool,
    pub envs: Vec<(String, Place)>,
}

/// Where an environment or a branch stands beside a line, as a list shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Place {
    /// The version that the environment serves, or that the branch has. None: nothing yet.
    pub ns: Option<String>,
    /// The branch that has it, as in [`Stand`].
    pub branch: Option<String>,
    /// That branch was deleted.
    pub gone: bool,
    /// The id of the line's newest change up to which it has everything.
    pub at: Option<String>,
    /// How many changes it has that the line lacks.
    pub ahead: Option<usize>,
    /// How many of the line's it lacks.
    pub behind: Option<usize>,
    /// The newest change it has.
    pub newest: Option<Said>,
    /// It is a branch that has done what it was for: [`Left::is_merged`].
    pub merged: bool,
    /// It is a branch whose docs alone the line's lacks.
    pub docs: bool,
}

impl Place {
    fn new(ns: &str, line: &Line, s: &Stand, newest: Option<&PatchObj>) -> Place {
        Place {
            ns: Some(ns.into()),
            branch: s.branch.clone(),
            gone: s.gone,
            at: s.at.and_then(|i| line.steps.get(i)).map(|(id, _)| id.clone()),
            ahead: s.ahead.as_ref().map(Vec::len),
            behind: s.behind(),
            newest: newest.map(Said::of),
            ..Place::default()
        }
    }

    /// One of the `envs` or `branches` of a Hub's `/v1/deploy/line`, and the newest change it has.
    fn told(v: &Value, newest: Option<&Value>) -> Place {
        let text = |k: &str| v[k].as_str().map(String::from);
        let many = |k: &str| v[k].as_u64().map(|n| n as usize);
        Place {
            ns: text("ns"),
            branch: text("branch"),
            gone: v["gone"] == true,
            at: text("at"),
            ahead: many("ahead"),
            behind: many("behind"),
            newest: newest.and_then(|c| Said::deserialize(c).ok()),
            merged: v["merged"] == true,
            docs: v["docs"] == true,
        }
    }

    /// `up to date`, `3 behind`, `2 ahead, 1 behind` or `docs ahead`. None when that isn't known.
    pub fn stands(&self) -> Option<String> {
        let some = |n: usize, word: &str| (n > 0).then(|| format!("{n} {word}"));
        let docs = self.docs.then(|| "docs ahead".to_string());
        let how: Vec<String> = some(self.ahead?, "ahead").or(docs).into_iter().chain(some(self.behind?, "behind")).collect();
        Some(if how.is_empty() { "up to date".into() } else { how.join(", ") })
    }

    /// What the newest change it has does, in a line.
    pub fn change(&self) -> Option<Cow<'_, str>> {
        self.newest.as_ref().map(Said::title)
    }
}

impl Environments {
    /// The newest `room` changes of a branch, and where every environment stands beside them.
    pub async fn line(&mut self, branch: &str, room: usize) -> Result<Lined> {
        if let Some(v) = self.line_of(branch, room, "").await {
            let list = |k: &str| v[k].as_array().map(Vec::as_slice).unwrap_or_default();
            let newest = |e: &Value| e["changes"].get(0).cloned().or_else(|| list("changes").iter().find(|c| c["id"] == e["at"]).cloned());
            return Ok(Lined {
                changes: list("changes").iter().filter_map(|c| Shown::deserialize(c).ok()).collect(),
                more: v["more"] == true,
                envs: list("envs").iter().filter_map(|e| Some((e["env"].as_str()?.into(), Place::told(e, newest(e).as_ref())))).collect(),
            });
        }
        let mut served = vec![];
        for env in self.list().await? {
            if let Some((rec, _)) = self.get(&env).await? {
                served.push((env, rec.ns.clone().filter(|ns| !ns.is_empty())));
            }
        }
        let (mut past, mut line) = (History::default(), Line::new(branch, self.cb.get_branch(branch).await?.and_then(|(ptr, _)| ptr.head)));
        line.read(&self.cb, &mut past, room).await;
        let versions: Vec<String> = served.iter().filter_map(|(_, ns)| ns.clone()).collect::<HashSet<_>>().into_iter().collect();
        let on = stands(&self.cb, &mut past, &mut line, &versions).await?;
        let place = |ns: &String| {
            let s = &on[ns];
            let newest = s.ahead.iter().flatten().next().or(s.at.and_then(|i| line.steps.get(i)));
            Place::new(ns, &line, s, newest.map(|(_, p)| &**p))
        };
        let (changes, more) = line.shown(&on, room);
        Ok(Lined {
            changes: changes.into_iter().map(|(skipped, (id, p))| Shown { id: id.clone(), ns: p.result.clone(), said: Said::of(p), skipped }).collect(),
            more,
            envs: served.into_iter().map(|(env, ns)| (env, ns.as_ref().map(place).unwrap_or_default())).collect(),
        })
    }

    /// Where every environment stands beside `branch`, by name.
    pub async fn places(&mut self, branch: &str) -> Result<Vec<(String, Place)>> {
        Ok(self.line(branch, 1).await?.envs)
    }

    /// Where every branch stands beside `branch`: that one first, then the one that changed last.
    pub async fn branch_places(&mut self, branch: &str) -> Result<Vec<(String, Place)>> {
        let all = branches(&self.cb).await?;
        let this = all.iter().find(|(b, _)| b == branch).map(|(_, ptr)| ptr);
        let (newest, others) = if let Some(v) = self.line_of(branch, 1, "&branches=1").await {
            let others = v["branches"].as_array().into_iter().flatten();
            (Place::told(&v, v["changes"].get(0)).newest, others.filter_map(|b| Some((b["name"].as_str()?.into(), Place::told(b, b.get("change"))))).collect())
        } else {
            let (mut past, mut line) = (History::default(), Line::new(branch, this.and_then(|ptr| ptr.head.clone())));
            line.read(&self.cb, &mut past, 1).await;
            let others = beside(&mut self.cb, &mut past, &mut line, usize::MAX).await?;
            let place =
                |b: &Beside| Place { merged: b.left.is_merged(), docs: !b.left.docs.is_empty(), ..Place::new(&b.ns, &line, &b.stand, b.newest.as_deref()) };
            let others: Vec<(String, Place)> = others.iter().map(|b| (b.name.clone(), place(b))).collect();
            (line.steps.first().map(|(_, p)| Said::of(p)), others)
        };
        let mut out: Vec<(String, Place)> = vec![];
        if let Some(ptr) = this {
            let (this_name, at) = (branch.to_string(), ptr.head.clone());
            let (ns, branch) = (Some(ptr.ns.clone()), Some(this_name.clone()));
            let place = Place { ns, branch, at, ahead: Some(0), behind: Some(0), newest, ..Place::default() };
            out.push((this_name, place));
        }
        out.extend(others);
        // A Hub leaves out the ones that haven't changed for long.
        let told: HashSet<String> = out.iter().map(|(b, _)| b.clone()).collect();
        out.extend(all.into_iter().filter(|(b, _)| !told.contains(b)).map(|(b, ptr)| (b, Place { ns: Some(ptr.ns), ..Place::default() })));
        Ok(out)
    }

    /// The version that someone means by the first digits of its hash or by its name: one that an
    /// environment serves or did, or one of the last of a branch, `main` before the others. None
    /// when what they say can't be either.
    pub(crate) async fn meant(&mut self, said: &str) -> Result<Option<String>> {
        if !names_a_version(said) {
            return Ok(None);
        }
        let mut served = vec![];
        for env in self.list().await? {
            if let Some((rec, _)) = self.get(&env).await? {
                served.extend(rec.ns.iter().chain(&rec.history).chain(&rec.rolled_back).cloned());
            }
        }
        if let Some(i) = find_version(&served, said).map_err(|m| err("usage", m))? {
            return Ok(Some(served[i].clone()));
        }
        match self.made(said).await? {
            Some(change) => Ok(Some(change.ns)),
            None => Err(err("missing", format!("no version is called {said}, among the last ones of each branch and those that environments served"))),
        }
    }

    /// The change that someone means by its id, or by what the version is called that it made.
    pub async fn change_meant(&mut self, said: &str) -> Result<String> {
        match self.cb.change_id(said).await {
            Err(e) if e.code == "missing" && names_a_version(said) => Ok(self.made(said).await?.ok_or(e)?.id),
            id => Ok(id?),
        }
    }

    /// The change that made the version called this: one of the last of a branch, `main` before
    /// the others.
    async fn made(&mut self, said: &str) -> Result<Option<Shown>> {
        let mut names = self.cb.branches().await?;
        names.sort_by_key(|b| (b != "main", b.clone()));
        for b in names {
            let mut last = self.line(&b, MAX_LINE).await?.changes;
            let versions: Vec<String> = last.iter().map(|c| c.ns.clone()).collect();
            if let Some(i) = find_version(&versions, said).map_err(|m| err("usage", m))? {
                return Ok(Some(last.swap_remove(i)));
            }
        }
        Ok(None)
    }

    /// What going from one version to another brings and takes back. None when that isn't known.
    pub async fn way(&self, from: Option<&str>, to: &str) -> Option<Way> {
        if let Some(hub) = self.remote() {
            let from = from.map(|f| format!("&from={}", encode_component(f))).unwrap_or_default();
            let v = hub.ask(&format!("/v1/compare?to={}{from}", encode_component(to))).await.ok()?;
            // Oldest first there. A Hub of before knows only what comes.
            let some = |k: &str| Some(v[k].as_array()?.iter().rev().filter_map(|c| Said::deserialize(c).ok()).collect());
            return Some((some("changes")?, some("takesBack")?));
        }
        let m = moves(&self.cb, &mut History::default(), from, to).await?;
        let some = |all: &[Step]| all.iter().map(|(_, p)| Said::of(p)).collect();
        Some((some(&m.brings), some(&m.takes_back)))
    }

    /// What was done to each of these names on a branch ([`Codebase::name_histories`]), asked of
    /// the Hub where there is one. A history that can't be read is empty, and not complete.
    pub async fn histories(&self, branch: &str, names: &[String], limit: usize) -> Vec<NameHistory> {
        let unread = |name: &String| NameHistory { name: name.clone(), ..Default::default() };
        let Some(hub) = self.remote() else {
            return match self.cb.name_histories(branch, names, limit).await {
                Ok(all) => all,
                Err(_) => names.iter().map(unread).collect(),
            };
        };
        // Many in one call, as long as an address may be.
        const LONGEST: usize = 1500;
        let mut groups: Vec<Vec<&String>> = vec![];
        let mut long = LONGEST;
        for name in names {
            long += name.len() + 3;
            if long > LONGEST {
                groups.push(vec![]);
                long = name.len();
            }
            groups.last_mut().expect("just pushed").push(name);
        }
        let hub = &hub;
        let of = |what: String| async move { hub.ask(&format!("/v1/code/history?at={}&{what}&limit={limit}", encode_component(branch))).await };
        let mut out = vec![];
        for group in groups {
            let all: Vec<String> = group.iter().map(|n| encode_component(n)).collect();
            let all = of(format!("names={}", all.join(","))).await.ok().and_then(|v| Vec::<NameHistory>::deserialize(&v["names"]).ok());
            match all.filter(|all| all.len() == group.len()) {
                Some(all) => out.extend(all),
                // An older Hub answers for one at a time.
                None => {
                    let each = group.iter().map(|name| async {
                        let one = of(format!("name={}", encode_component(name))).await.ok().and_then(|v| NameHistory::deserialize(v).ok());
                        one.unwrap_or_else(|| unread(name))
                    });
                    out.extend(futures::stream::iter(each).buffered(8).collect::<Vec<_>>().await);
                }
            }
        }
        out
    }

    /// What a Hub says about a branch's changes and what stands beside them, in one call. None
    /// without a Hub, or from one that doesn't know the call: then it is worked out here.
    async fn line_of(&self, branch: &str, room: usize, more: &str) -> Option<Value> {
        self.remote()?.ask(&format!("/v1/deploy/line?branch={}&room={room}{more}", encode_component(branch))).await.ok()
    }
}
