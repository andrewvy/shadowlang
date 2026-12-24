//! `shadow log`, `shadow env ls` and `shadow branches`: a branch's changes with the environments
//! beside them, what each environment serves and each branch has, and how far that is from `main`,
//! or from the branch that `--on` names.

use crate::term::look;
use crate::workspace::{R, Workspace, err};
use crate::{Args, out, to_v};
use serde_json::{Value, json};
use shadow_deploy::lineage::{Lined, MAX_LINE, Place, Said};
use shadow_deploy::look::{Look, cut, fit, table, width, widths};
use shadow_deploy::requests::number_of;
use std::collections::HashSet;

/// A branch's newest changes, each with the version that it made. An environment is beside the
/// newest change that it has.
pub(crate) async fn log(ws: &mut Workspace, branch: &str, limit: usize, json: bool) -> R<u8> {
    beside(ws, Some(branch)).await?;
    if json {
        let all = ws.envs.cb.log(branch, limit).await?;
        out(json, "", to_v(&all));
        return Ok(0);
    }
    let line = ws.envs.line(branch, limit).await?;
    out(json, &drawn(&look(ws), branch, limit, &line), Value::Null);
    Ok(0)
}

/// A change on the line, or one that an environment has besides.
struct Row<'a> {
    /// How many changes were left out before it.
    skipped: usize,
    /// The branch and the environments that have it as their newest.
    beside: String,
    dot: String,
    said: &'a Said,
    /// The branch it is on, when that is another.
    on: String,
    ns: &'a str,
}

fn drawn(look: &Look, branch: &str, limit: usize, line: &Lined) -> String {
    if line.changes.is_empty() {
        return format!("{branch} has no changes yet");
    }
    // Many environments on one change still leave room for what the changes do.
    const BESIDE: usize = 28;
    let label = |names: Vec<String>| look.bold(&fit(&names, BESIDE));
    let mut rows = vec![];
    for (i, c) in line.changes.iter().enumerate() {
        let mut skipped = c.skipped;
        let (here, off): (Vec<_>, Vec<_>) = line.envs.iter().filter(|(_, x)| x.at.as_ref() == Some(&c.id)).partition(|(_, x)| x.ahead == Some(0));
        // Environments that have changes of their own, beside the newest that they share with the line.
        let mut versions = HashSet::new();
        for (_, x) in &off {
            if let (Some(ns), Some(said)) = (&x.ns, &x.newest)
                && versions.insert(ns)
            {
                let same = off.iter().filter(|(_, y)| y.ns.as_ref() == Some(ns)).map(|(env, _)| env.clone());
                let ahead = x.ahead.map(|n| format!(", {n} ahead")).unwrap_or_default();
                let deleted = if x.gone { " (deleted)" } else { "" };
                let on = x.branch.as_deref().map(|b| look.dim(&format!("{b}{deleted}{ahead}"))).unwrap_or_default();
                let dot = format!("{} {}", look.dim("│"), look.cyan("●"));
                rows.push(Row { skipped: std::mem::take(&mut skipped), beside: label(same.collect()), dot, said, on, ns });
            }
        }
        let first = (i == 0).then(|| branch.to_string());
        let beside = label(first.into_iter().chain(here.iter().map(|(env, _)| env.clone())).collect());
        let dot = if here.is_empty() { look.dim("○") } else { look.cyan("●") };
        rows.push(Row { skipped, beside, dot, said: &c.said, on: String::new(), ns: &c.ns });
    }
    let mut lines = laid_out(look, &rows);
    if line.more {
        // A Hub draws no more than these of it.
        let whole = if limit < MAX_LINE { "" } else { " --json" };
        lines.push(look.dim(&format!("older ones: --limit {}{whole}", limit * 2)));
    }
    let lost = line.envs.iter().filter(|(_, x)| x.ns.is_some() && x.at.is_none());
    lines.extend(lost.map(|(env, x)| look.dim(&format!("{env} is {}", stands(x, branch)))));
    lines.join("\n")
}

/// The rows as wide as the terminal. A narrow one gets them without who made each change, then
/// without when, before a title is cut to less than what tells it from the others.
fn laid_out(look: &Look, rows: &[Row]) -> Vec<String> {
    const TELLING: usize = 32;
    let tail = |r: &Row| {
        let number = number_of(&r.said.intent).map(|n| format!(" {}", look.dim(n))).unwrap_or_default();
        if r.on.is_empty() { number } else { format!("{number}  {}", r.on) }
    };
    let taken = |cells: &[Vec<String>]| widths(cells).iter().filter(|w| **w > 0).map(|w| w + 2).sum::<usize>();
    let before: Vec<Vec<String>> = rows.iter().map(|r| vec![r.beside.clone(), r.dot.clone()]).collect();
    let made = |r: &Row| vec![look.dim(&look.who(&r.said.author)), look.dim(&look.ago(&r.said.time)), look.version(r.ns)];
    let mut after: Vec<Vec<String>> = rows.iter().map(made).collect();
    let mut room = usize::MAX;
    if let Some(columns) = look.columns {
        let longest = rows.iter().map(|r| width(&r.said.title()) + width(&tail(r))).max().unwrap_or(0);
        let left = |after: &[Vec<String>]| columns.saturating_sub(taken(&before) + taken(after));
        for i in 0..2 {
            if left(&after) < longest.min(TELLING) {
                after.iter_mut().for_each(|r| r[i].clear());
            }
        }
        room = left(&after);
    }
    let row = |((r, mut cells), after): ((&Row, Vec<String>), Vec<String>)| {
        let tail = tail(r);
        cells.push(cut(&r.said.title(), room.saturating_sub(width(&tail)).max(TELLING / 2)) + &tail);
        cells.extend(after);
        cells
    };
    let cells: Vec<Vec<String>> = rows.iter().zip(before).zip(after).map(row).collect();
    let to_dot = widths(&cells).first().filter(|w| **w > 0).map_or(0, |w| w + 2);
    let mut lines = vec![];
    for (r, line) in rows.iter().zip(table(&cells).lines()) {
        if r.skipped > 0 {
            lines.push(format!("{}{}", " ".repeat(to_dot), look.dim(&format!("┆  {} more", r.skipped))));
        }
        lines.push(line.to_string());
    }
    lines
}

/// Every environment: the version it serves, the branch that has it, how far that is behind, and
/// what its newest change does.
pub(crate) async fn environments(ws: &mut Workspace, on: Option<&str>, json: bool) -> R<u8> {
    let (look, branch) = (look(ws), beside(ws, on).await?);
    let all = ws.envs.places(branch).await?;
    let trust = ws.envs.trust().await?;
    let strict = |env: &str| trust.as_ref().is_some_and(|t| t.rule(env).is_some());
    let row = |(env, x): &(String, Place)| match &x.ns {
        Some(ns) => vec![look.bold(env), look.version(ns), stands(x, branch), if strict(env) { "needs approval".into() } else { String::new() }],
        None => vec![look.bold(env), "nothing yet".into()],
    };
    let data = all.iter().map(
        |(env, x)| json!({ "env": env, "ns": x.ns, "strict": strict(env), "branch": x.branch, "branchDeleted": x.gone, "ahead": x.ahead, "behind": x.behind, "change": x.change() }),
    );
    let text = if all.is_empty() { "(no environments)".into() } else { with_changes(&look, all.iter().map(row).collect(), &all) };
    out(json, &text, data.collect());
    Ok(0)
}

/// The line of one environment among them, without what its changes need.
pub(crate) async fn head(ws: &mut Workspace, env: &str, on: Option<&str>) -> R<String> {
    let (look, branch) = (look(ws), beside(ws, on).await?);
    let all: Vec<_> = ws.envs.places(branch).await?.into_iter().filter(|(e, _)| e == env).collect();
    let row = |(env, x): &(String, Place)| match &x.ns {
        Some(ns) => vec![look.bold(env), look.version(ns), stands(x, branch)],
        None => vec![look.bold(env), "nothing yet".into()],
    };
    Ok(with_changes(&look, all.iter().map(row).collect(), &all))
}

/// Every branch: what it has now, and how far that is from `main` or from the one that `--on` names,
/// which comes first. The one that this folder works on has a mark. Those that are merged have done
/// what they were for, and are only named, unless `--all` is there.
pub(crate) async fn branches(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let (look, branch, here) = (look(ws), beside(ws, a.flag("on")).await?, ws.branch().to_string());
    let all = ws.envs.branch_places(branch).await?;
    let data: Value = all
        .iter()
        .map(|(b, x)| json!({ "branch": b, "here": *b == here, "ns": x.ns, "ahead": x.ahead, "behind": x.behind, "change": x.change(), "docsAhead": x.docs, "merged": x.merged }))
        .collect();
    let is_done = |(b, x): &(String, Place)| x.merged && *b != here && !a.on("all");
    let (done, shown): (Vec<_>, Vec<_>) = all.into_iter().partition(is_done);
    let row = |(b, x): &(String, Place)| {
        let stands = match x.ahead {
            _ if b == branch => String::new(),
            Some(0) if !x.docs => format!("{branch} has all of it"),
            _ if x.merged => format!("{branch} has all of it"),
            _ => x.stands().unwrap_or_default(),
        };
        let mark = match shown.len() + done.len() {
            1 => String::new(),
            _ if *b == here => look.green("* "),
            _ => "  ".into(),
        };
        vec![mark + &look.bold(b), x.ns.as_deref().map(|ns| look.version(ns)).unwrap_or_default(), stands]
    };
    let mut lines = vec![with_changes(&look, shown.iter().map(row).collect(), &shown)];
    if !done.is_empty() {
        let names: Vec<String> = done.iter().map(|(b, _)| b.clone()).collect();
        lines.push(look.dim(&format!("  merged: {}", look.names(&names, 10))));
        if branch == "main" {
            lines.push(look.dim(&format!("  shadow branch rm --merged deletes {}", if names.len() == 1 { "it" } else { "them" })));
        }
    }
    out(json, &lines.join("\n"), data);
    Ok(0)
}

/// The branch to compare with: `main`, or the one that `--on` names, which has to be there.
async fn beside<'a>(ws: &Workspace, on: Option<&'a str>) -> R<&'a str> {
    if let Some(branch) = on
        && ws.envs.cb.get_branch(branch).await?.is_none()
    {
        return Err(err("missing", format!("no branch named '{branch}'")));
    }
    Ok(on.unwrap_or("main"))
}

/// `main, 3 behind`, or the branch that it is on instead with what that has of its own.
fn stands(x: &Place, branch: &str) -> String {
    let deleted = if x.gone { " (deleted)" } else { "" };
    match (&x.branch, x.stands()) {
        (Some(on), Some(how)) => format!("{on}{deleted}, {how}"),
        // It parted from the branch before all that was read.
        (Some(on), None) => format!("{on}{deleted}"),
        (None, _) => format!("not in the last {MAX_LINE} changes of {branch}"),
    }
}

/// Columns for what the newest change does, to recognize it by.
const WIDE: usize = 60;

/// These rows as a table, with what the newest change of each does at their end, in what the
/// terminal has left for that.
pub(crate) fn with_changes(look: &Look, mut rows: Vec<Vec<String>>, all: &[(String, Place)]) -> String {
    let before: usize = widths(&rows).iter().filter(|w| **w > 0).map(|w| w + 2).sum();
    let room = look.columns.map_or(WIDE, |c| c.saturating_sub(before).clamp(WIDE / 3, WIDE));
    for (row, (_, x)) in rows.iter_mut().zip(all) {
        row.extend(x.change().map(|c| cut(&c, room)));
    }
    table(&rows)
}
