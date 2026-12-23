//! Something that waits for someone, to read as text: what it changes, what people said about it,
//! how it stands and how to go on. The terminal prints it, and agents get it over MCP. A small
//! merge request shows every diff, a large one its outline; names that were asked for their own.

use serde_json::{Value, json};
use shadow_core::error::ShadowError;
use shadow_core::short_hash;
use shadow_core::text::{self, plain};
use shadow_deploy::comments::{self, About, Comment, Verdict};
use shadow_deploy::compare::{Entry, Outline, is_page};
use shadow_deploy::env::Environments;
use shadow_deploy::propose::load_pending_trust;
use shadow_deploy::renew::as_of_now;
use shadow_deploy::requests::{self, Request, View};
use shadow_deploy::review::{data_lines, data_news, format_review};
use shadow_deploy::util::count;

type R<T> = Result<T, Box<ShadowError>>;

/// A request whose diffs show more lines than this shows its outline.
const WHOLE: usize = 400;

/// Who reads it, and so how they go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    /// With commands. `color`: the lines of a diff have one.
    Terminal { color: bool },
    /// With its tools. It can't approve anything, so it isn't told how.
    Agent,
}

impl Reader {
    fn merge(self, n: u64) -> String {
        match self {
            Reader::Terminal { .. } => format!("shadow request merge {n}"),
            Reader::Agent => format!("shadow_request_merge with request {n}"),
        }
    }

    fn revise(self, r: &Request) -> String {
        match self {
            Reader::Terminal { .. } => format!("shadow request revise {}", r.n),
            Reader::Agent => format!("shadow_request_merge with branch {}", r.source),
        }
    }

    fn approve(self, about: &About) -> Option<String> {
        match self {
            Reader::Terminal { .. } => Some(format!("shadow approve {}", about.id())),
            Reader::Agent => None,
        }
    }

    fn finish(self, env: &str, id: &str) -> String {
        match self {
            Reader::Terminal { .. } => format!("shadow env finish {env} {id}"),
            Reader::Agent => format!("shadow_request_promotion with env {env} and request {id}"),
        }
    }

    fn view(self, name: &str) -> String {
        match self {
            Reader::Terminal { .. } => format!("shadow view {name}"),
            Reader::Agent => format!("shadow_view {name}"),
        }
    }

    fn diffs(self, n: u64, name: &str) -> String {
        match self {
            Reader::Terminal { .. } => format!("read a diff: shadow request show {n} {name}   every diff: shadow request show {n} --all"),
            Reader::Agent => format!("read some diffs: shadow_requests with request {n} and names [\"{name}\"]"),
        }
    }
}

/// `about` as text. Of a merge request `names` shows the diffs of these alone, and `all` every one.
pub async fn show(envs: &mut Environments, about: &About, names: &[&str], all: bool, reader: Reader) -> R<String> {
    let mut t = match about {
        About::Request(n) if !names.is_empty() => {
            let entries = changed(envs, *n, names).await?;
            return Ok(entries.iter().map(|e| diff(e, reader)).collect::<Vec<_>>().join("\n\n"));
        }
        About::Request(n) => return merge_request(envs, *n, all, reader).await,
        About::Promotion { env, id } => vec![format_review(&envs.review(env, id).await?)],
        About::Trust(id) => {
            let (what, by, signed) = trust_change(envs, id).await?;
            let so_far = if signed.is_empty() { String::new() } else { format!(", approved by {}", signed.join(", ")) };
            vec![format!("{}\n\nasked for by {by}{so_far}", what.join("\n"))]
        }
    };
    t.extend(comments::read(envs.cb.store.as_ref(), about).await?.iter().map(comment));
    let approve = reader.approve(about).map(|c| format!("approve it: {c}"));
    let then = match about {
        About::Promotion { env, id } => Some(reader.finish(env, id)),
        _ => None,
    };
    let next = match (approve, then) {
        (Some(a), Some(b)) => format!("{a}   then: {b}"),
        (Some(a), None) => a,
        (None, Some(b)) => format!("once a person approved it: {b}"),
        (None, None) => "it counts once a person approved it".into(),
    };
    t.push(next);
    Ok(t.join("\n\n"))
}

/// The same for a program: everything about it.
pub async fn data(envs: &mut Environments, about: &About, names: &[&str]) -> R<Value> {
    let mut v = match about {
        About::Request(n) if !names.is_empty() => return Ok(json!(changed(envs, *n, names).await?)),
        About::Request(n) => {
            let trust = envs.trust().await?;
            let mut v = requests::view(&mut envs.cb, trust.as_deref(), *n).await?;
            v.checks = requests::checks(envs, &v).await?;
            return Ok(json!(v));
        }
        About::Promotion { env, id } => {
            let r = envs.review(env, id).await?;
            json!({ "request": r.request, "evidence": r.evidence, "matches": r.matches, "changes": r.intents, "takesBack": r.takes_back, "approvals": r.approvals })
        }
        About::Trust(id) => {
            let (what, by, signed) = trust_change(envs, id).await?;
            json!({ "id": id, "changes": what, "by": by, "approvedBy": signed })
        }
    };
    v["comments"] = json!(comments::read(envs.cb.store.as_ref(), about).await?);
    Ok(v)
}

/// What a change to who approves what says, who asked for it, and who signed it so far.
async fn trust_change(envs: &mut Environments, id: &str) -> R<(Vec<String>, String, Vec<String>)> {
    let missing = || Box::new(ShadowError::simple("missing", format!("no pending trust change {id}")));
    let trust = envs.trust().await?.ok_or_else(missing)?;
    let store = envs.cb.store.clone();
    let (se, _) = load_pending_trust(store.as_ref(), id).await?.ok_or_else(missing)?;
    let now = as_of_now(store.as_ref(), &se.entry).await?;
    let signed = trust.signed_so_far(&now, &se.sigs);
    Ok((trust.describe_change(&now), now["by"].as_str().unwrap_or_default().into(), signed))
}

async fn changed(envs: &mut Environments, n: u64, names: &[&str]) -> R<Vec<Entry>> {
    let trust = envs.trust().await?;
    let entries = requests::entries(&mut envs.cb, trust.as_deref(), n, None, names).await?;
    match names.iter().find(|x| !entries.iter().any(|e| e.name == **x)) {
        Some(name) => Err(Box::new(ShadowError::simple("missing", format!("request #{n} doesn't change {name}")))),
        None => Ok(entries),
    }
}

async fn merge_request(envs: &mut Environments, n: u64, all: bool, reader: Reader) -> R<String> {
    let trust = envs.trust().await?;
    let room = if all { usize::MAX } else { WHOLE };
    let (mut v, o) = requests::outline(&mut envs.cb, trust.as_deref(), n, None, room).await?;
    v.checks = requests::checks(envs, &v).await?;
    let mut t = vec![line(&v.request)];
    if !v.request.description.is_empty() {
        t.push(format!("\n{}", plain(&v.request.description)));
    }
    if !v.changes.is_empty() || v.request.docs().is_none() {
        t.push(format!("\n{}:", count(v.changes.len() as i64, "change")));
    }
    t.extend(v.changes.iter().map(|c| format!("  {}  {}  {}", short_hash(&c.id), plain(&c.author), plain(&c.intent))));
    t.extend(outline(&o, n, reader));
    t.extend(v.comments.iter().map(|c| format!("\n{}", comment(c))));
    t.extend(standing(&v, reader));
    Ok(t.join("\n"))
}

/// A merge request in a list: its number, how it stands, what it is and whose.
pub fn line(r: &Request) -> String {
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
    plain(&format!("#{:<4} {state:<8} {} -> {}  {}  by {}{asks}", r.n, r.source, r.target, r.title, r.author)).into()
}

/// What someone said, with what they decided and what it is about.
pub fn comment(c: &Comment) -> String {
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
    plain(&format!("{} {}{did}{on}{text}", c.at, c.author)).into()
}

/// Every diff when all of them were read, else a line per name and how to read one.
fn outline(o: &Outline, n: u64, reader: Reader) -> Vec<String> {
    let whole = o.names.iter().all(|e| e.code.is_some());
    let width = o.names.iter().map(|e| e.name.chars().count()).max().unwrap_or(0).min(60);
    let mut t = vec![];
    if !o.data.is_empty() {
        t.push("\nNew uses of data".into());
        t.extend(data_lines(&o.data).iter().map(|l| format!("  {l}")));
    }
    for (title, tests, pages) in [("Code", false, false), ("Docs", false, true), ("Tests", true, false)] {
        let some: Vec<&Entry> = o.names.iter().filter(|e| e.for_tests == tests && is_page(&e.name) == pages).collect();
        if some.is_empty() {
            continue;
        }
        t.push(format!("\n{title}"));
        if whole {
            t.extend(some.iter().map(|e| format!("{}\n", diff(e, reader))));
        } else {
            t.extend(some.iter().map(|e| format!("  {:<width$}  {}", text::line(&e.name), text::line(&said(e)))));
        }
    }
    if o.more_names > 0 {
        t.push(format!("  ... and {} more", o.more_names));
    }
    let some = text::line(&o.follows.iter().take(5).map(String::as_str).collect::<Vec<_>>().join(", "));
    match o.follows.len() {
        0 => {}
        1 => t.push(format!("\n1 only follows what changed: {some}")),
        k @ 2..=5 => t.push(format!("\n{k} only follow what changed: {some}")),
        k => t.push(format!("\n{k} only follow what changed: {some}, ..")),
    }
    if !whole && let Some(e) = o.names.first() {
        t.push(format!("\n{}", reader.diffs(n, &text::line(&e.name))));
    }
    t
}

/// What happened to a name, in a few words.
fn said(e: &Entry) -> String {
    let mut s = match (&e.before, &e.after) {
        (None, _) => format!("new, {}", count(e.added as i64, "line")),
        (_, None) => format!("removed, {}", count(e.removed as i64, "line")),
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
fn diff(e: &Entry, reader: Reader) -> String {
    let color = reader == Reader::Terminal { color: true };
    let mut t = vec![format!("{}  {}", text::line(&e.name), text::line(&said(e)))];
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
            let row = format!("  {} {:>4}  {}", l.op, l.b.or(l.a).unwrap_or(0), text::line(&text)).trim_end().to_string();
            t.push(match l.op.as_str() {
                "+" if color => format!("\x1b[32m{row}\x1b[0m"),
                "-" if color => format!("\x1b[31m{row}\x1b[0m"),
                _ => row,
            });
        }
        if s.more > 0 {
            t.push(format!("         .. {} more lines: {}", s.more, reader.view(&e.name)));
        }
    }
    t.join("\n")
}

/// How a merge request stands: conflicts, checks, approvals, and what to do next.
pub fn standing(v: &View, reader: Reader) -> Vec<String> {
    let mut t = vec![];
    for h in &v.held {
        t.push(format!("\nconflict: {} ({} ways)", h.name, h.candidates.len()));
    }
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
            n => format!("{} of {} pass", c.passed, count(n as i64, "test")),
        };
        t.push(format!("\nmerged into {} as it is now ({}): {code}, {tests}", v.request.target, short_hash(&c.against)));
        for f in &c.failing {
            let why = f.error.as_deref().map(|e| format!(": {}", e.replace('\n', "\n      "))).unwrap_or_default();
            t.push(format!("  fails{}: {}{why}", if f.new { " (new)" } else { "" }, f.name));
        }
    }
    if let Some(a) = &v.approval {
        let by = if a.approved_by.is_empty() { "nobody yet".to_string() } else { a.approved_by.join(", ") };
        t.push(format!("\napprovals: {} of {} ({by})", a.approved_by.len(), a.needed));
    }
    let r = &v.request;
    let ask = r.asks.first().filter(|_| r.state == "open");
    if let Some(ask) = ask {
        t.push(match ask.rev < r.revisions.len() {
            true => format!("\n{} asked for changes, and it was revised since", ask.by),
            false => format!("\n{} asked for changes: change {}, then {}", ask.by, r.source, reader.revise(r)),
        });
    }
    if v.source_moved == Some(true) {
        t.push(format!("\n{} has changes this request doesn't offer yet: {}", r.source, reader.revise(r)));
    }
    let approve = reader.approve(&About::Request(r.n)).filter(|_| v.approval.as_ref().is_some_and(|a| !a.covered) && v.held.is_empty() && v.todos.is_empty());
    match (&v.blocked, v.mergeable) {
        (Some(b), _) => t.push(format!("\ncan't merge yet: {b}{}", approve.map(|c| format!(": {c}")).unwrap_or_default())),
        (None, true) if ask.is_some() => t.push(format!("\na person can merge it as it is: {}", reader.merge(r.n))),
        (None, true) => t.push(format!("\nready: {}", reader.merge(r.n))),
        _ => {}
    }
    t
}
