//! `shadow branch rm` and `shadow branch restore`: deleting branches, and bringing them back. What
//! may go is decided in [`shadow_deploy::branches`], here or by the project's Hub.

use crate::flags::quoted;
use crate::standing::{self, with_changes};
use crate::term::look;
use crate::workspace::{R, Workspace, err_help};
use crate::{Args, out, switch, to_v};
use serde_json::{Value, json};
use shadow_core::text::{counted, line};
use shadow_deploy::branches::{Deleted, Which, check_name, delete, is_done, restore};
use shadow_deploy::brings::titles;
use shadow_deploy::compare::History;
use shadow_deploy::lineage::{Place, Said};
use shadow_deploy::look::Look;
use shadow_lang::typecheck::list;
use std::collections::HashMap;

pub async fn command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let words = &a.pos[1..];
    match words.first().map(String::as_str) {
        None | Some("ls") => standing::branches(ws, a, json).await,
        Some("rm" | "delete" | "remove") => remove(ws, &words[1..], a.on("merged"), json).await,
        Some("restore") => match words.get(1) {
            Some(name) => back(ws, name, words.get(2).unwrap_or(name), json).await,
            None => deleted(ws, json).await,
        },
        Some(other) => {
            let help = format!("`shadow switch {}` goes to that branch, or makes it", quoted(other));
            Err(err_help("usage", format!("there is no `shadow branch {}`", line(other)), "S0802", &[&help, "`shadow help branch` shows what there is"]))
        }
    }
}

/// `shadow branch rm <branch>..`, or `--merged` for all that `main` has everything of.
async fn remove(ws: &mut Workspace, names: &[String], merged: bool, json: bool) -> R<u8> {
    let (look, here, me) = (look(ws), ws.branch().to_string(), ws.identity.clone());
    if names.is_empty() != merged {
        let help = ["`shadow branch rm louder` deletes one", "`shadow branch rm --merged` deletes all that main has everything of"];
        return Err(err_help("usage", if merged { "name branches, or say `--merged`" } else { "name the branches to delete" }, "S0801", &help));
    }
    if here != "main" && names.contains(&here) {
        return Err(err_help("usage", format!("this folder is on {here}"), "S0801", &["`shadow switch main` goes to main first"]));
    }
    // Asked while the branches are still there to compare with.
    let unsaved = switch::not_saved_on(ws, (!merged).then_some(names)).await?;
    let which = if merged { Which::MergedBut(vec![here.clone()]) } else { Which::These(names.to_vec()) };
    let mut done = delete(&mut ws.envs, &which, &me).await?;
    if done.deleted.is_empty() && names.len() == 1 && done.kept.len() == 1 {
        return Err(done.kept.remove(0).1);
    }

    let mut lines = said(&look, &done.deleted, &unsaved);
    for (branch, why) in &done.kept {
        let why = if merged && *branch == here { "this folder is on it" } else { &why.text };
        lines.push(format!("  {} {} stays: {why}", look.yellow("!"), look.bold(branch)));
    }
    if lines.is_empty() {
        lines.push("Nothing to delete: no branch is merged".into());
    }
    out(json, &lines.join("\n"), done.to_json());
    Ok(u8::from(!merged && !done.kept.is_empty()))
}

/// What went, those of which `main` has everything in one line. `unsaved`: what somebody wrote for a
/// branch here and never saved.
fn said(look: &Look, deleted: &[Deleted], unsaved: &HashMap<String, (String, &'static str)>) -> Vec<String> {
    let still = |d: &Deleted| {
        let (what, are) = unsaved.get(&d.branch)?;
        let comes = if *are == "isn't" { "comes" } else { "come" };
        Some(format!("  {} {what} {are} saved to {}, and {comes} back with it", look.yellow("!"), d.branch))
    };
    let (gone, had): (Vec<&Deleted>, Vec<&Deleted>) = deleted.iter().partition(|d| d.lost.is_empty() && d.docs.is_empty());
    let mut lines = vec![];
    match gone[..] {
        [] => {}
        [one] => lines.push(look.done(&format!("Deleted {}, main has all of it", look.bold(&one.branch)))),
        _ => {
            let names: Vec<String> = gone.iter().map(|d| d.branch.clone()).collect();
            let start = format!("Deleted {} branches that main has all of: ", names.len());
            lines.push(look.done(&(start.clone() + &look.names(&names, 2 + start.len()))));
        }
    }
    lines.extend(gone.iter().filter_map(|d| still(d)));
    for d in had {
        let name = look.bold(&d.branch);
        if d.lost.is_empty() {
            lines.push(look.done(&format!("Deleted {name}, with docs that main doesn't have: {}", look.names(&d.docs, 48 + d.branch.len()))));
        } else {
            lines.push(look.done(&format!("Deleted {name}, with {} that main doesn't have:", counted(d.lost.len(), "change"))));
            lines.extend(titles(look, '-', &d.lost));
        }
        if !d.served.is_empty() {
            let serve = if d.served.len() == 1 { "serves" } else { "serve" };
            lines.push(format!("  {} {serve} it, and nothing changes there", list(&d.served)));
        }
        lines.extend(still(d));
        lines.push(look.dim(&format!("  shadow branch restore {} brings it back", quoted(&d.branch))));
    }
    lines
}

/// How to delete a branch that has done what it was for: `into` has all of it.
pub async fn when_done(ws: &mut Workspace, name: &str, into: &str) -> R<Option<String>> {
    let trust = ws.envs.trust().await?;
    let done = is_done(&mut ws.envs.cb, trust.as_deref(), name, into).await?;
    Ok(done.then(|| look(ws).dim(&format!("  shadow branch rm {0} deletes {0}, {into} has all of it", quoted(name)))))
}

/// `shadow branch restore <branch> [<new name>]`.
async fn back(ws: &mut Workspace, name: &str, to: &str, json: bool) -> R<u8> {
    let (look, me) = (look(ws), ws.identity.clone());
    if to != name {
        check_name(to)?;
    }
    let ptr = restore(&mut ws.envs, name, to, &me).await?;
    let renamed = if to == name { String::new() } else { format!(" as {}", look.bold(to)) };
    let mut lines = vec![look.done(&format!("{} is back{renamed}, at {}", look.bold(name), look.version(&ptr.ns)))];
    if to != ws.branch() {
        lines.push(look.dim(&format!("  shadow switch {} goes to it", quoted(to))));
    }
    out(json, &lines.join("\n"), json!({ "branch": to, "was": name, "ns": ptr.ns }));
    Ok(0)
}

/// The branches that can be brought back, the one that was deleted last first.
async fn deleted(ws: &mut Workspace, json: bool) -> R<u8> {
    let (look, all) = (look(ws), ws.envs.cb.all_gone().await?);
    let mut past = History::default();
    past.read(&ws.envs.cb, &all.iter().filter_map(|g| g.ptr.head.clone()).collect::<Vec<_>>()).await;
    let mut places = vec![];
    for g in &all {
        let newest = match &g.ptr.head {
            Some(h) => past.patch(&ws.envs.cb, h).await,
            None => None,
        };
        let newest = newest.map(|p| Said { author: p.author.clone(), intent: p.intent.clone(), time: p.time.clone() });
        places.push((g.branch.clone(), Place { ns: Some(g.ptr.ns.clone()), newest, ..Place::default() }));
    }
    let when = |at: &str, by: &str| look.dim(&format!("deleted {} by {}", look.ago(at), look.who(by)));
    let rows = all.iter().map(|g| vec![look.bold(&g.branch), look.version(&g.ptr.ns), when(&g.at, &g.by)]).collect();
    let text = if all.is_empty() { "No branch was deleted".into() } else { with_changes(&look, rows, &places) };
    let data: Vec<Value> =
        all.iter().zip(&places).map(|(g, (_, x))| json!({ "branch": g.branch, "ns": g.ptr.ns, "by": g.by, "at": g.at, "change": x.change() })).collect();
    out(json, &text, to_v(&data));
    Ok(0)
}
