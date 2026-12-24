//! Merge requests: a numbered offer of one branch's changes to another, with comments, "Looks
//! good" marks and a merge. They live in the project's store beside `pending/`:
//!
//! - `requests/seq`: the last number given out (a compare-and-swap counter);
//! - `requests/<n>`: the request (`Request`), a mutable record;
//! - `comments/<n>/<id>`: what people say about it (`comments`), beside `requests/` and not below
//!   a request: a folder store can't hold `requests/<n>` and keys under it.
//!
//! A request offers what its source branch held when it was opened or last revised (the
//! revision's heads), not whatever the branch holds later: a merge brings exactly the changes
//! people looked at. `revise` takes the branch's changes again.
//!
//! Docs, pages, guides and which names are `pub` belong to no change, so a revision has them beside
//! its heads (`Revision::docs`), and a request may bring them alone. An approval covers them, and
//! for a rule that asks by author they are by whoever offered them.
//!
//! `author` is who the writer says it is (as for pending promotion requests), and so is `by` of a
//! revision; on a Hub the store stamps `responsible`, the person answerable for the token that
//! wrote it.
//!
//! Someone who reads a request can ask for changes (`Ask`) or reject it, both with a comment that
//! says why. An ask stands until whoever asked says "Looks good" or approves: meanwhile no agent
//! can merge the request, whatever approvals it has, but a person still can. A request that a
//! person rejected is reopened by a person.
//!
//! A branch the trust log gives a rule (`BranchRule`; a new trust root gives `main` one) takes
//! an agent's changes only through a request that enough people approved with a passkey or
//! security key: `mergeapprovals/<n>/<key>-<nonce>`, each a signed payload naming the exact
//! changes offered (`approval_payload`). An approval carries over when only the target moved,
//! and a new revision needs new ones (decisions 2, 3 and 6 of the design). So does code that the
//! merge has to write itself since then, because both sides changed a definition (`Writes`):
//! nobody has seen that. An agent can't merge it either where the request itself needs no approval.
//!
//! Not here yet: one numbering shared with promotion requests (decision 5).

use crate::comments::{self, About, MAX_CUT, MAX_TALK, Reviewed, begin, is_machine, is_person};
use crate::compare::{Comparison, Outline, Wrote, is_page, is_zero};
use crate::confirm::unconfirmed_names;
use crate::records::{Approval, TestResult, Unconfirmed, safe_key_id};
use crate::review::{data_news, quoted, screen, unconfirmed_part};
use crate::trust::{BranchRule, NS_MERGE, Trust};
use crate::util::{count, iso, iso_now, now_ms, parse_iso};
use crate::{Result, err, store_err};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_codebase::docs::LIBRARY;
use shadow_codebase::{Answer, BranchPtr, Change, Codebase, DocMap, DocsOffer, EditResult, Held, NsMap, Preview, Todo, readable};
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_core::hash::sha256_hex;
use shadow_core::text::{line, plain};
use shadow_lang::lexer::fingerprint;
use shadow_lang::typecheck::list as listed;
use shadow_store::{ObjectStore, PARALLEL_READS};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub use crate::comments::{Comment, MAX_COMMENTS, MAX_TEXT, Verdict};
pub use crate::compare::{Entry, NameChange, for_tests};
pub use crate::diff::{Line, Part, line_diff};

/// Requests `list` returns at most, newest first.
pub const MAX_LIST: usize = 200;
/// What `View::shorten` keeps: changes, the newest ones, and names that hold the request up.
pub const MAX_CHANGES: usize = 500;
pub const MAX_STUCK: usize = 200;
/// Characters an error says at most.
const MAX_ERROR: usize = 2_000;
/// Names a view shows with their source.
pub const MAX_NAMES: usize = 200;
/// Failing tests named at most.
const MAX_FAILING: usize = 50;
/// How often a merge is looked at again because its target moved on meanwhile.
const MERGE_TRIES: usize = 8;
/// Longest title. A description is at most as long as a comment.
pub const MAX_TITLE: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub v: u32,
    pub n: u64,
    /// "merge".
    pub kind: String,
    #[serde(deserialize_with = "in_a_line")]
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
    /// Who asked for changes and hasn't said since that it is fine now: one each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<Ask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Done>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<Merged>,
}

/// A title, whatever a client wrote for one.
fn in_a_line<'d, D: serde::Deserializer<'d>>(d: D) -> std::result::Result<String, D::Error> {
    String::deserialize(d).map(|t| words(&t))
}

/// `s` with one space between its words.
fn words(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    /// Of the changes that the source branch had and the target lacked, those that no other of
    /// them depended on. Merging the revision brings these with all they depend on. (An older
    /// client lists the branch's other changes too, which the target may have.)
    pub heads: Vec<String>,
    /// What the source branch said besides its code, where that is something else than when it was
    /// made. An older client doesn't offer it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<DocsOffer>,
    /// The patch the source branch was at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    pub at: String,
    pub by: String,
    /// The person answerable for who revised the request, stamped by the store. The first
    /// revision is by who opened it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible: Option<String>,
}

impl Request {
    /// The people answering for it: for opening it, and for what it offers now. Where a rule asks
    /// for somebody else, neither can be the only one to approve it.
    pub fn answered_for_by(&self) -> [&str; 2] {
        let opened = self.responsible.as_deref().unwrap_or(&self.author);
        let offered = match self.revisions.as_slice() {
            [_, .., last] => last.responsible.as_deref().unwrap_or(&last.by),
            _ => opened,
        };
        [opened, offered]
    }

    /// The docs that it offers now.
    pub fn docs(&self) -> Option<&DocsOffer> {
        self.revisions.last()?.docs.as_ref()
    }

    /// Who wrote what it brings: nobody signs docs, so they are by who offered them.
    fn authors<'a>(&'a self, incoming: &'a [Change]) -> impl Iterator<Item = &'a str> {
        let docs = self.revisions.last().filter(|r| r.docs.is_some()).map(|r| r.by.as_str());
        incoming.iter().map(|c| c.author.as_str()).chain(docs)
    }
}

/// Someone asked for changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub by: String,
    pub at: String,
    /// The revision they read, counted from 1.
    pub rev: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    pub by: String,
    pub at: String,
    /// Rejected by someone who read it, not withdrawn or left.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rejected: bool,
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
    /// Its doc maps before and after, if the merge changed what they say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<[String; 2]>,
    /// The changes the merge added, in the order they applied.
    pub changes: Vec<String>,
    /// The people whose approvals let it land, when the target's rule asked for any.
    #[serde(default, rename = "approvedBy", skip_serializing_if = "Vec::is_empty")]
    pub approved_by: Vec<String>,
}

/// What opening a request needs.
#[derive(Debug, Clone, Default)]
pub struct Opening {
    pub source: String,
    pub target: String,
    pub title: String,
    pub description: String,
}

/// A request as its page shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub request: Request,
    /// The request's description as blocks a page can lay out, its names linked.
    pub about: Value,
    /// The changes it brings (or brought, once merged), in the order they apply.
    pub changes: Vec<Change>,
    pub names: Vec<NameChange>,
    /// Names left out of `names` past MAX_NAMES.
    pub more_names: usize,
    pub held: Vec<Held>,
    /// Names that the target changed as well since, and that have both changes after the merge.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub both: Vec<Held>,
    /// What the merge writes for these itself.
    #[serde(skip)]
    pub writes: Writes,
    /// The ones of these that only a person can merge ([`for_a_person`]).
    #[serde(skip)]
    pub for_person: Vec<String>,
    pub todos: Vec<Todo>,
    pub comments: Vec<Comment>,
    /// Comments before the ones that are read.
    #[serde(skip_serializing_if = "is_zero")]
    pub more_comments: usize,
    /// What `shorten` left out: the oldest changes, and names past the first ones.
    #[serde(skip_serializing_if = "is_zero")]
    pub more_changes: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub more_held: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub more_todos: usize,
    /// While the request is open: the source branch has something else to offer than the last
    /// revision does (None: the branch is gone).
    pub source_moved: Option<bool>,
    /// Whether a merge would go through now.
    pub mergeable: bool,
    /// Why not, when it wouldn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// What the target's rule asks of this request, when it asks anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalState>,
    /// When it asks for approvals: code of the request that may do something else than it says.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed: Vec<Unconfirmed>,
    #[serde(skip_serializing_if = "is_zero")]
    pub more_unconfirmed: usize,
    /// Once it is merged or closed: what became of the branch that it offered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<Offered>,
    /// Checks on the result of merging it now (`checks`), when someone ran them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    /// For an open request: the target's names now and after the merge, and the target's namespace.
    #[serde(skip)]
    pub result: Option<(String, NsMap, NsMap)>,
}

/// The branch of a request that is merged or closed ([`crate::branches::offered`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Offered {
    /// Who deleted it, and when.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted: Option<Done>,
    /// How many changes it has that the request's target lacks.
    pub ahead: usize,
    /// Whether the target has all that was ever done on it, docs too.
    pub merged: bool,
}

impl View {
    /// Leaves out what a page can't show at once of a request that has very much of it: the oldest
    /// changes, all but the first names that hold it up, and the rest of older comments.
    /// `compared` has everything. After `kept_checks`, which counts them all.
    pub fn shorten(&mut self) {
        comments::shorten(&mut self.comments);
        self.more_changes = self.changes.len().saturating_sub(MAX_CHANGES);
        self.changes.drain(..self.more_changes);
        self.more_held = self.held.len().saturating_sub(MAX_STUCK);
        self.held.truncate(MAX_STUCK);
        self.both.truncate(MAX_STUCK);
        self.more_todos = self.todos.len().saturating_sub(MAX_STUCK);
        self.todos.truncate(MAX_STUCK);
        for t in &mut self.todos {
            t.error = begin(&t.error, MAX_ERROR);
        }
        self.more_unconfirmed = self.unconfirmed.len().saturating_sub(MAX_STUCK);
        self.unconfirmed.truncate(MAX_STUCK);
        for x in &mut self.unconfirmed {
            x.why = begin(&x.why, MAX_ERROR);
        }
    }
}

/// How much of why it was made each of `n` changes keeps in a list a page reads.
pub fn said(intent: &str, n: usize) -> String {
    begin(intent, (MAX_TALK / n.max(1)).max(MAX_CUT))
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
    /// Tests that there was no time for yet: whoever asks again gets on with them.
    pub left: usize,
    /// Of those that failed, the ones that a page has room for.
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
    let Some((_, before, after)) = &v.result else { return Ok(None) };
    let mut tests = envs.run_tests(after).await?;
    let was = envs.run_tests(&failing_in(before, &tests)).await?;
    new_first(&mut tests, &was);
    envs.say_why(after, &mut tests).await;
    Ok(checks_of(v, &tests, &was))
}

/// The same checks from results kept from earlier runs; None when a test would have to run.
pub async fn kept_checks(envs: &mut crate::env::Environments, v: &View) -> Result<Option<Checks>> {
    let Some((_, before, after)) = &v.result else { return Ok(None) };
    let Some(mut tests) = envs.kept_tests(after).await? else { return Ok(None) };
    let Some(was) = envs.kept_tests(&failing_in(before, &tests)).await? else { return Ok(None) };
    new_first(&mut tests, &was);
    Ok(if envs.knows_why(after, &mut tests) { checks_of(v, &tests, &was) } else { None })
}

/// The tests of the target `ns` that fail with the request.
pub fn failing_in(ns: &NsMap, tests: &[TestResult]) -> NsMap {
    let failed = tests.iter().filter(|t| t.fails());
    failed.filter_map(|t| Some((t.name.clone(), ns.get(&t.name)?.clone()))).collect()
}

/// Whether the request breaks a test that fails with it: it passes on the target, or isn't there.
/// `was`: what those that fail (`failing_in`) give on the target.
fn breaks(was: &[TestResult]) -> impl Fn(&TestResult) -> bool {
    let fail: HashSet<String> = was.iter().filter(|t| t.fails()).map(|t| t.name.clone()).collect();
    move |t| !fail.contains(&t.name)
}

/// Put the tests that the request breaks before others that fail: a page has room for some of them.
pub fn new_first(tests: &mut [TestResult], was: &[TestResult]) {
    let new = breaks(was);
    tests.sort_by_key(|t| !new(t));
}

/// The checks from the results of all tests on the merged code (`new_first`).
pub fn checks_of(v: &View, tests: &[TestResult], was: &[TestResult]) -> Option<Checks> {
    let (against, _, after) = v.result.as_ref()?;
    let new = breaks(was);
    Some(Checks {
        against: against.clone(),
        definitions: after.len(),
        errors: v.todos.len(),
        tests: tests.len(),
        passed: tests.iter().filter(|t| t.pass).count(),
        ran: tests.iter().filter(|t| !t.cached && !t.late).count(),
        left: tests.iter().filter(|t| t.late).count(),
        failing: tests
            .iter()
            .filter(|t| t.fails())
            .take(MAX_FAILING)
            .map(|t| Failing { name: t.name.clone(), error: t.error.as_deref().map(|e| begin(e, MAX_ERROR)), new: new(t) })
            .collect(),
    })
}

/// How long a merge approval stays good. It names the exact changes offered, so it carries
/// over while only the target moves; a new revision needs a new one, and so does a request that
/// brings more because its target went back, or whose merge writes something else than it did.
pub const APPROVAL_DAYS: i64 = 7;

/// The definitions that a merge writes itself, because the request and its target both changed
/// them ([`Preview::both`]): a hash of the source of each. That calls things by their names, so it
/// stays the same while other code changes.
pub type Writes = BTreeMap<String, String>;

/// What the merge that this is a preview of writes itself.
async fn writes(cb: &mut Codebase, p: &Preview) -> Result<Writes> {
    if p.both.is_empty() {
        return Ok(Writes::new());
    }
    cb.load_ns(&p.ns).await?;
    let naming = cb.naming(&p.ns);
    let says = |name: &str| sha256_hex(&fingerprint(&cb.source(&naming, name)));
    Ok(p.both.iter().map(|h| (h.name.clone(), says(&h.name))).collect())
}

/// Where the target's rule stands for a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalState {
    /// People needed, and why: "agent" (a change an agent wrote would land) or "always".
    pub needed: i64,
    pub when: String,
    /// The person answering for the request, or for its last revision, can't be the only approver.
    pub not_initiator: bool,
    /// People whose approvals cover what the request offers now.
    pub approved_by: Vec<String>,
    pub covered: bool,
    /// What the merge writes itself ([`Writes`]) that someone hasn't seen whose approval would
    /// count otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unseen: Vec<String>,
    /// People the trust log lets approve.
    pub approvers: Vec<String>,
}

/// What an approval names: the request, its target and the exact changes and docs its last
/// revision offers. Not the target's state, so it carries over when only the target moves.
pub fn evidence(r: &Request) -> String {
    let heads = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
    let mut of = json!({ "kind": "merge", "request": r.n, "source": r.source, "target": r.target, "heads": heads });
    if let Some(docs) = r.docs() {
        of["docs"] = json!(docs);
    }
    shadow_core::hash_of(&of)
}

/// The payload a person signs (namespace NS_MERGE) to approve what a request offers now, as this
/// shows it.
pub fn approval_payload(v: &View) -> Value {
    let (r, incoming) = (&v.request, &v.changes);
    let mut nonce = [0u8; 12];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
    let mut authors: Vec<&str> = r.authors(incoming).collect();
    authors.sort();
    authors.dedup();
    let mut payload = json!({
        "v": 1, "kind": "merge", "request": r.n, "title": r.title, "source": r.source, "target": r.target,
        "heads": r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default(),
        "changes": incoming.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        "authors": authors,
        "evidence": evidence(r),
        "initiator": r.responsible.clone().unwrap_or_else(|| r.author.clone()),
        "expires": iso(now_ms() + APPROVAL_DAYS * 24 * 3_600_000),
        "nonce": crate::util::b64url(&nonce),
    });
    if let Some(docs) = r.docs() {
        payload["docs"] = json!(docs);
    }
    if !v.writes.is_empty() {
        payload["writes"] = json!(v.writes);
    }
    payload
}

/// Whether what a person signed (`approval_payload`) names all that a merge brings.
pub fn covers(payload: &Value, incoming: &[Change], writes: &Writes) -> bool {
    names_all(payload, incoming) && unseen(payload, writes).next().is_none()
}

/// Whether it names all of these changes. A target that loses changes gets them back with a
/// request made on top of them.
fn names_all(payload: &Value, incoming: &[Change]) -> bool {
    let named: HashSet<&str> = payload.get("changes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    incoming.iter().all(|c| named.contains(c.id.as_str()))
}

/// What the merge writes itself, other than it was when somebody signed this.
fn unseen<'a>(payload: &'a Value, writes: &'a Writes) -> impl Iterator<Item = &'a String> {
    let seen = |name: &str| payload.get("writes")?.get(name)?.as_str();
    writes.iter().filter(move |(name, says)| seen(name) != Some(says)).map(|(name, _)| name)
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
    let c = trust.check(&a.payload, NS_MERGE, &a.sig, Some(now));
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

/// Store an approval after checking it. Whoever gives it no longer asks for changes.
pub async fn submit_approval(store: &dyn ObjectStore, trust: &Trust, a: &Approval) -> Result<()> {
    let key = approval_key(a);
    check_approval(trust, &key, a, now_ms()).map_err(|e| err("auth", e))?;
    let body = serde_json::to_string(a).map_err(|e| err("internal", e.to_string()))?;
    store.put_if_absent(&key, &body).await.map_err(store_err)?;
    let n = a.payload.get("request").and_then(Value::as_u64).unwrap_or_default();
    if get(store, n).await?.is_some_and(|(r, _)| r.asks.iter().any(|x| x.by == a.principal)) {
        let who = a.principal.clone();
        update(store, n, &move |r: &mut Request| {
            r.asks.retain(|x| x.by != who);
            Ok(())
        })
        .await?;
    }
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

/// What the target's rule asks of a request bringing `incoming`, whose merge writes `writes`
/// itself, and whether the approvals given cover it. None when the target has no rule, or its rule
/// doesn't apply. The approval of someone who asked for changes since doesn't count.
pub fn approval_state(trust: Option<&Trust>, r: &Request, (incoming, writes): (&[Change], &Writes), given: &[Approval], now: i64) -> Option<ApprovalState> {
    let trust = trust?;
    let rule: &BranchRule = trust.branch_rule(&r.target)?;
    if !rule.applies(r.authors(incoming)) {
        return None;
    }
    let ev = evidence(r);
    let mut approved_by: Vec<String> = vec![];
    let mut before: Vec<(String, Vec<&String>)> = vec![];
    for a in given {
        let current = a.field("kind") == Some("merge")
            && a.payload.get("request").and_then(Value::as_u64) == Some(r.n)
            && a.field("target") == Some(r.target.as_str())
            && a.field("evidence") == Some(ev.as_str())
            && names_all(&a.payload, incoming)
            && a.field("expires").and_then(parse_iso).is_some_and(|e| e > now);
        if !current {
            continue;
        }
        let c = trust.check(&a.payload, NS_MERGE, &a.sig, Some(now));
        let Some(k) = c.key.filter(|k| c.ok && c.human && k.principal == a.principal) else { continue };
        if r.asks.iter().any(|x| x.by == k.principal) {
            continue;
        }
        let unseen: Vec<&String> = unseen(&a.payload, writes).collect();
        if !unseen.is_empty() {
            before.push((k.principal, unseen));
        } else if !approved_by.contains(&k.principal) {
            approved_by.push(k.principal);
        }
    }
    approved_by.sort();
    let not_initiator = rule.not_initiator == Some(true);
    let enough = approved_by.len() as i64 >= rule.min;
    let covered = enough && (!not_initiator || r.answered_for_by().iter().all(|who| approved_by.iter().any(|p| p != who)));
    let again = before.into_iter().filter(|(who, _)| !covered && !approved_by.contains(who));
    let unseen: BTreeSet<&String> = again.flat_map(|(_, names)| names).collect();
    let unseen = unseen.into_iter().cloned().collect();
    Some(ApprovalState { needed: rule.min, when: rule.when.clone(), not_initiator, approved_by, covered, unseen, approvers: trust.human_principals() })
}

/// What a merge writes itself (`writes`) where the target's rule asks for no approval of the request
/// (`state`), but would of this if an agent had written it. A person merges it then, who can see it.
fn for_a_person(trust: Option<&Trust>, r: &Request, state: Option<&ApprovalState>, writes: &Writes) -> Vec<String> {
    let has_rule = trust.is_some_and(|t| t.branch_rule(&r.target).is_some());
    if has_rule && state.is_none() { writes.keys().cloned().collect() } else { vec![] }
}

/// Why an agent can't merge what the merge writes for these.
pub fn needs_a_person(r: &Request, names: &[String]) -> String {
    format!("{} changed {} too, so a person has to look at what the merge makes of both", r.target, a_few(names))
}

/// [`approval_state`] of each of these requests: None for those that aren't open. The branches
/// may be large and the requests many, so approvals are read only where a rule asks for them, and
/// a merge is tried only where there are enough.
pub async fn approval_states(cb: &mut Codebase, trust: Option<&Trust>, requests: &[Request]) -> Result<Vec<Option<ApprovalState>>> {
    let mut asked: Vec<(usize, Vec<Change>)> = vec![];
    for (i, r) in requests.iter().enumerate().filter(|(_, r)| r.state == "open") {
        let Some(rule) = trust.and_then(|t| t.branch_rule(&r.target)) else { continue };
        let heads = r.revisions.last().map(|l| l.heads.as_slice()).unwrap_or_default();
        let Some(incoming) = readable(cb.incoming(&r.target, heads).await)? else { continue };
        if rule.applies(r.authors(&incoming)) {
            asked.push((i, incoming));
        }
    }
    let mut out = vec![None; requests.len()];
    for some in asked.chunks(PARALLEL_READS) {
        let given = join_all(some.iter().map(|(i, _)| approvals(cb.store.as_ref(), requests[*i].n))).await;
        for ((i, incoming), given) in some.iter().zip(given) {
            let (r, given) = (&requests[*i], given?);
            let state = |writes: &Writes| approval_state(trust, r, (incoming, writes), &given, now_ms());
            out[*i] = state(&Writes::new());
            let enough = out[*i].as_ref().is_some_and(|a| a.covered);
            let heads = r.revisions.last().map(|l| l.heads.as_slice()).unwrap_or_default();
            if enough && let Some(p) = readable(cb.preview(&r.target, heads).await)? {
                out[*i] = state(&writes(cb, &p).await?);
            }
        }
    }
    Ok(out)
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

fn check_title(t: &str) -> Result<String> {
    let t = words(t);
    if t.is_empty() {
        return Err(err("usage", "a request needs a title"));
    }
    if t.chars().count() > MAX_TITLE {
        return Err(err("usage", format!("a title is at most {MAX_TITLE} characters")));
    }
    Ok(t)
}

fn check_open(r: &Request) -> Result<()> {
    match &r.closed {
        _ if r.state == "open" => Ok(()),
        Some(d) if d.rejected => Err(comments::rejected(&About::Request(r.n), &d.by, "")),
        _ => Err(err("usage", format!("request #{} is {}", r.n, r.state))),
    }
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
    for some in ns.chunks(PARALLEL_READS) {
        for r in join_all(some.iter().map(|n| get(store, *n))).await {
            out.extend(r?.map(|(r, _)| r).filter(|r| state.is_none_or(|s| s == r.state)));
        }
        if out.len() >= MAX_LIST {
            break;
        }
    }
    out.truncate(MAX_LIST);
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

/// Of the changes that `heads` reach and `target` lacks, those that no other of them depends on.
async fn lacking(cb: &mut Codebase, target: &str, heads: &[String]) -> Result<Vec<String>> {
    let changes = cb.incoming(target, heads).await?;
    let below: HashSet<&String> = changes.iter().flat_map(|c| &c.deps).collect();
    let mut tops: Vec<String> = changes.iter().map(|c| &c.id).filter(|id| !below.contains(id)).cloned().collect();
    tops.sort();
    Ok(tops)
}

/// What a branch has for another one.
struct Offer {
    heads: Vec<String>,
    docs: Option<DocsOffer>,
}

/// The docs of a branch, if they say anything else than when it was made.
async fn docs_offer(cb: &Codebase, source: &str, target: &str) -> Result<Option<DocsOffer>> {
    Ok(cb.docs_offer(source, target).await?.filter(|d| d.since.as_ref() != Some(&d.map)))
}

/// What `docs` say otherwise once these changes are merged, by name.
async fn says(cb: &mut Codebase, between: [&str; 2], heads: &[String], docs: Option<&DocsOffer>) -> Result<(DocMap, Vec<String>)> {
    let p = cb.preview(between[1], heads).await?;
    let moved = cb.docs_with(between, docs, &p).await?;
    Ok((moved.after, moved.changed))
}

/// What revising a request offers: None when its last revision offers all that its branch has for
/// the target. What the target does by itself, such as backing out a change that the branch has
/// too, gives the branch nothing new to offer.
async fn newer(cb: &mut Codebase, r: &Request, source: &BranchPtr) -> Result<Option<Offer>> {
    let Some(last) = r.revisions.last() else { return Ok(None) };
    let docs = docs_offer(cb, &r.source, &r.target).await?;
    let same_docs = docs.as_ref().map(|d| &d.map) == last.docs.as_ref().map(|d| &d.map);
    if same_docs && last.patch.is_some() && last.patch == source.head {
        return Ok(None);
    }
    let heads = cb.branch_heads(source).await?;
    let heads = lacking(cb, &r.target, &heads).await?;
    if heads == lacking(cb, &r.target, &last.heads).await? {
        // What it says besides may only follow its code, or be there already.
        if same_docs {
            return Ok(None);
        }
        let was = says(cb, [&r.source, &r.target], &heads, last.docs.as_ref()).await;
        let is = says(cb, [&r.source, &r.target], &heads, docs.as_ref()).await;
        if let (Ok((was, _)), Ok((is, _))) = (was, is)
            && was == is
        {
            return Ok(None);
        }
    }
    Ok(Some(Offer { heads, docs }))
}

/// Open a request to merge `o.source` into `o.target`. Without a title it has the message of the
/// only change it brings, or says whose docs it brings.
pub async fn open(cb: &mut Codebase, o: &Opening, author: &str, responsible: Option<&str>) -> Result<Request> {
    let mut r = unopened(cb, o, author, responsible).await?;
    if r.title.is_empty() {
        let heads = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
        r.title = title_from(&o.source, &cb.incoming(&o.target, &heads).await?)?;
    }
    r.n = next_number(cb.store.as_ref()).await?;
    let body = serde_json::to_string(&r).expect("request json");
    if cb.store.put_if_match(&key(r.n), &body, None).await.map_err(store_err)?.is_none() {
        return Err(err("contention", format!("request #{} already exists", r.n)));
    }
    Ok(r)
}

/// The request that opening `o` would make, before anybody does: its number is 0, and it has no
/// title when someone has to say what its changes are for.
async fn unopened(cb: &mut Codebase, o: &Opening, author: &str, responsible: Option<&str>) -> Result<Request> {
    if o.description.chars().count() > MAX_TEXT {
        return Err(err("usage", format!("a description is at most {MAX_TEXT} characters")));
    }
    if o.source == o.target {
        return Err(err("usage", "a request merges one branch into another"));
    }
    let no_branch = |name: &str| err("missing", format!("no branch named '{name}'"));
    let (source, _) = cb.get_branch(&o.source).await?.ok_or_else(|| no_branch(&o.source))?;
    if cb.get_branch(&o.target).await?.is_none() {
        return Err(no_branch(&o.target));
    }
    let heads = cb.branch_heads(&source).await?;
    let heads = lacking(cb, &o.target, &heads).await?;
    let docs = docs_offer(cb, &o.source, &o.target).await?;
    let said = if heads.is_empty() { says(cb, [&o.source, &o.target], &[], docs.as_ref()).await?.1 } else { vec![] };
    if heads.is_empty() && said.is_empty() {
        return Err(nothing_new(&o.source, &o.target));
    }
    let offer = Offer { heads, docs };
    let before = offered_before(cb.store.as_ref(), o, &offer).await?;
    if let Some(e) = before {
        return Err(e);
    }
    let Offer { heads, docs } = offer;
    let title = match o.title.trim() {
        "" if heads.is_empty() => docs_title(&said),
        "" => title_from(&o.source, &cb.incoming(&o.target, &heads).await?).unwrap_or_default(),
        t => check_title(t)?,
    };
    let at = iso_now();
    Ok(Request {
        v: 1,
        n: 0,
        kind: "merge".into(),
        title,
        description: o.description.trim().to_string(),
        author: author.into(),
        responsible: responsible.map(str::to_string),
        source: o.source.clone(),
        target: o.target.clone(),
        created: at.clone(),
        state: "open".into(),
        revisions: vec![Revision { heads, docs, patch: source.head, at, by: author.into(), responsible: None }],
        looks_good: vec![],
        asks: vec![],
        closed: None,
        merged: None,
    })
}

/// Why these changes can't be offered once more: a request offers the branch already, or a person
/// rejected exactly this. Looks at the newest requests alone.
async fn offered_before(store: &dyn ObjectStore, o: &Opening, offer: &Offer) -> Result<Option<crate::Error>> {
    let mut ns: Vec<u64> = store.list("requests/").await.map_err(store_err)?.iter().filter_map(|k| number_of_key(k)).collect();
    ns.sort_unstable_by(|a, b| b.cmp(a));
    ns.truncate(PARALLEL_READS);
    for r in join_all(ns.iter().map(|n| get(store, *n))).await {
        let Some((r, _)) = r? else { continue };
        if r.source != o.source || r.target != o.target {
            continue;
        }
        let same = r.revisions.last().is_some_and(|l| l.heads == offer.heads && l.docs == offer.docs);
        if r.state == "open" {
            let next = if same { String::new() } else { format!(": shadow request revise {} offers what it has now", r.n) };
            let text = format!("'{}' is offered for {} already, as request #{}{next}", r.source, r.target, r.n);
            return Ok(Some(Box::new(ShadowError::new("usage", text, None, About::Request(r.n).detail(), DiagParts::default()))));
        }
        if let Some(by) = rejected_by_person(&r).filter(|_| same) {
            let why = comments::rejection(store, &About::Request(r.n)).await?.map(|c| comments::why(&c)).unwrap_or_default();
            return Ok(Some(comments::rejected(&About::Request(r.n), by, &why)));
        }
    }
    Ok(None)
}

/// What the only change says that it does. Of several someone has to say what they are for.
fn title_from(source: &str, changes: &[Change]) -> Result<String> {
    let first_line = |c: &Change| begin(c.intent.lines().next().unwrap_or_default().trim(), MAX_TITLE);
    if let [one] = changes {
        return check_title(&first_line(one));
    }
    let some: Vec<String> = changes.iter().rev().take(5).map(|c| format!("\n  {}", first_line(c))).collect();
    let more = if changes.len() > some.len() { format!("\n  and {} more", changes.len() - some.len()) } else { String::new() };
    Err(err("usage", format!("a request needs a title that says what the {} changes on '{source}' are for:{}{more}", changes.len(), some.concat())))
}

/// The title of a request that brings docs alone. `said`: what they say otherwise.
fn docs_title(said: &[String]) -> String {
    fn called(s: &str) -> &str {
        match s.split_once(' ') {
            Some((_, name)) if s != LIBRARY => name,
            _ => s,
        }
    }
    let mut names: Vec<&str> = said.iter().map(|s| called(s)).collect();
    names.sort_unstable();
    names.dedup();
    let more = names.len().saturating_sub(3);
    names.truncate(3);
    let last = names.pop().unwrap_or_default();
    let list = match (names.is_empty(), more) {
        (true, _) => last.to_string(),
        (_, 0) => format!("{} and {last}", names.join(", ")),
        _ => format!("{}, {last} and {more} more", names.join(", ")),
    };
    begin(&format!("Docs of {list}"), MAX_TITLE)
}

fn nothing_new(source: &str, target: &str) -> crate::Error {
    err("usage", format!("'{target}' already has every change on '{source}'"))
}

/// Whether its last revision offers everything that its branch has for the target.
pub async fn offers_all(cb: &mut Codebase, r: &Request) -> Result<bool> {
    match cb.get_branch(&r.source).await? {
        Some((source, _)) => Ok(newer(cb, r, &source).await?.is_none()),
        None => Ok(true),
    }
}

/// The source branch of an open request.
async fn offered(cb: &Codebase, n: u64) -> Result<(Request, BranchPtr)> {
    let (r, _) = need(cb.store.as_ref(), n).await?;
    check_open(&r)?;
    let Some((source, _)) = cb.get_branch(&r.source).await? else { return Err(err("missing", format!("branch '{}' is gone", r.source))) };
    Ok((r, source))
}

/// Settle what is in conflict between a request and its target ([`Codebase::conflicts`]), as
/// somebody says. That goes on the source branch, with what the target has that it lacks, and the
/// request offers it all.
pub async fn resolve(
    cb: &mut Codebase,
    trust: Option<&Trust>,
    n: u64,
    answers: &[Answer],
    by: &str,
    responsible: Option<&str>,
) -> Result<(Request, EditResult)> {
    let (r, source) = offered(cb, n).await?;
    // Nobody gets around the approvals that a branch asks for.
    if trust.is_some_and(|t| t.branch_rule(&r.source).is_some()) {
        let why = format!("'{}' has a rule of its own, so open a request that merges '{}' into it", r.source, r.target);
        return Err(err("policy", why));
    }
    if newer(cb, &r, &source).await?.is_some() {
        return Err(err("stale", format!("'{}' has newer changes, which `shadow request revise {n}` offers", r.source)));
    }
    let heads = cb.branch_heads(&source).await?;
    let did = cb.settle_conflicts([&r.source, &r.target], &heads, answers, by).await?;
    Ok((revise(cb, n, by, responsible).await?, did))
}

/// Offer what the source branch holds now. Who asked for changes looks again: their ask stays.
pub async fn revise(cb: &mut Codebase, n: u64, by: &str, responsible: Option<&str>) -> Result<Request> {
    let (r, source) = offered(cb, n).await?;
    let nothing_more = |r: &Request| err("usage", format!("request #{} already offers everything on '{}'", r.n, r.source));
    let Offer { heads, docs } = newer(cb, &r, &source).await?.ok_or_else(|| nothing_more(&r))?;
    if heads.is_empty() && says(cb, [&r.source, &r.target], &[], docs.as_ref()).await?.1.is_empty() {
        return Err(nothing_new(&r.source, &r.target));
    }
    let next = Revision { heads, docs, patch: source.head, at: iso_now(), by: by.into(), responsible: responsible.map(str::to_string) };
    update(cb.store.as_ref(), n, &move |r: &mut Request| {
        check_open(r)?;
        if r.revisions.last().is_some_and(|l| l.heads == next.heads && l.docs == next.docs) {
            return Err(nothing_more(r));
        }
        r.revisions.push(next.clone());
        // A mark was for what people saw.
        r.looks_good.clear();
        Ok(())
    })
    .await
}

/// It is fine as it is: who says so no longer asks for changes.
pub async fn looks_good(store: &dyn ObjectStore, n: u64, who: &str) -> Result<Request> {
    let who = who.to_string();
    update(store, n, &move |r: &mut Request| {
        check_open(r)?;
        r.asks.retain(|a| a.by != who);
        if !r.looks_good.contains(&who) {
            r.looks_good.push(who.clone());
        }
        Ok(())
    })
    .await
}

/// Ask for changes: `c` says which. It takes back what the same person said was fine.
pub async fn ask_changes(store: &dyn ObjectStore, n: u64, c: Comment) -> Result<Request> {
    let (r, _) = need(store, n).await?;
    check_open(&r)?;
    if r.author == c.author {
        return Err(err("usage", format!("request #{n} is your own: change its branch, then shadow request revise {n}")));
    }
    let c = comments::add(store, &About::Request(n), Comment { verdict: Some(Verdict::Changes), ..c }).await?;
    update(store, n, &move |r: &mut Request| {
        check_open(r)?;
        r.looks_good.retain(|w| *w != c.author);
        r.asks.retain(|a| a.by != c.author);
        r.asks.push(Ask { by: c.author.clone(), at: c.at.clone(), rev: r.revisions.len() });
        Ok(())
    })
    .await
}

/// Close a request without merging it: its author takes it back, or nobody needs it any more.
pub async fn close(store: &dyn ObjectStore, n: u64, who: &str) -> Result<Request> {
    end(store, n, Done { by: who.into(), at: iso_now(), rejected: false }).await
}

/// Close a request because it should not merge: `c` says why, when it says anything.
pub async fn reject(store: &dyn ObjectStore, n: u64, c: Comment) -> Result<Request> {
    let (r, _) = need(store, n).await?;
    check_open(&r)?;
    let c = comments::add(store, &About::Request(n), Comment { verdict: Some(Verdict::Rejected), ..c }).await?;
    end(store, n, Done { by: c.author, at: c.at, rejected: true }).await
}

async fn end(store: &dyn ObjectStore, n: u64, done: Done) -> Result<Request> {
    update(store, n, &move |r: &mut Request| {
        check_open(r)?;
        r.state = "closed".into();
        r.closed = Some(done.clone());
        Ok(())
    })
    .await
}

/// Open a closed request again. What a person rejected, only a person reopens.
pub async fn reopen(store: &dyn ObjectStore, n: u64, c: Comment) -> Result<Request> {
    let who = c.author.clone();
    let check = move |r: &Request| {
        if r.state != "closed" {
            return Err(err("usage", format!("request #{} is {}", r.n, r.state)));
        }
        match rejected_by_person(r).filter(|_| !is_person(&who)) {
            Some(by) => Err(err("guard", format!("{by} rejected request #{}. Only a person can reopen it", r.n))),
            None => Ok(()),
        }
    };
    check(&need(store, n).await?.0)?;
    comments::add(store, &About::Request(n), Comment { verdict: Some(Verdict::Reopened), ..c }).await?;
    update(store, n, &move |r: &mut Request| {
        check(r)?;
        r.state = "open".into();
        r.closed = None;
        Ok(())
    })
    .await
}

fn rejected_by_person(r: &Request) -> Option<&str> {
    r.closed.as_ref().filter(|d| d.rejected && is_person(&d.by)).map(|d| d.by.as_str())
}

/// Why an agent can't make this change to a request by writing its record: what people said
/// about it is theirs, and stands until they take it back.
pub fn speaks_for_people(old: Option<&Request>, new: &Request) -> Option<String> {
    let n = new.n;
    let (asks, marks): (&[Ask], &[String]) = old.map_or((&[], &[]), |r| (&r.asks, &r.looks_good));
    if let Some(a) = asks.iter().find(|a| is_person(&a.by) && !new.asks.contains(a)) {
        return Some(format!("{} asked for changes to request #{n}, and only they can say it is fine now", a.by));
    }
    if let Some(who) =
        new.asks.iter().filter(|a| !asks.contains(a)).map(|a| &a.by).chain(new.looks_good.iter().filter(|w| !marks.contains(w))).find(|w| is_person(w))
    {
        return Some(format!("only {who} can say what {who} thinks of request #{n}"));
    }
    let before = old.map_or(0, |r| r.revisions.len());
    // Docs are by whoever offers them, and a branch's rule goes by that.
    if let Some(r) = new.revisions.iter().skip(before).find(|r| r.docs.is_some() && !is_machine(&r.by)) {
        return Some(match is_person(&r.by) {
            true => format!("only {} can offer docs in their name", r.by),
            false => format!("docs that an agent offers are by agent:<name>, not by `{}`", line(&r.by)),
        });
    }
    let old = old?;
    if let Some(by) = rejected_by_person(old).filter(|_| new.state != "closed" || new.closed != old.closed) {
        return Some(format!("{by} rejected request #{n}. Only a person can reopen it"));
    }
    if old.closed != new.closed && new.closed.as_ref().is_some_and(|d| is_person(&d.by)) {
        return Some(format!("only a person can close request #{n} in a person's name"));
    }
    (new.state == "merged").then(|| asked(old)).flatten()
}

/// Why a request that someone asked to change can't merge yet.
fn asked(r: &Request) -> Option<String> {
    let a = r.asks.first()?;
    let next = if a.rev < r.revisions.len() { format!("it was revised since, and {} looks again", a.by) } else { "change it, then revise the request".into() };
    Some(format!("{} asked for changes: {next}", a.by))
}

/// Say something about a request, or about one definition or line it changes.
pub async fn comment(store: &dyn ObjectStore, n: u64, c: Comment) -> Result<Comment> {
    need(store, n).await?;
    comments::add(store, &About::Request(n), Comment { verdict: None, ..c }).await
}

/// Why a merge of what the preview shows wouldn't go through.
async fn blocked(cb: &mut Codebase, r: &Request, p: &Preview) -> Result<Option<String>> {
    if let Some(h) = p.held.first() {
        let settle = match cb.held_library(h).await? {
            Some(what) => format!("settle it on {}: {what}", r.source),
            None => format!("edit it on {} to settle it", r.source),
        };
        return Ok(Some(format!("{} is changed two ways; `shadow merge {} {}`, then {settle}", h.name, r.target, r.source)));
    }
    Ok(p.todos.first().map(|t| format!("{} would no longer check: {}", t.name, t.error)))
}

/// Whether `who` may merge what the preview shows, and the people whose approvals let it.
async fn may_merge(cb: &mut Codebase, trust: Option<&Trust>, r: &Request, p: &Preview, given: &[Approval], who: &str) -> Result<Vec<String>> {
    let n = r.n;
    if let Some(why) = blocked(cb, r, p).await? {
        return Err(err("conflict", format!("request #{n} can't merge yet: {why}")));
    }
    let writes = writes(cb, p).await?;
    let state = approval_state(trust, r, (&p.changes, &writes), given, now_ms());
    if let Some(a) = state.as_ref().filter(|a| !a.covered) {
        let detail = json!({ "request": n, "needs": { "min": a.needed, "notInitiator": a.not_initiator }, "approvedBy": a.approved_by });
        let detail = detail.as_object().cloned().unwrap_or_default();
        let text = format!("request #{n} can't merge yet: {}", waiting_for(r, a));
        return Err(Box::new(ShadowError::new("pending", text, None, detail, DiagParts::default())));
    }
    let unseen = for_a_person(trust, r, state.as_ref(), &writes);
    if is_machine(who) && !unseen.is_empty() {
        let text = format!("request #{n} can't merge yet: {}", needs_a_person(r, &unseen));
        let detail = json!({ "request": n, "unseen": unseen }).as_object().cloned().unwrap_or_default();
        let help = Some(vec![Help::msg(format!("a person can merge it: `shadow request merge {n}`"))]);
        return Err(Box::new(ShadowError::new("pending", text, None, detail, DiagParts { help, ..Default::default() })));
    }
    Ok(state.map(|a| a.approved_by).unwrap_or_default())
}

/// Merge what the request's last revision offers into its target. With a trust log, the
/// target's rule must be met by the approvals stored for the request. While someone asks for
/// changes, only a person can merge it, and so it is where the merge writes code that such a rule
/// would ask an approval for if an agent had written it.
pub async fn merge(cb: &mut Codebase, trust: Option<&Trust>, n: u64, who: &str) -> Result<(Request, Option<EditResult>)> {
    let (r, _) = need(cb.store.as_ref(), n).await?;
    check_open(&r)?;
    if let Some(why) = asked(&r).filter(|_| !is_person(who)) {
        return Err(err("pending", format!("request #{n} can't merge yet: {why}")));
    }
    let heads = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
    let given = if trust.is_some() { approvals(cb.store.as_ref(), n).await? } else { vec![] };
    let intent = merged_as(n, &r.title);
    for _ in 0..MERGE_TRIES {
        let p = cb.preview(&r.target, &heads).await?;
        let approved_by = may_merge(cb, trust, &r, &p, &given, who).await?;
        // Already there (merged some other way): mark it merged.
        if p.changes.is_empty() && r.docs().is_none() {
            return merged(cb, n, who, &p, approved_by, None).await;
        }
        // Where the target has moved on, what the merge does there now is looked at first.
        if let Some(did) = cb.merge_offered([&r.source, &r.target], &heads, r.docs(), (who, &intent), &p).await? {
            return merged(cb, n, who, &p, approved_by, Some(did)).await;
        }
    }
    Err(err("contention", format!("branch '{}' is too contended; try again", r.target)))
}

/// Note that a request is merged, and how: what the merge did, and the target's doc maps before
/// and after, unless all was there already.
async fn merged(
    cb: &Codebase,
    n: u64,
    who: &str,
    p: &Preview,
    approved_by: Vec<String>,
    did: Option<(EditResult, [String; 2])>,
) -> Result<(Request, Option<EditResult>)> {
    let changes: Vec<String> = p.changes.iter().map(|c| c.id.clone()).collect();
    let (res, base, result, patch, docs) = match did {
        None => (None, p.base.clone(), p.base.clone(), None, None),
        Some((e, docs)) => {
            let docs = (!e.docs.is_empty()).then_some(docs);
            let (base, result, patch) = (e.base.clone(), e.result.clone(), e.patch.clone());
            (Some(e), base, result, patch, docs)
        }
    };
    let who = who.to_string();
    let req = update(cb.store.as_ref(), n, &move |r: &mut Request| {
        check_open(r)?;
        r.state = "merged".into();
        r.merged = Some(Merged {
            by: who.clone(),
            at: iso_now(),
            patch: patch.clone(),
            base: base.clone(),
            result: result.clone(),
            docs: docs.clone(),
            changes: changes.clone(),
            approved_by: approved_by.clone(),
        });
        Ok(())
    })
    .await?;
    Ok((req, res))
}

/// What the change that merges a request says.
fn merged_as(n: u64, title: &str) -> String {
    format!("merge request #{n}: {title}")
}

/// What a change says that it does, in a line: of one that merged a request, the request's title.
pub fn title_of(intent: &str) -> Cow<'_, str> {
    let line = intent.lines().next().unwrap_or_default().trim();
    plain(line.strip_prefix("merge request #").and_then(|t| t.split_once(": ")).map_or(line, |(_, title)| title))
}

/// The number of the merge request that a change merged, as people write it: `#2`.
pub fn number_of(intent: &str) -> Option<&str> {
    let (number, _) = intent.trim_start().strip_prefix("merge request ")?.split_once(": ")?;
    number.strip_prefix('#').is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())).then_some(number)
}

/// Merge request `n` wherever the store is, and what came of it. A Hub checks the approvals and
/// moves the branch itself: an agent signed in as the person whose computer it is on says who it is.
pub async fn land(envs: &mut crate::env::Environments, n: u64, who: &str) -> Result<(Request, Value)> {
    let done = match envs.remote() {
        Some(hub) => hub.call(&format!("/v1/requests/{n}/merge"), json!({ "as": who })).await,
        None => {
            let trust = envs.trust().await?;
            merge(&mut envs.cb, trust.as_deref(), n, who).await.map(|(r, e)| json!({ "request": r, "merge": e }))
        }
    };
    let v = match done {
        Ok(v) => v,
        // Whoever approved it may have merged it as well.
        Err(e) => match get(envs.cb.store.as_ref(), n).await? {
            Some((r, _)) if r.state == "merged" => json!({ "request": r, "note": e.message() }),
            _ => return Err(e),
        },
    };
    let r = serde_json::from_value(v["request"].clone()).map_err(|e| err("store", format!("the Hub's answer is unreadable: {e}")))?;
    Ok((r, v))
}

/// What a person reads before approving a merge request: who brings what, from where, into
/// where, and every name it writes. The asker's own words come last.
pub fn review_text(v: &View) -> String {
    let r = &v.request;
    let mut t = vec![
        format!("#{} {}", r.n, r.title),
        format!("{} brings {} from {} into {} (revision {})", r.author, brings(v), r.source, r.target, r.revisions.len()),
    ];
    if let Some(who) = r.responsible.as_deref().filter(|w| *w != r.author) {
        t.push(format!("answered for by {who}"));
    }
    if let [_, .., last] = r.revisions.as_slice() {
        let who = last.responsible.as_deref().filter(|w| *w != last.by).map(|w| format!(", answered for by {w}")).unwrap_or_default();
        t.push(format!("last revised by {}{who}", last.by));
    }
    t.push(String::new());
    t.extend(unconfirmed_part(&v.unconfirmed));
    if !v.changes.is_empty() {
        t.push("Changes".into());
    }
    for c in &v.changes {
        t.push(format!("  {}  {}", shadow_core::short_hash(&c.id), quoted(&c.author, &c.intent)));
    }
    t.extend(names_text(v, "  "));
    if v.more_names > 0 {
        t.push(format!("  ... and {} more", v.more_names));
    }
    if let Some(b) = &v.blocked {
        t.push(String::new());
        t.push(format!("Not mergeable yet: {b}"));
    }
    if !r.description.is_empty() {
        t.push(String::new());
        t.push(format!("What {} says about it; Shadowlang did not check it:", r.author));
        t.extend(r.description.lines().map(|l| format!("  {l}")));
    }
    screen(&t)
}

/// What it brings, in a few words.
fn brings(v: &View) -> String {
    if v.changes.is_empty() && v.request.docs().is_some() { "docs".into() } else { count(v.changes.len() as i64, "change") }
}

/// The names a request changes, as text: the code, its docs, then its tests (as the page shows them).
/// Each name says whether it was renamed or only follows, then what its type, effects and tests
/// say, then its removed and added lines; every line starts with `indent`.
pub fn names_text(v: &View, indent: &str) -> Vec<String> {
    let mut t = vec![];
    for (title, tests, pages) in [("Names", false, false), ("Docs", false, true), ("Tests", true, false)] {
        let names: Vec<&NameChange> = v.names.iter().filter(|n| n.for_tests == tests && is_page(&n.name) == pages).collect();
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
            let too = v.writes.contains_key(&n.name).then(|| format!("{} changed it too, and both changes are kept", v.request.target));
            let notes: Vec<String> = n.renamed_from.iter().map(|f| format!("renamed from {f}")).chain(too).collect();
            let note = match notes.join("; ") {
                n if !n.is_empty() => format!("  ({n})"),
                _ if n.derived => "  (follows)".into(),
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
            t.extend(n.data.as_ref().and_then(|d| data_news(d, n.data_was.as_ref())).map(|does| format!("{more}{does}")));
            if !n.derived && !n.for_tests && n.kind == "fn" && n.after.is_some() && !n.docs_alone() {
                t.push(match n.tested_by.len() {
                    0 => format!("{more}no test reaches it"),
                    1..=3 => format!("{more}tested by {}", n.tested_by.names().collect::<Vec<_>>().join(", ")),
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
    let have = a.approved_by.len() as i64;
    if a.not_initiator && have >= a.needed {
        let only = a.approved_by.first().map_or(r.answered_for_by()[0], String::as_str);
        return format!("{} needs an approval from someone other than {only}", r.target);
    }
    if !a.unseen.is_empty() {
        let (who, so_far) =
            if a.needed == 1 { ("a person has".into(), String::new()) } else { (format!("{} people have", a.needed), format!(" ({have} so far)")) };
        let what = format!("{} changed {} too since it was approved", r.target, a_few(&a.unseen));
        return format!("{what}, and {who} to approve what the merge makes of both{so_far}");
    }
    let what = if a.when == "always" { "every change" } else { "an agent's changes" };
    let approval = if a.needed == 1 { "a person's approval".to_string() } else { format!("the approval of {} people ({have} so far)", a.needed) };
    format!("{} takes {what} with {approval}", r.target)
}

/// "ago, home and 3 more".
fn a_few(names: &[String]) -> String {
    let more = if names.len() > 3 { names.len() - 2 } else { 0 };
    let shown = names[..names.len() - more].iter().map(|n| line(n));
    listed(&shown.chain((more > 0).then(|| format!("{more} more"))).collect::<Vec<_>>())
}

/// Everything a request's page shows, with the first MAX_NAMES names' whole sources.
pub async fn view(cb: &mut Codebase, trust: Option<&Trust>, n: u64) -> Result<View> {
    let (mut v, diff) = compared(cb, trust, n, None).await?;
    complete(cb, trust, &mut v).await?;
    if let Some(d) = diff {
        let names: Vec<&String> = d.written.iter().chain(&d.follows).collect();
        v.more_names = names.len().saturating_sub(MAX_NAMES);
        v.names = d.read(cb, &names[..names.len().min(MAX_NAMES)]).await?;
    }
    Ok(v)
}

/// A request as a review opens it: everything about it, and every name it writes, the first
/// ones with their code (as many as show `room` lines). `view.names` stays empty.
pub async fn outline(cb: &mut Codebase, trust: Option<&Trust>, n: u64, since: Option<usize>, room: usize) -> Result<(View, Outline)> {
    let (mut v, diff) = compared(cb, trust, n, since).await?;
    complete(cb, trust, &mut v).await?;
    let o = match diff {
        Some(d) => d.outline(cb, room, None, None).await?,
        None => Outline::default(),
    };
    Ok((v, o))
}

/// What a request does to these names, with their code: the rest of an outline, a few at a time.
/// Names it doesn't change are left out.
pub async fn entries(cb: &mut Codebase, trust: Option<&Trust>, n: u64, since: Option<usize>, names: &[&str]) -> Result<Vec<Entry>> {
    let (_, diff) = compared(cb, trust, n, since).await?;
    match diff {
        Some(d) => d.entries(cb, names).await,
        None => Ok(vec![]),
    }
}

/// Look for what only a review as a whole says, not its parts, which are asked for one by one: what is
/// `unconfirmed` in all of the request's code, and what became of its `branch`.
pub async fn complete(cb: &mut Codebase, trust: Option<&Trust>, v: &mut View) -> Result<()> {
    let brings = if v.request.merged.is_some() { 0 } else { v.changes.len() };
    v.branch = crate::branches::offered(cb, trust, &v.request, brings).await?;
    if v.approval.is_some()
        && let Some((_, before, ns)) = &v.result
    {
        v.unconfirmed = unconfirmed_names(cb, before, ns).await?;
    }
    Ok(())
}

/// A request without its names, and what it changes, compared but not read. `since` compares
/// with what one of its revisions (1 is the first) would have given instead of with the target:
/// what changed for someone who read that revision. `complete` finds out the rest.
pub async fn compared(cb: &mut Codebase, trust: Option<&Trust>, n: u64, since: Option<usize>) -> Result<(View, Option<Comparison>)> {
    let (r, _) = need(cb.store.as_ref(), n).await?;
    let comments = comments::read(cb.store.as_ref(), &About::Request(n)).await?;
    let earlier = match since {
        Some(k) if r.merged.is_some() => return Err(err("usage", format!("#{n} is merged; there is nothing to compare revision {k} with"))),
        Some(k) => {
            let Some(rev) = k.checked_sub(1).and_then(|i| r.revisions.get(i)) else { return Err(err("missing", format!("#{n} has no revision {k}"))) };
            Some((rev.heads.clone(), rev.docs.clone()))
        }
        None => None,
    };
    compared_with(cb, trust, r, comments, earlier).await
}

/// The same of the request that opening `o` would make now, for whoever is about to.
pub async fn compared_unopened(
    cb: &mut Codebase,
    trust: Option<&Trust>,
    o: &Opening,
    author: &str,
    responsible: Option<&str>,
) -> Result<(View, Option<Comparison>)> {
    let r = unopened(cb, o, author, responsible).await?;
    compared_with(cb, trust, r, vec![], None).await
}

/// `earlier`: what a revision offered, to compare with what it would have given.
async fn compared_with(
    cb: &mut Codebase,
    trust: Option<&Trust>,
    r: Request,
    comments: Vec<Comment>,
    earlier: Option<(Vec<String>, Option<DocsOffer>)>,
) -> Result<(View, Option<Comparison>)> {
    let offered = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
    let offered_docs = r.docs().cloned();
    let more_comments = comments::before(&comments);
    let mut v = View {
        request: r,
        about: json!([]),
        changes: vec![],
        names: vec![],
        more_names: 0,
        held: vec![],
        both: vec![],
        writes: Writes::new(),
        for_person: vec![],
        todos: vec![],
        comments,
        more_comments,
        more_changes: 0,
        more_held: 0,
        more_todos: 0,
        source_moved: None,
        mergeable: false,
        blocked: None,
        approval: None,
        unconfirmed: vec![],
        more_unconfirmed: 0,
        branch: None,
        checks: None,
        result: None,
    };
    if let Some(m) = &v.request.merged {
        v.changes = cb.get_changes(&m.changes).await?;
        let (before, after) = (cb.get_ns(&m.base).await?, cb.get_ns(&m.result).await?);
        let docs = match &m.docs {
            Some([was, is]) => Some([doc_map(cb, was).await?, doc_map(cb, is).await?]),
            None => None,
        };
        let wrote: Vec<Wrote> = v.changes.iter().map(Wrote::change).collect();
        let diff = Comparison::with_docs(cb, before, after, &wrote, docs).await?;
        lay_out(&mut v, Some(&diff));
        return Ok((v, Some(diff)));
    }
    if cb.get_branch(&v.request.target).await?.is_none() {
        v.blocked = Some(format!("branch '{}' is gone", v.request.target));
        lay_out(&mut v, None);
        return Ok((v, None));
    }
    if v.request.state == "open"
        && let Some((source, _)) = cb.get_branch(&v.request.source).await?
    {
        v.source_moved = Some(newer(cb, &v.request, &source).await?.is_some());
    }
    let p = match cb.preview(&v.request.target, &offered).await {
        Ok(p) => p,
        // Its changes can't be applied there: the review says why, and what they are.
        Err(e) if e.id.is_some() => {
            v.changes = cb.incoming(&v.request.target, &offered).await?;
            let help: Vec<&str> = e.help.iter().map(|h| h.message.as_str()).collect();
            v.blocked = Some(std::iter::once(e.message().as_str()).chain(help).collect::<Vec<_>>().join("; "));
            lay_out(&mut v, None);
            return Ok((v, None));
        }
        Err(e) => return Err(e),
    };
    let wrote: Vec<Wrote> = p.changes.iter().map(|c| Wrote::brought(&p, c)).collect();
    let docs = cb.docs_with([&v.request.source, &v.request.target], offered_docs.as_ref(), &p).await?;
    let whole = Comparison::with_docs(cb, p.before.clone(), p.ns.clone(), &wrote, Some([docs.before, docs.after.clone()])).await?;
    let diff = match earlier {
        Some((heads, docs_then)) => match cb.preview(&v.request.target, &heads).await {
            Ok(was) => {
                let read: HashSet<&String> = was.changes.iter().map(|c| &c.id).collect();
                let wrote: Vec<Wrote> = p.changes.iter().filter(|c| !read.contains(&c.id)).map(|c| Wrote::brought(&p, c)).collect();
                let then = cb.docs_with([&v.request.source, &v.request.target], docs_then.as_ref(), &was).await?;
                Comparison::with_docs(cb, was.ns, p.ns.clone(), &wrote, Some([then.after, docs.after])).await?.part_of(whole)
            }
            // That revision couldn't be applied, so nobody has read a result of it.
            Err(e) if e.id.is_some() => whole,
            Err(e) => return Err(e),
        },
        None => whole,
    };
    // Nobody has approved what isn't opened yet.
    let given = if trust.is_some() && v.request.n > 0 { approvals(cb.store.as_ref(), v.request.n).await? } else { vec![] };
    let open = v.request.state == "open";
    v.writes = writes(cb, &p).await?;
    v.approval = if open { approval_state(trust, &v.request, (&p.changes, &v.writes), &given, now_ms()) } else { None };
    v.for_person = if open { for_a_person(trust, &v.request, v.approval.as_ref(), &v.writes) } else { vec![] };
    v.blocked = blocked(cb, &v.request, &p).await?.or_else(|| v.approval.as_ref().filter(|a| !a.covered).map(|a| waiting_for(&v.request, a)));
    v.mergeable = open && v.blocked.is_none();
    v.result = open.then_some((p.base, p.before, p.ns));
    (v.changes, v.held, v.both, v.todos) = (p.changes, p.held, p.both, p.todos);
    lay_out(&mut v, Some(&diff));
    Ok((v, Some(diff)))
}

/// The target before and after the request.
pub(crate) async fn versions(cb: &mut Codebase, r: &Request) -> Result<[Reviewed; 2]> {
    if let Some(m) = &r.merged {
        let [was, is] = match &m.docs {
            Some([was, is]) => [Some(doc_map(cb, was).await?), Some(doc_map(cb, is).await?)],
            None => [None, None],
        };
        return Ok([Reviewed { ns: cb.get_ns(&m.base).await?, docs: was }, Reviewed { ns: cb.get_ns(&m.result).await?, docs: is }]);
    }
    let heads = r.revisions.last().map(|l| l.heads.as_slice()).unwrap_or_default();
    let p = cb.preview(&r.target, heads).await?;
    let docs = cb.docs_with([&r.source, &r.target], r.docs(), &p).await?;
    Ok([Reviewed { ns: p.before, docs: Some(docs.before) }, Reviewed { ns: p.ns, docs: Some(docs.after) }])
}

/// A doc map by its hash. A branch without docs has none.
async fn doc_map(cb: &mut Codebase, hash: &str) -> Result<DocMap> {
    if hash.is_empty() { Ok(DocMap { v: 1, ..Default::default() }) } else { cb.get_doc_map(hash).await }
}

/// What people wrote on a request, as blocks, with the names of its code linked.
fn lay_out(v: &mut View, diff: Option<&Comparison>) {
    let kind = |n: &str| match diff {
        Some(d) if d.knows(n) => Some("def"),
        _ => shadow_lang::mark::is_builtin(n).then_some("builtin"),
    };
    v.about = shadow_docs::render::message(&v.request.description, &kind);
    comments::lay_out(&mut v.comments, &kind);
}
