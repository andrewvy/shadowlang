//! Merge requests: a numbered offer of one branch's changes to another, with comments, "Looks
//! good" marks and a merge. They live in the project's store beside `pending/`:
//!
//! - `requests/seq`: the last number given out (a compare-and-swap counter);
//! - `requests/<n>`: the request (`Request`), a mutable record;
//! - `comments/<n>/<id>`: one comment each, written once (beside `requests/`, not below a
//!   request: a folder store can't hold `requests/<n>` and keys under it).
//!
//! A request offers what its source branch held when it was opened or last revised (the
//! revision's heads), not whatever the branch holds later: a merge brings exactly the changes
//! people looked at. `revise` takes the branch's changes again.
//!
//! `author` is who the writer says it is (as for pending promotion requests); on a Hub the
//! store stamps `responsible`, the person answerable for the token that wrote it.
//!
//! A branch the trust log gives a rule (`BranchRule`; a new trust root gives `main` one) takes
//! an agent's changes only through a request that enough people approved with a passkey or
//! security key: `mergeapprovals/<n>/<key>-<nonce>`, each a signed payload naming the exact
//! changes offered (`approval_payload`). An approval carries over when only the target moved,
//! and a new revision needs new ones (decisions 2, 3 and 6 of the design).
//!
//! Not here yet: one numbering shared with promotion requests (decision 5).

use crate::records::{Approval, safe_key_id};
use crate::trust::{BranchRule, NS_MERGE, Trust};
use crate::util::{iso, iso_now, now_ms, parse_iso};
use crate::{Result, err, store_err};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_codebase::{Change, Codebase, EditResult, Held, NsMap, Todo};
use shadow_store::ObjectStore;
use std::collections::HashSet;

pub use crate::diff::{Line, Part, line_diff};

/// Requests `list` returns at most, newest first.
pub const MAX_LIST: usize = 200;
/// Comments read per request.
pub const MAX_COMMENTS: usize = 500;
/// Names a view shows with their source.
pub const MAX_NAMES: usize = 200;
/// Longest title and description, and comment.
pub const MAX_TITLE: usize = 200;
pub const MAX_TEXT: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub v: u32,
    pub n: u64,
    /// "merge".
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible: Option<String>,
    /// The branch the changes come from, and the one they go into.
    pub source: String,
    pub target: String,
    pub created: String,
    /// "open", "merged" or "closed".
    pub state: String,
    /// What the request offered, oldest first; the last one is what a merge brings.
    pub revisions: Vec<Revision>,
    #[serde(default)]
    pub looks_good: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Done>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<Merged>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    /// The source branch's frontier changes at the time.
    pub heads: Vec<String>,
    pub at: String,
    pub by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    pub by: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Merged {
    pub by: String,
    pub at: String,
    /// The merge patch on the target, if the merge moved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// The target's namespace before and after.
    pub base: String,
    pub result: String,
    /// The changes the merge added, in the order they applied.
    pub changes: Vec<String>,
    /// The people whose approvals let it land, when the target's rule asked for any.
    #[serde(default, rename = "approvedBy", skip_serializing_if = "Vec::is_empty")]
    pub approved_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible: Option<String>,
    pub text: String,
    /// The definition it is about, by name and the hash it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    pub at: String,
}

/// What opening a request needs.
#[derive(Debug, Clone, Default)]
pub struct Opening {
    pub source: String,
    pub target: String,
    pub title: String,
    pub description: String,
}

/// One name a request changes on its target.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NameChange {
    pub name: String,
    /// The name it had, when the request only renames it (same hash under a new name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    /// What it is: "fn", "test", "type", "table" or "lib" (of what it was, once removed).
    pub kind: String,
    /// A test, or a definition kept for tests (`for_tests`): shown apart from the code.
    pub for_tests: bool,
    /// Moved by the merge to follow what a change moved (a caller), not written by a change, or
    /// written again with the same source: it reads the same and only uses new versions.
    pub derived: bool,
    /// The changes that wrote it.
    pub by: Vec<String>,
    /// The definition's source, line by line.
    pub lines: Vec<Line>,
    /// Its type before and after, as a diff, when a function's type changed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sig: Vec<Line>,
    /// Effects its type allows now that it didn't (all of them for a new function), and
    /// effects it no longer allows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects_added: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects_removed: Vec<String>,
    /// The tests that reach it after the merge, by name (empty for tests, types and what is removed).
    pub tested_by: Vec<String>,
}

/// A request as its page shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub request: Request,
    /// The changes it brings (or brought, once merged), in the order they apply.
    pub changes: Vec<Change>,
    pub names: Vec<NameChange>,
    /// Names left out of `names` past MAX_NAMES.
    pub more_names: usize,
    pub held: Vec<Held>,
    pub todos: Vec<Todo>,
    pub comments: Vec<Comment>,
    /// The source branch has changes the last revision doesn't offer (None: the branch is gone).
    pub source_moved: Option<bool>,
    /// Whether a merge would go through now.
    pub mergeable: bool,
    /// Why not, when it wouldn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// What the target's rule asks of this request, when it asks anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalState>,
    /// Checks on the result of merging it now (`checks`), when someone ran them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    /// For an open request: the target's names now and after the merge, and the target's namespace.
    #[serde(skip)]
    pub result: Option<(String, NsMap, NsMap)>,
}

/// What the result of merging a request now would do: does it check, do its tests pass.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Checks {
    /// The target's namespace it was checked against (they re-run when the target moves).
    pub against: String,
    /// Definitions on the result, and those that would no longer check.
    pub definitions: usize,
    pub errors: usize,
    /// Tests on the result: how many, how many passed, how many ran now (the rest came from the cache).
    pub tests: usize,
    pub passed: usize,
    pub ran: usize,
    pub failing: Vec<Failing>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Failing {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// It passes on the target, or isn't there: this request breaks it.
    pub new: bool,
}

/// Run the checks on what merging the request now would give. Tests run through the test
/// cache, so after the first run only tests whose code changed run again.
pub async fn checks(envs: &mut crate::env::Environments, v: &View) -> Result<Option<Checks>> {
    let Some((against, before, after)) = &v.result else { return Ok(None) };
    let tests = envs.run_tests(after).await?;
    let failed: Vec<&crate::records::TestResult> = tests.iter().filter(|t| !t.pass).collect();
    let mut failing = vec![];
    if !failed.is_empty() {
        let was: std::collections::HashMap<String, bool> = envs.run_tests(before).await?.into_iter().map(|t| (t.name, t.pass)).collect();
        for t in failed.iter().take(50) {
            failing.push(Failing { name: t.name.clone(), error: t.error.clone(), new: was.get(&t.name).is_none_or(|p| *p) });
        }
    }
    Ok(Some(Checks {
        against: against.clone(),
        definitions: after.len(),
        errors: v.todos.len(),
        tests: tests.len(),
        passed: tests.iter().filter(|t| t.pass).count(),
        ran: tests.iter().filter(|t| !t.cached).count(),
        failing,
    }))
}

/// How long a merge approval stays good. It names the exact changes offered, so it carries
/// over while only the target moves; a new revision needs a new one.
pub const APPROVAL_DAYS: i64 = 7;

/// Where the target's rule stands for a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalState {
    /// People needed, and why: "agent" (a change an agent wrote would land) or "always".
    pub needed: i64,
    pub when: String,
    /// The person answering for the request can't be the only approver.
    pub not_initiator: bool,
    /// People whose approvals cover what the request offers now.
    pub approved_by: Vec<String>,
    pub covered: bool,
    /// People the trust log lets approve.
    pub approvers: Vec<String>,
}

/// What an approval names: the request, its target and the exact changes its last revision
/// offers. Not the target's state, so it carries over when only the target moves.
pub fn evidence(r: &Request) -> String {
    let heads = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
    shadow_core::hash_of(&json!({ "kind": "merge", "request": r.n, "source": r.source, "target": r.target, "heads": heads }))
}

/// The payload a person signs (namespace NS_MERGE) to approve what a request offers now.
pub fn approval_payload(r: &Request, incoming: &[Change]) -> Value {
    let mut nonce = [0u8; 12];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
    let mut authors: Vec<&str> = incoming.iter().map(|c| c.author.as_str()).collect();
    authors.sort();
    authors.dedup();
    json!({
        "v": 1, "kind": "merge", "request": r.n, "title": r.title, "source": r.source, "target": r.target,
        "heads": r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default(),
        "changes": incoming.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        "authors": authors,
        "evidence": evidence(r),
        "initiator": r.responsible.clone().unwrap_or_else(|| r.author.clone()),
        "expires": iso(now_ms() + APPROVAL_DAYS * 24 * 3_600_000),
        "nonce": crate::util::b64url(&nonce),
    })
}

pub fn approval_key(a: &Approval) -> String {
    let n = a.payload.get("request").map(|v| v.to_string()).unwrap_or_default();
    format!("mergeapprovals/{n}/{}-{}", safe_key_id(&a.key_id()), a.field("nonce").unwrap_or(""))
}

/// Why a merge approval can't be stored: it must be a present, enrolled person's signature
/// over a merge payload, filed under its request.
pub fn check_approval(trust: &Trust, key: &str, a: &Approval, now: i64) -> std::result::Result<(), String> {
    if a.field("kind") != Some("merge") || a.payload.get("request").and_then(Value::as_u64).is_none() {
        return Err("not a merge approval".into());
    }
    if key != approval_key(a) {
        return Err("approval is filed under the wrong request".into());
    }
    let c = trust.check(&a.payload, NS_MERGE, &a.sig, Some(now), false);
    if !c.ok {
        return Err(format!("approval does not verify: {}", c.error.unwrap_or_default()));
    }
    let k = c.key.as_ref().map(|k| k.principal.clone()).unwrap_or_default();
    if !c.human {
        return Err(format!("approval by {k} is not a person's with presence"));
    }
    if k != a.principal {
        return Err("approval names a different principal than its key".into());
    }
    Ok(())
}

/// Store an approval after checking it.
pub async fn submit_approval(store: &dyn ObjectStore, trust: &Trust, a: &Approval) -> Result<()> {
    let key = approval_key(a);
    check_approval(trust, &key, a, now_ms()).map_err(|e| err("auth", e))?;
    let body = serde_json::to_string(a).map_err(|e| err("internal", e.to_string()))?;
    store.put_if_absent(&key, &body).await.map_err(store_err)?;
    Ok(())
}

pub async fn approvals(store: &dyn ObjectStore, n: u64) -> Result<Vec<Approval>> {
    let mut out = vec![];
    for k in store.list(&format!("mergeapprovals/{n}/")).await.map_err(store_err)?.into_iter().take(200) {
        let Some(o) = store.get(&k).await.map_err(store_err)? else { continue };
        if let Ok(a) = serde_json::from_str::<Approval>(&o.body) {
            out.push(a);
        }
    }
    Ok(out)
}

/// What the target's rule asks of a request bringing `incoming`, and whether the approvals
/// given cover it. None when the target has no rule, or its rule doesn't apply.
pub fn approval_state(trust: Option<&Trust>, r: &Request, incoming: &[Change], given: &[Approval], now: i64) -> Option<ApprovalState> {
    let trust = trust?;
    let rule: &BranchRule = trust.branch_rule(&r.target)?;
    if !rule.applies(incoming.iter().map(|c| c.author.as_str())) {
        return None;
    }
    let ev = evidence(r);
    let mut approved_by: Vec<String> = vec![];
    for a in given {
        let current = a.field("kind") == Some("merge")
            && a.payload.get("request").and_then(Value::as_u64) == Some(r.n)
            && a.field("target") == Some(r.target.as_str())
            && a.field("evidence") == Some(ev.as_str())
            && a.field("expires").and_then(parse_iso).is_some_and(|e| e > now);
        if !current {
            continue;
        }
        let c = trust.check(&a.payload, NS_MERGE, &a.sig, Some(now), false);
        let Some(k) = c.key.filter(|k| c.ok && c.human && k.principal == a.principal) else { continue };
        if !approved_by.contains(&k.principal) {
            approved_by.push(k.principal);
        }
    }
    approved_by.sort();
    let not_initiator = rule.not_initiator == Some(true);
    let initiator = r.responsible.as_deref().unwrap_or(&r.author);
    let enough = approved_by.len() as i64 >= rule.min;
    let covered = enough && (!not_initiator || approved_by.iter().any(|p| p != initiator));
    Some(ApprovalState { needed: rule.min, when: rule.when.clone(), not_initiator, approved_by, covered, approvers: trust.human_principals() })
}

fn key(n: u64) -> String {
    format!("requests/{n}")
}

/// The number in `requests/<n>`, for that key alone (not its comments).
pub fn number_of_key(k: &str) -> Option<u64> {
    let rest = k.strip_prefix("requests/")?;
    if rest.is_empty() || rest.len() > 12 || !rest.bytes().all(|b| b.is_ascii_digit()) || rest.starts_with('0') {
        return None;
    }
    rest.parse().ok()
}

/// The request number and comment id in `comments/<n>/<id>`.
pub fn comment_key(k: &str) -> Option<(u64, &str)> {
    let rest = k.strip_prefix("comments/")?;
    let (n, id) = rest.split_once('/')?;
    let n = number_of_key(&format!("requests/{n}"))?;
    let ok = !id.is_empty() && id.len() <= 80 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then_some((n, id))
}

fn check_title(t: &str) -> Result<String> {
    let t = t.trim();
    if t.is_empty() {
        return Err(err("usage", "a request needs a title"));
    }
    if t.chars().count() > MAX_TITLE {
        return Err(err("usage", format!("a title is at most {MAX_TITLE} characters")));
    }
    Ok(t.to_string())
}

fn check_text(t: &str, what: &str) -> Result<()> {
    if t.chars().count() > MAX_TEXT {
        return Err(err("usage", format!("{what} is at most {MAX_TEXT} characters")));
    }
    Ok(())
}

/// The next request number.
async fn next_number(store: &dyn ObjectStore) -> Result<u64> {
    for _ in 0..16 {
        let cur = store.get("requests/seq").await.map_err(store_err)?;
        let (n, etag) = match &cur {
            Some(o) => (o.body.trim().parse::<u64>().map_err(|_| err("integrity", "requests/seq is not a number"))?, Some(o.etag.as_str())),
            None => (0, None),
        };
        if store.put_if_match("requests/seq", &(n + 1).to_string(), etag).await.map_err(store_err)?.is_some() {
            return Ok(n + 1);
        }
    }
    Err(err("contention", "too many requests opened at once; try again"))
}

pub async fn get(store: &dyn ObjectStore, n: u64) -> Result<Option<(Request, String)>> {
    let Some(o) = store.get(&key(n)).await.map_err(store_err)? else { return Ok(None) };
    let r: Request = serde_json::from_str(&o.body).map_err(|e| err("integrity", format!("request #{n} is unreadable: {e}")))?;
    Ok(Some((r, o.etag)))
}

async fn need(store: &dyn ObjectStore, n: u64) -> Result<(Request, String)> {
    get(store, n).await?.ok_or_else(|| err("missing", format!("no request #{n}")))
}

/// Requests in this state ("open", "merged", "closed"; None for all), newest first.
pub async fn list(store: &dyn ObjectStore, state: Option<&str>) -> Result<Vec<Request>> {
    let mut ns: Vec<u64> = store.list("requests/").await.map_err(store_err)?.iter().filter_map(|k| number_of_key(k)).collect();
    ns.sort_unstable_by(|a, b| b.cmp(a));
    let mut out = vec![];
    for n in ns {
        if out.len() >= MAX_LIST {
            break;
        }
        let Some((r, _)) = get(store, n).await? else { continue };
        if state.is_none_or(|s| s == r.state) {
            out.push(r);
        }
    }
    Ok(out)
}

/// Change a request with compare-and-swap; `f` may refuse.
async fn update(store: &dyn ObjectStore, n: u64, f: &(dyn Fn(&mut Request) -> Result<()> + Send + Sync)) -> Result<Request> {
    for _ in 0..8 {
        let (mut r, etag) = need(store, n).await?;
        f(&mut r)?;
        let body = serde_json::to_string(&r).expect("request json");
        if store.put_if_match(&key(n), &body, Some(&etag)).await.map_err(store_err)?.is_some() {
            return Ok(r);
        }
    }
    Err(err("contention", format!("request #{n} is changing too fast; try again")))
}

async fn heads_of(cb: &mut Codebase, branch: &str) -> Result<Option<Vec<String>>> {
    let Some((ptr, _)) = cb.get_branch(branch).await? else { return Ok(None) };
    let mut h = cb.branch_set(&ptr).await?.heads;
    h.sort();
    Ok(Some(h))
}

/// Open a request to merge `o.source` into `o.target`.
pub async fn open(cb: &mut Codebase, o: &Opening, author: &str, responsible: Option<&str>) -> Result<Request> {
    let title = check_title(&o.title)?;
    check_text(&o.description, "a description")?;
    if o.source == o.target {
        return Err(err("usage", "a request merges one branch into another"));
    }
    let Some(heads) = heads_of(cb, &o.source).await? else { return Err(err("missing", format!("no branch named '{}'", o.source))) };
    if cb.get_branch(&o.target).await?.is_none() {
        return Err(err("missing", format!("no branch named '{}'", o.target)));
    }
    let p = cb.preview(&o.target, &heads).await?;
    if p.changes.is_empty() {
        return Err(err("usage", format!("'{}' already has every change on '{}'", o.target, o.source)));
    }
    let n = next_number(cb.store.as_ref()).await?;
    let at = iso_now();
    let r = Request {
        v: 1,
        n,
        kind: "merge".into(),
        title,
        description: o.description.trim().to_string(),
        author: author.into(),
        responsible: responsible.map(str::to_string),
        source: o.source.clone(),
        target: o.target.clone(),
        created: at.clone(),
        state: "open".into(),
        revisions: vec![Revision { heads, at, by: author.into() }],
        looks_good: vec![],
        closed: None,
        merged: None,
    };
    let body = serde_json::to_string(&r).expect("request json");
    if cb.store.put_if_match(&key(n), &body, None).await.map_err(store_err)?.is_none() {
        return Err(err("contention", format!("request #{n} already exists")));
    }
    Ok(r)
}

/// Offer what the source branch holds now.
pub async fn revise(cb: &mut Codebase, n: u64, by: &str) -> Result<Request> {
    let (r, _) = need(cb.store.as_ref(), n).await?;
    let Some(heads) = heads_of(cb, &r.source).await? else { return Err(err("missing", format!("branch '{}' is gone", r.source))) };
    let by = by.to_string();
    update(cb.store.as_ref(), n, &move |r: &mut Request| {
        if r.state != "open" {
            return Err(err("usage", format!("request #{} is {}", r.n, r.state)));
        }
        if r.revisions.last().is_some_and(|l| l.heads == heads) {
            return Err(err("usage", format!("request #{} already offers everything on '{}'", r.n, r.source)));
        }
        r.revisions.push(Revision { heads: heads.clone(), at: iso_now(), by: by.clone() });
        // A mark was for what people saw.
        r.looks_good.clear();
        Ok(())
    })
    .await
}

pub async fn looks_good(store: &dyn ObjectStore, n: u64, who: &str) -> Result<Request> {
    let who = who.to_string();
    update(store, n, &move |r: &mut Request| {
        if r.state != "open" {
            return Err(err("usage", format!("request #{} is {}", r.n, r.state)));
        }
        if !r.looks_good.contains(&who) {
            r.looks_good.push(who.clone());
        }
        Ok(())
    })
    .await
}

pub async fn close(store: &dyn ObjectStore, n: u64, who: &str) -> Result<Request> {
    let who = who.to_string();
    update(store, n, &move |r: &mut Request| {
        if r.state != "open" {
            return Err(err("usage", format!("request #{} is {}", r.n, r.state)));
        }
        r.state = "closed".into();
        r.closed = Some(Done { by: who.clone(), at: iso_now() });
        Ok(())
    })
    .await
}

pub async fn reopen(store: &dyn ObjectStore, n: u64) -> Result<Request> {
    update(store, n, &|r: &mut Request| {
        if r.state != "closed" {
            return Err(err("usage", format!("request #{} is {}", r.n, r.state)));
        }
        r.state = "open".into();
        r.closed = None;
        Ok(())
    })
    .await
}

pub async fn comment(store: &dyn ObjectStore, n: u64, author: &str, responsible: Option<&str>, text: &str, about: Option<(&str, &str)>) -> Result<Comment> {
    let text = text.trim();
    if text.is_empty() {
        return Err(err("usage", "a comment needs some text"));
    }
    check_text(text, "a comment")?;
    need(store, n).await?;
    let mut c = Comment {
        id: String::new(),
        author: author.into(),
        responsible: responsible.map(str::to_string),
        text: text.into(),
        name: about.map(|a| a.0.to_string()),
        hash: about.map(|a| a.1.to_string()),
        at: iso_now(),
    };
    // Numbered in the order they are written: the next free number.
    for _ in 0..8 {
        let have = store.list(&format!("comments/{n}/")).await.map_err(store_err)?.iter().filter(|k| comment_key(k).is_some()).count();
        c.id = format!("{:06}", have + 1);
        let body = serde_json::to_string(&c).expect("comment json");
        if store.put_if_absent(&format!("comments/{n}/{}", c.id), &body).await.map_err(store_err)? {
            return Ok(c);
        }
    }
    Err(err("contention", format!("too many comments on #{n} at once; try again")))
}

pub async fn comments(store: &dyn ObjectStore, n: u64) -> Result<Vec<Comment>> {
    let mut keys: Vec<String> =
        store.list(&format!("comments/{n}/")).await.map_err(store_err)?.into_iter().filter(|k| comment_key(k).is_some_and(|(m, _)| m == n)).collect();
    keys.sort();
    keys.truncate(MAX_COMMENTS);
    let mut out = vec![];
    for k in keys {
        let Some(o) = store.get(&k).await.map_err(store_err)? else { continue };
        let Ok(mut c) = serde_json::from_str::<Comment>(&o.body) else { continue };
        c.id = comment_key(&k).map(|(_, id)| id.to_string()).unwrap_or_default();
        out.push(c);
    }
    Ok(out)
}

/// Why a merge of what the preview shows wouldn't go through.
fn blocked(p: &shadow_codebase::Preview) -> Option<String> {
    if let Some(h) = p.held.first() {
        return Some(format!("{} is changed two ways; edit it on the source branch to settle it", h.name));
    }
    if let Some(t) = p.todos.first() {
        return Some(format!("{} would no longer check: {}", t.name, t.error));
    }
    None
}

/// Merge what the request's last revision offers into its target. With a trust log, the
/// target's rule must be met by the approvals stored for the request.
pub async fn merge(cb: &mut Codebase, trust: Option<&Trust>, n: u64, who: &str) -> Result<(Request, Option<EditResult>)> {
    let (r, _) = need(cb.store.as_ref(), n).await?;
    if r.state != "open" {
        return Err(err("usage", format!("request #{n} is {}", r.state)));
    }
    let heads = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
    let p = cb.preview(&r.target, &heads).await?;
    if let Some(why) = blocked(&p) {
        return Err(err("conflict", format!("request #{n} can't merge yet: {why}")));
    }
    let given = if trust.is_some() { approvals(cb.store.as_ref(), n).await? } else { vec![] };
    let state = approval_state(trust, &r, &p.changes, &given, now_ms());
    if let Some(a) = state.as_ref().filter(|a| !a.covered) {
        return Err(err("pending", format!("request #{n} can't merge yet: {}", waiting_for(&r, a))));
    }
    let approved_by = state.map(|a| a.approved_by).unwrap_or_default();
    let changes: Vec<String> = p.changes.iter().map(|c| c.id.clone()).collect();
    let (res, base, result, patch) = if changes.is_empty() {
        // Already there (merged some other way): mark it merged.
        (None, p.base.clone(), p.base.clone(), None)
    } else {
        let e = cb.merge_heads(&r.target, &heads, who, &format!("merge request #{n}: {}", r.title)).await?;
        let (b, res, pa) = (e.base.clone(), e.result.clone(), e.patch.clone());
        (Some(e), b, res, pa)
    };
    let who = who.to_string();
    let req = update(cb.store.as_ref(), n, &move |r: &mut Request| {
        if r.state != "open" {
            return Err(err("usage", format!("request #{} is {}", r.n, r.state)));
        }
        r.state = "merged".into();
        r.merged = Some(Merged {
            by: who.clone(),
            at: iso_now(),
            patch: patch.clone(),
            base: base.clone(),
            result: result.clone(),
            changes: changes.clone(),
            approved_by: approved_by.clone(),
        });
        Ok(())
    })
    .await?;
    Ok((req, res))
}

/// What a person reads before approving a merge request: who brings what, from where, into
/// where, and every name it writes.
pub fn review_text(v: &View) -> String {
    let r = &v.request;
    let mut t = vec![
        format!("#{} {}", r.n, r.title),
        format!("{} brings {} change(s) from {} into {} (revision {})", r.author, v.changes.len(), r.source, r.target, r.revisions.len()),
    ];
    if let Some(who) = r.responsible.as_deref().filter(|w| *w != r.author) {
        t.push(format!("answered for by {who}"));
    }
    if !r.description.is_empty() {
        t.push(String::new());
        t.push(r.description.clone());
    }
    t.push(String::new());
    t.push("Changes".into());
    for c in &v.changes {
        t.push(format!("  {}  {}  {}", shadow_core::short_hash(&c.id), c.author, c.intent));
    }
    t.extend(names_text(v, "  "));
    if v.more_names > 0 {
        t.push(format!("  ... and {} more", v.more_names));
    }
    if let Some(b) = &v.blocked {
        t.push(String::new());
        t.push(format!("Not mergeable yet: {b}"));
    }
    t.join("\n")
}

/// The names a request changes, as text: the code, then its tests (as the page shows them).
/// Each name says whether it was renamed or only follows, then what its type, effects and tests
/// say, then its removed and added lines; every line starts with `indent`.
pub fn names_text(v: &View, indent: &str) -> Vec<String> {
    let mut t = vec![];
    for (title, tests) in [("Names", false), ("Tests", true)] {
        let names: Vec<&NameChange> = v.names.iter().filter(|n| n.for_tests == tests).collect();
        if names.is_empty() {
            continue;
        }
        t.push(String::new());
        t.push(title.into());
        for n in names {
            let mark = match (&n.before, &n.after) {
                (None, _) => "+",
                (_, None) => "-",
                _ => "~",
            };
            let note = match (&n.renamed_from, n.derived) {
                (Some(f), _) => format!("  (renamed from {f})"),
                (None, true) => "  (follows)".into(),
                _ => String::new(),
            };
            t.push(format!("{indent}{mark} {}{note}", n.name));
            let more = format!("{indent}    ");
            if let (Some(a), Some(b)) = (n.sig.iter().find(|l| l.op == "-"), n.sig.iter().find(|l| l.op == "+")) {
                t.push(format!("{more}type: {} -> {}", a.text, b.text));
            }
            if !n.effects_added.is_empty() {
                t.push(format!("{more}{}: {}", if n.before.is_some() { "now uses" } else { "uses" }, n.effects_added.join(", ")));
            }
            if !n.effects_removed.is_empty() {
                t.push(format!("{more}no longer uses: {}", n.effects_removed.join(", ")));
            }
            if !n.derived && !n.for_tests && n.kind == "fn" && n.after.is_some() {
                t.push(match n.tested_by.len() {
                    0 => format!("{more}no test reaches it"),
                    1..=3 => format!("{more}tested by {}", n.tested_by.join(", ")),
                    k => format!("{more}tested by {k} tests"),
                });
            }
            for l in n.lines.iter().filter(|l| l.op != " ") {
                t.push(format!("{more}{} {}", l.op, l.text));
            }
        }
    }
    t
}

/// What an uncovered rule still needs, in words.
pub fn waiting_for(r: &Request, a: &ApprovalState) -> String {
    let left = (a.needed - a.approved_by.len() as i64).max(1);
    let who = if a.when == "always" { "every change".to_string() } else { "an agent's changes".to_string() };
    let mut s = format!("{} takes {who} with {} person's approval; {left} more needed: shadow request approve {}", r.target, a.needed, r.n);
    if a.needed > 1 {
        s = s.replace("person's", "people's");
    }
    if a.not_initiator && a.approved_by.len() as i64 >= a.needed {
        s = format!("{} needs an approval from someone other than {}", r.target, r.responsible.as_deref().unwrap_or(&r.author));
    }
    s
}

/// Name segments that mark a definition kept for tests (`board.fixture.issue`, `tests.seed`).
const TEST_SEGMENTS: [&str; 7] = ["test", "tests", "testing", "fixture", "fixtures", "mock", "mocks"];

/// Is a definition part of the tests rather than the code: a test, or named under a segment
/// such as `fixture` or `tests` (a request's page shows these apart, as tests).
pub fn for_tests(name: &str, kind: &str) -> bool {
    kind == "test" || name.split('.').any(|s| TEST_SEGMENTS.iter().any(|t| s.eq_ignore_ascii_case(t)))
}

fn kind_name(k: Option<shadow_codebase::Kind>) -> &'static str {
    use shadow_codebase::Kind;
    match k {
        Some(Kind::Test) => "test",
        Some(Kind::Type) => "type",
        Some(Kind::Table) => "table",
        Some(Kind::Lib) => "lib",
        Some(Kind::Fn | Kind::Impl) | None => "fn",
    }
}

async fn source_of(cb: &mut Codebase, ns: &NsMap, name: &str) -> String {
    cb.view(ns, name).await.unwrap_or_default()
}

async fn name_changes(cb: &mut Codebase, before: &NsMap, after: &NsMap, changes: &[Change]) -> (Vec<NameChange>, usize) {
    let mut written: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for c in changes {
        for n in c.touches().into_keys() {
            written.entry(n).or_default().push(c.id.clone());
        }
    }
    // Code that only calls things by other names now keeps its hash: its text changed all the same.
    let mut renames_calls: HashSet<&String> = HashSet::new();
    for (n, h) in after.iter().filter(|(n, h)| written.contains_key(*n) && before.get(*n) == Some(h)) {
        if before.written().get(n) != after.written().get(n) && cb.preload([h]).await.is_ok() && source_of(cb, before, n).await != source_of(cb, after, n).await
        {
            renames_calls.insert(n);
        }
    }
    let mut names: Vec<&String> = before
        .keys()
        .chain(after.keys())
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|n| before.get(*n) != after.get(*n) || renames_calls.contains(n))
        .collect();
    // What the changes wrote first, then what followed them; by name within each.
    names.sort_by(|a, b| written.contains_key(*b).cmp(&written.contains_key(*a)).then_with(|| shadow_core::hash::utf16_cmp(a, b)));
    // A name a change renamed (or that went away while another came with the same hash) shows
    // as one entry, under its new name. Renames chain: a -> b, then b -> c is a -> c.
    let mut renamed: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for c in changes {
        for m in &c.moves {
            if let shadow_codebase::Move::Rename { from, to, .. } = m {
                let first = renamed.remove(from).unwrap_or_else(|| from.clone());
                renamed.insert(to.clone(), first);
            }
        }
    }
    renamed.retain(|to, from| !before.contains_key(to) && after.contains_key(to) && before.contains_key(from) && !after.contains_key(from));
    let mut gone: std::collections::HashMap<&String, Vec<&String>> = std::collections::HashMap::new();
    let taken: HashSet<String> = renamed.values().cloned().collect();
    for n in names.iter().filter(|n| !after.contains_key(**n) && !taken.contains(**n)) {
        if let Some(h) = before.get(*n) {
            gone.entry(h).or_default().push(n);
        }
    }
    let mut by_hash = vec![];
    for n in names.iter().filter(|n| !before.contains_key(**n) && !renamed.contains_key(**n)) {
        if let Some(old) = after.get(*n).and_then(|h| gone.get_mut(h)).and_then(|v| (!v.is_empty()).then(|| v.remove(0))) {
            by_hash.push(((*n).clone(), old.clone()));
        }
    }
    renamed.extend(by_hash);
    let old_names: HashSet<&String> = renamed.values().collect();
    names.retain(|n| !old_names.contains(n));
    let more = names.len().saturating_sub(MAX_NAMES);
    let names: Vec<&String> = names.into_iter().take(MAX_NAMES).collect();
    // Which tests reach what this request writes (functions only: a type is reached through them).
    let targets: HashSet<String> = names
        .iter()
        .filter_map(|n| after.get(*n))
        .filter(|h| matches!(cb.kind_of(h), Some(shadow_codebase::Kind::Fn | shadow_codebase::Kind::Impl) | None))
        .cloned()
        .collect();
    let reaching = cb.tests_reaching(after, &targets).await.unwrap_or_default();
    let mut out = vec![];
    for name in names {
        let from = renamed.get(name).cloned();
        let old_name = from.as_ref().unwrap_or(name);
        let (b, a) = (before.get(old_name).cloned(), after.get(name).cloned());
        let old = if b.is_some() { source_of(cb, before, old_name).await } else { String::new() };
        let new = if a.is_some() { source_of(cb, after, name).await } else { String::new() };
        let kind = kind_name(a.as_deref().or(b.as_deref()).and_then(|h| cb.kind_of(h)));
        let was = if b.is_some() { cb.term_facts(before, old_name).await.ok().flatten() } else { None };
        let is = if a.is_some() { cb.term_facts(after, name).await.ok().flatten() } else { None };
        // Its type, when it changed (both versions are functions).
        let sig = match (&was, &is) {
            (Some((x, _)), Some((y, _))) if x != y => line_diff(x, y),
            _ => vec![],
        };
        let effs = |f: &Option<(String, Vec<String>)>| f.as_ref().map(|x| x.1.clone()).unwrap_or_default();
        let (ew, ei) = (effs(&was), effs(&is));
        let lines = line_diff(&old, &new);
        let same = from.is_none() && b.is_some() && a.is_some() && sig.is_empty() && lines.iter().all(|l| l.op == " ");
        let tested_by = if kind == "test" { vec![] } else { a.as_ref().and_then(|h| reaching.get(h)).cloned().unwrap_or_default() };
        out.push(NameChange {
            name: name.clone(),
            renamed_from: from.clone(),
            kind: kind.into(),
            for_tests: for_tests(name, kind),
            before: b,
            after: a,
            derived: !written.contains_key(name) || same,
            by: written.get(name).cloned().unwrap_or_default(),
            lines,
            sig,
            effects_added: ei.iter().filter(|e| !ew.contains(e)).cloned().collect(),
            effects_removed: ew.iter().filter(|e| !ei.contains(e)).cloned().collect(),
            tested_by,
        });
    }
    (out, more)
}

/// Everything a request's page shows.
pub async fn view(cb: &mut Codebase, trust: Option<&Trust>, n: u64) -> Result<View> {
    let (r, _) = need(cb.store.as_ref(), n).await?;
    let comments = comments(cb.store.as_ref(), n).await?;
    let offered = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
    let source_moved = heads_of(cb, &r.source).await?.map(|h| h != offered);
    if let Some(m) = r.merged.clone() {
        let mut changes = vec![];
        for id in &m.changes {
            changes.push(cb.get_change(id).await?);
        }
        let before = cb.get_ns(&m.base).await?;
        let after = cb.get_ns(&m.result).await?;
        let (names, more_names) = name_changes(cb, &before, &after, &changes).await;
        return Ok(View {
            request: r,
            changes,
            names,
            more_names,
            held: vec![],
            todos: vec![],
            comments,
            source_moved,
            mergeable: false,
            blocked: None,
            approval: None,
            checks: None,
            result: None,
        });
    }
    if cb.get_branch(&r.target).await?.is_none() {
        let why = format!("branch '{}' is gone", r.target);
        return Ok(View {
            request: r,
            changes: vec![],
            names: vec![],
            more_names: 0,
            held: vec![],
            todos: vec![],
            comments,
            source_moved,
            mergeable: false,
            blocked: Some(why),
            approval: None,
            checks: None,
            result: None,
        });
    }
    let p = cb.preview(&r.target, &offered).await?;
    let (names, more_names) = name_changes(cb, &p.before, &p.ns, &p.changes).await;
    let given = if trust.is_some() { approvals(cb.store.as_ref(), n).await? } else { vec![] };
    let approval = if r.state == "open" { approval_state(trust, &r, &p.changes, &given, now_ms()) } else { None };
    let why = blocked(&p).or_else(|| approval.as_ref().filter(|a| !a.covered).map(|a| waiting_for(&r, a)));
    let mergeable = r.state == "open" && why.is_none();
    let result = (r.state == "open").then(|| (p.base.clone(), p.before.clone(), p.ns.clone()));
    Ok(View {
        request: r,
        changes: p.changes,
        names,
        more_names,
        held: p.held,
        todos: p.todos,
        comments,
        source_moved,
        mergeable,
        blocked: why,
        approval,
        checks: None,
        result,
    })
}
