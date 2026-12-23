//! `shadow requests`: everything that waits for someone, whether it goes into a branch, to an
//! environment or into the trust log. `shadow request show`, `comment`, `reject` and `reopen`: one
//! of them, by its id.

use crate::term::{look, stdout_color};
use crate::workspace::{R, Workspace, err, err_help};
use crate::{Args, approve, hubaccount, out, switch, to_v};
use serde_json::{Value, json};
use shadow_deploy::comments::{self, About, Comment, is_id};
use shadow_deploy::requests;
use shadow_deploy::waiting::Waiting;
use shadow_tools::requestview::{self, Reader};

/// What `id` names: a merge request's number, a change to an environment's `req_..` or a trust
/// change's id. One that something else came before is named by what it goes on as.
pub(crate) async fn named(ws: &Workspace, a: &Args, id: &str) -> R<About> {
    if id.is_empty() {
        return Err(err("usage", "which one? `shadow requests` lists them, each with its id"));
    }
    let about = comments::named(ws.store.as_ref(), id, a.flag("env")).await?;
    newest(ws, about).await
}

/// The number of the merge request that `verb` is for: the other kinds have no such step.
pub(crate) async fn merge_request(ws: &Workspace, a: &Args, verb: &str, id: &str) -> R<u64> {
    match named(ws, a, id).await? {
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

/// Everything that waits for someone, or with an environment what waits for that.
pub(crate) async fn list(ws: &mut Workspace, a: &Args, which: &str, json: bool) -> R<u8> {
    if is_id(which) {
        return show(ws, a, which, &[], false, json).await;
    }
    let env = Some(which).filter(|e| !e.is_empty()).or(a.flag("env"));
    if let Some(env) = env
        && ws.envs.get(env).await?.is_none()
    {
        return Err(err("missing", format!("no environment {env}")));
    }
    let all = ws.envs.waiting(env).await?;
    let mut t: Vec<String> = all.iter().map(entry).collect();
    if !all.is_empty() {
        let page = ws.hub.as_ref().and_then(|h| hubaccount::page(&h.url, "/requests"));
        t.push(format!("read one: shadow request show <id>   approve one: shadow approve <id>{}", page.map(|p| format!("\nor on {p}")).unwrap_or_default()));
    }
    out(json, &if t.is_empty() { "(no open requests)".into() } else { t.join("\n\n") }, to_v(&all));
    Ok(0)
}

/// One of them, and how it goes on when people have approved it.
fn entry(w: &Waiting) -> String {
    let next = match &w.env {
        _ if !w.approved => return w.text(),
        Some(env) => approve::finish_with(env, &w.id),
        None => format!("shadow request merge {}", w.id),
    };
    format!("{}\n    go on: {next}", w.text())
}

/// Offer the changes of a branch: of the one that is named, or else of the one that the folder is
/// on. Other words are the title. Without any it has the message of the only change it brings.
pub(crate) async fn open(ws: &mut Workspace, a: &Args, words: &[String], json: bool) -> R<u8> {
    let target = a.flag("into").unwrap_or("main").to_string();
    let named = match words {
        [] => false,
        // One word that is no branch is one with a mistake in it.
        [one] if !one.contains(' ') => true,
        [first, ..] => ws.envs.cb.get_branch(first).await?.is_some(),
    };
    let here = a.flag("on").unwrap_or_else(|| ws.branch()).to_string();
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
    let page = ws.hub.as_ref().and_then(|h| hubaccount::page(&h.url, &format!("/requests/{}", r.n)));
    let mut v = to_v(&r);
    v["url"] = json!(page);
    let next = page.unwrap_or_else(|| format!("shadow request show {}", r.n));
    let look = look(ws);
    let mut lines = vec![look.done(&format!("Opened #{}  {}", r.n, r.title)), format!("  {next}")];
    if !json
        && r.source == ws.branch()
        && let Some((names, are)) = switch::not_saved_here(ws).await?
    {
        let then = format!("shadow save, then shadow request revise {}", r.n);
        lines.push(format!("  {} {names} {are} saved, and not in it: {then}", look.yellow("!")));
    }
    out(json, &lines.join("\n"), v);
    Ok(0)
}

/// What it goes on as, if something else came first. Says so.
pub async fn newest(ws: &Workspace, about: About) -> R<About> {
    let now = comments::newest(ws.store.as_ref(), &about).await?;
    if now != about {
        eprintln!("{}. It goes on as {}.", comments::after_what(ws.store.as_ref(), &about).await, now.id());
    }
    Ok(now)
}

/// Say something about it: `verb` is comment, ask, reject or reopen, `--about` the definition, or
/// the line of one (`chat.send:12`), that a comment is on.
pub(crate) async fn say(ws: &mut Workspace, a: &Args, verb: &str, about: &About, text: &str, json: bool) -> R<u8> {
    let mut c = Comment::by(&ws.identity, None, text);
    if let Some(on) = a.flag("about") {
        c = point(ws, about, on, c).await?;
    }
    let store = ws.store.clone();
    let store = store.as_ref();
    let what = about.said();
    let id = about.id();
    let (said, v) = match (verb, about) {
        ("ask", About::Request(n)) => {
            let next = format!("no agent can merge it until you say it is fine: shadow request looks-good {n}");
            (format!("asked for changes to {what}; {next}"), to_v(&requests::ask_changes(store, *n, c).await?))
        }
        ("comment", About::Request(n)) => (format!("commented on {what}"), to_v(&requests::comment(store, *n, c).await?)),
        ("comment", _) => (format!("commented on {what}"), to_v(&comments::comment(store, about, c).await?)),
        ("reject", _) => {
            let v = match about {
                About::Request(n) => to_v(&requests::reject(store, *n, c).await?),
                _ => to_v(&comments::reject(store, about, c).await?),
            };
            (format!("rejected {what}. To open it again: shadow reopen {id}"), v)
        }
        ("reopen", About::Request(n)) => (format!("{what} is open again"), to_v(&requests::reopen(store, *n, c).await?)),
        ("reopen", _) => (format!("{what} is open again"), to_v(&comments::reopen(store, about, c).await?)),
        _ => return Err(err("usage", format!("`shadow request {verb}` is for merge requests. To turn {what} down: shadow reject {id}"))),
    };
    out(json, &said, v);
    Ok(0)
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
pub(crate) async fn show(ws: &mut Workspace, a: &Args, id: &str, names: &[String], all: bool, json: bool) -> R<u8> {
    let about = named(ws, a, id).await?;
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    if json {
        out(json, "", requestview::data(&mut ws.envs, &about, &names).await?);
        return Ok(0);
    }
    let text = requestview::show(&mut ws.envs, &about, &names, all, Reader::Terminal { color: stdout_color() }).await?;
    out(json, &text, Value::Null);
    Ok(0)
}
