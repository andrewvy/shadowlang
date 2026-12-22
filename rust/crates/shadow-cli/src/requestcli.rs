//! `shadow request show`: a merge request to read in a terminal. A small one prints every diff,
//! a large one its outline; named definitions print their own diffs.

use crate::format::pad;
use crate::workspace::{R, Workspace, err};
use crate::{Args, out, to_v};
use shadow_core::short_hash;
use shadow_deploy::compare::{Entry, Outline};
use shadow_deploy::requests::{self, View};
use std::io::IsTerminal;

/// A request whose diffs show more lines than this prints its outline.
const WHOLE: usize = 400;

pub(crate) async fn show(ws: &mut Workspace, a: &Args, n: u64, line: &dyn Fn(&requests::Request) -> String, json: bool) -> R<u8> {
    let trust = ws.envs.trust().await?;
    let trust = trust.as_deref();
    let asked: Vec<&str> = a.pos.iter().skip(3).map(String::as_str).collect();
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
    t.push(format!("\n{} change(s):", v.changes.len()));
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
        k @ 1..=5 => t.push(format!("\n{k} only follow(s) what changed: {}", o.follows.join(", "))),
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
    for c in &v.comments {
        t.push(format!("\n{} {}{}: {}", c.at, c.author, c.name.as_deref().map(|n| format!(" on {n}")).unwrap_or_default(), c.text));
    }
    if !v.request.looks_good.is_empty() {
        t.push(format!("\nlooks good to {}", v.request.looks_good.join(", ")));
    }
    if let Some(c) = &v.checks {
        t.push(format!(
            "\nchecks on {} plus this request: {} definitions, {} that no longer check; tests {} of {} pass ({} ran, {} from the cache)",
            short_hash(&c.against),
            c.definitions,
            c.errors,
            c.passed,
            c.tests,
            c.ran,
            c.tests - c.ran
        ));
        for f in &c.failing {
            t.push(format!("  fails{}: {}{}", if f.new { " (new)" } else { "" }, f.name, f.error.as_deref().map(|e| format!(": {e}")).unwrap_or_default()));
        }
    }
    if let Some(a) = &v.approval {
        let by = if a.approved_by.is_empty() { "nobody yet".to_string() } else { a.approved_by.join(", ") };
        t.push(format!("\napprovals: {} of {} ({by})", a.approved_by.len(), a.needed));
    }
    if v.source_moved == Some(true) {
        t.push(format!("\n{} has changes this request doesn't offer yet: shadow request revise {}", v.request.source, v.request.n));
    }
    match (&v.blocked, v.mergeable) {
        (Some(b), _) => t.push(format!("\ncan't merge yet: {b}")),
        (None, true) => t.push(format!("\nready: shadow request merge {}", v.request.n)),
        _ => {}
    }
    t
}
