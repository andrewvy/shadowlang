//! Views of a project's environments, promotion requests and trust log, for the Hub's web pages
//! (`GET /v1/deploy/*`). Everything here is built from objects the store already keeps
//! (`refs/env/*`, `evidence/*`, `pending/*`, `approvals/*`, `comments/*`, `trust/*`, patches);
//! nothing is written, except that a review of an open promote request rebuilds its evidence
//! with cached test results, as the store's approval page does with fresh ones. What people say
//! about a promotion or a trust change is the only thing a call here writes (`POST`).
//!
//! | Endpoint | Answer |
//! | --- | --- |
//! | `/v1/deploy/envs[?env=]` | `{envs: [{env, seq, ns, signer, hubSigned, strict, rule, grants, evidence, routes: [{route, handler, hash, effects}], schedules: [{name, when, handler, hash, effects, state, next}], history: [{ns, routes, approvedBy}], rolledBack: [ns], versions: [{ns, change: {author, intent, time}}]}]}`; `versions` is every one in `ns`, `history` and `rolledBack`, newest code first, so a rollback never moves one, each with the change that made it (null when no branch within reach has it); a schedule's `state` is `"live"`, `"starts"` or `"stops"` (staged: at the next promote), `next` its next planned runs while it is live |
//! | `/v1/deploy/line[?branch=main][&room=][&before=<id>][&env=][&branches=1]` | `{branch, changes: [{id, base, ns, author, intent, time, skipped}], more, envs: [{env, ns, branch, at, behind, ahead, changes}], versions, branches}`: the branch's changes, newest first, and where each environment stands on them. `at` is the change up to which it has everything, `behind` how many it lacks, `ahead` how many it has that the branch doesn't (the newest few in `changes`), `branch` the branch it is on: this one when it is not ahead. All are null for a version too far back, or on no branch. A change an environment stands on is there though it comes after the first `room` ones; `skipped` says how many were left out before it. With `before`, the ones older than that change, and only the environments that run one of them. With `env`, every version that environment ran in the same way (`versions`, newest code first). With `branches=1`, the other branches too, each `{name, ns, change, branch, at, behind, ahead}`, newest first |
//! | `/v1/deploy/requests[?env=][&state=closed]` | `{requests: [{id, env, kind, from, ns, initiator, responsible, created, needs, title, changes, defs, routes, schedules, approvedBy, approvals, comments, rejected}]}`, open ones, `comments` being how many there are, `title` being what its newest change says and `changes` how many it brings (50 at most), `schedules` being `[{name, change, was, when, handler, hash, effects}]` with `change` `"added"`, `"changed"` (its time or its code) or `"removed"`; with `state=closed` the closed ones, newest first, each with `outcome`: `"rejected"` (`rejected` is the comment that says so), or for one made for an older record, so never usable, `"done"` when the environment has run the version since, else `"closed"` |
//! | `/v1/deploy/review?env=&id=` | `{request, open, outcome, matches, evidence, evidenceError, intents, defs, routes, schedules, approvedBy, approvals, comments, moreComments, rejected, reopens}`; `evidence` of one whose environment is still as it was when it was asked for, `outcome` of a closed one, as in the list; `comments` as a merge request has them; `reopens`: it is rejected, and can be reopened |
//! | `/v1/deploy/trust` | `{trust: null}` or `{trust: {root, seq, policy, hubKey, envs, keys, revoked, log, pending: [{id, seq, op, by, time, summary, lines, signedBy, needs, entry, entryText, comments, moreComments, rejected}]}}`, the rejected ones in `pending` too while they could still land |
//! | `/v1/deploy/requests/<env>/<id>/comments`, `/v1/deploy/trust/<id>/comments` | `{comments, moreComments, rejected}` alone, without working out what the request does; with `?of=<id>,<id>`, `{comments}`: these whole |
//! | `POST /v1/deploy/requests/<env>/<id>/<comment\|reject\|reopen>` | the comment that keeps it, from `{text}`, and for `comment` `{name, hash, line}` when it is about a definition or a line of it (the store adds what the line says) |
//! | `POST /v1/deploy/trust/<id>/<comment\|reject\|reopen>` | the same for a trust change |
//!
//! A token limited to some environments sees only theirs (the trust log is everyone's, as in
//! `/v1/list`). Lists are bounded.

use crate::guard::GuardedStore;
use crate::requestview::{may_write, names_of, read_json, said};
use crate::service::{Body, TokenRecord, json_res};
use hyper::Response;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, NsMap};
use shadow_core::ast::{Def, Type};
use shadow_core::error::ShadowError;
use shadow_core::nested;
use shadow_deploy::Trust;
use shadow_deploy::comments::{self, About, Comment};
use shadow_deploy::compare::History;
use shadow_deploy::env::Environments;
use shadow_deploy::lineage::{self, Line, Stand, Step};
use shadow_deploy::records::{Approval, EnvRecord, Evidence, PendingRequest, evidence_core_hash, record_hash, request_id_of};
use shadow_deploy::requests::{Merged, Request};
use shadow_deploy::util::iso;
use shadow_runtime::schedule;
use shadow_store::ObjectStore;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

type Fail = Box<ShadowError>;
type R<T> = std::result::Result<T, Fail>;

/// At most this many environments, requests, approvals per request, routes per environment and trust entries.
const MAX_ENVS: usize = 50;
const MAX_REQUESTS: usize = 100;
const MAX_APPROVALS: usize = 50;
const MAX_ROUTES: usize = 500;
const MAX_LOG: usize = 200;
/// Planned runs shown for each schedule.
const NEXT_RUNS: usize = 3;
/// How many patches, over all branches, are read to order the versions environments served.
const MAX_ORDER_PATCHES: usize = 300;
/// Changes of a branch sent at once: when nobody says how many, and at most.
const LINE_ROOM: usize = 50;
const MAX_LINE_ROOM: usize = 200;
/// Changes named, of those an environment has and the branch doesn't.
const MAX_AHEAD: usize = 5;
/// Other branches listed, the ones that changed last.
const MAX_BRANCHES: usize = 50;

fn err(code: &str, m: impl Into<String>) -> Fail {
    Box::new(ShadowError::simple(code, m))
}

fn store_fail(e: shadow_store::StoreError) -> Fail {
    err("store", e.to_string())
}

/// `GET /v1/deploy/*`, after the service checked the token. `envs` is only taken for a review.
pub(crate) async fn handle(
    store: &Arc<GuardedStore>,
    envs: &tokio::sync::Mutex<Environments>,
    tok: &TokenRecord,
    p: &str,
    query: &HashMap<String, String>,
) -> R<Response<Body>> {
    if !tok.scopes.iter().any(|s| ["read", "runtime", "write", "admin"].contains(&s.as_str())) {
        return Ok(json_res(403, &json!({ "error": { "code": "guard", "message": "no read scope" } })));
    }
    let only = query.get("env").filter(|e| !e.is_empty()).cloned();
    if let Some(e) = &only
        && !env_ok(e)
    {
        return Err(err("usage", format!("bad environment name {e}")));
    }
    let v = match p {
        "/v1/deploy/envs" => env_views(store, tok, only.as_deref()).await?,
        "/v1/deploy/line" => line_view(store, tok, query).await?,
        "/v1/deploy/requests" => requests(store, tok, only.as_deref(), query.get("state").map(String::as_str) == Some("closed")).await?,
        "/v1/deploy/review" => {
            let id = query.get("id").cloned().unwrap_or_default();
            let Some(env) = only else { return Err(err("usage", "review needs ?env=<environment>&id=<request>")) };
            if !id_ok(&id) {
                return Err(err("usage", "review needs ?env=<environment>&id=<request>"));
            }
            review(store, envs, tok, &env, &id).await?
        }
        "/v1/deploy/trust" => trust_view(store).await?,
        _ if p.ends_with("/comments") => {
            let (about, _) = spoken_of(tok, p)?;
            let names = match &about {
                About::Promotion { .. } => comments::versions(&mut codebase(store), &about).await?.1,
                _ => Default::default(),
            };
            let mut all = comments::read(store.as_ref(), &about).await?;
            match query.contains_key("of") {
                true => {
                    let of = names_of(query)?;
                    all.retain(|c| of.contains(&c.id.as_str()));
                    lay_out(&mut all, &names);
                    json!({ "comments": all })
                }
                false => Value::Object(talk(all, &names)),
            }
        }
        _ => return Ok(json_res(404, &json!({ "error": { "code": "missing", "message": format!("no such endpoint {p}") } }))),
    };
    Ok(json_res(200, &v))
}

fn env_ok(e: &str) -> bool {
    !e.is_empty() && e.len() <= 64 && e.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
}

fn codebase(store: &Arc<GuardedStore>) -> Codebase {
    let s: Arc<dyn ObjectStore> = store.clone();
    Codebase::new(s)
}

/// The promotion or the trust change that `/v1/deploy/requests/<env>/<id>/<op>` or
/// `/v1/deploy/trust/<id>/<op>` names, if this token may see it, and the op.
fn spoken_of<'a>(tok: &TokenRecord, p: &'a str) -> R<(About, &'a str)> {
    match p.split('/').skip(3).collect::<Vec<_>>()[..] {
        ["requests", env, id, op] if env_ok(env) && id_ok(id) => match sees(tok, env) {
            true => Ok((About::promotion(env, id), op)),
            false => Err(err("guard", format!("token {} may not see {env}", tok.principal))),
        },
        ["trust", id, op] if id_ok(id) => Ok((About::Trust(id.into()), op)),
        _ => Err(err("missing", format!("no such endpoint {p}"))),
    }
}

/// `POST /v1/deploy/*`: someone comments on a promotion or a trust change, rejects it or reopens
/// it. The rules are shadow_deploy::comments.
pub(crate) async fn say(store: &Arc<GuardedStore>, tok: &TokenRecord, p: &str, body: &str) -> R<Response<Body>> {
    let (about, op) = spoken_of(tok, p)?;
    if !may_write(tok) {
        return Err(err("guard", format!("token {} may not comment on this", tok.principal)));
    }
    let c = said(tok, &read_json(body)?)?;
    let s = store.as_ref();
    let c = match op {
        "comment" => comments::comment(s, &about, comments::quoted(&mut codebase(store), &about, c).await?).await?,
        "reject" => comments::reject(s, &about, c).await?,
        "reopen" => comments::reopen(s, &about, c).await?,
        _ => return Err(err("missing", format!("no such endpoint {p}"))),
    };
    Ok(json_res(200, &json!(c)))
}

/// What people said about a promotion or a trust change, as its page shows it: `comments`,
/// `moreComments` and `rejected`. `names`: the code they may name in it.
fn talk(mut all: Vec<Comment>, names: &NsMap) -> Map<String, Value> {
    let rejected = comments::last_word(&all).cloned();
    lay_out(&mut all, names);
    comments::shorten(&mut all);
    let mut m = Map::new();
    m.insert("moreComments".into(), json!(comments::before(&all)));
    m.insert("comments".into(), json!(all));
    m.insert("rejected".into(), json!(rejected));
    m
}

fn lay_out(all: &mut [Comment], names: &NsMap) {
    comments::lay_out(all, &|n| if names.contains_key(n) { Some("def") } else { shadow_lang::mark::is_builtin(n).then_some("builtin") });
}

/// May this token see environment `env`?
fn sees(tok: &TokenRecord, env: &str) -> bool {
    tok.envs.as_ref().is_none_or(|es| es.iter().any(|e| e == env))
}

async fn get_json<T: DeserializeOwned>(store: &GuardedStore, key: &str) -> R<Option<T>> {
    match store.get(key).await.map_err(store_fail)? {
        None => Ok(None),
        Some(o) => Ok(nested::from_str(&o.body).ok()),
    }
}

/// An entry key that is a route people call (not ROUTER, SCHEDULE .. or other bookkeeping).
fn is_route(k: &str) -> bool {
    k == "FALLBACK" || ["GET ", "POST ", "PUT ", "PATCH ", "DELETE ", "ANY ", "HEAD ", "OPTIONS "].iter().any(|m| k.starts_with(m))
}

fn route_count(e: &IndexMapRef) -> usize {
    e.keys().filter(|k| is_route(k)).count()
}

type IndexMapRef = indexmap::IndexMap<String, String>;

/// The effects a definition performs, as environments grant them (Environments::effects_of).
fn effects(cb: &Codebase, h: &str) -> Vec<String> {
    let mut v: Vec<String> = match cb.try_def(h).as_deref() {
        Some(Def::Fn(t)) | Some(Def::Test(t)) => match &t.sig {
            Type::Fn { eff, .. } => eff.iter().map(|e| grant_form(cb, e)).collect(),
            _ => vec![],
        },
        _ => vec![],
    };
    v.sort();
    v.dedup();
    v
}

fn grant_form(cb: &Codebase, e: &str) -> String {
    if let Some((base, h)) = shadow_lang::core::origin_eff(e).filter(|(_, h)| shadow_core::hash::split_hash(h).is_some())
        && let Some(Def::Type(t)) = cb.try_def(h).as_deref()
        && let Some(o) = &t.origin
    {
        return format!("{base}<{o}>");
    }
    e.to_string()
}

fn approvers(a: Option<&Vec<Approval>>) -> Vec<String> {
    let mut v: Vec<String> = a.map(|l| l.iter().map(|x| x.principal.clone()).collect()).unwrap_or_default();
    v.dedup();
    v
}

// ---------- environments ----------

/// The environments a token sees, with their records.
async fn env_records(store: &Arc<GuardedStore>, tok: &TokenRecord, only: Option<&str>) -> R<Vec<(String, EnvRecord)>> {
    let mut recs = vec![];
    let names = store.list("refs/env/").await.map_err(store_fail)?.into_iter().map(|k| k["refs/env/".len()..].to_string());
    for env in names.filter(|e| sees(tok, e) && only.is_none_or(|o| o == e)).take(MAX_ENVS) {
        if let Some(rec) = get_json::<EnvRecord>(store, &format!("refs/env/{env}")).await? {
            recs.push((env, rec));
        }
    }
    Ok(recs)
}

async fn env_views(store: &Arc<GuardedStore>, tok: &TokenRecord, only: Option<&str>) -> R<Value> {
    let recs = env_records(store, tok, only).await?;
    let trust = Trust::load(&**store, store.pinned_root().as_deref()).await.ok().flatten();
    let mut cb = codebase(store);
    let mut out = vec![];
    let made = made_by(&cb, recs.iter().flat_map(|(_, r)| versions(r)).cloned().collect()).await;
    for (env, rec) in recs {
        // Handler names: a --route table names them; a router's come from the evidence.
        let mut handlers: HashMap<String, String> = rec.config.routes.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
        if let Some(h) = &rec.evidence
            && let Some(ev) = get_json::<Evidence>(store, &format!("evidence/{h}")).await?
        {
            for r in ev.routed.unwrap_or_default() {
                handlers.insert(r.route, r.handler);
            }
        }
        let routes: Vec<(&String, &String)> = rec.entries.iter().filter(|(k, _)| is_route(k)).take(MAX_ROUTES).collect();
        let _ = cb.preload(routes.iter().map(|(_, h)| h.as_str())).await;
        let routes: Vec<Value> = routes
            .iter()
            .map(|(r, h)| json!({ "route": r, "handler": handlers.get(*r).cloned().unwrap_or_default(), "hash": h, "effects": effects(&cb, h) }))
            .collect();
        let schedules = schedule_views(&mut cb, &rec).await;
        let n = rec.history.len();
        let eh = shadow_deploy::records::align_history(n, rec.entry_history.as_ref());
        let ah = shadow_deploy::records::align_history(n, rec.approval_history.as_ref());
        let history: Vec<Value> =
            (0..n).rev().map(|i| json!({ "ns": rec.history[i], "routes": eh[i].as_ref().map(route_count), "approvedBy": approvers(ah[i].as_ref()) })).collect();
        let rule = trust.as_ref().and_then(|t| t.rule(&env).cloned());
        out.push(json!({
            "env": env,
            "seq": rec.seq,
            "ns": rec.ns,
            "signer": rec.signer,
            "hubSigned": rec.hub.is_some(),
            "strict": rule.is_some(),
            "rule": rule,
            "grants": rec.config.grants,
            "evidence": rec.evidence,
            "approvedBy": approvers(rec.approvals.as_ref()),
            "routes": routes,
            "schedules": schedules,
            "history": history,
            "rolledBack": rec.rolled_back.iter().rev().collect::<Vec<_>>(),
            "versions": in_order(&rec, &made),
        }));
    }
    Ok(json!({ "envs": out }))
}

fn change_view((id, p): &Step) -> Value {
    json!({ "id": id, "base": p.base, "ns": p.result, "author": p.author, "intent": p.intent, "time": p.time })
}

/// Where something stands beside a branch's changes: on which branch, up to which change it has
/// everything, how many it lacks and how many it has of its own.
fn stand_view(line: &Line, s: &Stand) -> Map<String, Value> {
    let v = json!({ "branch": s.branch, "at": s.at.map(|i| &line.steps[i].0), "behind": s.behind, "ahead": s.ahead.as_ref().map(Vec::len) });
    let Value::Object(m) = v else { unreachable!("an object") };
    m
}

/// A branch's changes, and where the environments stand on them (the table above has the parts).
async fn line_view(store: &Arc<GuardedStore>, tok: &TokenRecord, query: &HashMap<String, String>) -> R<Value> {
    let asked = |k: &str| query.get(k).filter(|v| !v.is_empty());
    let name = asked("branch").map_or("main", String::as_str);
    let room = asked("room").and_then(|r| r.parse().ok()).unwrap_or(LINE_ROOM).clamp(1, MAX_LINE_ROOM);
    let envs = env_records(store, tok, None).await?;
    let s: Arc<dyn ObjectStore> = store.clone();
    let cb = Codebase::new(s);
    let mut past = History::default();
    if let Some(id) = asked("before") {
        if !shadow_core::hash::is_hash(id) {
            return Err(err("usage", "before takes the id of a change"));
        }
        let from = cb.get_patch(id).await?.parent;
        let mut line = Line::new(name, from);
        line.read(&cb, &mut past, room).await;
        let place = |ns: &Option<String>| line.steps.iter().find(|(_, p)| Some(&p.result) == ns.as_ref());
        let seen: Vec<Value> =
            envs.iter().filter_map(|(env, rec)| place(&rec.ns).map(|(id, _)| json!({ "env": env, "ns": rec.ns, "branch": name, "at": id }))).collect();
        return Ok(json!({ "branch": name, "changes": line.steps.iter().map(change_view).collect::<Vec<_>>(), "more": line.more(), "envs": seen }));
    }
    let mut line = Line::new(name, cb.get_branch(name).await?.and_then(|(ptr, _)| ptr.head));
    line.read(&cb, &mut past, room).await;
    let one = asked("env").and_then(|e| envs.iter().find(|(env, _)| env == e)).map(|(_, rec)| rec);
    let ran: HashSet<&String> = envs.iter().filter_map(|(_, rec)| rec.ns.as_ref()).chain(one.into_iter().flat_map(versions)).collect();
    let ran: Vec<String> = ran.into_iter().filter(|ns| !ns.is_empty()).cloned().collect();
    let stands = lineage::stands(&cb, &mut past, &mut line, &ran).await?;
    let stand = |ns: &Value| {
        let s = ns.as_str().and_then(|ns| stands.get(ns)).cloned().unwrap_or_default();
        let mut v = stand_view(&line, &s);
        v.insert("ns".into(), ns.clone());
        v.insert("changes".into(), s.ahead.iter().flatten().take(MAX_AHEAD).map(change_view).collect());
        v
    };
    let on: Vec<Value> = envs
        .iter()
        .map(|(env, rec)| {
            let mut v = stand(&json!(rec.ns));
            v.insert("env".into(), json!(env));
            Value::Object(v)
        })
        .collect();
    let mut shown: Vec<usize> = (0..line.steps.len().min(room)).chain(stands.values().filter_map(|s| s.at)).collect();
    shown.sort_unstable();
    shown.dedup();
    let changes: Vec<Value> = shown
        .iter()
        .enumerate()
        .map(|(i, at)| {
            let mut v = change_view(&line.steps[*at]);
            v["skipped"] = json!(at - if i == 0 { 0 } else { shown[i - 1] + 1 });
            v
        })
        .collect();
    let more = line.more() || shown.last().is_some_and(|l| l + 1 < line.steps.len());
    let mut out = json!({ "branch": name, "changes": changes, "more": more, "envs": on });
    if let Some(rec) = one {
        let made = made_by(&cb, versions(rec).cloned().collect()).await;
        out["versions"] = in_order(rec, &made).iter().map(|v| Value::Object(stand(&v["ns"]))).collect();
    }
    if asked("branches").is_some() {
        out["branches"] = other_branches(&cb, &mut past, &mut line).await?;
    }
    Ok(out)
}

/// The branches besides the one shown, the one that changed last first, with where each stands.
async fn other_branches(cb: &Codebase, past: &mut History, line: &mut Line) -> R<Value> {
    let mut heads = vec![];
    for b in lineage::branches(cb).await?.into_iter().filter(|(b, _)| *b != line.branch) {
        let made = match &b.1.head {
            Some(h) => past.patch(cb, h).await,
            None => None,
        };
        heads.push((made, b));
    }
    heads.sort_by(|a, b| b.0.as_ref().map(|p| &p.time).cmp(&a.0.as_ref().map(|p| &p.time)));
    heads.truncate(MAX_BRANCHES);
    let some: Vec<lineage::Branch> = heads.iter().map(|(_, b)| b.clone()).collect();
    let stands = lineage::branches_stand(cb, past, line, &some).await;
    let rows = heads.iter().zip(&stands).map(|((made, (b, ptr)), s)| {
        let mut v = stand_view(line, s);
        v.insert("name".into(), json!(b));
        v.insert("ns".into(), json!(ptr.ns));
        v.insert("change".into(), json!(made.as_ref().map(|p| json!({ "author": p.author, "intent": p.intent, "time": p.time }))));
        Value::Object(v)
    });
    Ok(rows.collect())
}

/// How many versions of a branch are read back to find a merge.
const MAX_SINCE: usize = 300;

/// Where a merged request is served: each environment, what it serves, and whether that has the
/// request (`has`). It does when it is what the merge made or something its branch became later,
/// or, from another branch, when every name the merge wrote is as the merge left it.
pub(crate) async fn served_in(cb: &mut Codebase, tok: &TokenRecord, r: &Request, m: &Merged) -> R<Vec<Value>> {
    let mut later: HashSet<String> = HashSet::new();
    let mut at = cb.get_branch(&r.target).await?.and_then(|(ptr, _)| ptr.head);
    while let Some(h) = at.take_if(|_| later.len() < MAX_SINCE) {
        let Ok(p) = cb.get_patch(&h).await else { break };
        let reached = m.patch.as_deref() == Some(&h) || p.result == m.result;
        later.insert(p.result);
        at = p.parent.filter(|_| !reached);
    }
    later.insert(m.result.clone());
    let (before, after) = (cb.get_ns(&m.base).await?, cb.get_ns(&m.result).await?);
    let wrote: Vec<&String> = before.keys().chain(after.keys()).filter(|n| before.get(*n) != after.get(*n)).collect();
    let mut out = vec![];
    for k in cb.store.list("refs/env/").await.map_err(store_fail)?.into_iter().take(MAX_ENVS) {
        let env = &k["refs/env/".len()..];
        let Some(o) = cb.store.get(&k).await.map_err(store_fail)?.filter(|_| sees(tok, env)) else { continue };
        let Ok(rec) = nested::from_str::<EnvRecord>(&o.body) else { continue };
        let has = match &rec.ns {
            None => false,
            Some(ns) if later.contains(ns) => true,
            Some(ns) => {
                let ns = cb.get_ns(ns).await.unwrap_or_default();
                !wrote.is_empty() && wrote.iter().all(|n| ns.get(*n) == after.get(*n))
            }
        };
        out.push(json!({ "env": env, "ns": rec.ns, "has": has }));
    }
    Ok(out)
}

/// Every version a record names: what it serves, its rollback window and what rollbacks left.
fn versions(rec: &EnvRecord) -> impl Iterator<Item = &String> {
    rec.ns.iter().chain(&rec.history).chain(&rec.rolled_back)
}

/// The change that made a version's code: its newest patch.
struct Made {
    time: String,
    /// How many patches were read before it: of two made at the same time, the one read first is newer.
    read: usize,
    author: String,
    intent: String,
}

/// The change that made each version in `wanted`. One no patch within reach made is left out.
async fn made_by(cb: &Codebase, mut wanted: HashSet<String>) -> HashMap<String, Made> {
    let mut made = HashMap::new();
    let mut read = 0;
    let mut branches = cb.branches().await.unwrap_or_default();
    branches.sort_by_key(|b| b != "main");
    for b in branches {
        let mut at = cb.get_branch(&b).await.ok().flatten().and_then(|(ptr, _)| ptr.head);
        while let Some(h) = at
            && !wanted.is_empty()
            && read < MAX_ORDER_PATCHES
        {
            let Ok(p) = cb.get_patch(&h).await else { break };
            if wanted.remove(&p.result) {
                made.insert(p.result, Made { time: p.time, read, author: p.author, intent: p.intent });
            }
            read += 1;
            at = p.parent;
        }
    }
    made
}

/// A record's versions, newest code first. The record's own lists follow the order versions were
/// left in, which changes with every rollback; this doesn't. Versions with no known change come last.
fn in_order(rec: &EnvRecord, made: &HashMap<String, Made>) -> Vec<Value> {
    let at = |h: &str| made.get(h).map(|m| (&m.time, Reverse(m.read)));
    let mut all: Vec<&String> = versions(rec).filter(|h| !h.is_empty()).collect();
    all.sort_by(|a, b| at(b).cmp(&at(a)).then_with(|| a.cmp(b)));
    all.dedup();
    all.into_iter().map(|h| json!({ "ns": h, "change": made.get(h).map(|m| json!({ "author": m.author, "intent": m.intent, "time": m.time })) })).collect()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The name a schedule's code has: the configured one if it still means that code, else any
/// name for it in the version (the configured one may be staged, pointing elsewhere).
fn schedule_handler(ns: &HashMap<String, String>, configured: Option<&String>, hash: &str) -> String {
    match configured {
        Some(n) if ns.get(n).is_none_or(|h| h == hash) => n.clone(),
        _ => ns.iter().filter(|(_, h)| *h == hash).map(|(n, _)| n).min().or(configured).cloned().unwrap_or_default(),
    }
}

async fn names_in(cb: &mut Codebase, ns: Option<&str>) -> HashMap<String, String> {
    match ns {
        Some(h) => cb.get_ns(h).await.map(|m| m.into_iter().collect()).unwrap_or_default(),
        None => HashMap::new(),
    }
}

/// An environment's schedules by name: the ones its servers run now, with their next planned
/// runs, and the ones configured since, which start or stop at the next promote. How past runs
/// went is in the app's own data store, which this store never sees.
async fn schedule_views(cb: &mut Codebase, rec: &EnvRecord) -> Vec<Value> {
    let live: Vec<(&String, &String)> = rec.entries.iter().filter(|(k, _)| schedule::is_schedule_key(k)).collect();
    let staged: Vec<(&String, &String)> = rec.config.routes.iter().filter(|(k, _)| schedule::is_schedule_key(k) && !rec.entries.contains_key(*k)).collect();
    if live.is_empty() && staged.is_empty() {
        return vec![];
    }
    let ns = names_in(cb, rec.ns.as_deref()).await;
    let _ = cb.preload(live.iter().map(|(_, h)| h.as_str())).await;
    let now = now_ms();
    let mut out: Vec<(&str, Value)> = vec![];
    for (k, h) in live {
        let Some((name, when)) = schedule::split_key(k) else { continue };
        let configured = rec.config.routes.get(k);
        let next: Vec<String> = match (configured, schedule::parse(when)) {
            (Some(_), Ok(s)) => s.upcoming(now, NEXT_RUNS).into_iter().map(iso).collect(),
            // About to stop: the next run only, as a promote may come before the others.
            (None, Ok(s)) => s.upcoming(now, 1).into_iter().map(iso).collect(),
            _ => vec![],
        };
        out.push((
            name,
            json!({
                "name": name, "when": when, "handler": schedule_handler(&ns, configured, h), "hash": h, "effects": effects(cb, h),
                "state": if configured.is_some() { "live" } else { "stops" }, "next": next,
            }),
        ));
    }
    for (k, def) in staged {
        let Some((name, when)) = schedule::split_key(k) else { continue };
        out.push((name, json!({ "name": name, "when": when, "handler": def, "hash": null, "effects": [], "state": "starts", "next": [] })));
    }
    // By name; the one running now before the one that replaces it.
    out.sort_by(|a, b| a.0.cmp(b.0));
    out.into_iter().map(|(_, v)| v).collect()
}

// ---------- promotion requests ----------

/// What a request changes in a namespace's names, and in the routes served.
async fn def_changes(cb: &mut Codebase, from: Option<&str>, to: Option<&str>) -> Value {
    let a = match from {
        Some(f) => cb.get_ns(f).await.unwrap_or_default(),
        None => Default::default(),
    };
    let b = match to {
        Some(t) => cb.get_ns(t).await.unwrap_or_default(),
        None => return json!({ "added": [], "changed": [], "removed": [] }),
    };
    let mut names: Vec<&String> = a.keys().chain(b.keys()).collect::<HashSet<_>>().into_iter().collect();
    names.sort();
    let (mut added, mut changed, mut removed) = (vec![], vec![], vec![]);
    for n in names {
        match (a.get(n), b.get(n)) {
            (x, y) if x == y => {}
            (None, _) => added.push(n.clone()),
            (_, None) => removed.push(n.clone()),
            _ => changed.push(n.clone()),
        }
    }
    json!({ "added": added, "changed": changed, "removed": removed })
}

fn route_changes(before: &IndexMapRef, after: &IndexMapRef) -> Value {
    let added: Vec<&String> = after.keys().filter(|k| is_route(k) && !before.contains_key(*k)).collect();
    let removed: Vec<&String> = before.keys().filter(|k| is_route(k) && !after.contains_key(*k)).collect();
    let changed: Vec<&String> = after.iter().filter(|(k, h)| is_route(k) && before.get(*k).is_some_and(|b| b != *h)).map(|(k, _)| k).collect();
    json!({ "added": added, "removed": removed, "changed": changed })
}

/// What a request does to an environment's schedules, by name. A new time is a new key in the
/// entries, so a name in both, with another time or other code, is one change and not two.
async fn schedule_changes(cb: &mut Codebase, cur: &EnvRecord, r: &PendingRequest) -> Vec<Value> {
    // name -> (when, hash, configured handler)
    type Of<'a> = std::collections::BTreeMap<&'a str, (&'a str, &'a String, Option<&'a String>)>;
    fn of<'a>(entries: &'a IndexMapRef, routes: &'a IndexMapRef) -> Of<'a> {
        entries.iter().filter_map(|(k, h)| schedule::split_key(k).map(|(n, w)| (n, (w, h, routes.get(k))))).collect()
    }
    let before = of(&cur.entries, &cur.config.routes);
    let after = of(&r.entries, &r.config.routes);
    let same = |n: &str| matches!((before.get(n), after.get(n)), (Some(a), Some(b)) if a.0 == b.0 && a.1 == b.1);
    let mut names: Vec<&str> = before.keys().chain(after.keys()).copied().filter(|n| !same(n)).collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        return vec![];
    }
    let old_ns = names_in(cb, cur.ns.as_deref()).await;
    let new_ns = names_in(cb, r.ns.as_deref()).await;
    let _ = cb.preload(names.iter().filter_map(|n| after.get(n).or(before.get(n))).map(|(_, h, _)| h.as_str())).await;
    let mut out = vec![];
    for n in names {
        let (b, a) = (before.get(n), after.get(n));
        let Some((_, hash, configured)) = a.or(b) else { continue };
        out.push(json!({
            "name": n,
            "change": match (b, a) { (None, _) => "added", (_, None) => "removed", _ => "changed" },
            "was": b.map(|x| x.0),
            "when": a.map(|x| x.0),
            "handler": schedule_handler(if a.is_some() { &new_ns } else { &old_ns }, *configured, hash),
            "hash": hash,
            "effects": effects(cb, hash),
        }));
    }
    out
}

/// The approvals given for a request: who, whether they still match it, and until when they count.
async fn approvals(store: &GuardedStore, r: &PendingRequest) -> R<Vec<Value>> {
    let mut out = vec![];
    let keys = store.list(&format!("approvals/{}/{}/", r.env, r.id)).await.map_err(store_fail)?;
    for k in keys.into_iter().take(MAX_APPROVALS) {
        let Some(a) = get_json::<Approval>(store, &k).await? else { continue };
        let fresh = a.field("evidence") == Some(r.evidence.as_str()) && a.field("prev") == Some(r.prev.as_str());
        out.push(json!({ "principal": a.principal, "fresh": fresh, "expires": a.field("expires") }));
    }
    Ok(out)
}

fn approved_by(list: &[Value]) -> Vec<String> {
    let mut v: Vec<String> = list.iter().filter(|a| a["fresh"] == json!(true)).filter_map(|a| a["principal"].as_str().map(str::to_string)).collect();
    v.sort();
    v.dedup();
    v
}

/// The request as the list shows it: no entries or config (the review has those).
fn summary(r: &PendingRequest) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in [
        ("id", json!(r.id)),
        ("env", json!(r.env)),
        ("kind", json!(r.kind)),
        ("from", json!(r.from)),
        ("ns", json!(r.ns)),
        ("initiator", json!(r.initiator)),
        ("responsible", json!(r.responsible)),
        ("created", json!(r.created)),
        ("needs", serde_json::to_value(&r.needs).unwrap_or(Value::Null)),
    ] {
        m.insert(k.into(), v);
    }
    m
}

/// How a closed request ended: "done" when its environment has had what it asked for since.
fn outcome(cur: &EnvRecord, r: &PendingRequest, rejected: bool) -> &'static str {
    if rejected {
        return "rejected";
    }
    let served = |ns: &String| cur.ns.as_ref() == Some(ns) || cur.history.contains(ns) || cur.rolled_back.contains(ns);
    let done = match r.kind.as_str() {
        // Its version was served already: only the configuration tells.
        "configure" => serde_json::to_value(&cur.config).ok() == serde_json::to_value(&r.config).ok(),
        _ => r.ns.as_ref().is_some_and(served),
    };
    if done { "done" } else { "closed" }
}

/// Pending objects read at most, when listing closed requests (they are never deleted).
const MAX_CLOSED_SCAN: usize = 1000;

async fn requests(store: &Arc<GuardedStore>, tok: &TokenRecord, only: Option<&str>, closed: bool) -> R<Value> {
    let prefix = match only {
        Some(e) => format!("pending/{e}/"),
        None => "pending/".into(),
    };
    let mut cb = codebase(store);
    let said = comments::overview(store.as_ref(), true).await?;
    let on = |r: &PendingRequest| said.get(&format!("{}/{}", r.env, r.id)).cloned().unwrap_or_default();
    let mut current: HashMap<String, Option<EnvRecord>> = HashMap::new();
    let mut out = vec![];
    let mut found: Vec<(PendingRequest, EnvRecord)> = vec![];
    for k in store.list(&prefix).await.map_err(store_fail)?.into_iter().take(if closed { MAX_CLOSED_SCAN } else { usize::MAX }) {
        if !closed && found.len() >= MAX_REQUESTS {
            break;
        }
        let Some(env) = k.split('/').nth(1).map(str::to_string) else { continue };
        if !sees(tok, &env) {
            continue;
        }
        let Some(r) = get_json::<PendingRequest>(store, &k).await? else { continue };
        if r.env != env {
            continue;
        }
        if !current.contains_key(&env) {
            current.insert(env.clone(), get_json::<EnvRecord>(store, &format!("refs/env/{env}")).await?);
        }
        // A request made for an older record can never be used: it is closed, as a rejected one is.
        let Some(cur) = current.get(&env).and_then(|c| c.as_ref()) else { continue };
        if (record_hash(cur) == r.prev && on(&r).1.is_none()) == closed {
            continue;
        }
        found.push((r, cur.clone()));
    }
    // Newest first; closed lists keep the newest MAX_REQUESTS.
    found.sort_by(|a, b| b.0.created.cmp(&a.0.created));
    found.truncate(MAX_REQUESTS);
    let mut history = History::default();
    for (r, cur) in found {
        let routes = route_changes(&cur.entries, &r.entries);
        let defs = def_changes(&mut cb, r.from.as_deref(), r.ns.as_deref()).await;
        let schedules = schedule_changes(&mut cb, &cur, &r).await;
        let brings = match (&r.kind[..], &r.ns) {
            ("promote", Some(ns)) => history.said(&cb, r.from.as_deref(), ns).await,
            _ => vec![],
        };
        let given = approvals(store, &r).await?;
        let mut m = summary(&r);
        m.insert("title".into(), json!(brings.first().map(|i| &i["intent"])));
        m.insert("changes".into(), json!(brings.len()));
        m.insert("defs".into(), defs);
        m.insert("routes".into(), routes);
        m.insert("schedules".into(), json!(schedules));
        m.insert("approvedBy".into(), json!(approved_by(&given)));
        m.insert("approvals".into(), json!(given));
        let (comments, rejected) = on(&r);
        if closed {
            m.insert("outcome".into(), json!(outcome(&cur, &r, rejected.is_some())));
        }
        m.insert("comments".into(), json!(comments));
        m.insert("rejected".into(), json!(rejected.map(|c| Comment { text: comments::gist(&c.text), ..c })));
        out.push(Value::Object(m));
    }
    Ok(json!({ "requests": out }))
}

async fn review(store: &Arc<GuardedStore>, envs: &tokio::sync::Mutex<Environments>, tok: &TokenRecord, env: &str, id: &str) -> R<Value> {
    if !sees(tok, env) {
        return Err(err("guard", format!("token {} is not for {env}", tok.principal)));
    }
    let Some(r) = get_json::<PendingRequest>(store, &format!("pending/{env}/{id}")).await? else {
        return Err(err("missing", format!("no request {id} for {env}")));
    };
    if r.env != env || request_id_of(&r.env, &r.prev, r.ns.as_deref(), &r.entries, &r.config) != id {
        return Err(err("auth", format!("request {id} does not match its own contents; refusing to show it")));
    }
    let cur = get_json::<EnvRecord>(store, &format!("refs/env/{env}")).await?;
    let same = cur.as_ref().is_some_and(|c| record_hash(c) == r.prev);
    let mut cb = codebase(store);
    let routes = cur.as_ref().map(|c| route_changes(&c.entries, &r.entries)).unwrap_or(Value::Null);
    let defs = def_changes(&mut cb, r.from.as_deref(), r.ns.as_deref()).await;
    let schedules = match &cur {
        Some(c) => schedule_changes(&mut cb, c, &r).await,
        None => vec![],
    };
    let intents = match (&r.kind[..], &r.ns) {
        ("promote", Some(ns)) => History::default().said(&cb, r.from.as_deref(), ns).await,
        _ => vec![],
    };
    // The evidence, rebuilt as an approver sees it, but with cached test results: a page view
    // must not rerun every test. The approval page reruns them before anyone signs.
    let (evidence, evidence_error) = match cur.as_ref().filter(|_| same) {
        Some(c) => match envs.lock().await.evidence_of(c, &r, false).await {
            Ok(e) => (Some(e), None),
            Err(e) => (None, Some(e.message())),
        },
        None => (None, None),
    };
    let matches = evidence.as_ref().map(|e| evidence_core_hash(e) == r.evidence);
    let names = match &r.ns {
        Some(ns) => cb.get_ns(ns).await.unwrap_or_default(),
        None => Default::default(),
    };
    let talk = talk(comments::read(store.as_ref(), &About::promotion(env, id)).await?, &names);
    let rejected = !talk["rejected"].is_null();
    let open = same && !rejected;
    let outcome = cur.as_ref().filter(|_| !open).map(|c| outcome(c, &r, rejected));
    let given = approvals(store, &r).await?;
    let mut req = serde_json::to_value(&r).map_err(|e| err("internal", e.to_string()))?;
    if let Value::Object(m) = &mut req {
        m.remove("initiatorKey");
    }
    let mut v = json!({
        "request": req,
        "open": open,
        "reopens": same && rejected,
        "outcome": outcome,
        "matches": matches,
        "evidence": evidence,
        "evidenceError": evidence_error,
        "intents": intents,
        "defs": defs,
        "routes": routes,
        "schedules": schedules,
        "approvedBy": approved_by(&given),
        "approvals": given,
    });
    v.as_object_mut().expect("an answer is an object").extend(talk);
    Ok(v)
}

// ---------- the trust log ----------

async fn trust_view(store: &Arc<GuardedStore>) -> R<Value> {
    // Loading the log checks every entry's signatures against the one before.
    let t = match Trust::load(&**store, store.pinned_root().as_deref()).await {
        Ok(Some(t)) => t,
        Ok(None) => return Ok(json!({ "trust": null })),
        Err(e) => return Ok(json!({ "trust": null, "error": e.message() })),
    };
    // Who each key belongs to, revoked ones too, and where each key came in.
    let mut owner: HashMap<String, String> = HashMap::new();
    for (id, k) in &t.keys {
        owner.insert(id.clone(), k.principal.clone());
    }
    for (id, (k, _)) in &t.revoked {
        owner.insert(id.clone(), k.principal.clone());
    }
    let mut added: HashMap<String, (i64, Value)> = HashMap::new();
    let mut log = vec![];
    for (i, se) in t.log.iter().enumerate() {
        let e = &se.entry;
        let seq = e.get("seq").and_then(Value::as_i64).unwrap_or(i as i64);
        let op = e.get("op").and_then(Value::as_str).unwrap_or("").to_string();
        let time = e.get("time").cloned().unwrap_or(Value::Null);
        let mut new_keys: Vec<Value> = vec![];
        if op == "root" {
            new_keys = e.get("keys").and_then(Value::as_array).cloned().unwrap_or_default();
        } else if op == "enroll" {
            new_keys = e.get("key").cloned().into_iter().collect();
        }
        for k in &new_keys {
            if let Some(id) = k.get("keyId").and_then(Value::as_str) {
                added.entry(id.to_string()).or_insert((seq, time.clone()));
                if let Some(p) = k.get("principal").and_then(Value::as_str) {
                    owner.entry(id.to_string()).or_insert_with(|| p.to_string());
                }
            }
        }
        let mut signed: Vec<String> =
            se.sigs.iter().filter_map(|s| s.get("keyId").and_then(Value::as_str)).map(|id| owner.get(id).cloned().unwrap_or_else(|| id.to_string())).collect();
        signed.dedup();
        let key = new_keys.first().cloned().unwrap_or(Value::Null);
        log.push(json!({
            "seq": seq,
            "op": op,
            "time": time,
            "env": e.get("env"),
            // An environment's rule; a branch's has another shape (branchRule).
            "rule": if op == "env" { e.get("rule") } else { None },
            "branch": e.get("branch"),
            "branchRule": if op == "branch" { e.get("rule") } else { None },
            "principal": key.get("principal").or_else(|| e.get("principal")),
            "keyId": key.get("keyId").or_else(|| e.get("keyId")),
            "keys": new_keys.len(),
            "reason": e.get("reason"),
            "policy": e.get("policy"),
            "signedBy": signed,
        }));
    }
    let log: Vec<Value> = log.into_iter().rev().take(MAX_LOG).collect();
    let key_view = |id: &str, k: &shadow_deploy::TrustKey| {
        let (seq, time) = added.get(id).cloned().unwrap_or((0, Value::Null));
        json!({
            "keyId": id,
            "principal": k.principal,
            "kind": k.kind,
            "passkey": k.webauthn.is_some(),
            "presence": k.presence,
            "label": k.label,
            "scopes": k.scopes,
            "expires": k.expires,
            "addedSeq": seq,
            "addedAt": time,
        })
    };
    let keys: Vec<Value> = t.keys.iter().map(|(id, k)| key_view(id, k)).collect();
    let revoked: Vec<Value> = t.revoked.iter().map(|(id, (k, why))| json!({ "keyId": id, "principal": k.principal, "reason": why })).collect();
    let rules: Vec<Value> = t.envs.iter().map(|(e, r)| json!({ "env": e, "rule": r })).collect();
    let branches: Vec<Value> = t.branches.iter().map(|(b, r)| json!({ "branch": b, "rule": r })).collect();
    let pending = pending_trust(store, &t).await?;
    Ok(json!({
        "trust": {
            "root": t.root,
            "seq": t.seq,
            "policy": t.policy,
            "hubKey": t.hub_key,
            "envs": rules,
            "branches": branches,
            "keys": keys,
            "revoked": revoked,
            "log": log,
            "pending": pending,
        }
    }))
}

/// Trust changes waiting for people's signatures (`pendingtrust/<id>`) that would land next:
/// what each changes, in words, who proposed it and who approved it so far. Older ones (made
/// for an earlier head of the log) can never land, so they aren't shown.
async fn pending_trust(store: &Arc<GuardedStore>, t: &Trust) -> R<Vec<Value>> {
    let mut out = vec![];
    let keys = store.list("pendingtrust/").await.map_err(store_fail)?;
    for k in keys.iter().take(MAX_REQUESTS) {
        let Some(se) = get_json::<shadow_deploy::SignedEntry>(store, k).await.ok().flatten() else { continue };
        let e = &se.entry;
        let prev = e.get("prev").and_then(Value::as_str).unwrap_or_default();
        let follows = e.get("seq").and_then(Value::as_i64) == Some(t.seq + 1) && t.log.last().is_some_and(|l| shadow_core::hash::hashes_to(prev, &l.entry));
        if !follows {
            continue;
        }
        let lines = t.describe_change(e);
        let (signed_by, _) = t.humans_who_signed(e, shadow_deploy::NS_TRUST, &se.sigs, None);
        let id = &k["pendingtrust/".len()..];
        let mut v = json!({
            "id": id,
            "seq": e.get("seq"),
            "op": e.get("op"),
            "by": e.get("by"),
            "time": e.get("time"),
            "summary": lines.first(),
            "lines": lines.get(1..).unwrap_or_default(),
            "signedBy": signed_by,
            "needs": t.policy.threshold,
            "entry": e,
            "entryText": serde_json::to_string_pretty(e).unwrap_or_default(),
        });
        v.as_object_mut().expect("a change is an object").extend(talk(comments::read(store.as_ref(), &About::Trust(id.into())).await?, &Default::default()));
        out.push(v);
    }
    Ok(out)
}
