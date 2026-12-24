//! Merge requests below a store, and what lies between two versions of its code.
//!
//! | Endpoint | Answer |
//! | --- | --- |
//! | `GET /v1/requests[?state=open\|merged\|closed][&approvals=1]` | the requests, without their descriptions, the revisions before the last (`revision` is its number), what that one offers (`heads`) and the changes merged ones brought; `approvals=1` adds, for each open one, where its target's rule stands (`approval`), so a list can show who is waiting on whom |
//! | `GET /v1/requests/<n>` | the request with the first names' whole sources, and the checks on what merging it now gives (typecheck and the tests, through the test cache) |
//! | `GET /v1/requests/<n>?outline=<lines>` | the request with every name it writes, in the order a review shows them: the code under its namespaces, each where its first name comes up, then the tests. The first names carry their code, as many as show `lines` lines. Each says which of the review's sections is its own (`section`, from 0), or whose it shares because their edits are the same (`under`). A revision says when and by whom, not which changes it offered (`heads`). `checks` only when every test's result is kept already, and why the ones that fail do. `about` and each comment's `doc` are the texts as blocks (`shadow_docs`), their names linked. `held` lists the names that both sides changed and that somebody has to settle, `both` those that have both changes after the merge: each candidate says who made its change, when and what for (`author`, `time`, `intent`), and whether the request brings it (`here`). Once merged, `envs`: each environment and whether it serves the request (`has`). Once merged or closed, `branch`: what became of the branch it offered, `{deleted: {by, at}, ahead, merged}`; none for one that can't be deleted (`shadow_deploy::branches`) |
//! | `GET /v1/requests/<n>/names?of=<name>,<name>` | `{request, names, comments, places}`: these names with their code, and what was said about them |
//! | `GET /v1/requests/<n>/comments` | `{request, changes, moreChanges, comments, moreComments, places}`: the conversation alone, as the outline has it |
//! | `GET /v1/requests/<n>/comments?of=<id>,<id>` | `{request, comments, places}`: these comments whole |
//! | `GET /v1/requests/<n>/checks` | `{request, checks, places}`: runs the tests that have no result yet, for ten seconds, and then those that answered false once more, to find out what was (`shadow_deploy::why`). `checks.left` counts the tests that are left then: asking again gets on with them |
//! | `GET /v1/requests/<n>/conflicts` | `{request, conflicts, more, left, places}`: what somebody has to decide before it can merge. Each conflict is a definition (`name`; `was`, if a side gave it another name) or a library, with its `code` in order: a stretch of it that is settled, as a review shows one, or a spot that has one of several `ways`, those of the `sides`. A way has the lines that the side changed as `code`, and what they are then as `text`. Of a side it says whether the request brings it (`here`), whether it took the definition away (`gone`), the last change that made it so, and how many `more` did. `together` is what all of them did, where that is a definition which doesn't check, and `wrong` why. `more` conflicts than the answer holds can't be settled with this, and those `left` only in files |
//! | `GET /v1/requests/new?source=<branch>[&target=<branch>]`, and `/names`, `/comments`, `/checks`, `/conflicts` below it | the same for the request that opening one would make now, which has the number 0, and no title when someone has to say what its changes are for. When an open one offers that branch already, or a person rejected exactly this, the error has the number of that one (`detail.request`) |
//! | `GET /v1/compare?from=<version>&to=<version>&outline=<lines>` | `{changes, takesBack, names, follows, moreNames, moreFollows}`: what lies between two versions, such as the one an environment serves and the one it is offered; `takesBack` are the changes that only the first one has; without `from`, everything is new |
//! | `GET /v1/compare/names?from=<version>&to=<version>&of=<name>,<name>` | `{names, places}` |
//! | `POST /v1/requests` | opens one |
//! | `POST /v1/requests/<n>/<comment\|looks-good\|ask-changes\|reject\|revise\|close\|reopen\|merge>` | `comment` takes `{text}`, and `{name, hash, line}` when it is about a definition or a line of it (the store adds what the line says); `ask-changes` takes the same, `reject` and `reopen` a `text` they can do without |
//! | `POST /v1/requests/<n>/resolve` | takes `{answers: [{name, seen, says}]}`, one for every conflict: `seen` is that of the conflict, and `says` has for each spot in it the number of a side, `"both"` for `together`, or `{text}`. `{request, resolved}`: the branch of the request has that now, with all that the target had besides, and the request offers it. If any of it doesn't check, nothing changes, and `detail.wrong` of the error has `{name, message, line, quote}` for each |
//!
//! `places` says where the review has each name that the answer mentions, in code or in what someone
//! wrote, so that a part of a page can lead there without the outline: `{name, section, under}`.
//! `since=<revision>` compares with what that revision of the request would have given instead of
//! with the target: what changed since someone read it. `width=<characters>`, on an outline, counts
//! a name's `rows` with its lines wrapped there. `change=<id>` asks for the review of only what that
//! one of its changes wrote; the answer repeats it, when it is one of them. An outline then says how
//! many names there are in `all`. Names of the others have their places in the review of all (`whole`).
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
use indexmap::IndexSet;
use serde::Serialize;
use serde_json::{Value, json};
use shadow_codebase::{Answer, Candidate, Change, Codebase, Held, Say};
use shadow_core::error::ShadowError;
use shadow_deploy::comments::{self, About, Comment, is_person};
use shadow_deploy::compare::{Comparison, History, Outline, Spot, Wrote, json_size};
use shadow_deploy::conflicts;
use shadow_deploy::env::Environments;
use shadow_deploy::lineage::{Moves, Step, moves};
use shadow_deploy::requests::{self, Checks, Opening, Request, Revision, View};
use shadow_deploy::testruns::TestTime;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

type Fail = Box<ShadowError>;
type R<T> = std::result::Result<T, Fail>;

fn err(code: &str, m: impl Into<String>) -> Fail {
    Box::new(ShadowError::simple(code, m))
}

/// A request that takes longer is dropped.
const DEADLINE: Duration = Duration::from_secs(30);
/// Past this many definitions in memory the reader starts over.
const READER_CAP: usize = 200_000;
/// The most time a request's tests may take when its page is read (`requests::Checks::left`), and
/// what they have after waiting for others' tests, so that each gets on with some.
const CHECKS_BUDGET_MS: i64 = 10_000;
const LEAST_BUDGET_MS: i64 = 1_000;
/// Lines of code an outline carries at most, and names or comments read at once.
const MAX_ROOM: usize = 5_000;
pub(crate) const MAX_AT_ONCE: usize = 100;
/// Bytes an answer with an outline takes at most, with some left for what is added to it.
const MAX_ANSWER: usize = 1_000_000;
/// Longest body accepted, and longest one with the code of definitions in it.
const MAX_BODY: usize = 64 * 1024;
const MAX_CODE: usize = 512 * 1024;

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
    read_json_up_to(MAX_BODY, body)
}

fn read_json_up_to(most: usize, body: &str) -> R<Value> {
    if body.len() > most {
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

/// What somebody decides on each conflict of a request.
fn answers(b: &Value) -> R<Vec<Answer>> {
    let say = |v: &Value| match v {
        Value::Number(n) => Some(Say::Side(n.as_u64()? as usize)),
        Value::String(s) => (s == "both").then_some(Say::Together),
        v => Some(Say::Text(v["text"].as_str()?.into())),
    };
    let answer = |a: &Value| {
        let says = a["says"].as_array()?.iter().map(say).collect::<Option<Vec<_>>>()?;
        Some(Answer { name: a["name"].as_str()?.into(), seen: a["seen"].as_str()?.into(), says })
    };
    let all = b["answers"].as_array().and_then(|all| all.iter().map(answer).collect());
    all.ok_or_else(|| err("usage", "resolve needs answers: [{name, seen, says: [<number of a side>, \"both\" or {text}]}]"))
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

fn changes_json(v: &requests::View) -> Vec<Value> {
    v.changes.iter().map(|c| change_json(&c.id, &c.author, &c.intent, &c.time, v.changes.len())).collect()
}

/// The first of these names that both sides changed, and who did each change for what. `here`: the
/// request brings this one; the target has the others.
async fn sides_json(cb: &Codebase, v: &requests::View, names: &[Held]) -> Value {
    let names = &names[..names.len().min(requests::MAX_STUCK)];
    let own: HashMap<&str, &Change> = v.changes.iter().map(|c| (c.id.as_str(), c)).collect();
    let of = names.iter().flat_map(|h| &h.candidates).map(|c| &c.change);
    let others: IndexSet<String> = of.filter(|id| !own.contains_key(id.as_str())).cloned().collect();
    // A page goes without what can't be read of these.
    let others = cb.get_changes(&others.into_iter().collect::<Vec<_>>()).await.unwrap_or_default();
    let others: HashMap<&str, &Change> = others.iter().map(|c| (c.id.as_str(), c)).collect();
    let side = |c: &Candidate| {
        let id = c.change.as_str();
        let mut side = json!({ "change": id, "hash": c.hash, "intent": "", "here": own.contains_key(id) });
        if let Some(by) = own.get(id).or_else(|| others.get(id)) {
            side["intent"] = json!(requests::said(&by.intent, 2 * names.len()));
            (side["author"], side["time"]) = (json!(by.author), json!(by.time));
        }
        side
    };
    names.iter().map(|h| json!({ "name": h.name, "candidates": h.candidates.iter().map(side).collect::<Vec<_>>() })).collect()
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

/// The change that `change` names, when it is one of these.
pub(crate) fn one_of<'q, 'i>(query: &'q HashMap<String, String>, mut ids: impl Iterator<Item = &'i str>) -> Option<&'q str> {
    query.get("change").map(String::as_str).filter(|c| ids.any(|id| id == *c))
}

/// A name, and where a review shows it.
#[derive(Serialize)]
struct Place<'a> {
    name: &'a str,
    #[serde(flatten)]
    spot: &'a Spot,
}

/// The places of the names that these parts of an answer mention.
fn mentioned(names: &HashMap<String, Spot>, parts: &[&Value]) -> Value {
    fn look<'a>(v: &Value, names: &'a HashMap<String, Spot>, found: &mut BTreeMap<&'a str, &'a Spot>) {
        match v {
            Value::String(s) => found.extend(names.get_key_value(s).map(|(name, spot)| (name.as_str(), spot))),
            Value::Array(xs) => xs.iter().for_each(|x| look(x, names, found)),
            Value::Object(o) => o.values().for_each(|x| look(x, names, found)),
            _ => {}
        }
    }
    let mut found = BTreeMap::new();
    parts.iter().for_each(|part| look(part, names, &mut found));
    json!(found.into_iter().map(|(name, spot)| Place { name, spot }).collect::<Vec<_>>())
}

/// A part of a review, with what its links need: which change it is about, and the places of the
/// names that it mentions.
pub(crate) async fn placed(cb: &mut Codebase, diff: Option<&Comparison>, change: Option<&str>, mut part: Value) -> R<Value> {
    let places = match diff {
        Some(d) => d.places(cb, change).await?,
        None => HashMap::new(),
    };
    part["places"] = mentioned(&places, &[&part]);
    part["change"] = json!(change);
    Ok(part)
}

/// The answer `v` with an outline. That of what one change wrote has the places of the others that
/// it mentions; its own names say where they are.
async fn outline_json(cb: &mut Codebase, diff: Option<&Comparison>, change: Option<&str>, mut v: Value, mut o: Outline, changes: Vec<Value>) -> R<Value> {
    v["changes"] = json!(changes);
    if let (Some(d), Some(_)) = (diff, change) {
        let mut others = d.places(cb, change).await?;
        others.retain(|_, spot| spot.whole);
        v["places"] = mentioned(&others, &[&v, &json!(o)]);
        v["change"] = json!(change);
    }
    o.fit(MAX_ANSWER.saturating_sub(json_size(&v)));
    let Value::Object(o) = json!(o) else { unreachable!("an outline is an object") };
    v.as_object_mut().expect("an answer is an object").extend(o);
    Ok(v)
}

/// Which request a path names: one by its number, or `new` for the one that opening it would make.
enum Which<'a> {
    Number(u64),
    New(Opening, &'a TokenRecord),
}

const NEW: &str = "new";

impl<'a> Which<'a> {
    fn of(n: &str, tok: &'a TokenRecord, query: &HashMap<String, String>) -> R<Which<'a>> {
        if n != NEW {
            return number(n).map(Which::Number);
        }
        let branch = |k: &str| query.get(k).filter(|b| !b.is_empty()).cloned();
        let source = branch("source").ok_or_else(|| err("usage", "new needs ?source=<branch>"))?;
        let target = branch("target").unwrap_or_else(|| "main".into());
        Ok(Which::New(Opening { source, target, ..Default::default() }, tok))
    }

    async fn compared(&self, envs: &mut Environments, since: Option<usize>) -> R<(View, Option<Comparison>)> {
        let trust = envs.trust().await?;
        let (cb, trust) = (&mut envs.cb, trust.as_deref());
        match self {
            Which::Number(n) => requests::compared(cb, trust, *n, since).await,
            Which::New(o, tok) => requests::compared_unopened(cb, trust, o, &tok.principal, Some(tok.responsible())).await,
        }
    }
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
        [n] => {
            let room = count(query, "outline")?.unwrap_or(0);
            let (mut v, diff) = Which::of(n, tok, query)?.compared(envs, since).await?;
            requests::complete(&mut envs.cb, trust, &mut v).await?;
            v.checks = requests::kept_checks(envs, &v).await?;
            let (held, both) = (sides_json(&envs.cb, &v, &v.held).await, sides_json(&envs.cb, &v, &v.both).await);
            let change = one_of(query, v.changes.iter().map(|c| c.id.as_str()));
            let o = match &diff {
                Some(d) => d.outline(&mut envs.cb, room.min(MAX_ROOM), count(query, "width")?, change).await?,
                None => Outline::default(),
            };
            v.shorten();
            let changes = changes_json(&v);
            (v.changes, v.held, v.both) = (vec![], vec![], vec![]);
            let mut out = json!(v);
            out["held"] = held;
            if both != json!([]) {
                out["both"] = both;
            }
            out["request"]["revisions"] = plain(&v.request.revisions);
            let mut out = outline_json(&mut envs.cb, diff.as_ref(), change, out, o, changes).await?;
            if let Some(m) = &v.request.merged {
                out["envs"] = json!(crate::deployview::served_in(&mut envs.cb, tok, &v.request, m).await?);
            }
            Ok(out)
        }
        [n, part @ ("names" | "comments")] => {
            let of = if *part == "names" || query.contains_key("of") { names_of(query)? } else { vec![] };
            let (mut v, diff) = Which::of(n, tok, query)?.compared(envs, since).await?;
            let change = one_of(query, v.changes.iter().map(|c| c.id.as_str()));
            let mut out = json!({ "request": listed(&v.request) });
            match *part {
                "names" => {
                    v.comments.retain(|c| c.name.as_deref().is_some_and(|n| of.contains(&n)));
                    comments::shorten(&mut v.comments);
                    out["comments"] = json!(v.comments);
                    out["names"] = match &diff {
                        Some(d) => json!(d.entries(&mut envs.cb, &of).await?),
                        None => json!([]),
                    };
                }
                "comments" if !of.is_empty() => {
                    v.comments.retain(|c| of.contains(&c.id.as_str()));
                    out["comments"] = json!(v.comments);
                }
                _ => {
                    let more = |n: usize| Some(n).filter(|n| *n > 0);
                    v.shorten();
                    out["request"]["revisions"] = plain(&v.request.revisions);
                    (out["changes"], out["moreChanges"]) = (json!(changes_json(&v)), json!(more(v.more_changes)));
                    (out["comments"], out["moreComments"]) = (json!(v.comments), json!(more(v.more_comments)));
                }
            }
            placed(&mut envs.cb, diff.as_ref(), change, out).await
        }
        [n, "conflicts"] => {
            let (v, diff) = Which::of(n, tok, query)?.compared(envs, None).await?;
            let mut out = json!({ "request": listed(&v.request) });
            let asked = conflicts::asked(&mut envs.cb, &v, MAX_ANSWER.saturating_sub(json_size(&out))).await?;
            let Value::Object(asked) = json!(asked) else { unreachable!("it has fields") };
            out.as_object_mut().expect("an answer is an object").extend(asked);
            placed(&mut envs.cb, diff.as_ref(), None, out).await
        }
        _ => Err(err("missing", format!("no such endpoint {p}"))),
    }
}

/// What lies between two versions, and the changes that come and go from one to the other, as far as
/// those are known.
pub(crate) async fn between_versions(cb: &mut Codebase, from: Option<&str>, to: &str) -> R<(Comparison, Moves)> {
    let before = match from {
        Some(f) => cb.get_ns(f).await?,
        None => Default::default(),
    };
    let after = cb.get_ns(to).await?;
    let moves = moves(cb, &mut History::default(), from, to).await.unwrap_or_default();
    let mut wrote = vec![];
    for (id, p) in moves.brings.iter().rev() {
        wrote.push(Wrote::patch(cb, id, p).await?);
    }
    for (id, p) in &moves.takes_back {
        wrote.push(Wrote::patch(cb, id, p).await?.undone());
    }
    Ok((Comparison::new(cb, before, after, &wrote).await?, moves))
}

/// Answer `GET /v1/compare..`.
async fn compare(cb: &mut Codebase, p: &str, parts: &[&str], query: &HashMap<String, String>) -> R<Value> {
    let version = |k: &str| query.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let Some(to) = version("to") else {
        return Err(err("usage", "compare needs ?to=<version>, and ?from=<version> unless everything is new"));
    };
    let (diff, moves) = between_versions(cb, version("from"), to).await?;
    let change = one_of(query, moves.ids());
    match parts {
        [] => {
            let o = diff.outline(cb, count(query, "outline")?.unwrap_or(0).min(MAX_ROOM), count(query, "width")?, change).await?;
            let n = moves.ids().count();
            let told = |some: &[Step]| -> Vec<Value> { some.iter().rev().map(|(id, p)| change_json(id, &p.author, &p.intent, &p.time, n)).collect() };
            outline_json(cb, Some(&diff), change, json!({ "takesBack": told(&moves.takes_back) }), o, told(&moves.brings)).await
        }
        ["names"] => {
            let names = json!({ "names": diff.entries(cb, &names_of(query)?).await? });
            placed(cb, Some(&diff), change, names).await
        }
        _ => Err(err("missing", format!("no such endpoint {p}"))),
    }
}

/// Lets `work` read with the project's reader, which answers one request at a time. What takes
/// longer than DEADLINE is dropped, and the reader with it.
pub(crate) async fn reading<T>(svc: &ProjectService, work: impl AsyncFnOnce(&mut Environments) -> R<T>) -> R<T> {
    let reader = |had: Option<Environments>| match had.filter(|envs| envs.cb.cached() <= READER_CAP) {
        Some(envs) => Ok(envs),
        None => svc.code_reader(),
    };
    tokio::time::timeout(DEADLINE, in_turn(&svc.code, reader, work)).await.unwrap_or_else(|_| Err(too_long()))
}

/// Lets `work` use what is in `slot`, as `make` hands it over. It is back in there once it has
/// answered: whoever comes after a work that was dropped half-way doesn't get what that one used.
async fn in_turn<S, T>(slot: &tokio::sync::Mutex<Option<S>>, make: impl FnOnce(Option<S>) -> R<S>, work: impl AsyncFnOnce(&mut S) -> R<T>) -> R<T> {
    let mut slot = slot.lock().await;
    let mut used = make(slot.take())?;
    let done = work(&mut used).await;
    *slot = Some(used);
    done
}

fn too_long() -> Fail {
    err("unavailable", format!("reading it took longer than {} seconds", DEADLINE.as_secs()))
}

/// The checks of a request, whose tests run now unless their results are kept. The project's reader
/// only reads what they need: nobody who wants to know something else waits for them.
async fn checks(svc: &ProjectService, v: &View) -> R<Option<Checks>> {
    let Some((_, before, after)) = &v.result else { return Ok(None) };
    let began = Instant::now();
    let time = || Some(TestTime::of((CHECKS_BUDGET_MS - began.elapsed().as_millis() as i64).max(LEAST_BUDGET_MS)));
    let _turn = tokio::time::timeout(DEADLINE, svc.tests.lock()).await.map_err(|_| too_long())?;
    let mut tests = reading(svc, async |envs| envs.tests(after).await).await?.run(time()).await?;
    let before = requests::failing_in(before, &tests);
    let was = reading(svc, async |envs| envs.tests(&before).await).await?.run(time()).await?;
    requests::new_first(&mut tests, &was);
    // Whoever gets on with those that are left finds out why any of them failed.
    if tests.iter().all(|t| !t.late) {
        let mut asked = reading(svc, async |envs| Ok(envs.ask_why(after, &mut tests).await)).await?;
        let time = time();
        while let Some(found) = asked.next(time).await {
            let say = async |envs: &mut Environments| {
                envs.say_found(&asked, found, &mut tests);
                Ok(())
            };
            reading(svc, say).await?;
        }
    }
    Ok(requests::checks_of(v, &tests, &was))
}

/// Answer `GET /v1/requests/<n>`.
async fn whole(svc: &ProjectService, n: u64) -> R<Value> {
    let read = async |envs: &mut Environments| {
        let trust = envs.trust().await?;
        requests::view(&mut envs.cb, trust.as_deref(), n).await
    };
    let mut v = reading(svc, read).await?;
    v.checks = checks(svc, &v).await?;
    Ok(json!(v))
}

/// Answer `GET /v1/requests/<n>/checks`.
async fn checked(svc: &ProjectService, which: Which<'_>, query: &HashMap<String, String>) -> R<Value> {
    let since = count(query, "since")?;
    let (v, diff) = reading(svc, async |envs| which.compared(envs, since).await).await?;
    let out = json!({ "request": listed(&v.request), "checks": checks(svc, &v).await? });
    let change = one_of(query, v.changes.iter().map(|c| c.id.as_str()));
    reading(svc, async |envs| placed(&mut envs.cb, diff.as_ref(), change, out).await).await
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
        let outline = count(query, "outline")?;
        let answer = match parts.as_slice() {
            _ if comparing => reading(svc, async |envs| compare(&mut envs.cb, p, &parts, query).await).await,
            [n] if outline.is_none() && *n != NEW => whole(svc, number(n)?).await,
            [n, "checks"] => checked(svc, Which::of(n, tok, query)?, query).await,
            _ => reading(svc, async |envs| read(envs, tok, p, &parts, query).await).await,
        };
        return Ok(Some(json_res(200, &answer?)));
    }
    if method != "POST" {
        return Ok(None);
    }
    if !may_write(tok) {
        return Err(err("guard", format!("token {} may not change requests", tok.principal)));
    }
    let b = read_json_up_to(if parts.last() == Some(&"resolve") { MAX_CODE } else { MAX_BODY }, body)?;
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
                "revise" => json!(requests::revise(cb, n, &who, Some(&responsible)).await?),
                "resolve" => {
                    let (r, e) = requests::resolve(cb, trust.as_deref(), n, &answers(&b)?, &who, Some(&responsible)).await?;
                    json!({ "request": r, "resolved": e })
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_a_dropped_work_used_is_gone() {
        let slot = tokio::sync::Mutex::new(None);
        let new = |had: Option<Vec<u8>>| Ok(had.unwrap_or_default());
        let one = async |used: &mut Vec<u8>| {
            used.push(1);
            Ok(used.len())
        };
        assert_eq!(in_turn(&slot, new, one).await.unwrap(), 1);
        assert_eq!(in_turn(&slot, new, one).await.unwrap(), 2);
        // Others wait already when this one is dropped half-way.
        let stuck = in_turn(&slot, new, async |used: &mut Vec<u8>| {
            used.push(2);
            std::future::pending::<R<()>>().await
        });
        let (stuck, next) = tokio::join!(tokio::time::timeout(Duration::from_millis(20), stuck), in_turn(&slot, new, one));
        assert!(stuck.is_err());
        assert_eq!(next.unwrap(), 1);
        // What fails says so, and is no reason to start over.
        let fails = in_turn(&slot, new, async |_: &mut Vec<u8>| Err::<(), _>(err("missing", "nothing")));
        assert_eq!(fails.await.unwrap_err().code, "missing");
        assert_eq!(in_turn(&slot, new, one).await.unwrap(), 2);
    }
}
