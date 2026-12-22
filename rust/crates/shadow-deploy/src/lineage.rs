//! Where versions stand on a branch's line of changes: which branch an environment runs, what
//! `main` has that it doesn't, and what it has that `main` doesn't.
//!
//! Each patch of a branch added changes to the branch's set, or took some out. What two branches
//! have is compared by those changes, not by patches: a branch whose request was merged has
//! nothing `main` lacks, and one that took in `main`'s newer changes is not behind them. Only
//! the patches since the two parted are read.

use crate::Result;
use crate::compare::History;
use futures::future::join_all;
use shadow_codebase::{BranchPtr, Codebase, PatchObj};
use shadow_store::PARALLEL_READS;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Patches of a line read at most to find the versions on it.
const MAX_LINE: usize = 300;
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
