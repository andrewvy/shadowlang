//! Views of a project's environments, promotion requests and trust log, for the Hub's web pages
//! (`GET /v1/deploy/*`). Everything here is built from objects the store already keeps
//! (`refs/env/*`, `evidence/*`, `pending/*`, `approvals/*`, `comments/*`, `trust/*`, patches),
//! and the servers from what they say (servers.rs);
//! nothing is written, except that a review of an open promote request rebuilds its evidence
//! with cached test results, as the store's approval page does with fresh ones. What people say
//! about a promotion or a trust change, and a rule someone asks for, are the only things a call here
//! writes (`POST`).
//!
//! | Endpoint | Answer |
//! | --- | --- |
//! | `/v1/deploy/envs[?env=]` | `{envs: [{env, seq, ns, signer, hubSigned, strict, rule, grants, secrets: [{name, for, by, at}], secretsKey, limits, evidence, routes: [{route, handler, hash, effects}], staged: [{route, handler, state}], schedules: [{name, when, handler, hash, effects, state, next}], history: [{ns, routes, approvedBy}], rolledBack: [ns], versions: [{ns, change: {author, intent, time}}], servers: [{name, by, host, ns, seq, at, shared, newest, stays, why?}]}]}`; `versions` is every one in `ns`, `history` and `rolledBack`, newest code first, so a rollback never moves one, each with the change that made it (null when no branch within reach has it); `staged` is the routes set or taken away since the last promote, whose `state` is `"starts"` or `"stops"` as the next one does (`route` is `""` for all those of a router function, `handler`); a schedule's `state` is `"live"`, `"starts"` or `"stops"` (staged: at the next promote), `next` its next planned runs while it is live; `secrets` says where each may go and who set it, never a value, and `secretsKey` is the fingerprint of the key they are sealed to; `servers` are those that run it now, as they say themselves: `by` is the principal of the token and `name` the part of it that names one, `host` the machine, `ns` and `seq` the version and the record that each serves (null for nothing yet), `at` its address if it knows one, `shared` whether its rows are in a database that others can use too, `newest` the newest record that it has read, and `stays` why it goes on without that one: it needs an `"update"` of `shadow`, or it couldn't change its `"tables"` or open the `"secrets"`, with more about that in `why` if it has it; one whose `shadow` is from before servers said all this has only `name` and `by` |
//! | `/v1/deploy/servers?env=` | `{servers}` of one environment alone, for someone who waits for them |
//! | `/v1/deploy/line[?branch=main][&room=][&before=<id>][&env=][&branches=1][&deleted=<branch>]` | `{branch, changes: [{id, base, ns, author, intent, time, skipped}], more, envs: [{env, ns, branch, at, behind, ahead, changes}], versions, branches, deleted}`: the branch's changes, newest first, and where each environment stands on them. `at` is the change up to which it has everything, `behind` how many it lacks, `ahead` how many it has that the branch doesn't (the newest few in `changes`), `branch` the branch it is on: this one when it is not ahead. All are null for a version too far back, or on no branch. A change an environment stands on is there though it comes after the first `room` ones; `skipped` says how many were left out before it. With `before`, the ones older than that change, and only the environments that run one of them. With `env`, every version that environment ran in the same way (`versions`, newest code first). With `branches=1`, the other branches too, each `{name, ns, change, branch, at, behind, ahead, merged, docs}`, newest first: `merged` ones have nothing left for this branch, those with `docs` nothing but docs. A version that only a deleted branch has says so with `gone`. With `deleted=<branch>`, `{name, ns, by, at}` of the branch of that name that was deleted last, null when there is one now |
//! | `/v1/deploy/requests[?env=][&state=closed]` | `{requests: [{id, env, kind, from, ns, initiator, responsible, created, needs, title, changes, defs, routes, schedules, approvedBy, approvals, grants, configChange, comments, rejected, done, overtaken}]}`, open ones, `comments` being how many there are, `title` being what the newest change it brings says and `changes` how many it brings, `takesBack` `{title, changes}` the same of what the environment has now and won't have then, left out when that is nothing, `schedules` being `[{name, change, was, when, handler, hash, effects}]` with `change` `"added"`, `"changed"` (its time or its code) or `"removed"`; `grants` and `configChange`, as evidence has them, only for a change of configuration, and for an open promotion that brings grants; with `state=closed` the closed ones, newest first, each with `outcome`: `"rejected"` (`rejected` is the comment that says so), `"done"` when it was carried out (`done` is `{author, at}`, null for one from before that was noted), else `"closed"`: something else changed its environment first and ended it (`overtaken` is `{author, at, text}`, the text saying why, null for one from before that was noted). One that goes on as another request since its environment changed is in neither list |
//! | `/v1/deploy/review?env=&id=` | `{request, open, outcome, done, overtaken, renewed, renews, matches, evidence, evidenceError, intents, takesBack, defs, routes, schedules, approvedBy, approvals, comments, moreComments, rejected, reopens}`; `evidence` of an open one worked out anew, and why its tests fail, of a closed one as it was when it was asked for (null for one from before requests kept that), `intents` the changes it brings and `takesBack` the ones that the environment has now and won't have then, each `[{author, intent, time}]`, newest first, `outcome`, `done` and `overtaken` of a closed one, as in the list; `renewed` the id of the request it goes on as, since its environment changed, and `renews` on that one `{id, by, at, env, approvedBy}`: the one it was, who changed the environment and when, and who had approved it until then; `comments` as a merge request has them; `reopens`: it is rejected, and can be reopened |
//! | `/v1/deploy/ungranted?env=&ns=` | `{grants, title, changes, takesBack}`: what that version needs that the environment doesn't grant, so that a promote of it is refused unless it brings them along (`grant` of `/v1/envs/<env>/promote`); the rest as `/v1/deploy/requests` would say it of a request for it |
//! | `/v1/deploy/trust` | `{trust: null}` or `{trust: {root, seq, policy, hubKey, envs, keys, revoked, log, pending}}`; `pending` are the changes that wait, and the rejected ones that could still land, each as below |
//! | `/v1/deploy/trust/<id>` | one trust change that waits, or did: `{id, signs, seq, op, by, time, summary, lines, signedBy, needs, entry, entryText, outcome, done, overtaken, renewed, renews, comments, moreComments, rejected, reopens}`. `entry` is what people sign when they approve it now, and `signs` its id: a rule vouches for what its environment serves, so that moves on with the environment. Once it landed, `entry` is what landed. The rest is as a request has it: `renews.env` is the environment that changed first, null when another change landed first; `renews.at` is null when nobody signed it since, and `approvedBy` names those whose signatures don't count any more |
//! | `/v1/deploy/trust/closed` | `{changes}`: the trust changes that landed or can't any more, the last one asked for first, without those that go on as another one |
//! | `/v1/deploy/requests/<env>/<id>/comments`, `/v1/deploy/trust/<id>/comments` | `{comments, moreComments, rejected, done, renewed, renews, overtaken}` alone, without working out what the request does; with `?of=<id>,<id>`, `{comments}`: these whole. A promotion's say as well where the review of what it brings has the names in them: `places`, as in `/v1/compare/names` (requestview.rs) |
//! | `POST /v1/deploy/requests/<env>/<id>/<comment\|reject\|reopen>` | the comment that keeps it, from `{text}`, and for `comment` `{name, hash, line}` when it is about a definition or a line of it (the store adds what the line says) |
//! | `POST /v1/deploy/trust/<id>/<comment\|reject\|reopen>` | the same for a trust change |
//! | `POST /v1/deploy/trust/rules` | `{id}`: the trust change that waits for an approver now, from `{env, rule}` or `{branch, rule}`. `rule` is what to change of the one there is, or null for none |
//!
//! A token limited to some environments sees only theirs (the trust log is everyone's, as in
//! `/v1/list`). Lists are bounded.

use crate::guard::GuardedStore;
use crate::requestview::{between_versions, caller, may_write, names_of, one_of, placed, read_json, reading, said};
use crate::servers::Servers;
use crate::service::{Body, ProjectService, TokenRecord, json_res};
use futures::future::try_join_all;
use hyper::Response;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, NsMap, PatchObj, grant_form};
use shadow_core::ast::{Def, Type};
use shadow_core::error::ShadowError;
use shadow_core::nested;
use shadow_deploy::comments::{self, About, Comment, Said, Verdict};
use shadow_deploy::compare::History;
use shadow_deploy::env::{Environments, config_evidence, evidence, routed_of};
use shadow_deploy::limits;
use shadow_deploy::lineage::{self, Line, Moves, Stand, Step};
use shadow_deploy::propose;
use shadow_deploy::records::{Approval, Entries, EnvRecord, Evidence, PendingRequest, evidence_core_hash, evidence_core_hash_is, record_hash, request_id_of};
use shadow_deploy::renew::{as_of_now, same_change, waiting};
use shadow_deploy::requests::{Merged, Request};
use shadow_deploy::secrets;
use shadow_deploy::trust::change_id;
use shadow_deploy::util::iso;
use shadow_deploy::{NS_TRUST, SignedEntry, Trust, approved_with};
use shadow_runtime::router::ROUTER;
use shadow_runtime::schedule;
use shadow_store::{ObjectStore, PARALLEL_READS};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

type Fail = Box<ShadowError>;
type R<T> = std::result::Result<T, Fail>;

/// At most this many environments, requests, approvals per request, routes per environment and trust entries.
const MAX_ENVS: usize = 50;
const MAX_REQUESTS: usize = 100;
const MAX_APPROVALS: usize = 50;
/// How often one may have gone on as another, for those who approved it before to be named.
const MAX_RENEWED: usize = 20;
const MAX_ROUTES: usize = 500;
const MAX_LOG: usize = 200;
/// Planned runs shown for each schedule.
const NEXT_RUNS: usize = 3;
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

/// `GET /v1/deploy/*`, after the service checked the token. Its environments are only taken for a
/// review.
pub(crate) async fn handle(svc: &ProjectService, tok: &TokenRecord, p: &str, query: &HashMap<String, String>) -> R<Response<Body>> {
    let (store, envs, servers) = (&svc.guarded, &svc.envs, &svc.servers);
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
        "/v1/deploy/envs" => env_views(store, servers, tok, only.as_deref()).await?,
        "/v1/deploy/servers" => {
            let Some(env) = only else { return Err(err("usage", "servers needs ?env=<environment>")) };
            if !sees(tok, &env) {
                return Err(err("guard", format!("token {} may not see {env}", tok.principal)));
            }
            json!({ "servers": servers.of(&env) })
        }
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
        // What a version needs to be allowed in an environment, and what goes when it comes: for a
        // page that offers to promote it.
        "/v1/deploy/ungranted" => {
            let (Some(env), Some(ns)) = (only, query.get("ns").filter(|ns| id_ok(ns))) else {
                return Err(err("usage", "ungranted needs ?env=<environment>&ns=<version>"));
            };
            if !sees(tok, &env) {
                return Err(err("guard", format!("token {} may not see {env}", tok.principal)));
            }
            let grants = envs.lock().await.ungranted(&env, ns).await?;
            let from = get_json::<EnvRecord>(store, &format!("refs/env/{env}")).await?.and_then(|cur| cur.ns);
            let moves = lineage::moves(&codebase(store), &mut History::default(), from.as_deref(), ns).await.unwrap_or_default();
            let mut m = told(&moves);
            m.insert("grants".into(), json!(grants));
            Value::Object(m)
        }
        "/v1/deploy/trust" => trust_view(store).await?,
        _ if p.ends_with("/comments") => match spoken_of(tok, p)?.0 {
            about @ About::Promotion { .. } => reading(svc, async |envs| said_of_promotion(store, &mut envs.cb, &about, query).await).await?,
            about => said_of(store, &about, query, &NsMap::default()).await?,
        },
        "/v1/deploy/trust/closed" => closed_trust(store).await?,
        _ if p.strip_prefix("/v1/deploy/trust/").is_some_and(id_ok) => one_trust_change(store, &p["/v1/deploy/trust/".len()..]).await?,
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
    if p == "/v1/deploy/trust/rules" {
        return ask_for_rule(store, tok, &read_json(body)?).await;
    }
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

/// `POST /v1/deploy/trust/rules`: someone asks for another rule for an environment or a branch
/// (shadow_deploy::propose), which waits for an approver. Answers `{"id"}`.
async fn ask_for_rule(store: &Arc<GuardedStore>, tok: &TokenRecord, b: &Value) -> R<Response<Body>> {
    let env = b["env"].as_str().unwrap_or_default();
    if !may_write(tok) || !sees(tok, env) && !env.is_empty() {
        return Err(err("guard", format!("token {} may not ask for this", tok.principal)));
    }
    if !env.is_empty() && !env_ok(env) {
        return Err(err("usage", format!("{env} can't be an environment's name")));
    }
    let Some(log) = store.trust().await.map_err(store_fail)? else {
        return Err(err("missing", "nobody can approve here yet: set up who can first"));
    };
    let id = propose::ask_for_rule(store.as_ref(), &log, &caller(tok, b), b).await?;
    Ok(json_res(200, &json!({ "id": id })))
}

/// What was said about a promotion or a trust change: all of it, or the comments that `of` names,
/// whole. `names`: the code they may name.
async fn said_of(store: &GuardedStore, about: &About, query: &HashMap<String, String>, names: &NsMap) -> R<Value> {
    let mut all = comments::read(store, about).await?;
    if !query.contains_key("of") {
        return Ok(Value::Object(talk(store, about, all, names).await?));
    }
    let of = names_of(query)?;
    all.retain(|c| of.contains(&c.id.as_str()));
    lay_out(&mut all, names);
    Ok(json!({ "comments": all }))
}

/// The same with where the review of what a promotion brings has the names in it.
async fn said_of_promotion(store: &GuardedStore, cb: &mut Codebase, about: &About, query: &HashMap<String, String>) -> R<Value> {
    let [_, after] = comments::versions(cb, about).await?;
    let said = said_of(store, about, query, &after.ns).await?;
    let About::Promotion { env, id } = about else { return Ok(said) };
    let asked = get_json::<PendingRequest>(store, &format!("pending/{env}/{id}")).await?;
    let diff = match asked.and_then(|r| r.ns.filter(|to| r.from.as_ref() != Some(to)).map(|to| (r.from, to))) {
        Some((from, to)) => Some(between_versions(cb, from.as_deref(), &to).await?),
        None => None,
    };
    let change = diff.as_ref().and_then(|(_, moves)| one_of(query, moves.ids()));
    placed(cb, diff.as_ref().map(|(d, _)| d), change, said).await
}

/// All that was said about a promotion or a trust change, as its page shows it: `comments`,
/// `moreComments` and `rejected`; and what became of it: `done`, `renewed`, `renews` and
/// `overtaken`. `names`: the code they may name in it.
async fn talk(store: &GuardedStore, about: &About, mut all: Vec<Comment>, names: &NsMap) -> R<Map<String, Value>> {
    let mut m = Map::new();
    m.insert("moreComments".into(), json!(comments::before(&all)));
    m.insert("rejected".into(), json!(comments::last_word(&all)));
    m.insert("done".into(), json!(comments::done(&all)));
    m.insert("renewed".into(), json!(comments::renewed(&all)));
    m.insert("renews".into(), went_on_from(store, about, &all).await?);
    m.insert("overtaken".into(), json!(comments::overtaken(&all)));
    all.retain(|c| !c.verdict.is_some_and(Verdict::is_note));
    lay_out(&mut all, names);
    comments::shorten(&mut all);
    m.insert("comments".into(), json!(all));
    Ok(m)
}

/// What it was before something else came first: who came first and when, with a change to which
/// environment, or to the trust log (null), and who had approved it until then.
async fn went_on_from(store: &GuardedStore, about: &About, said: &[Comment]) -> R<Value> {
    let Some(note) = comments::renews(said) else { return Ok(Value::Null) };
    let mut approved: Vec<String> = vec![];
    let mut next = Some(note.text.clone());
    for _ in 0..MAX_RENEWED {
        let Some(id) = next else { break };
        let was = about.another(&id);
        approved.extend(who_approved(store, &was).await?);
        next = comments::renews(&comments::read(store, &was).await?).map(|c| c.text.clone());
    }
    approved.sort();
    approved.dedup();
    let env = match about {
        About::Promotion { env, .. } => Some(env.clone()),
        // Both follow the same entry of the log, so it was the environment that changed.
        About::Trust(id) => {
            let entry = async |id: &str| R::Ok(get_json::<SignedEntry>(store, &format!("pendingtrust/{id}")).await?.map(|se| se.entry));
            let (now, was) = (entry(id).await?, entry(&note.text).await?);
            now.zip(was).filter(|(now, was)| now["prev"] == was["prev"]).and_then(|(now, _)| now["env"].as_str().map(str::to_string))
        }
        About::Request(_) => None,
    };
    Ok(json!({ "id": note.text, "by": note.author, "at": note.at, "env": env, "approvedBy": approved }))
}

/// Who approved a promotion or a trust change as it was then.
async fn who_approved(store: &GuardedStore, about: &About) -> R<Vec<String>> {
    Ok(match about {
        About::Promotion { env, id } => match get_json::<PendingRequest>(store, &format!("pending/{env}/{id}")).await? {
            Some(r) => approved_by(&approvals(store, &r).await?),
            None => vec![],
        },
        About::Trust(id) => match (get_json::<SignedEntry>(store, &format!("pendingtrust/{id}")).await?, store.trust().await.map_err(store_fail)?) {
            (Some(se), Some(t)) => t.humans_who_signed(&se.entry, NS_TRUST, &se.sigs, None).0,
            _ => vec![],
        },
        About::Request(_) => vec![],
    })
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

/// What is under each of these keys, read several at a time.
async fn get_all<T: DeserializeOwned>(store: &GuardedStore, keys: &[String]) -> R<Vec<Option<T>>> {
    let read = store.get_bodies(keys).await.into_iter();
    read.map(|b| Ok(b.map_err(store_fail)?.and_then(|b| nested::from_str(&b).ok()))).collect()
}

/// An entry key that is a route people call (not ROUTER, SCHEDULE .. or other bookkeeping).
fn is_route(k: &str) -> bool {
    k == "FALLBACK" || ["GET ", "POST ", "PUT ", "PATCH ", "DELETE ", "ANY ", "HEAD ", "OPTIONS "].iter().any(|m| k.starts_with(m))
}

fn route_count(e: &Entries) -> usize {
    e.keys().filter(|k| is_route(k)).count()
}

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

fn approvers(a: Option<&Vec<Approval>>) -> Vec<String> {
    let mut v: Vec<String> = a.map(|l| l.iter().map(|x| x.principal.clone()).collect()).unwrap_or_default();
    v.dedup();
    v
}

// ---------- environments ----------

/// The environments a token sees, with their records.
async fn env_records(store: &Arc<GuardedStore>, tok: &TokenRecord, only: Option<&str>) -> R<Vec<(String, EnvRecord)>> {
    let mut keys = store.list("refs/env/").await.map_err(store_fail)?;
    let name = |k: &str| k["refs/env/".len()..].to_string();
    keys.retain(|k| sees(tok, &name(k)) && only.is_none_or(|o| o == name(k)));
    keys.truncate(MAX_ENVS);
    let recs = get_all(store, &keys).await?;
    Ok(keys.iter().zip(recs).filter_map(|(k, rec)| Some((name(k), rec?))).collect())
}

async fn env_views(store: &Arc<GuardedStore>, servers: &Servers, tok: &TokenRecord, only: Option<&str>) -> R<Value> {
    let recs = env_records(store, tok, only).await?;
    let trust = Trust::load(&**store, store.pinned_root().as_deref()).await.ok().flatten();
    let mut cb = codebase(store);
    let mut out = vec![];
    let made = History::default().made(&cb, recs.iter().flat_map(|(_, r)| versions(r)).cloned()).await;
    for (env, rec) in recs {
        // Handler names: a --route table names them, and a router the others.
        let mut handlers: HashMap<String, String> = rec.config.routes.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
        for r in routed_of(&mut cb, &rec).await.unwrap_or_default() {
            handlers.insert(r.route, r.handler);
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
        let secrets: Vec<Value> =
            secrets::refs_of(&rec).iter().map(|(name, s)| json!({ "name": name, "for": s.allowed, "by": s.by, "at": iso(s.at) })).collect();
        out.push(json!({
            "env": env,
            "seq": rec.seq,
            "ns": rec.ns,
            "signer": rec.signer,
            "hubSigned": rec.hub.is_some(),
            "strict": rule.is_some(),
            "rule": rule,
            "grants": rec.config.grants,
            "secrets": secrets,
            "secretsKey": secrets::env_public_key(&rec).map(|k| secrets::key_fingerprint(&k)),
            "limits": rec.config.extra.get(limits::KEY),
            "evidence": rec.evidence,
            "approvedBy": approvers(rec.approvals.as_ref()),
            "routes": routes,
            "staged": staged_routes(&rec),
            "schedules": schedules,
            "history": history,
            "rolledBack": rec.rolled_back.iter().rev().collect::<Vec<_>>(),
            "versions": in_order(&rec, &made),
            "servers": servers.of(&env),
        }));
    }
    Ok(json!({ "envs": out }))
}

fn change_view((id, p): &Step) -> Value {
    json!({ "id": id, "base": p.base, "ns": p.result, "author": p.author, "intent": p.intent, "time": p.time })
}

/// A change where only what it says matters.
fn said_by(p: &PatchObj) -> Value {
    json!({ "author": p.author, "intent": p.intent, "time": p.time })
}

/// Where something stands beside a branch's changes: on which branch, up to which change it has
/// everything, how many it lacks and how many it has of its own.
fn stand_view(line: &Line, s: &Stand) -> Map<String, Value> {
    let v = json!({ "branch": s.branch, "at": s.at.map(|i| &line.steps[i].0), "behind": s.behind(), "ahead": s.ahead.as_ref().map(Vec::len) });
    let Value::Object(mut m) = v else { unreachable!("an object") };
    if s.gone {
        m.insert("gone".into(), json!(true));
    }
    m
}

/// A branch's changes, and where the environments stand on them (the table above has the parts).
async fn line_view(store: &Arc<GuardedStore>, tok: &TokenRecord, query: &HashMap<String, String>) -> R<Value> {
    let asked = |k: &str| query.get(k).filter(|v| !v.is_empty());
    let name = asked("branch").map_or("main", String::as_str);
    let room = asked("room").and_then(|r| r.parse().ok()).unwrap_or(LINE_ROOM).clamp(1, MAX_LINE_ROOM);
    let envs = env_records(store, tok, None).await?;
    let s: Arc<dyn ObjectStore> = store.clone();
    let mut cb = Codebase::new(s);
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
    let (shown, more) = line.shown(&stands, room);
    let changes: Vec<Value> = shown
        .into_iter()
        .map(|(skipped, step)| {
            let mut v = change_view(step);
            v["skipped"] = json!(skipped);
            v
        })
        .collect();
    let mut out = json!({ "branch": name, "changes": changes, "more": more, "envs": on });
    if let Some(rec) = one {
        let made = past.made(&cb, versions(rec).cloned()).await;
        out["versions"] = in_order(rec, &made).iter().map(|v| Value::Object(stand(&v["ns"]))).collect();
    }
    if asked("branches").is_some() {
        out["branches"] = other_branches(&mut cb, &mut past, &mut line).await?;
    }
    if let Some(name) = asked("deleted") {
        let gone = if cb.get_branch(name).await?.is_some() { None } else { cb.gone(name).await? };
        out["deleted"] = json!(gone.map(|g| json!({ "name": g.branch, "ns": g.ptr.ns, "by": g.by, "at": g.at })));
    }
    Ok(out)
}

/// The branches besides the one shown, the one that changed last first, with where each stands.
async fn other_branches(cb: &mut Codebase, past: &mut History, line: &mut Line) -> R<Value> {
    let others = lineage::beside(cb, past, line, MAX_BRANCHES).await?;
    let rows = others.iter().map(|b| {
        let mut v = stand_view(line, &b.stand);
        v.insert("name".into(), json!(b.name));
        v.insert("ns".into(), json!(b.ns));
        v.insert("change".into(), json!(b.newest.as_deref().map(said_by)));
        v.insert("merged".into(), json!(b.left.is_merged()));
        v.insert("docs".into(), json!(!b.left.docs.is_empty()));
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
    if m.docs.is_some() && m.base == m.result {
        // No environment serves docs.
        return Ok(vec![]);
    }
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
    rec.ns.iter().chain(&rec.history).chain(&rec.rolled_back).filter(|ns| !ns.is_empty())
}

/// The newest change that made each version's code (`History::made`).
type Made = HashMap<String, (usize, Step)>;

/// A record's versions, newest code first. The record's own lists follow the order versions were
/// left in, which changes with every rollback; this doesn't. Versions with no known change come last.
fn in_order(rec: &EnvRecord, made: &Made) -> Vec<Value> {
    // Of two made at the same time, the one that was looked at first is newer.
    let at = |h: &str| made.get(h).map(|(i, (_, p))| (&p.time, Reverse(*i)));
    let mut all: Vec<&String> = versions(rec).collect();
    all.sort_by(|a, b| at(b).cmp(&at(a)).then_with(|| a.cmp(b)));
    all.dedup();
    all.into_iter().map(|h| json!({ "ns": h, "change": made.get(h).map(|(_, (_, p))| said_by(p)) })).collect()
}

/// What the newest change that comes says, how many come, and the same for the ones that go.
fn told(moves: &Moves) -> Map<String, Value> {
    let newest = |some: &[Step]| some.first().map(|(_, p)| p.intent.clone());
    let mut m = Map::from_iter([("title".into(), json!(newest(&moves.brings))), ("changes".into(), json!(moves.brings.len()))]);
    if !moves.takes_back.is_empty() {
        m.insert("takesBack".into(), json!({ "title": newest(&moves.takes_back), "changes": moves.takes_back.len() }));
    }
    m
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

/// The routes set since the last promote, which start at the next one, and those taken away since,
/// which stop then. A router's aren't known by name before.
fn staged_routes(rec: &EnvRecord) -> Vec<Value> {
    let (set, runs) = (&rec.config.routes, &rec.entries);
    let router = set.get(ROUTER);
    let starts = router.filter(|_| !runs.contains_key(ROUTER)).map(|f| ("", f.as_str(), "starts")).into_iter();
    let starts = starts.chain(set.iter().filter(|(k, _)| is_route(k) && !runs.contains_key(*k)).map(|(k, f)| (k.as_str(), f.as_str(), "starts")));
    let stops = runs.keys().filter(|k| router.is_none() && is_route(k) && !set.contains_key(*k)).map(|k| (k.as_str(), "", "stops"));
    starts.chain(stops).take(MAX_ROUTES).map(|(route, handler, state)| json!({ "route": route, "handler": handler, "state": state })).collect()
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

fn route_changes(before: &Entries, after: &Entries) -> Value {
    let added: Vec<&String> = after.keys().filter(|k| is_route(k) && !before.contains_key(*k)).collect();
    let removed: Vec<&String> = before.keys().filter(|k| is_route(k) && !after.contains_key(*k)).collect();
    let changed: Vec<&String> = after.iter().filter(|(k, h)| is_route(k) && before.get(*k).is_some_and(|b| b != *h)).map(|(k, _)| k).collect();
    json!({ "added": added, "removed": removed, "changed": changed })
}

/// What a request does to an environment's schedules, by name. A new time is a new key in the
/// entries, so a name in both, with another time or other code, is one change and not two.
async fn schedule_changes(cb: &mut Codebase, was: &Entries, configured: &Entries, r: &PendingRequest) -> Vec<Value> {
    // name -> (when, hash, configured handler)
    type Of<'a> = std::collections::BTreeMap<&'a str, (&'a str, &'a String, Option<&'a String>)>;
    fn of<'a>(entries: &'a Entries, routes: &'a Entries) -> Of<'a> {
        entries.iter().filter_map(|(k, h)| schedule::split_key(k).map(|(n, w)| (n, (w, h, routes.get(k))))).collect()
    }
    let before = of(was, configured);
    let after = of(&r.entries, &r.config.routes);
    let same = |n: &str| matches!((before.get(n), after.get(n)), (Some(a), Some(b)) if a.0 == b.0 && a.1 == b.1);
    let mut names: Vec<&str> = before.keys().chain(after.keys()).copied().filter(|n| !same(n)).collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        return vec![];
    }
    let old_ns = names_in(cb, r.from.as_deref()).await;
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

/// What a closed request would have done, or did, as those who approved it saw it. One made
/// before requests kept that has it only while it is the last thing its environment was given.
async fn kept(store: &GuardedStore, cur: &EnvRecord, r: &PendingRequest) -> Option<Evidence> {
    let h = r.kept.as_ref().or(cur.evidence.as_ref())?;
    let e = evidence(store, h).await.ok()??;
    evidence_core_hash_is(&r.evidence, &e).then_some(e)
}

/// The entry points that ran when it was asked for, and the names configured for them then, as far
/// as anything still says so.
fn before<'a>(cur: &'a EnvRecord, r: &'a PendingRequest) -> (Option<Entries>, &'a Entries) {
    if record_hash(cur) == r.prev { (Some(cur.entries.clone()), &cur.config.routes) } else { (r.entries_before(), &r.config.routes) }
}

/// How a closed request ended: "done" when it was carried out. One made before that was noted
/// (`Verdict::Done`), and before requests kept their evidence, counts as done while its environment
/// shows it.
fn outcome(cur: &EnvRecord, r: &PendingRequest, rejected: bool, done: bool) -> &'static str {
    if rejected {
        return "rejected";
    }
    let served = |ns: &String| cur.ns.as_ref() == Some(ns) || cur.history.contains(ns) || cur.rolled_back.contains(ns);
    let shows = || match r.kind.as_str() {
        // Its version was served already: only the configuration tells.
        "configure" => serde_json::to_value(&cur.config).ok() == serde_json::to_value(&r.config).ok(),
        _ => r.ns.as_ref().is_some_and(served),
    };
    if done || (r.kept.is_none() && shows()) { "done" } else { "closed" }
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
    let env_of = |k: &String| k.split('/').nth(1).unwrap_or_default().to_string();
    let mut keys = store.list(&prefix).await.map_err(store_fail)?;
    keys.retain(|k| sees(tok, &env_of(k)));
    if closed {
        keys.truncate(MAX_CLOSED_SCAN);
    }
    let envs: Vec<String> = keys.iter().map(env_of).collect::<HashSet<_>>().into_iter().collect();
    let recs = get_all::<EnvRecord>(store, &envs.iter().map(|e| format!("refs/env/{e}")).collect::<Vec<_>>()).await?;
    let current: HashMap<String, EnvRecord> = envs.into_iter().zip(recs).filter_map(|(e, rec)| Some((e, rec?))).collect();
    let mut found: Vec<(PendingRequest, &EnvRecord)> = vec![];
    for some in keys.chunks(PARALLEL_READS) {
        for (k, r) in some.iter().zip(get_all::<PendingRequest>(store, some).await?) {
            let Some(r) = r.filter(|r| r.env == env_of(k)) else { continue };
            // A request made for an older record can never be used: it is closed, as a rejected one is.
            let Some(cur) = current.get(&r.env) else { continue };
            let said = on(&r);
            // One that goes on as another isn't in either list: that one is.
            if said.renewed.is_none() && (record_hash(cur) == r.prev && said.rejected.is_none()) != closed {
                found.push((r, cur));
            }
        }
        if !closed && found.len() >= MAX_REQUESTS {
            break;
        }
    }
    // Newest first; closed lists keep the newest MAX_REQUESTS.
    found.sort_by(|a, b| b.0.created.cmp(&a.0.created));
    found.truncate(MAX_REQUESTS);
    // Who approved each, and for a change of configuration what it does: it has no code to be named
    // after. What a promotion that waits grants besides says itself.
    let mut read = vec![];
    for some in found.chunks(PARALLEL_READS) {
        let each = some.iter().map(|(r, cur)| async {
            let config = match r.kind.as_str() {
                "configure" if closed => kept(store, cur, r).await,
                "configure" => Some(config_evidence(cur, &r.config)),
                "promote" if !closed && r.config.grants != cur.config.grants => Some(config_evidence(cur, &r.config)),
                _ => None,
            };
            R::Ok((approvals(store, r).await?, config))
        });
        read.extend(try_join_all(each).await?);
    }
    let mut out = vec![];
    let mut history = History::default();
    for ((r, cur), (given, config)) in found.into_iter().zip(read) {
        let (was, configured) = before(cur, &r);
        let routes = route_changes(was.as_ref().unwrap_or(&r.entries), &r.entries);
        let defs = def_changes(&mut cb, r.from.as_deref(), r.ns.as_deref()).await;
        let schedules = match &was {
            Some(was) => schedule_changes(&mut cb, was, configured, &r).await,
            None => vec![],
        };
        let mut m = summary(&r);
        m.append(&mut told(&Moves::of(&cb, &mut history, &r).await));
        m.insert("defs".into(), defs);
        m.insert("routes".into(), routes);
        m.insert("schedules".into(), json!(schedules));
        m.insert("approvedBy".into(), json!(approved_by(&given)));
        m.insert("approvals".into(), json!(given));
        if let Some(e) = config {
            m.insert("grants".into(), json!(e.grants));
            m.insert("configChange".into(), json!(e.config_change));
        }
        let Said { comments, rejected, done, overtaken, .. } = on(&r);
        if closed {
            m.insert("outcome".into(), json!(outcome(cur, &r, rejected.is_some(), done.is_some())));
        }
        m.insert("comments".into(), json!(comments));
        m.insert("rejected".into(), json!(rejected.map(|c| Comment { text: comments::gist(&c.text), ..c })));
        m.insert("done".into(), json!(done));
        m.insert("overtaken".into(), json!(overtaken));
        out.push(Value::Object(m));
    }
    Ok(json!({ "requests": out }))
}

async fn review(store: &Arc<GuardedStore>, envs: &tokio::sync::Mutex<Environments>, tok: &TokenRecord, env: &str, id: &str) -> R<Value> {
    if !sees(tok, env) {
        return Err(err("guard", format!("token {} is not for {env}", tok.principal)));
    }
    let Some(mut r) = get_json::<PendingRequest>(store, &format!("pending/{env}/{id}")).await? else {
        return Err(err("missing", format!("no request {id} for {env}")));
    };
    if r.env != env || request_id_of(&r.env, &r.prev, r.ns.as_deref(), &r.entries, &r.config) != id {
        return Err(err("auth", format!("request {id} does not match its own contents; refusing to show it")));
    }
    let cur = get_json::<EnvRecord>(store, &format!("refs/env/{env}")).await?;
    let same = cur.as_ref().is_some_and(|c| record_hash(c) == r.prev);
    let mut cb = codebase(store);
    let (was, configured) = match &cur {
        Some(c) => before(c, &r),
        None => (r.entries_before(), &r.config.routes),
    };
    let routes = was.as_ref().map(|was| route_changes(was, &r.entries)).unwrap_or(Value::Null);
    let defs = def_changes(&mut cb, r.from.as_deref(), r.ns.as_deref()).await;
    let schedules = match &was {
        Some(was) => schedule_changes(&mut cb, was, configured, &r).await,
        None => vec![],
    };
    let moves = Moves::of(&cb, &mut History::default(), &r).await;
    // The evidence, rebuilt as an approver sees it, but with cached test results: a page view
    // must not rerun every test. The approval page reruns them before anyone signs.
    let (evidence, evidence_error) = match &cur {
        Some(c) if same => {
            let mut envs = envs.lock().await;
            match envs.evidence_of(c, &r, false).await {
                Ok(e) => {
                    r.needs = envs.needs_of(c, &r, &e).await?;
                    (Some(envs.explained(&e).await), None)
                }
                Err(e) => (None, Some(e.message())),
            }
        }
        Some(c) => (kept(store, c, &r).await, None),
        None => (None, None),
    };
    let matches = evidence.as_ref().filter(|_| same).map(|e| evidence_core_hash(e) == r.evidence);
    let names = match &r.ns {
        Some(ns) => cb.get_ns(ns).await.unwrap_or_default(),
        None => Default::default(),
    };
    let about = About::promotion(env, id);
    let talk = talk(store, &about, comments::read(store.as_ref(), &about).await?, &names).await?;
    let (rejected, done) = (!talk["rejected"].is_null(), !talk["done"].is_null());
    let open = same && !rejected;
    let outcome = cur.as_ref().filter(|_| !open).map(|c| outcome(c, &r, rejected, done));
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
        "intents": lineage::said(&moves.brings),
        "takesBack": lineage::said(&moves.takes_back),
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
    let mut pending = vec![];
    if let Some(last) = t.log.last() {
        for (id, se) in waiting(store.as_ref(), &last.entry).await?.iter().take(MAX_REQUESTS) {
            pending.push(trust_change(store, &t, &t, id, se).await?);
        }
    }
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

/// A trust change as its page shows it. `log` is the trust log as it was when it was asked for, and
/// `t` as it is now: what it changes is said of the log before it.
async fn trust_change(store: &Arc<GuardedStore>, t: &Trust, log: &Trust, id: &str, se: &SignedEntry) -> R<Value> {
    let about = About::Trust(id.into());
    let mut said = talk(store, &about, comments::read(store.as_ref(), &about).await?, &Default::default()).await?;
    let asked = &se.entry;
    let landed = t.log.get(log.log.len()).filter(|l| same_change(&l.entry, asked));
    let prev = asked.get("prev").and_then(Value::as_str).unwrap_or_default();
    let next = said["renewed"].is_null() && t.log.last().is_some_and(|l| shadow_core::hash::hashes_to(prev, &l.entry));
    let entry = match landed {
        Some(l) => l.entry.clone(),
        None if next => as_of_now(store.as_ref(), asked).await?,
        None => asked.clone(),
    };
    let mut signed_by = match landed {
        Some(l) => log.humans_who_signed(&l.entry, NS_TRUST, &l.sigs, None).0,
        None if next => log.signed_so_far(asked, &se.sigs),
        None => log.humans_who_signed(asked, NS_TRUST, &se.sigs, None).0,
    };
    let same = entry == *asked;
    if landed.is_none() && !same && !signed_by.is_empty() {
        // They signed it with what its environment served then.
        let env = asked.get("env").and_then(Value::as_str).unwrap_or_default();
        let by = get_json::<EnvRecord>(store, &format!("refs/env/{env}")).await?.map(|r| r.signer);
        said.insert("renews".into(), json!({ "id": id, "by": by, "at": null, "env": env, "approvedBy": std::mem::take(&mut signed_by) }));
    }
    let rejected = !said["rejected"].is_null();
    let outcome = match landed {
        Some(_) => Some("done"),
        None if rejected => Some("rejected"),
        None => (!next).then_some("closed"),
    };
    let lines = log.describe_change(&entry);
    let mut v = json!({
        "id": id,
        "signs": if same { id.to_string() } else { change_id(&entry) },
        "seq": entry.get("seq"),
        "op": entry.get("op"),
        "by": entry.get("by"),
        "time": entry.get("time"),
        "summary": lines.first(),
        "lines": lines.get(1..).unwrap_or_default(),
        "signedBy": signed_by,
        "needs": log.policy.threshold,
        "entryText": serde_json::to_string_pretty(&entry).unwrap_or_default(),
        "entry": entry,
        "outcome": outcome,
        "reopens": rejected && next,
    });
    v.as_object_mut().expect("a change is an object").extend(said);
    Ok(v)
}

/// The trust log until this entry of it.
fn log_before(t: &Trust, seq: usize) -> R<Trust> {
    let mut log = Trust::from_root(t.log.first().cloned().ok_or_else(|| err("trust", "the trust log is empty"))?)?;
    for se in t.log.iter().take(seq).skip(1) {
        log.apply(se.clone())?;
    }
    Ok(log)
}

fn seq_of(se: &SignedEntry) -> usize {
    se.entry.get("seq").and_then(Value::as_u64).unwrap_or_default() as usize
}

async fn one_trust_change(store: &Arc<GuardedStore>, id: &str) -> R<Value> {
    let missing = || err("missing", format!("there is no trust change {id}"));
    let se = get_json::<SignedEntry>(store, &format!("pendingtrust/{id}")).await?.ok_or_else(missing)?;
    let t = store.trust().await.map_err(store_fail)?.ok_or_else(missing)?;
    let log = log_before(&t, seq_of(&se))?;
    let mut v = trust_change(store, &t, &log, id, &se).await?;
    if v["outcome"].is_null()
        && let Some(lines) = v["lines"].as_array().cloned()
    {
        let more = approved_with(&mut codebase(store), &log, &v["entry"]).await?;
        v["lines"] = lines.into_iter().chain(more.into_iter().map(Value::from)).collect();
    }
    Ok(v)
}

/// The trust changes that landed or can't any more, the last one asked for first.
async fn closed_trust(store: &Arc<GuardedStore>) -> R<Value> {
    let Some(t) = store.trust().await.map_err(store_fail)? else { return Ok(json!({ "changes": [] })) };
    let keys = store.list("pendingtrust/").await.map_err(store_fail)?;
    let read = get_all::<SignedEntry>(store, &keys).await?;
    let mut all: Vec<(&str, SignedEntry)> = keys.iter().zip(read).filter_map(|(k, se)| Some((&k["pendingtrust/".len()..], se?))).collect();
    all.retain(|(_, se)| (1..t.log.len()).contains(&seq_of(se)));
    let asked = |se: &SignedEntry| se.entry.get("time").and_then(Value::as_str).unwrap_or_default().to_string();
    all.sort_by_cached_key(|(_, se)| Reverse(asked(se)));
    all.truncate(MAX_REQUESTS);
    // Each is described as of the log before it, so they are read in the order of the log.
    let mut order: Vec<usize> = (0..all.len()).collect();
    order.sort_by_key(|i| seq_of(&all[*i].1));
    let mut log = log_before(&t, 1)?;
    let mut out: Vec<(usize, Value)> = vec![];
    for i in order {
        let (id, se) = &all[i];
        for next in t.log.iter().take(seq_of(se)).skip(log.log.len()) {
            log.apply(next.clone())?;
        }
        let v = trust_change(store, &t, &log, id, se).await?;
        if v["renewed"].is_null() {
            out.push((i, v));
        }
    }
    out.sort_by_key(|(i, _)| *i);
    Ok(json!({ "changes": out.into_iter().map(|(_, v)| v).collect::<Vec<_>>() }))
}
