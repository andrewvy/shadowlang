//! `shadow requests`: what waits for someone, a line for each, and below it what it waits for.
//! `shadow request ls`: the merge requests alone, those that have ended too.

use crate::format::fitted;
use crate::requestcli::reader;
use crate::workspace::{R, Workspace, err, err_help};
use crate::{Args, approve, hubaccount, out, to_v};
use shadow_core::text::{counted, line};
use shadow_deploy::requests::{self, Request};
use shadow_deploy::waiting::Waiting;
use shadow_tools::requestview::{Reader, people};

/// Everything that waits, or what waits for environment `env`.
pub async fn waiting(ws: &mut Workspace, env: Option<&str>, json: bool) -> R<u8> {
    if let Some(env) = env
        && ws.envs.get(env).await?.is_none()
    {
        return Err(err("missing", format!("no environment {env}")));
    }
    let all = ws.envs.waiting(env).await?;
    out(json, &of_these(ws, &all).await?, to_v(&all));
    Ok(0)
}

/// Each of these, for people.
pub async fn of_these(ws: &mut Workspace, all: &[Waiting]) -> R<String> {
    let approvers = ws.envs.trust().await?.map(|t| t.human_principals()).unwrap_or_default();
    let mut lines = rows(&reader(ws, None), all, &approvers);
    match all.first() {
        None => lines.push("No open requests".into()),
        Some(first) => lines.push(more(ws, &first.id)),
    }
    Ok(lines.join("\n"))
}

/// `shadow request ls [--state open|merged|closed|all]`.
pub async fn merges(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let state = a.flag("state").unwrap_or("open");
    if !["open", "merged", "closed", "all"].contains(&state) {
        return Err(err_help("usage", format!("--state {state}: there is no such state"), "S0802", &["it is open, merged, closed or all"]));
    }
    let some = requests::list(ws.store.as_ref(), Some(state).filter(|s| *s != "all")).await?;
    let look = reader(ws, None).look;
    let row = |r: &Request| {
        let (did, by, at) = match (&r.merged, &r.closed) {
            (Some(m), _) => ("merged by ", &m.by, &m.at),
            (_, Some(d)) => (if d.rejected { "rejected by " } else { "closed by " }, &d.by, &d.at),
            _ => ("", &r.author, &r.created),
        };
        let who = look.dim(&format!("{did}{}", look.who(by)));
        vec![look.yellow(&format!("#{}", r.n)), line(&r.title), branches(&r.source, &r.target), who, look.dim(&look.ago(at))]
    };
    let mut lines = fitted(&look, some.iter().map(row).collect(), 1);
    match some.first() {
        None if state == "all" => lines = vec!["No requests".into()],
        None => lines = vec![format!("No {state} requests")],
        Some(first) => lines.push(more(ws, &first.n.to_string())),
    }
    out(json, &lines.join("\n"), to_v(&some));
    Ok(0)
}

/// How to read one of them, and the page that lists them.
fn more(ws: &Workspace, id: &str) -> String {
    let page = ws.hub.as_ref().and_then(|h| hubaccount::page(&h.url, "/requests")).map(|p| format!("\n{p}")).unwrap_or_default();
    format!("\n{}", reader(ws, None).look.dim(&format!("Read one: shadow request show {id}{page}")))
}

/// The branch that comes, and the one it goes into unless that is `main`.
fn branches(source: &str, target: &str) -> String {
    line(&if target == "main" { source.into() } else { format!("{source} → {target}") })
}

/// Merge requests, and after an empty line the changes to environments and to who approves what.
fn rows(to: &Reader, all: &[Waiting], approvers: &[String]) -> Vec<String> {
    let look = &to.look;
    let comments = |n: usize| if n == 0 { String::new() } else { look.dim(&counted(n, "comment")) };
    let whose = |w: &Waiting| [look.dim(&look.who(&w.by)), look.dim(&look.ago(&w.created)), comments(w.comments)];
    let merge = |w: &&Waiting| {
        let branches = w.source.iter().zip(&w.target).map(|(s, t)| branches(s, t)).collect();
        [vec![look.yellow(&format!("#{}", w.id)), line(&w.title), branches], whose(w).into()].concat()
    };
    let other = |w: &&Waiting| [vec![line(&w.title)], whose(w).into()].concat();
    let (merges, others): (Vec<&Waiting>, Vec<&Waiting>) = all.iter().partition(|w| w.kind == "merge");
    let rows = [fitted(look, merges.iter().map(merge).collect(), 1), fitted(look, others.iter().map(other).collect(), 0)];
    let mut lines = vec![];
    for (some, rows) in [merges, others].iter().zip(rows).filter(|(some, _)| !some.is_empty()) {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        for (w, row) in some.iter().zip(rows) {
            lines.push(row);
            lines.extend(waits(to, w, approvers).map(|what| format!("    {what}")));
        }
    }
    lines
}

/// What one of them waits for, and the command that goes on with it. None: it only has to be merged.
fn waits(to: &Reader, w: &Waiting, approvers: &[String]) -> Option<String> {
    let look = &to.look;
    let asked = |revised: bool| w.asks.iter().filter(|a| a.revised == revised).map(|a| a.by.clone()).collect::<Vec<_>>();
    let (wait, again) = (asked(false), asked(true));
    // Whoever asked looks again first.
    let looks = again.iter().any(|by| look.me.as_ref() == Some(by));
    let by = people(look, &w.approved_by);
    let mut says = vec![];
    if !wait.is_empty() {
        says.push(format!("{} asked for changes", people(look, &wait)));
    } else if !again.is_empty() {
        says.push(format!("revised since {} asked for changes", people(look, &again)));
    }
    let missing = w.needs.min - w.approved_by.len() as i64;
    match w.needs.min {
        _ if w.approved => says.push(format!("approved by {by}")),
        0 => {}
        n if by.is_empty() => says.push(format!("needs {}", counted(n as usize, "approval"))),
        // Theirs count, but someone else has to agree as well.
        _ if missing <= 0 => says.push(format!("approved by {by}, needs someone else's approval")),
        _ => says.push(format!("approved by {by}, needs {missing} more")),
    }
    let answers = [w.responsible.as_deref().unwrap_or(&w.by)];
    let command = match &w.env {
        _ if !wait.is_empty() || looks => None,
        None if w.approved => Some(format!("shadow request merge {}", w.id)),
        Some(env) if w.approved => Some(approve::finish_with(env, &w.id)),
        _ if w.needs.min > 0 && to.can_approve(approvers, &w.needs, &w.approved_by, &answers) => Some(format!("shadow approve {}", w.id)),
        _ => None,
    };
    // Its id has to stand somewhere.
    let command = command.or_else(|| (w.kind != "merge").then(|| format!("shadow request show {}", w.id)));
    let what = says.join(", ");
    match (what.is_empty(), command) {
        (true, command) => command,
        (_, None) => Some(what),
        (_, Some(command)) => Some(format!("{what}: {command}")),
    }
}
