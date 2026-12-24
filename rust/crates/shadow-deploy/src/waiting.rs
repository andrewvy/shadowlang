//! What waits for someone: merge requests that are open, changes to environments, and changes to
//! who approves what. One list of them all, for the terminal and for agents.

use crate::comments::{self, About, Comment};
use crate::compare::History;
use crate::env::{Environments, config_evidence, get_json, known_request};
use crate::limits;
use crate::lineage::{Moves, Step};
use crate::look::Look;
use crate::propose::list_pending_trust;
use crate::records::{Approval, ConfigChange, EnvRecord, Evidence, Needs, PendingRequest, record_hash_is};
use crate::renew::as_of_now;
use crate::requests::{self, ApprovalState, Request};
use crate::util::{count, now_ms, parse_iso};
use crate::{Result, err, store_err};
use futures::future::join_all;
use serde::Serialize;
use serde_json::{Map, Value};
use shadow_store::PARALLEL_READS;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// One of them, as a list shows it.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Waiting {
    /// What commands take for it: a merge request's number, `req_..`, or a trust change's id.
    pub id: String,
    /// "merge", "promote", "configure", "rollback", "rehash" or "trust".
    pub kind: String,
    /// What it does, in a line.
    pub title: String,
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub responsible: Option<String>,
    pub created: String,
    /// The branches of a merge request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The environment that it changes, or whose approvals it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// The version an environment serves, and the one it would.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ns: Option<String>,
    /// How many people have to approve it (0: it can go ahead without), and why.
    pub needs: Needs,
    /// Who did, for what it is now.
    pub approved_by: Vec<String>,
    /// That is enough.
    pub approved: bool,
    /// Who asked for changes first and hasn't said since that it is fine.
    pub asks: Vec<Asked>,
    pub comments: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Asked {
    pub by: String,
    /// It has other code by now than they read.
    pub revised: bool,
}

impl Waiting {
    /// What it does, and below that whose it is, how it stands and what it needs approval for.
    pub fn text(&self) -> String {
        let id = if self.kind == "merge" { format!("#{}", self.id) } else { self.id.clone() };
        let branches = self.source.iter().zip(&self.target).map(|(s, t)| format!("{s} into {t}, ")).collect::<String>();
        let said = if self.comments > 0 { format!(", {}", count(self.comments as i64, "comment")) } else { String::new() };
        let mut t = format!("{id}  {}\n    {branches}by {}{said}: {}", self.title, self.by, self.stands());
        if !self.needs.reasons.is_empty() {
            t.push_str(&format!("\n    {}", brief(&self.needs.reasons).join("; ")));
        }
        t
    }

    fn stands(&self) -> String {
        let asked = |revised: bool| self.asks.iter().filter(|a| a.revised == revised).map(|a| a.by.clone()).collect::<Vec<_>>();
        let (wait, again) = (asked(false), asked(true));
        if !wait.is_empty() {
            return format!("{} asked for changes", some_of(&wait));
        }
        let revised = if again.is_empty() { String::new() } else { format!("revised after {} asked for changes, ", some_of(&again)) };
        let by = some_of(&self.approved_by);
        let needs = match self.needs.min {
            _ if self.approved => format!("approved by {by}"),
            0 => "needs no approval".into(),
            n if by.is_empty() => format!("needs {}", count(n, "approval")),
            // Theirs count, but someone else has to agree as well.
            n if self.approved_by.len() as i64 >= n => format!("approved by {by}, and needs someone else's approval"),
            n => format!("needs {}, has {by}'s", count(n, "approval")),
        };
        format!("{revised}{needs}")
    }
}

/// Why a change needs approval, at a glance. The page it is approved on shows all of it.
pub fn brief(reasons: &[String]) -> Vec<String> {
    const WIDE: usize = 90;
    if let Some(first) = reasons.iter().find(|r| *r == "first promotion") {
        return vec![first.clone()];
    }
    let short = |r: &String| {
        let Some((what, items)) = r.split_once(": ") else { return r.clone() };
        let between = if items.contains("; ") { "; " } else { ", " };
        let items: Vec<&str> = items.split(between).collect();
        let fits = |n: &usize| what.len() + items[..*n].iter().map(|i| i.len() + 2).sum::<usize>() <= WIDE;
        let n = (1..=items.len()).rev().find(fits).unwrap_or(1).min(items.len());
        let more = if n < items.len() { format!(" and {} more", items.len() - n) } else { String::new() };
        format!("{what}: {}{more}", items[..n].join(between))
    };
    reasons.iter().map(short).collect()
}

/// "Clock", "Clock and Random", "Clock, Random and 3 more".
fn some_of(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        [first, second, rest @ ..] => format!("{first}, {second} and {} more", rest.len()),
    }
}

/// What a change to an environment does, in a line: `Promote prod: Say hello in the chat`,
/// `Roll back "Say hello in the chat" on prod`, `Let prod use Clock`.
pub fn title(r: &PendingRequest, cur: &EnvRecord, moves: &Moves) -> String {
    let env = &r.env;
    let version = r.ns.as_deref().map(|ns| Look::default().version(ns)).unwrap_or_default();
    let newest = |some: &[Step]| {
        let (first, rest) = some.split_first()?;
        let more = if rest.is_empty() { String::new() } else { format!(" and {} more", rest.len()) };
        Some((requests::title_of(&first.1.intent).to_string(), more))
    };
    match (r.kind.as_str(), newest(&moves.brings), newest(&moves.takes_back)) {
        ("configure", ..) => configures(env, &config_evidence(cur, &r.config)),
        ("rehash", ..) => format!("Hash the code of {env} again"),
        (_, Some((first, more)), _) => format!("Promote {env}: {first}{more}"),
        (_, None, Some((first, more))) => format!("Roll back \"{first}\"{more} on {env}"),
        ("rollback", ..) => format!("Roll {env} back to {version}"),
        // The code that it has, with other permissions.
        _ if r.ns == cur.ns => configures(env, &config_evidence(cur, &r.config)),
        _ => format!("Promote {version} to {env}"),
    }
}

/// What a change of an environment's configuration does, in a line: `Let prod use Clock and Random`,
/// `Add the secret STRIPE_KEY to prod`, `Change prod's permissions and secrets`.
pub fn configures(env: &str, e: &Evidence) -> String {
    let mut does: Vec<(&str, String)> = vec![];
    if let Some(g) = &e.grants {
        match (&g.added[..], &g.removed[..]) {
            ([], []) => {}
            (more, []) => does.push(("permissions", format!("Let {env} use {}", some_of(more)))),
            ([], gone) => does.push(("permissions", format!("Stop {env} from using {}", some_of(gone)))),
            _ => does.push(("permissions", format!("Change what {env} may use"))),
        }
    }
    if let Some(c) = &e.config_change {
        let secrets = each(env, "secrets", c);
        // The first secret comes with the key that all of them are sealed to.
        let key = sealing_key(env, c).filter(|_| secrets.is_none() || c.before.get("secretsKey").is_some_and(|k| !k.is_null()));
        does.extend(key.map(|t| ("key", t)));
        does.extend(secrets.map(|t| ("secrets", t)));
        does.extend(each(env, "settings", c).map(|t| ("settings", t)));
        let of = |v: &Map<String, Value>| v.get(limits::KEY).cloned().unwrap_or_default();
        does.extend(limits::title(env, &of(&c.before), &of(&c.after)).map(|t| (limits::KEY, t)));
    }
    match &does[..] {
        [] => format!("Change {env}'s configuration"),
        [(_, one)] => one.clone(),
        some => format!("Change {env}'s {}", some_of(&some.iter().map(|(what, _)| what.to_string()).collect::<Vec<_>>())),
    }
}

fn sealing_key(env: &str, c: &ConfigChange) -> Option<String> {
    let has = |v: &Map<String, Value>| v.get("secretsKey").is_some_and(|k| !k.is_null());
    match (has(&c.before), has(&c.after)) {
        (false, false) => None,
        (false, true) => Some(format!("Give {env} a key for its secrets")),
        (true, true) => Some(format!("Give {env} another key for its secrets")),
        (true, false) => Some(format!("Take away the key for {env}'s secrets")),
    }
}

/// The secrets or settings that change: `kind` is what the configuration calls them.
fn each(env: &str, kind: &str, c: &ConfigChange) -> Option<String> {
    let of = |v: &Map<String, Value>| v.get(kind).and_then(Value::as_object).cloned().unwrap_or_default();
    let (before, after) = (of(&c.before), of(&c.after));
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).filter(|n| before.get(*n) != after.get(*n)).collect();
    let how = |n: &String| match (before.get(n), after.get(n)) {
        (None, _) => "add",
        (_, None) => "remove",
        (Some(a), Some(b)) if kind == "secrets" && a.get("hash") == b.get("hash") => "to",
        _ => "value",
    };
    let hows: BTreeSet<&str> = names.iter().map(|n| how(n)).collect();
    let first = names.first()?;
    let one = kind.trim_end_matches('s');
    let the = if names.len() == 1 { format!("the {one} {first}") } else { format!("{} {kind}", names.len()) };
    let hows: Vec<&str> = hows.into_iter().collect();
    Some(match (&hows[..], kind) {
        (["remove"], _) => format!("Remove {the} from {env}"),
        (_, "settings") => match after.get(*first).filter(|_| names.len() == 1).map(|v| v.as_str().map_or_else(|| v.to_string(), String::from)) {
            Some(v) if v.chars().count() < 40 => format!("Set {first} to {v} on {env}"),
            _ => format!("Set {the} on {env}"),
        },
        (["add"], _) => format!("Add {the} to {env}"),
        (["value"], _) => format!("Replace {the} on {env}"),
        (["to"], _) => format!("Change where {env} may send {the}"),
        _ => format!("Change {the} on {env}"),
    })
}

/// A change to an environment that waits, what that is now, and what was said about the change.
struct Change {
    request: PendingRequest,
    cur: Arc<EnvRecord>,
    said: Vec<Comment>,
}

impl Environments {
    /// Everything that waits: merge requests, then changes to environments, then changes to who
    /// approves what, the newest of each first. With `env` only what is about that environment.
    pub async fn waiting(&mut self, env: Option<&str>) -> Result<Vec<Waiting>> {
        let mut all = if env.is_none() { self.merges().await? } else { vec![] };
        for mut some in [self.changes(env).await?, self.trust_changes(env).await?] {
            some.sort_by(|a, b| b.created.cmp(&a.created));
            all.extend(some);
        }
        Ok(all)
    }

    async fn merges(&mut self) -> Result<Vec<Waiting>> {
        let trust = self.trust().await?;
        let open = requests::list(self.cb.store.as_ref(), Some("open")).await?;
        if open.is_empty() {
            return Ok(vec![]);
        }
        let mut comments: HashMap<u64, usize> = HashMap::new();
        for k in self.cb.store.list("comments/").await.map_err(store_err)? {
            if let Some((About::Request(n), _)) = comments::place(&k) {
                *comments.entry(n).or_default() += 1;
            }
        }
        let states = requests::approval_states(&mut self.cb, trust.as_deref(), &open).await?;
        let one = |(r, state): (Request, Option<ApprovalState>)| {
            let w = Waiting {
                id: r.n.to_string(),
                kind: r.kind,
                title: r.title,
                by: r.author,
                responsible: r.responsible,
                created: r.created,
                source: Some(r.source),
                target: Some(r.target),
                asks: r.asks.into_iter().map(|a| Asked { by: a.by, revised: a.rev < r.revisions.len() }).collect(),
                comments: comments.get(&r.n).copied().unwrap_or_default(),
                ..Waiting::default()
            };
            let Some(s) = state else { return w };
            Waiting { needs: Needs { min: s.needed, not_initiator: s.not_initiator, reasons: vec![] }, approved_by: s.approved_by, approved: s.covered, ..w }
        };
        Ok(open.into_iter().zip(states).map(one).collect())
    }

    async fn changes(&mut self, env: Option<&str>) -> Result<Vec<Waiting>> {
        let mut out = vec![];
        let mut history = History::default();
        for Change { request: r, cur, said } in self.waiting_changes(env).await? {
            let title = title(&r, &cur, &Moves::of(&self.cb, &mut history, &r).await);
            let (approved_by, enough) = approvals_of(&r, &self.approvals_for(&r.env, &r.id).await?);
            out.push(Waiting {
                id: r.id,
                kind: r.kind,
                title,
                by: r.initiator,
                responsible: r.responsible,
                created: r.created,
                env: Some(r.env),
                from: r.from,
                ns: r.ns,
                approved: enough && r.needs.min > 0,
                needs: r.needs,
                approved_by,
                comments: comments::by_people(&said),
                ..Waiting::default()
            });
        }
        Ok(out)
    }

    /// What one of them does, in a line.
    pub async fn title(&self, r: &PendingRequest) -> Result<String> {
        let cur = get_json::<EnvRecord>(&self.cb, &format!("refs/env/{}", r.env)).await?;
        let (cur, _) = cur.ok_or_else(|| err("missing", format!("no environment {}", r.env)))?;
        Ok(title(r, &cur, &Moves::of(&self.cb, &mut History::default(), r).await))
    }

    async fn trust_changes(&mut self, env: Option<&str>) -> Result<Vec<Waiting>> {
        let Some(trust) = self.trust().await? else { return Ok(vec![]) };
        let store = self.cb.store.clone();
        let mut out = vec![];
        for p in list_pending_trust(store.as_ref(), &trust).await? {
            let e = as_of_now(store.as_ref(), &p.se.entry).await?;
            let text = |k: &str| e.get(k).and_then(Value::as_str).map(String::from);
            let said = comments::read(store.as_ref(), &About::Trust(p.id.clone())).await?;
            if env.is_some_and(|x| text("env").as_deref() != Some(x)) || comments::last_word(&said).is_some() {
                continue;
            }
            out.push(Waiting {
                id: p.id,
                kind: "trust".into(),
                title: trust.describe_change(&e).into_iter().next().unwrap_or_default(),
                by: text("by").unwrap_or_default(),
                created: text("time").unwrap_or_default(),
                env: text("env"),
                needs: Needs { min: trust.policy.threshold, ..Needs::default() },
                // It is in the log as soon as enough people signed it, so these are too few.
                approved_by: trust.signed_so_far(&e, &p.se.sigs),
                comments: comments::by_people(&said),
                ..Waiting::default()
            });
        }
        Ok(out)
    }

    /// The requests to environments that wait: not the ones someone rejected.
    pub async fn pending_requests(&self, env: Option<&str>) -> Result<Vec<PendingRequest>> {
        Ok(self.waiting_changes(env).await?.into_iter().map(|c| c.request).collect())
    }

    async fn waiting_changes(&self, env: Option<&str>) -> Result<Vec<Change>> {
        let prefix = env.map_or("pending/".into(), |e| format!("pending/{e}/"));
        let store = self.cb.store.as_ref();
        let keys = store.list(&prefix).await.map_err(store_err)?;
        let mut now: HashMap<String, Option<Arc<EnvRecord>>> = HashMap::new();
        let mut out = vec![];
        for some in keys.chunks(PARALLEL_READS) {
            for stored in join_all(some.iter().map(|k| get_json::<Value>(&self.cb, k))).await {
                let Ok(Some((stored, _))) = stored else { continue };
                let request = match known_request(stored) {
                    Ok(r) => r,
                    Err(e) if e.code == "newer" => return Err(e),
                    Err(_) => continue,
                };
                if !now.contains_key(&request.env) {
                    let cur = get_json::<EnvRecord>(&self.cb, &format!("refs/env/{}", request.env)).await?;
                    now.insert(request.env.clone(), cur.map(|(c, _)| Arc::new(c)));
                }
                // One for an older state can never be used, whatever was said about it.
                let Some(cur) = now[&request.env].clone().filter(|c| record_hash_is(&request.prev, c)) else { continue };
                let said = comments::read(store, &About::promotion(&request.env, &request.id)).await?;
                if comments::last_word(&said).is_none() {
                    out.push(Change { request, cur, said });
                }
            }
        }
        Ok(out)
    }
}

/// Who approved a change to an environment, and whether that is enough.
pub fn approvals_of(r: &PendingRequest, given: &[Approval]) -> (Vec<String>, bool) {
    let by = approved(given, r);
    let initiator = r.responsible.as_deref().unwrap_or(&r.initiator);
    let enough = by.len() as i64 >= r.needs.min && (!r.needs.not_initiator || by.iter().any(|p| p != initiator));
    (by, enough)
}

/// Who approved exactly this change, as long as that counts.
fn approved(given: &[Approval], r: &PendingRequest) -> Vec<String> {
    let now = now_ms();
    let counts = |a: &&Approval| {
        let ends = a.field("expires").and_then(parse_iso);
        a.field("evidence") == Some(r.evidence.as_str()) && a.field("prev") == Some(r.prev.as_str()) && ends.is_none_or(|e| e > now)
    };
    given.iter().filter(counts).map(|a| a.principal.clone()).collect::<BTreeSet<_>>().into_iter().collect()
}
