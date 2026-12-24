//! `shadow merge`, `pick` and `back-out`: what others did comes to a branch, or goes off it again.
//! Where both sides changed a name, the branch keeps both versions until somebody saves the name as
//! it should be. An answer shows what the other side did to it, and which file to save then.

use crate::flags::quoted;
use crate::format::{format_edit, format_held};
use crate::saving::{Source, defined_in, folder, from_here, sources};
use crate::workspace::{R, Workspace, err};
use crate::{Args, out, switch, to_v};
use shadow_codebase::changes::authored_moves;
use shadow_codebase::{Change, EditResult, Held, Move, NsMap, PatchOp};
use shadow_core::text::line;
use shadow_deploy::look::Look;
use shadow_deploy::requests::title_of;
use shadow_lang::typecheck::list;
use shadow_tools::requestview::{joined, theirs, these};

/// Names of which an answer shows what the other side did, at most.
const SHOWN: usize = 5;

pub async fn command(ws: &mut Workspace, a: &Args, json: bool, branch: &str, look: &Look) -> R<u8> {
    let (cmd, named) = (a.pos[0].as_str(), a.pos.get(1).cloned().unwrap_or_default());
    let who = ws.identity.clone();
    let comes = Coming::of(ws, a, branch).await?;
    let into = comes.into.clone();
    let cb = &mut ws.envs.cb;
    let (r, what) = match (cmd, &comes.heads[..]) {
        ("merge", _) => (cb.merge(&named, &into, &who).await?, named.as_str()),
        ("pick", [change, ..]) => (cb.pick(change, &into, &who).await?, "that change"),
        _ => {
            let change = ws.envs.change_meant(&named).await?;
            (ws.envs.cb.back_out(&change, &into, a.on("with-dependents"), &who).await?, "that")
        }
    };
    let held = ws.envs.cb.held(&into).await?;
    let mut v = to_v(&r);
    v["held"] = to_v(&held);
    if json {
        out(json, "", v);
        return Ok(0);
    }
    let (met, before): (Vec<Held>, Vec<Held>) = held.into_iter().partition(|h| comes.changes.iter().any(|c| c.touches().contains_key(&h.name)));
    // Which of two versions a branch goes on with until somebody settles it is no news.
    let settled = |op: &PatchOp| !authored_moves(std::slice::from_ref(op)).iter().flat_map(Move::names).any(|n| met.iter().any(|h| h.name == n));
    let new = EditResult { ops: r.ops.iter().filter(|op| settled(op)).cloned().collect(), ..r.clone() };
    let more = !new.docs.is_empty() || !new.todos.is_empty() || !authored_moves(&new.ops).is_empty();
    let mut parts = vec![];
    if met.is_empty() || more {
        parts.push(vec![format_edit(&mut ws.envs.cb, look, &into, what, &new).await?]);
    }
    if !before.is_empty() && !r.noop {
        parts.push(vec![format_held(&mut ws.envs.cb, look, &before).await?]);
    }
    if !met.is_empty() {
        parts.extend(comes.both(ws, look, &met).await?);
        parts.push(settle(ws, look, &comes, &met, more).await?);
    } else if !r.noop {
        parts.extend(switch::next(ws, &comes.from, &into).map(|next| vec![format!("Next: {}", look.bold(&next))]));
    }
    out(json, &joined(parts), v);
    Ok(0)
}

/// What a command brings to a branch.
struct Coming {
    into: String,
    /// The branch that it comes from. Empty where it is a change alone.
    from: String,
    heads: Vec<String>,
    /// The changes that the branch doesn't have yet, oldest first.
    changes: Vec<Change>,
    /// The version that they come from.
    ns: NsMap,
}

impl Coming {
    async fn of(ws: &mut Workspace, a: &Args, branch: &str) -> R<Coming> {
        let named = a.pos.get(1).map_or("", String::as_str);
        let (into, from) = match a.pos[0].as_str() {
            "merge" => match (a.pos.get(2).map(String::as_str), a.flag("into")) {
                (Some(one), Some(other)) if one != other => {
                    return Err(err("usage", format!("a merge goes into one branch, and here are two: {} and {}", line(one), line(other))));
                }
                // Into the branch that the folder is on, unless it is that one.
                (one, other) => (one.or(other).unwrap_or(if named == branch { "main" } else { branch }), named),
            },
            "pick" => (a.flag("into").unwrap_or(branch), ""),
            _ => return Ok(Coming { into: branch.into(), from: String::new(), heads: vec![], changes: vec![], ns: NsMap::new() }),
        };
        let heads = if from.is_empty() {
            let meant = ws.envs.change_meant(named).await?;
            vec![ws.envs.cb.change_id(&meant).await?]
        } else {
            match ws.envs.cb.get_branch(from).await? {
                Some((ptr, _)) => ws.envs.cb.branch_heads(&ptr).await?,
                // The merge says so, and which there are.
                None => vec![],
            }
        };
        let cb = &mut ws.envs.cb;
        let changes = if heads.is_empty() { vec![] } else { cb.incoming(into, &heads).await? };
        let version = cb.ns_hash_of(if from.is_empty() { into } else { from }).await?;
        Ok(Coming { into: into.into(), from: from.into(), heads, changes, ns: cb.get_ns(&version).await? })
    }

    /// The names that both sides changed, and what the other one did to them.
    async fn both(&self, ws: &mut Workspace, look: &Look, met: &[Held]) -> R<Vec<Vec<String>>> {
        let names: Vec<String> = met.iter().map(|h| h.name.clone()).collect();
        let (from, did) = if self.from.is_empty() { ("that change", "it") } else { (&*self.from, &*self.from) };
        let shown = these(look, &names, 40);
        let head = format!("{} {} and {from} both changed {shown}. What {did} did:", look.yellow("!"), self.into);
        let mut parts = vec![vec![head]];
        let branch = if self.from.is_empty() { &self.into } else { &self.from };
        parts.extend(theirs(&mut ws.envs.cb, look, &self.ns, branch, &self.changes, &names[..names.len().min(SHOWN)]).await?);
        if names.len() > SHOWN {
            parts.push(vec![look.dim(&format!("and {} more: shadow changes {branch}", names.len() - SHOWN))]);
        }
        Ok(parts)
    }
}

/// How to have both sides' changes in one version, step by step. `more`: something else is new on
/// the branch too.
async fn settle(ws: &mut Workspace, look: &Look, comes: &Coming, met: &[Held], more: bool) -> R<Vec<String>> {
    let into = &comes.into;
    let (mut steps, mut names) = (vec![], vec![]);
    // The files of the folder may have it all already, but not those of another branch.
    steps.extend(switch::next(ws, &comes.from, into).filter(|_| more || into != ws.branch()));
    for h in met {
        match ws.envs.cb.held_library(h).await? {
            Some(what) => steps.push(what),
            None => names.push(line(&h.name)),
        }
    }
    let files = if into == ws.branch() || comes.from == ws.branch() { files_with(ws, &names) } else { vec![] };
    if !files.is_empty() {
        let inside: Vec<String> = files.iter().map(|(file, names)| format!("{} in {file}", these(look, names, 40))).collect();
        steps.push(format!("put both changes into {}", list(&inside)));
        steps.push(format!("shadow save {}", files.iter().map(|(file, _)| quoted(file)).collect::<Vec<_>>().join(" ")));
    } else if !names.is_empty() {
        steps.push(format!("save {} on {into} as {} should be", these(look, &names, 40), if names.len() == 1 { "it" } else { "they" }));
    }
    Ok(match &steps[..] {
        [one] => vec![format!("Next: {}", look.bold(one))],
        _ => std::iter::once("Next:".to_string()).chain(steps.iter().map(|s| format!("  {}", look.bold(s)))).collect(),
    })
}

/// The project's files that define some of these names, and which.
fn files_with(ws: &Workspace, names: &[String]) -> Vec<(String, Vec<String>)> {
    let its = |text: &str| defined_in(text).into_iter().filter(|n| names.contains(n)).collect::<Vec<_>>();
    let files = sources(&folder(ws)).into_iter().map(|path| (from_here(&path), std::fs::read_to_string(&path).unwrap_or_default()));
    files.map(|(file, text)| (file, its(&text))).filter(|(_, its)| !its.is_empty()).collect()
}

/// What a save or a pull says of the names in these files that the branch still has two versions of.
pub async fn still_open(ws: &mut Workspace, look: &Look, branch: &str, files: &[Source]) -> R<Vec<String>> {
    let held = ws.envs.cb.held(branch).await?;
    if held.is_empty() {
        return Ok(vec![]);
    }
    let mut lines = vec![];
    for file in files {
        let names = defined_in(&file.text);
        let its: Vec<&Held> = held.iter().filter(|h| names.contains(&h.name)).collect();
        for h in &its {
            let mut sides = vec![];
            for c in &h.candidates {
                if let Some(by) = ws.envs.cb.get_changes(std::slice::from_ref(&c.change)).await?.pop() {
                    sides.push(format!("\"{}\" by {}", title_of(&by.intent), look.who(&by.author)));
                }
            }
            lines.push(format!("  {} {} still has two versions on {branch}: {}", look.yellow("!"), h.name, list(&sides)));
        }
        if !its.is_empty() {
            let them = if its.len() == 1 { "it" } else { "them" };
            let how = match &*file.file {
                "-" => format!("saving {them} without other changes settles {them}"),
                name => format!("shadow save {}{} settles {them}, as the file has {them}", quoted(name), look.on(branch)),
            };
            lines.push(look.dim(&format!("    {how}")));
        }
    }
    Ok(lines)
}
