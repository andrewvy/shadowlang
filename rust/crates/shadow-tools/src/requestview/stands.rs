//! How a merge request stands: what is in its way, what its tests say, what people say to it, and
//! what comes next.

use super::{Reader, begins, people, these};
use shadow_codebase::Codebase;
use shadow_core::error::ShadowError;
use shadow_core::text::{counted, line};
use shadow_deploy::branches::check_name;
use shadow_deploy::look::Look;
use shadow_deploy::records::{Needs, TestResult};
use shadow_deploy::requests::{ApprovalState, Checks, Failing, Request, View, needs_a_person, waiting_for};
use shadow_deploy::review::unconfirmed_lines;
use shadow_deploy::tested::{failed, failures, pass};

/// How many names are told of that don't fit any more. The rest are counted.
const SHOWN: usize = 8;

/// How it stands and what comes next, a paragraph each.
pub async fn standing(cb: &mut Codebase, v: &View, to: &Reader) -> Result<Vec<Vec<String>>, Box<ShadowError>> {
    let (look, r) = (&to.look, &v.request);
    if r.state != "open" {
        return Ok(vec![over(r, to).into_iter().chain(its_branch(v, to)).collect()]);
    }
    let mut t = in_the_way(v, look);
    let free = t.is_empty();
    t.extend(v.checks.iter().flat_map(|c| tests(look, r, c, free)));
    let not_confirmed = "not confirmed: ";
    t.extend(unconfirmed_lines(&v.unconfirmed, not_confirmed).iter().map(|l| if l.starts_with(not_confirmed) { heed(look, l) } else { l.clone() }));
    t.extend(v.approval.iter().map(|a| approval(r, a, look)));
    t.extend(r.asks.iter().map(|a| {
        let who = look.who(&a.by);
        heed(look, &if a.rev < r.revisions.len() { format!("Revised since {who} asked for changes") } else { format!("{} asked for changes", begins(&who)) })
    }));
    if !r.looks_good.is_empty() {
        t.push(look.done(&format!("Looks good to {}", people(look, &r.looks_good))));
    }
    if v.source_moved == Some(true) {
        t.push(heed(look, &format!("{} has changes that aren't offered yet: {}", r.source, to.revise(r))));
    }
    let next = if v.held.is_empty() && v.todos.is_empty() { next(v, to) } else { settle(cb, v, to).await? };
    Ok(vec![t, next])
}

fn heed(look: &Look, what: &str) -> String {
    format!("{} {what}", look.yellow("!"))
}

fn wrong(look: &Look, what: &str) -> String {
    format!("{} {what}", look.red("✗"))
}

/// How it ended.
fn over(r: &Request, to: &Reader) -> Vec<String> {
    let look = &to.look;
    if let Some(m) = &r.merged {
        let approved = if m.approved_by.is_empty() { String::new() } else { format!(", approved by {}", people(look, &m.approved_by)) };
        return vec![look.done(&format!("Merged by {} {}{approved}", look.who(&m.by), look.ago(&m.at)))];
    }
    let Some(d) = &r.closed else { return vec![] };
    let by = format!("by {} {}", look.who(&d.by), look.ago(&d.at));
    let again = to.approves().then(|| format!("  To open it again: shadow reopen {}", r.n));
    std::iter::once(if d.rejected { wrong(look, &format!("Rejected {by}")) } else { format!("Closed {by}") }).chain(again).collect()
}

/// What there is to do about the branch that it offered, for somebody at a terminal who isn't on it.
fn its_branch(v: &View, to: &Reader) -> Option<String> {
    let (look, r, branch) = (&to.look, &v.request, &v.request.source);
    let b = v.branch.as_ref().filter(|_| to.approves() && look.branch.as_ref() != Some(branch) && check_name(branch).is_ok())?;
    match (&b.deleted, r.merged.is_some()) {
        (None, true) if b.merged => Some(look.dim(&format!("  shadow branch rm {branch} deletes its branch"))),
        (None, true) if b.ahead > 0 => Some(heed(look, &format!("{branch} has {} since: shadow request open {branch}", counted(b.ahead, "change")))),
        (Some(by), false) => Some(look.dim(&format!("  {branch} was deleted {}: shadow branch restore {branch}", look.ago(&by.at)))),
        _ => None,
    }
}

/// What keeps it from merging, besides approvals.
fn in_the_way(v: &View, look: &Look) -> Vec<String> {
    let r = &v.request;
    let mut t = vec![];
    if !v.held.is_empty() {
        let names: Vec<String> = v.held.iter().map(|h| line(&h.name)).collect();
        t.push(wrong(look, &format!("{} and {} both changed {}", r.source, r.target, these(look, &names, 40))));
    }
    t.extend(v.todos.iter().take(SHOWN).map(|todo| {
        let why = todo.error.strip_prefix(&format!("{}: ", todo.name)).unwrap_or(&todo.error);
        wrong(look, &format!("{} would no longer check: {}", line(&todo.name), line(why)))
    }));
    if v.todos.len() > SHOWN {
        t.push(format!("  and {} more", v.todos.len() - SHOWN));
    }
    if t.is_empty() && v.approval.as_ref().is_none_or(|a| a.covered) {
        t.extend(v.blocked.iter().map(|why| wrong(look, &line(why))));
    }
    t
}

/// Whether it checks with what the target is now, and how its tests go there. `free`: nothing is in
/// its way.
fn tests(look: &Look, r: &Request, c: &Checks, free: bool) -> Vec<String> {
    let with = format!("with {} as it is now", r.target);
    let fail = c.tests - c.passed - c.left;
    let (new, old): (Vec<&Failing>, Vec<&Failing>) = c.failing.iter().partition(|f| f.new);
    let mut t = vec![];
    if !new.is_empty() {
        let result = |f: &&Failing| {
            let (name, error) = (f.name.clone(), f.error.clone());
            TestResult { name, hash: String::new(), pass: false, cached: false, error, late: false }
        };
        t.push(wrong(look, &format!("{} {with}", failed(fail, c.tests))));
        t.extend(failures(look, &new.iter().map(result).collect::<Vec<_>>()));
        t.extend(old.iter().take(SHOWN).map(|f| look.dim(&format!("      {}: fails on {} too", line(&f.name), r.target))));
    } else if fail > 0 {
        let names: Vec<String> = old.iter().map(|f| line(&f.name)).collect();
        let does = if fail == 1 { "as it does" } else { "as they do" };
        t.push(heed(look, &format!("{}, {does} on {}: {}", failed(fail, c.tests), r.target, look.names(&names, 48))));
    } else if free && c.left == 0 {
        let pass = if c.tests == 0 { ". There are no tests".into() } else { format!(", and {}", pass(c.tests)) };
        t.push(look.done(&format!("It checks {with}{pass}")));
    }
    if c.left > 0 {
        t.push(heed(look, &format!("{} had no time to run", counted(c.left, "test"))));
    }
    t
}

/// What the target's rule asks for, or who gave it.
fn approval(r: &Request, a: &ApprovalState, look: &Look) -> String {
    let by = people(look, &a.approved_by);
    if a.covered {
        return look.done(&format!("Approved by {by}"));
    }
    if !a.unseen.is_empty() {
        return heed(look, &waiting_for(r, a));
    }
    let what = if a.when == "always" { "every change" } else { "an agent's changes" };
    let whose = match (a.needed, a.not_initiator) {
        (..=1, false) => "a person's approval".to_string(),
        (..=1, true) => "an approval by someone else than who offers them".into(),
        (n, false) => format!("the approval of {n} people"),
        (n, true) => format!("the approval of {n} people, not only of who offers them"),
    };
    let so_far = if by.is_empty() { String::new() } else { format!(". Approved by {by} so far") };
    heed(look, &format!("{} takes {what} with {whose}{so_far}", r.target))
}

fn next(v: &View, to: &Reader) -> Vec<String> {
    let r = &v.request;
    let own = [Some(&r.author), r.responsible.as_ref()].into_iter().flatten().any(|who| to.is_me(who));
    let asked = r.asks.iter().any(|a| a.rev >= r.revisions.len());
    if asked && (own || to.agent) {
        return to.next(&format!("change {}, then {}", r.source, to.revise(r)));
    }
    if let Some(mine) = r.asks.iter().find(|a| to.is_me(&a.by)) {
        let fine = to.command("looks-good", r);
        return if mine.rev < r.revisions.len() { to.next(&fine) } else { vec![to.look.dim(&format!("If it is fine after all: {fine}"))] };
    }
    if let Some(a) = v.approval.as_ref().filter(|a| !a.covered) {
        let (needs, by) = (Needs { min: a.needed, not_initiator: a.not_initiator, reasons: vec![] }, r.answered_for_by());
        if to.can_approve(&a.approvers, &needs, &a.approved_by, &by) {
            return to.next(&format!("shadow approve {}", r.n));
        }
        let own = |who: &String| a.not_initiator && a.needed <= 1 && by.iter().all(|b| b == who);
        let who: Vec<String> = a.approvers.iter().filter(|who| !a.approved_by.contains(who) && !own(who)).cloned().collect();
        return vec![to.look.dim(&if who.is_empty() { "Nobody else can approve it yet".into() } else { format!("{} can approve it", people(&to.look, &who)) })];
    }
    // While somebody waits for changes only a person can merge it.
    if !v.mergeable || !r.asks.is_empty() && !to.approves() {
        return vec![];
    }
    if !to.approves() && !v.for_person.is_empty() {
        return vec![heed(&to.look, &format!("{}, and merge it", needs_a_person(r, &v.for_person)))];
    }
    let fails = v.checks.as_ref().is_some_and(|c| c.failing.iter().any(|f| f.new));
    if asked || fails { vec![format!("It can merge all the same: {}", to.merge(r))] } else { to.next(&to.merge(r)) }
}

/// How to have what is in the way out of it, step by step: on the branch that it offers.
async fn settle(cb: &mut Codebase, v: &View, to: &Reader) -> Result<Vec<String>, Box<ShadowError>> {
    let r = &v.request;
    let mut steps = vec![];
    if !to.agent && to.look.branch.as_ref() != Some(&r.source) {
        steps.push(format!("shadow switch {}", r.source));
    }
    if !has_all_of(cb, &r.source, &r.target).await {
        steps.push(if to.agent { format!("shadow merge {} {}", r.target, r.source) } else { format!("shadow merge {}", r.target) });
    }
    let mut mine = vec![];
    for h in &v.held {
        match cb.held_library(h).await? {
            Some(what) => steps.push(what),
            None => mine.push(line(&h.name)),
        }
    }
    mine.extend(v.todos.iter().map(|t| line(&t.name)));
    if !mine.is_empty() {
        let (mine, are) = (these(&to.look, &mine, 24), if mine.len() == 1 { "it" } else { "they" });
        if to.agent {
            steps.push(format!("save {mine} as {are} should be"));
        } else {
            steps.extend([format!("write {mine} as {are} should be"), "shadow save".into()]);
        }
    }
    steps.push(to.revise(r));
    Ok(std::iter::once("Next:".to_string()).chain(steps.iter().map(|s| format!("  {}", to.look.bold(s)))).collect())
}

/// Whether a branch has every change of another already, so that a merge would bring nothing.
async fn has_all_of(cb: &mut Codebase, branch: &str, other: &str) -> bool {
    let Ok(Some((ptr, _))) = cb.get_branch(other).await else { return false };
    let Ok(heads) = cb.branch_heads(&ptr).await else { return false };
    cb.incoming(branch, &heads).await.is_ok_and(|changes| changes.is_empty())
}
