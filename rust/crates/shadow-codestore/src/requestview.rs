//! Merge requests below a store, and what lies between two versions of its code.
//!
//! | Endpoint | Answer |
//! | --- | --- |
//! | `GET /v1/requests[?state=open\|merged\|closed][&approvals=1]` | the requests, without their descriptions, the revisions before the last (`revision` is its number), what that one offers (`heads`) and the changes merged ones brought; `approvals=1` adds, for each open one, where its target's rule stands (`approval`), so a list can show who is waiting on whom |
//! | `GET /v1/requests/<n>` | the request with the first names' whole sources, and the checks on what merging it now gives (typecheck and the tests, through the test cache) |
//! | `GET /v1/requests/<n>?outline=<lines>` | the request with every name it writes, in its author's order; the first names carry their code, as many as show `lines` lines. A revision says when and by whom, not which changes it offered (`heads`). `checks` only when every test's result is kept already. `about` and each comment's `doc` are the texts as blocks (`shadow_docs`), their names linked. Each candidate of `held` says what its change was made for (`intent`) and whether the request brings it (`here`). Once merged, `envs`: each environment and whether it serves the request (`has`). |
//! | `GET /v1/requests/<n>/names?of=<name>,<name>` | `{names}`: these names with their code |
//! | `GET /v1/requests/<n>/comments?of=<id>,<id>` | `{comments}`: these comments whole |
//! | `GET /v1/requests/<n>/checks` | `{checks}`: runs the tests that have no result yet |
//! | `GET /v1/compare?from=<version>&to=<version>&outline=<lines>` | `{changes, names, follows, moreNames, moreFollows}`: what lies between two versions, such as the one an environment serves and the one it is offered; without `from`, everything is new |
//! | `GET /v1/compare/names?from=<version>&to=<version>&of=<name>,<name>` | `{names}` |
//! | `POST /v1/requests` | opens one |
//! | `POST /v1/requests/<n>/<comment\|looks-good\|ask-changes\|reject\|revise\|close\|reopen\|merge>` | `comment` takes `{text}`, and `{name, hash, line}` when it is about a definition or a line of it (the store adds what the line says); `ask-changes` takes the same, `reject` and `reopen` a `text` they can do without |
//!
//! `since=<revision>`, on an outline and its names, compares with what that revision of the
//! request would have given instead of with the target: what changed since someone read it.
//! `width=<characters>`, on an outline, counts a name's `rows` with its lines wrapped there.
//!
//! An outline stays under 1 MiB, which is what a Shadowlang program reads as JSON at once, however
//! large the request is. Past that the last names go without code, then they are only counted
//! (`moreNames`, `moreFollows`); so are the oldest changes and comments and the last of the names
//! that hold a merge up (`moreChanges`, `moreComments`, `moreHeld`, `moreTodos`), and older
//! comments only say how they begin, as one line of plain text (`cut`).
//!
//! Reading needs read scope; the rest needs write or admin. A request's `author` is the
//! token's principal and `responsible` the person answerable for it, whatever the body says. Only
//! an agent that uses a person's token can name itself (`as`): it may do less than the person.
//! The records and their rules are shadow_deploy::requests; the guard checks raw writes to
//! `requests/` the same way, so a client writing them itself can't do more than these can.
//!
//! A merge into a branch the trust log gives a rule needs the approvals that rule asks for
//! (`mergeapprovals/<n>/..`, written through the store API, which checks each signature, or
//! by the store's approval page).

use crate::service::{Body, ProjectService, TokenRecord, json_res, named};
use hyper::Response;
use serde_json::{Value, json};
use shadow_codebase::Codebase;
use shadow_core::error::ShadowError;
use shadow_deploy::comments::{self, About, Comment, is_person};
use shadow_deploy::compare::{Comparison, History, Outline, Wrote, json_size};
use shadow_deploy::env::Environments;
use shadow_deploy::lineage::{Step, moves};
use shadow_deploy::requests::{self, Opening, Request, Revision};
use std::collections::HashMap;
use std::time::Duration;

type Fail = Box<ShadowError>;
type R<T> = std::result::Result<T, Fail>;

fn err(code: &str, m: impl Into<String>) -> Fail {
    Box::new(ShadowError::simple(code, m))
}

/// A request that takes longer is dropped.
const DEADLINE: Duration = Duration::from_secs(30);
/// The most time a request's tests may take when its page is read.
const CHECKS_BUDGET_MS: i64 = 10_000;
/// Lines of code an outline carries at most, and names or comments read at once.
const MAX_ROOM: usize = 5_000;
const MAX_AT_ONCE: usize = 100;
/// Bytes an answer with an outline takes at most, with some left for what is added to it.
const MAX_ANSWER: usize = 1_000_000;
/// Longest body accepted.
const MAX_BODY: usize = 64 * 1024;

pub(crate) fn may_write(tok: &TokenRecord) -> bool {
    tok.scopes.iter().any(|s| s == "write" || s == "admin")
}

fn may_read(tok: &TokenRecord) -> bool {
    may_write(tok) || tok.scopes.iter().any(|s| s == "read")
}

fn text(b: &Value, k: &str) -> String {
    b.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The body of a call that changes something.
pub(crate) fn read_json(body: &str) -> R<Value> {
    if body.len() > MAX_BODY {
        return Err(err("usage", "the body is too long"));
    }
    if body.trim().is_empty() { Ok(json!({})) } else { serde_json::from_str(body).map_err(|e| err("usage", e.to_string())) }
}

/// Who makes a call: the token's principal, or the agent that the body names (`as`).
pub(crate) fn caller(tok: &TokenRecord, b: &Value) -> String {
    acting(tok, &text(b, "as"))
}

/// The token's principal, or the agent `name` at work in the terminal of the person whose token it
/// is. What only a person may do, it may not.
pub(crate) fn acting(tok: &TokenRecord, name: &str) -> String {
    let agent = Some(name).filter(|a| a.starts_with("agent:") && named(a) && is_person(&tok.principal));
    agent.unwrap_or(&tok.principal).to_string()
}

/// What a caller says: `{text}`, and what it is about, `{name, hash, line, quote}`. A form sends
/// a line as text.
pub(crate) fn said(tok: &TokenRecord, b: &Value) -> R<Comment> {
    let some = |k: &str| Some(text(b, k)).filter(|t| !t.is_empty());
    let line = match &b["line"] {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s.parse::<u32>().map_err(|_| err("usage", "line is a number"))?),
        v => Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| err("usage", "line is a number"))?),
    };
    let about = Comment { name: some("name"), hash: some("hash"), line, quote: some("quote").filter(|_| line.is_some()), ..Default::default() };
    let by = Comment::by(&caller(tok, b), Some(tok.responsible()), &text(b, "text"));
    Ok(Comment { author: by.author, responsible: by.responsible, text: by.text, at: by.at, ..about })
}

/// A number in the query, when it is there.
fn count(query: &HashMap<String, String>, k: &str) -> R<Option<usize>> {
    match query.get(k).filter(|v| !v.is_empty()) {
        Some(v) => v.parse().map(Some).map_err(|_| err("usage", format!("{k} is a number"))),
        None => Ok(None),
    }
}

/// The names (or the ids of comments) in `of`, separated by commas.
pub(crate) fn names_of(query: &HashMap<String, String>) -> R<Vec<&str>> {
    let names: Vec<&str> = query.get("of").map(|v| v.split(',').filter(|n| !n.is_empty()).collect()).unwrap_or_default();
    match names.len() {
        0 => Err(err("usage", "of=<name>,<name>.. says which")),
        n if n > MAX_AT_ONCE => Err(err("usage", format!("at most {MAX_AT_ONCE} at once"))),
        _ => Ok(names),
    }
}

/// Who made a change, and why: not what it moved, which the names beside it say. `n`: how many
/// changes are listed.
fn change_json(id: &str, author: &str, intent: &str, time: &str, n: usize) -> Value {
    json!({ "id": id, "author": author, "intent": requests::said(intent, n), "time": time })
}

/// The first names both sides changed, and what each change did it for. `here`: the request
/// brings this one; the target has the others.
async fn held_json(cb: &Codebase, v: &requests::View) -> Value {
    let own: HashMap<&str, &str> = v.changes.iter().map(|c| (c.id.as_str(), c.intent.as_str())).collect();
    let mut held = vec![];
    for h in v.held.iter().take(requests::MAX_STUCK) {
        let mut sides = vec![];
        for c in &h.candidates {
            let here = own.get(c.change.as_str());
            let intent = match here {
                Some(i) => i.to_string(),
                None => cb.get_change(&c.change).await.map(|c| c.intent).unwrap_or_default(),
            };
            sides.push(json!({ "change": c.change, "hash": c.hash, "intent": requests::said(&intent, 2 * v.held.len()), "here": here.is_some() }));
        }
        held.push(json!({ "name": h.name, "candidates": sides }));
    }
    json!(held)
}

/// Revisions as pages show them: who offered something new, and when. What each brought is a list
/// of changes by id, which can be long and says nothing to a reader.
fn plain(revisions: &[Revision]) -> Value {
    json!(revisions.iter().map(|r| json!({ "at": r.at, "by": r.by })).collect::<Vec<_>>())
}

/// A request in a list: without what can be long and only its own page shows.
fn listed(r: &Request) -> Value {
    let mut v = json!(r);
    v["revision"] = json!(r.revisions.len());
    v["revisions"] = plain(&r.revisions[r.revisions.len().saturating_sub(1)..]);
    v.as_object_mut().expect("a request is an object").remove("description");
    if let Some(m) = v.get_mut("merged").and_then(Value::as_object_mut) {
        m.remove("changes");
    }
    v
}

fn outline_json(mut v: Value, mut o: Outline, changes: Vec<Value>) -> Value {
    v["changes"] = json!(changes);
    o.fit(MAX_ANSWER.saturating_sub(json_size(&v)));
    let Value::Object(o) = json!(o) else { unreachable!("an outline is an object") };
    v.as_object_mut().expect("an answer is an object").extend(o);
    v
}

/// Answer `GET /v1/requests..`: `parts` is the path after it.
async fn read(envs: &mut Environments, tok: &TokenRecord, p: &str, parts: &[&str], query: &HashMap<String, String>) -> R<Value> {
    let trust = envs.trust().await?;
    let trust = trust.as_deref();
    let since = count(query, "since")?;
    match parts {
        [] => {
            let state = query.get("state").map(String::as_str).filter(|s| *s != "all");
            let list = requests::list(envs.cb.store.as_ref(), state).await?;
            let mut out: Vec<Value> = list.iter().map(listed).collect();
            if query.get("approvals").is_some_and(|v| v == "1") {
                let states = requests::approval_states(&mut envs.cb, trust, &list).await?;
                for (v, a) in out.iter_mut().zip(states) {
                    if let Some(a) = a {
                        v["approval"] = json!(a);
                    }
                }
            }
            Ok(json!({ "requests": out }))
        }
        [n] => match count(query, "outline")? {
            Some(room) => {
                let (mut v, o) = requests::outline(&mut envs.cb, trust, number(n)?, since, room.min(MAX_ROOM), count(query, "width")?).await?;
                v.checks = requests::kept_checks(envs, &v).await?;
                let held = held_json(&envs.cb, &v).await;
                v.shorten();
                let changes = v.changes.iter().map(|c| change_json(&c.id, &c.author, &c.intent, &c.time, v.changes.len())).collect();
                (v.changes, v.held) = (vec![], vec![]);
                let mut out = json!(v);
                out["held"] = held;
                out["request"]["revisions"] = plain(&v.request.revisions);
                let mut out = outline_json(out, o, changes);
                if let Some(m) = &v.request.merged {
                    out["envs"] = json!(crate::deployview::served_in(&mut envs.cb, tok, &v.request, m).await?);
                }
                Ok(out)
            }
            None => {
                let mut v = requests::view(&mut envs.cb, trust, number(n)?).await?;
                v.checks = checks(envs, &v).await?;
                Ok(json!(v))
            }
        },
        [n, "names"] => Ok(json!({ "names": requests::entries(&mut envs.cb, trust, number(n)?, since, &names_of(query)?).await? })),
        [n, "comments"] => Ok(json!({ "comments": requests::comments_of(&mut envs.cb, trust, number(n)?, &names_of(query)?).await? })),
        [n, "checks"] => {
            let v = requests::state(&mut envs.cb, trust, number(n)?).await?;
            Ok(json!({ "checks": checks(envs, &v).await? }))
        }
        _ => Err(err("missing", format!("no such endpoint {p}"))),
    }
}

/// Checks on what a merge would give, within a budget: a slow test fails as out of time.
async fn checks(envs: &mut Environments, v: &requests::View) -> R<Option<requests::Checks>> {
    envs.set_test_budget(Some(CHECKS_BUDGET_MS));
    let checks = requests::checks(envs, v).await;
    envs.set_test_budget(None);
    checks
}

/// Answer `GET /v1/compare..`.
async fn compare(envs: &mut Environments, p: &str, parts: &[&str], query: &HashMap<String, String>) -> R<Value> {
    let cb = &mut envs.cb;
    let from = query.get("from").map(String::as_str).filter(|v| !v.is_empty());
    let Some(to) = query.get("to").map(String::as_str).filter(|v| !v.is_empty()) else {
        return Err(err("usage", "compare needs ?to=<version>, and ?from=<version> unless everything is new"));
    };
    let before = match from {
        Some(f) => cb.get_ns(f).await?,
        None => Default::default(),
    };
    let after = cb.get_ns(to).await?;
    let moves = moves(cb, &mut History::default(), from, to).await.unwrap_or_default();
    let mut wrote = vec![];
    for (id, p) in moves.brings.iter().rev() {
        wrote.push(Wrote::patch(cb, id, p).await);
    }
    for (id, p) in &moves.takes_back {
        wrote.push(Wrote::patch(cb, id, p).await.undone());
    }
    let diff = Comparison::new(cb, before, after, &wrote).await;
    match parts {
        [] => {
            let o = diff.outline(cb, count(query, "outline")?.unwrap_or(0).min(MAX_ROOM), count(query, "width")?).await;
            let told = |some: &[Step]| -> Vec<Value> { some.iter().rev().map(|(id, p)| change_json(id, &p.author, &p.intent, &p.time, wrote.len())).collect() };
            Ok(outline_json(json!({ "takesBack": told(&moves.takes_back) }), o, told(&moves.brings)))
        }
        ["names"] => Ok(json!({ "names": diff.entries(cb, &names_of(query)?).await })),
        _ => Err(err("missing", format!("no such endpoint {p}"))),
    }
}

fn number(s: &str) -> R<u64> {
    requests::number_of_key(&format!("requests/{s}")).ok_or_else(|| err("missing", format!("no request {s}")))
}

/// Answer a `/v1/requests` or `/v1/compare` call; None if `p` isn't one.
pub(crate) async fn handle(
    svc: &ProjectService,
    tok: &TokenRecord,
    method: &str,
    p: &str,
    query: &HashMap<String, String>,
    body: &str,
) -> R<Option<Response<Body>>> {
    let rest = |root: &str| p.strip_prefix(root).filter(|r| r.is_empty() || r.starts_with('/'));
    let (rest, comparing) = match (rest("/v1/requests"), rest("/v1/compare")) {
        (Some(r), _) => (r, false),
        (None, Some(r)) if method == "GET" => (r, true),
        _ => return Ok(None),
    };
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if method == "GET" {
        if !may_read(tok) {
            return Err(err("guard", format!("token {} may not read requests", tok.principal)));
        }
        let work = async {
            let mut slot = svc.code.lock().await;
            if slot.is_none() {
                *slot = Some(svc.code_reader()?);
            }
            let Some(envs) = slot.as_mut() else { return Err(err("internal", "no code reader")) };
            if comparing { compare(envs, p, &parts, query).await } else { read(envs, tok, p, &parts, query).await }
        };
        return match tokio::time::timeout(DEADLINE, work).await {
            Ok(v) => Ok(Some(json_res(200, &v?))),
            Err(_) => {
                if let Ok(mut slot) = svc.code.try_lock() {
                    *slot = None;
                }
                Err(err("unavailable", format!("reading it took longer than {} seconds", DEADLINE.as_secs())))
            }
        };
    }
    if method != "POST" {
        return Ok(None);
    }
    if !may_write(tok) {
        return Err(err("guard", format!("token {} may not change requests", tok.principal)));
    }
    let b = read_json(body)?;
    let who = caller(tok, &b);
    let responsible = tok.responsible().to_string();
    let mut envs = svc.envs.lock().await;
    let trust = envs.trust().await?;
    let cb = &mut envs.cb;
    let v = match parts.as_slice() {
        [] => {
            let o = Opening {
                source: text(&b, "source"),
                target: b.get("target").and_then(Value::as_str).unwrap_or("main").to_string(),
                title: text(&b, "title"),
                description: text(&b, "description"),
            };
            json!(requests::open(cb, &o, &who, Some(&responsible)).await?)
        }
        [n, op] => {
            let n = number(n)?;
            let said = || said(tok, &b);
            match *op {
                "comment" | "ask-changes" => {
                    let c = comments::quoted(cb, &About::Request(n), said()?).await?;
                    match *op {
                        "comment" => json!(requests::comment(cb.store.as_ref(), n, c).await?),
                        _ => json!(requests::ask_changes(cb.store.as_ref(), n, c).await?),
                    }
                }
                "reject" => json!(requests::reject(cb.store.as_ref(), n, said()?).await?),
                "looks-good" => json!(requests::looks_good(cb.store.as_ref(), n, &who).await?),
                "revise" => json!(requests::revise(cb, n, &who).await?),
                "close" => json!(requests::close(cb.store.as_ref(), n, &who).await?),
                "reopen" => json!(requests::reopen(cb.store.as_ref(), n, said()?).await?),
                "merge" => {
                    let (r, e) = requests::merge(cb, trust.as_deref(), n, &who).await?;
                    json!({ "request": r, "merge": e })
                }
                _ => return Err(err("missing", format!("no such endpoint {p}"))),
            }
        }
        _ => return Err(err("missing", format!("no such endpoint {p}"))),
    };
    Ok(Some(json_res(200, &v)))
}
