//! `shadow request ..`: the changes of a branch, offered for review. They are read, talked about,
//! revised, approved and merged, and so is everything else that waits for someone: a change to an
//! environment or to who approves what. `which` says how a command finds the one that it is about.

mod list;
pub(crate) mod offered;
mod which;

pub(crate) use list::{of_these, waiting};
pub(crate) use which::{newest, to_approve, which};

use crate::format::brought;
use crate::term::look;
use crate::workspace::{R, Workspace, err, err_help};
use crate::{Args, approve, approve_command, branchcli, hubaccount, out, switch, to_v};
use serde_json::{Value, json};
use shadow_codebase::DocMap;
use shadow_deploy::brings::titles;
use shadow_deploy::comments::{self, About, Comment, is_id};
use shadow_deploy::compare::docs_between;
use shadow_deploy::lineage::Said;
use shadow_deploy::requests::{self, Request, title_of};
use shadow_lang::diagnostics::close_matches;
use shadow_tools::requestview::{self, Reader};
use std::collections::HashSet;

/// What one can do with a request.
const VERBS: &[&str] = &["open", "ls", "show", "comment", "ask", "looks-good", "approve", "revise", "merge", "reject", "close", "reopen"];

/// What other tools call some of these.
const OTHER_VERBS: &[(&str, &str)] = &[
    ("create", "open"),
    ("new", "open"),
    ("list", "ls"),
    ("view", "show"),
    ("diff", "show"),
    ("update", "revise"),
    ("edit", "revise"),
    ("land", "merge"),
    ("ask-changes", "ask"),
    ("request-changes", "ask"),
    ("lgtm", "looks-good"),
    ("decline", "reject"),
];

pub(crate) async fn command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let Some((verb, words)) = a.pos[1..].split_first() else { return waiting(ws, a.flag("env"), json).await };
    match verb.as_str() {
        "open" => open(ws, a, words, json).await,
        "ls" => list::merges(ws, a, json).await,
        "show" => show(ws, a, words, json).await,
        "approve" => approve_command(ws, a, words, json).await,
        "merge" => merge(ws, a, words, json).await,
        "revise" => revise(ws, a, words, json).await,
        "comment" | "ask" | "looks-good" | "reject" | "close" | "reopen" => say(ws, a, verb, words, json).await,
        id if is_id(id) => show(ws, a, &a.pos[1..], json).await,
        other => {
            let other = shadow_core::text::line(other);
            let meant = OTHER_VERBS.iter().find(|(o, _)| *o == other).map(|(_, verb)| verb.to_string());
            let close = || close_matches(&other, &VERBS.iter().map(|v| v.to_string()).collect::<Vec<_>>()).into_iter().next();
            let help = meant.or_else(close).map(|verb| format!("there is `shadow request {verb}`"));
            let help = help.unwrap_or_else(|| "`shadow help request` says what there is".into());
            Err(err_help("usage", format!("there is no `shadow request {other}`"), "S0802", &[&help]))
        }
    }
}

/// Who reads what this says. `r`: the merge request that it is about.
fn reader(ws: &Workspace, r: Option<u64>) -> Reader {
    let page = |n| hubaccount::page(&ws.hub.as_ref()?.url, &format!("/requests/{n}"));
    Reader { look: look(ws), agent: false, page: r.and_then(page) }
}

/// The merge request that `verb` is for: the other kinds have no such step.
async fn merge_request(ws: &mut Workspace, a: &Args, verb: &str, words: &[String]) -> R<u64> {
    match which(ws, a, verb, words).await?.0 {
        About::Request(n) => Ok(n),
        About::Promotion { env, id } if verb == "merge" => {
            Err(err("usage", format!("{id} is a change to {env}. Once it is approved: {}", approve::finish_with(&env, &id))))
        }
        About::Trust(id) if verb == "merge" => {
            Err(err("usage", format!("{id} is a change to the trust log, and lands once it is approved: shadow approve {id}")))
        }
        other => Err(err("usage", format!("{verb} is for merge requests, and {} isn't one", other.id()))),
    }
}

/// Offer the changes of a branch: of the one that is named, or else of the one that the folder is
/// on. Other words are the title. Without any it has the message of the only change it brings.
async fn open(ws: &mut Workspace, a: &Args, words: &[String], json: bool) -> R<u8> {
    let target = a.flag("into").unwrap_or("main").to_string();
    let named = match words {
        [] => false,
        // One word that is no branch is one with a mistake in it.
        [one] if !one.contains(' ') => true,
        [first, ..] => ws.envs.cb.get_branch(first).await?.is_some(),
    };
    let here = which::branch(ws, a).to_string();
    let (source, title) = if named { (words[0].clone(), words[1..].join(" ")) } else { (here, words.join(" ")) };
    if source == target && !named {
        let help = "`shadow request open <branch>` offers one, and `shadow branches` lists them";
        return Err(err_help("usage", format!("this folder is on {target} itself, so say which branch to offer"), "S0801", &[help]));
    }
    if a.has("title") && !title.is_empty() {
        return Err(err("usage", format!("it has two titles: \"{title}\", and the one after --title")));
    }
    let title = a.flag("title").map_or(title, str::to_string);
    let o = requests::Opening { source, target, title, description: a.flag("description").unwrap_or_default().into() };
    let who = ws.identity.clone();
    let r = requests::open(&mut ws.envs.cb, &o, &who, None).await?;
    offered::note(ws, &r.source, Some(r.n));
    let to = reader(ws, Some(r.n));
    let mut v = to_v(&r);
    v["url"] = json!(to.page);
    let mut lines = vec![to.look.done(&said("Opened", &r))];
    if !json {
        lines.extend(offers(ws, &to, &r).await?);
    }
    out(json, &lines.join("\n"), v);
    Ok(0)
}

/// Offer what the branch has now.
async fn revise(ws: &mut Workspace, a: &Args, words: &[String], json: bool) -> R<u8> {
    let n = merge_request(ws, a, "revise", words).await?;
    let who = ws.identity.clone();
    let r = requests::revise(&mut ws.envs.cb, n, &who, None).await?;
    if json {
        out(json, "", to_v(&r));
        return Ok(0);
    }
    let to = reader(ws, Some(n));
    let mut lines = vec![to.look.done(&said("Revised", &r))];
    if let [.., was, is] = &r.revisions[..] {
        let cb = &mut ws.envs.cb;
        let had: HashSet<String> = cb.incoming(&r.target, &was.heads).await?.into_iter().map(|c| c.id).collect();
        let new = cb.incoming(&r.target, &is.heads).await?.into_iter().rev().filter(|c| !had.contains(&c.id));
        let new: Vec<Said> = new.map(|c| Said { author: c.author, intent: c.intent, time: c.time }).collect();
        lines.extend(titles(&to.look, '+', &new));
    }
    lines.extend(offers(ws, &to, &r).await?);
    out(json, &lines.join("\n"), Value::Null);
    Ok(0)
}

/// Where a request is read, and what the files of this folder have that it doesn't.
async fn offers(ws: &mut Workspace, to: &Reader, r: &Request) -> R<Vec<String>> {
    let mut lines = vec![format!("  {}", to.page.clone().unwrap_or_else(|| to.command("show", r)))];
    if r.source == ws.branch()
        && let Some((names, are)) = switch::not_saved_here(ws).await?
    {
        lines.push(format!("  {} {names} {are} saved, and not in it: shadow save, then {}", to.look.yellow("!"), to.command("revise", r)));
    }
    Ok(lines)
}

/// Merge it, once those who have to have approved it.
async fn merge(ws: &mut Workspace, a: &Args, words: &[String], json: bool) -> R<u8> {
    let n = merge_request(ws, a, "merge", words).await?;
    let who = ws.identity.clone();
    let (r, v) = match requests::land(&mut ws.envs, n, &who).await {
        Err(e) if e.code == "pending" => {
            let again = async |ws: &mut Workspace| requests::land(&mut ws.envs, n, &who).await;
            match approve::merge(ws, a, json, n, e, again).await? {
                Ok(merged) => merged,
                Err(code) => return Ok(code),
            }
        }
        // What is in its way and how to go on reads better than the error does.
        Err(e) if e.code == "conflict" && !json => {
            let (to, trust) = (reader(ws, Some(n)), ws.envs.trust().await?);
            let v = requests::view(&mut ws.envs.cb, trust.as_deref(), n).await?;
            let stands = requestview::standing(&mut ws.envs.cb, &v, &to).await?;
            eprintln!("{} can't merge yet\n\n{}", said("", &v.request).trim_start(), requestview::joined(stands));
            return Ok(1);
        }
        merged => merged?,
    };
    offered::note(ws, &r.source, None);
    let look = look(ws);
    let mut lines = vec![];
    match &r.merged {
        // Somebody was here before.
        Some(m) if v.get("note").is_some() => lines.push(look.done(&format!("#{n} is merged already, by {} {}", look.who(&m.by), look.ago(&m.at)))),
        Some(m) => {
            let cb = &mut ws.envs.cb;
            lines.push(look.done(&said("Merged", &r)));
            let ops = match &m.patch {
                Some(patch) => cb.get_patch(patch).await?.ops,
                None => vec![],
            };
            if m.patch.is_some() {
                lines.push(format!("  {} is now {}", r.target, look.bold_version(&m.result)));
            }
            let [was, is] = m.docs.clone().unwrap_or_default();
            let mut maps = [DocMap::default(), DocMap::default()];
            for (map, hash) in maps.iter_mut().zip([&was, &is]).filter(|(_, hash)| !hash.is_empty()) {
                *map = cb.get_doc_map(hash).await?;
            }
            lines.extend(brought(cb, &look, &ops, &docs_between(&maps[0], &maps[1]), &is).await?);
        }
        None => lines.push(look.done(&said("Merged", &r))),
    }
    if r.source != ws.branch() && !json {
        lines.extend(branchcli::when_done(ws, &r.source, &r.target).await?);
    }
    let next = switch::next(ws, &r.source, &r.target).map(|next| format!("\n\nNext: {}", look.bold(&next)));
    out(json, &(lines.join("\n") + &next.unwrap_or_default()), v);
    Ok(0)
}

/// `Merged #5  Say hello`.
fn said(did: &str, r: &Request) -> String {
    format!("{did} #{}  {}", r.n, shadow_core::text::line(&r.title))
}

/// Say something about it, or what is to become of it. With `--about` a comment is on a definition,
/// or on the line of one (`chat.send:12`).
pub(crate) async fn say(ws: &mut Workspace, a: &Args, verb: &str, words: &[String], json: bool) -> R<u8> {
    let (about, words) = which(ws, a, verb, words).await?;
    let mut c = Comment::by(&ws.identity, None, &words.join(" "));
    if let Some(on) = a.flag("about") {
        c = point(ws, &about, on, c).await?;
    }
    let (look, what) = (look(ws), called(ws, &about).await?);
    let (store, who) = (ws.store.clone(), ws.identity.clone());
    let (store, id) = (store.as_ref(), about.id());
    let again = format!("  To open it again: shadow reopen {id}");
    let (says, v) = match (verb, &about) {
        ("comment", About::Request(n)) => (vec![format!("Commented on {what}")], to_v(&requests::comment(store, *n, c).await?)),
        ("comment", _) => (vec![format!("Commented on {what}")], to_v(&comments::comment(store, &about, c).await?)),
        ("ask", About::Request(n)) => {
            let r = requests::ask_changes(store, *n, c).await?;
            let until = format!("  No agent can merge it until you say it is fine: shadow request looks-good {n}");
            (vec![format!("Asked for changes to {what}"), until], to_v(&r))
        }
        ("looks-good" | "close", About::Request(n)) => {
            if !c.text.trim().is_empty() {
                requests::comment(store, *n, c).await?;
            }
            match verb {
                "close" => (vec![format!("Closed {what}"), again], to_v(&requests::close(store, *n, &who).await?)),
                _ => (vec![format!("Looks good to you: {what}")], to_v(&requests::looks_good(store, *n, &who).await?)),
            }
        }
        ("reject", About::Request(n)) => (vec![format!("Rejected {what}"), again], to_v(&requests::reject(store, *n, c).await?)),
        ("reject", _) => (vec![format!("Rejected {what}"), again], to_v(&comments::reject(store, &about, c).await?)),
        ("reopen", About::Request(n)) => (vec![format!("Opened again: {what}")], to_v(&requests::reopen(store, *n, c).await?)),
        ("reopen", _) => (vec![format!("Opened again: {what}")], to_v(&comments::reopen(store, &about, c).await?)),
        _ => return Err(err("usage", format!("`shadow request {verb}` is for merge requests. To turn {id} down: shadow reject {id}"))),
    };
    if let (About::Request(n), "close" | "reject" | "reopen") = (&about, verb)
        && let Some((r, _)) = requests::get(store, *n).await?
    {
        offered::note(ws, &r.source, (verb == "reopen").then_some(*n));
    }
    let [first, rest @ ..] = &says[..] else { unreachable!("it says something") };
    out(json, &std::iter::once(look.done(first)).chain(rest.iter().cloned()).collect::<Vec<_>>().join("\n"), v);
    Ok(0)
}

/// Its id, and what it does.
async fn called(ws: &mut Workspace, about: &About) -> R<String> {
    let title = match about {
        About::Request(n) => requests::get(ws.store.as_ref(), *n).await?.map(|(r, _)| r.title),
        About::Promotion { env, id } => match ws.envs.pending(env, id).await? {
            Some(r) => Some(ws.envs.title(&r).await?),
            None => None,
        },
        About::Trust(id) => match (ws.envs.trust().await?, shadow_deploy::propose::load_pending_trust(ws.store.as_ref(), id).await?) {
            (Some(trust), Some((se, _))) => trust.describe_change(&se.entry).into_iter().next(),
            _ => None,
        },
    };
    let number = if matches!(about, About::Request(_)) { "#" } else { "" };
    let title = title.map(|t| format!("  {}", title_of(&t))).unwrap_or_default();
    Ok(format!("{number}{}{title}", about.id()))
}

/// The comment, on a definition as the request has it, or on one of its lines.
async fn point(ws: &mut Workspace, about: &About, on: &str, c: Comment) -> R<Comment> {
    let cb = &mut ws.envs.cb;
    let [before, after] = comments::versions(cb, about).await?;
    let (name, line) = match on.rsplit_once(':').map(|(name, k)| (name, k.parse::<u32>())) {
        Some((name, Ok(k))) => (name, Some(k)),
        _ => (on, None),
    };
    let of = if after.get(name).is_some() { &after } else { &before };
    let hash = of.get(name).cloned().ok_or_else(|| err("missing", format!("{} doesn't have {name}", about.said())))?;
    let quote = match line {
        Some(k) => Some(comments::line_of(cb, of, name, k).await?),
        None => None,
    };
    Ok(Comment { name: Some(name.into()), hash: Some(hash), line, quote, ..c })
}

/// What one does, what people said about it and how it stands.
pub(crate) async fn show(ws: &mut Workspace, a: &Args, words: &[String], json: bool) -> R<u8> {
    let (about, names) = which(ws, a, "show", words).await?;
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    if json {
        out(json, "", requestview::data(&mut ws.envs, &about, &names).await?);
        return Ok(0);
    }
    let to = reader(ws, if let About::Request(n) = about { Some(n) } else { None });
    let text = requestview::show(&mut ws.envs, &about, &names, a.on("all"), &to).await?;
    out(json, &text, Value::Null);
    Ok(0)
}
