//! `shadow request show`: a merge request to read in a terminal. A small one prints every diff,
//! a large one its outline; named definitions print their own diffs. `shadow comment`, `reject`
//! and `reopen`: what someone says about a merge request, a promotion or a trust change.

use crate::format::pad;
use crate::hublink::count;
use crate::workspace::{R, Workspace, err};
use crate::{Args, out, to_v};
use shadow_core::short_hash;
use shadow_deploy::comments::{self, About, Comment, Verdict};
use shadow_deploy::compare::{Entry, Outline};
use shadow_deploy::requests::{self, Request, View};
use shadow_deploy::review::{data_lines, data_news};
use std::io::IsTerminal;

/// A request whose diffs show more lines than this prints its outline.
const WHOLE: usize = 400;

/// What `id` names: a merge request's number, a promotion's `req_..` or a trust change's id. One that
/// something else came before is named by what it goes on as.
pub(crate) async fn named(ws: &Workspace, a: &Args, id: &str) -> R<About> {
    let n = id.trim_start_matches('#');
    if n.len() < 16
        && let Ok(n) = n.parse()
    {
        return Ok(About::Request(n));
    }
    if id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return newest(ws, About::Trust(id.into())).await;
    }
    let keys = match a.flag("env") {
        Some(env) => vec![format!("pending/{env}/{id}")],
        None => ws.store.list("pending/").await.map_err(|e| err("store", e.to_string()))?,
    };
    let env = keys.iter().find_map(|k| k.strip_prefix("pending/")?.strip_suffix(id)?.strip_suffix('/'));
    let env = env.ok_or_else(|| err("missing", format!("there is no request {id}")))?;
    newest(ws, About::promotion(env, id)).await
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
    let id = match about {
        About::Request(n) => n.to_string(),
        About::Promotion { id, .. } | About::Trust(id) => id.clone(),
    };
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
        _ => return Err(err("usage", format!("{verb} takes the number of a merge request"))),
    };
    out(json, &said, v);
    Ok(0)
}

/// The comment, on a definition as the request has it, or on one of its lines.
async fn point(ws: &mut Workspace, about: &About, on: &str, c: Comment) -> R<Comment> {
    let cb = &mut ws.envs.cb;
    let (before, after) = comments::versions(cb, about).await?;
    let (name, line) = match on.rsplit_once(':').map(|(name, k)| (name, k.parse::<u32>())) {
        Some((name, Ok(k))) => (name, Some(k)),
        _ => (on, None),
    };
    let ns = if after.contains_key(name) { &after } else { &before };
    let hash = ns.get(name).cloned().ok_or_else(|| err("missing", format!("{} doesn't have {name}", about.said())))?;
    let quote = match line {
        Some(k) => Some(comments::line_of(cb, ns, name, k).await?),
        None => None,
    };
    Ok(Comment { name: Some(name.into()), hash: Some(hash), line, quote, ..c })
}

/// A request in a list: its number, how it stands, what it is and whose.
pub(crate) fn line(r: &Request) -> String {
    let state = match &r.closed {
        Some(d) if d.rejected => "rejected",
        _ => &r.state,
    };
    // Who asked for changes reads it again once it is revised.
    let (again, wait): (Vec<_>, Vec<_>) = r.asks.iter().filter(|_| r.state == "open").partition(|a| a.rev < r.revisions.len());
    let names = |xs: Vec<&requests::Ask>| xs.iter().map(|a| a.by.as_str()).collect::<Vec<_>>().join(", ");
    let mut asks = String::new();
    if !wait.is_empty() {
        asks.push_str(&format!("  changes asked for by {}", names(wait)));
    }
    if !again.is_empty() {
        asks.push_str(&format!("  revised for {}", names(again)));
    }
    format!("#{:<4} {state:<8} {} -> {}  {}  by {}{asks}", r.n, r.source, r.target, r.title, r.author)
}

/// What someone said, with what they decided and what it is about.
pub(crate) fn comment(c: &Comment) -> String {
    let did = match c.verdict {
        Some(Verdict::Changes) => " asked for changes",
        Some(Verdict::Rejected) => " rejected it",
        Some(Verdict::Reopened) => " opened it again",
        Some(Verdict::Done) => " carried it out",
        Some(Verdict::Renewed) => " changed something else first, and it goes on as",
        Some(Verdict::Renews) => " changed something else first, and this goes on from",
        Some(Verdict::Overtaken) => " changed something else first",
        None => "",
    };
    let line = c.line.map(|k| format!(":{k}")).unwrap_or_default();
    let on = c.name.as_deref().map(|n| format!(" on {n}{line}")).unwrap_or_default();
    let text = if c.text.is_empty() { String::new() } else { format!(": {}", c.text) };
    format!("{} {}{did}{on}{text}", c.at, c.author)
}

pub(crate) async fn show(ws: &mut Workspace, a: &Args, n: u64, asked: &[String], json: bool) -> R<u8> {
    let trust = ws.envs.trust().await?;
    let trust = trust.as_deref();
    let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
    if !asked.is_empty() {
        let entries = requests::entries(&mut ws.envs.cb, trust, n, None, &asked).await?;
        if let Some(name) = asked.iter().find(|x| !entries.iter().any(|e| e.name == **x)) {
            return Err(err("missing", format!("request #{n} doesn't change {name}")));
        }
        let text: Vec<String> = entries.iter().map(|e| diff(e, colored())).collect();
        out(json, &text.join("\n\n"), to_v(&entries));
        return Ok(0);
    }
    if json {
        let mut v = requests::view(&mut ws.envs.cb, trust, n).await?;
        v.checks = requests::checks(&mut ws.envs, &v).await?;
        out(json, "", to_v(&v));
        return Ok(0);
    }
    let room = if a.on("all") { usize::MAX } else { WHOLE };
    let (mut v, o) = requests::outline(&mut ws.envs.cb, trust, n, None, room, None).await?;
    v.checks = requests::checks(&mut ws.envs, &v).await?;
    let mut t = vec![line(&v.request)];
    if !v.request.description.is_empty() {
        t.push(format!("\n{}", v.request.description));
    }
    t.push(format!("\n{}:", count(v.changes.len(), "change")));
    t.extend(v.changes.iter().map(|c| format!("  {}  {}  {}", short_hash(&c.id), c.author, c.intent)));
    t.extend(names(&o, n));
    t.extend(standing(&v));
    out(json, &t.join("\n"), serde_json::Value::Null);
    Ok(0)
}

fn colored() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

/// Every diff when all of them were read, else a line per name and how to read one.
fn names(o: &Outline, n: u64) -> Vec<String> {
    let whole = o.names.iter().all(|e| e.code.is_some());
    let width = o.names.iter().map(|e| e.name.chars().count()).max().unwrap_or(0).min(60);
    let mut t = vec![];
    if !o.data.is_empty() {
        t.push("\nNew uses of data".into());
        t.extend(data_lines(&o.data).iter().map(|l| format!("  {l}")));
    }
    for (title, tests) in [("Code", false), ("Tests", true)] {
        let some: Vec<&Entry> = o.names.iter().filter(|e| e.for_tests == tests).collect();
        if some.is_empty() {
            continue;
        }
        t.push(format!("\n{title}"));
        if whole {
            t.extend(some.iter().map(|e| format!("{}\n", diff(e, colored()))));
        } else {
            t.extend(some.iter().map(|e| format!("  {}  {}", pad(&e.name, width), said(e))));
        }
    }
    if o.more_names > 0 {
        t.push(format!("  ... and {} more", o.more_names));
    }
    match o.follows.len() {
        0 => {}
        1 => t.push(format!("\n1 only follows what changed: {}", o.follows[0])),
        k @ 2..=5 => t.push(format!("\n{k} only follow what changed: {}", o.follows.join(", "))),
        k => t.push(format!("\n{k} only follow what changed: {}, ..", o.follows[..5].join(", "))),
    }
    if !whole && let Some(e) = o.names.first() {
        t.push(format!("\nread a diff: shadow request show {n} {}   every diff: shadow request show {n} --all", e.name));
    }
    t
}

/// What happened to a name, in a few words.
fn said(e: &Entry) -> String {
    let mut s = match (&e.before, &e.after) {
        (None, _) => format!("new, {} lines", e.added),
        (_, None) => format!("removed, {} lines", e.removed),
        _ => format!("+{} -{}", e.added, e.removed),
    };
    if let Some(from) = &e.renamed_from {
        s.push_str(&format!(", renamed from {from}"));
    }
    if e.before.is_some() && !e.effects_added.is_empty() {
        s.push_str(&format!(", now uses {}", e.effects_added.join(", ")));
    }
    if !e.effects_removed.is_empty() {
        s.push_str(&format!(", no longer uses {}", e.effects_removed.join(", ")));
    }
    if let Some(does) = e.data.as_ref().and_then(|d| data_news(d, e.data_was.as_ref())) {
        s.push_str(&format!(", {does}"));
    }
    if e.tests == Some(0) {
        s.push_str(", no test reaches it");
    }
    s
}

/// One name's diff: numbered lines, with the ones that stayed the same folded away.
fn diff(e: &Entry, color: bool) -> String {
    let mut t = vec![format!("{}  {}", e.name, said(e))];
    let some = e.tested_by.len().min(5);
    if some > 0 {
        let more = e.tests.unwrap_or(some).max(some) - some;
        t[0].push_str(&format!(", tested by {}{}", e.tested_by[..some].join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
    }
    for s in e.code.iter().flatten() {
        if s.folded {
            t.push(format!("         .. {} lines the same", s.lines.len() + s.more));
            continue;
        }
        for l in &s.lines {
            let text: String = l.s.iter().map(|b| b.t.as_str()).collect();
            let row = format!("  {} {:>4}  {text}", l.op, l.b.or(l.a).unwrap_or(0)).trim_end().to_string();
            t.push(match l.op.as_str() {
                "+" if color => format!("\x1b[32m{row}\x1b[0m"),
                "-" if color => format!("\x1b[31m{row}\x1b[0m"),
                _ => row,
            });
        }
        if s.more > 0 {
            t.push(format!("         .. {} more lines: shadow view {}", s.more, e.name));
        }
    }
    t.join("\n")
}

/// Where the request stands: conflicts, what people said, checks, approvals, and what to do next.
fn standing(v: &View) -> Vec<String> {
    let mut t = vec![];
    for h in &v.held {
        t.push(format!("\nconflict: {} ({} ways)", h.name, h.candidates.len()));
    }
    t.extend(v.comments.iter().map(|c| format!("\n{}", comment(c))));
    if !v.request.looks_good.is_empty() {
        t.push(format!("\nlooks good to {}", v.request.looks_good.join(", ")));
    }
    if let Some(c) = &v.checks {
        let code = match c.errors {
            0 => "everything checks".to_string(),
            1 => "1 definition no longer checks".to_string(),
            n => format!("{n} definitions no longer check"),
        };
        let tests = match c.tests {
            0 => "no tests".to_string(),
            1 if c.passed == 1 => "its test passes".to_string(),
            n if c.passed == n => format!("all {n} tests pass"),
            n => format!("{} of {} pass", c.passed, count(n, "test")),
        };
        t.push(format!("\nmerged into {} as it is now ({}): {code}, {tests}", v.request.target, short_hash(&c.against)));
        for f in &c.failing {
            t.push(format!("  fails{}: {}{}", if f.new { " (new)" } else { "" }, f.name, f.error.as_deref().map(|e| format!(": {e}")).unwrap_or_default()));
        }
    }
    if let Some(a) = &v.approval {
        let by = if a.approved_by.is_empty() { "nobody yet".to_string() } else { a.approved_by.join(", ") };
        t.push(format!("\napprovals: {} of {} ({by})", a.approved_by.len(), a.needed));
    }
    let ask = v.request.asks.first().filter(|_| v.request.state == "open");
    if let Some(ask) = ask {
        t.push(match ask.rev < v.request.revisions.len() {
            true => format!("\n{} asked for changes, and it was revised since", ask.by),
            false => format!("\n{} asked for changes: change {}, then shadow request revise {}", ask.by, v.request.source, v.request.n),
        });
    }
    if v.source_moved == Some(true) {
        t.push(format!("\n{} has changes this request doesn't offer yet: shadow request revise {}", v.request.source, v.request.n));
    }
    match (&v.blocked, v.mergeable) {
        (Some(b), _) => t.push(format!("\ncan't merge yet: {b}")),
        (None, true) if ask.is_some() => t.push(format!("\na person can merge it as it is: shadow request merge {}", v.request.n)),
        (None, true) => t.push(format!("\nready: shadow request merge {}", v.request.n)),
        _ => {}
    }
    t
}
