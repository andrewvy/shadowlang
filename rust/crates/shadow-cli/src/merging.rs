//! `shadow merge`, `pick` and `back-out`: what others did comes to a branch, or goes off it again,
//! and into the files of the folder that works on it. Where both sides changed a name, the branch
//! keeps both versions until somebody saves the name as it should be. A file that has it gets both
//! for that ([`crate::marks`]). Where there is none, an answer shows what the other side did.

use crate::flags::quoted;
use crate::format::{format_edit, format_held};
use crate::marks::Marks;
use crate::requestcli::offered;
use crate::saving::{self, Brought, Source, all_of, bring_to, defined_in, folder, from_here, left_to, not_here, project, sources, told};
use crate::workspace::{Error, R, Workspace, err, err_help};
use crate::{Args, out, switch, to_v};
use shadow_codebase::changes::authored_moves;
use shadow_codebase::{Change, EditResult, Held, Move, NsMap, PatchOp};
use shadow_core::text::line;
use shadow_deploy::look::Look;
use shadow_lang::typecheck::list;
use shadow_tools::requestview::{joined, theirs, these};
use shadow_tools::saved::{self, Bring, Came, Pulling};

/// Names of which an answer shows what the other side did, at most.
const SHOWN: usize = 5;

pub async fn command(ws: &mut Workspace, a: &Args, json: bool, branch: &str, look: &Look) -> R<u8> {
    let (cmd, named) = (a.pos[0].as_str(), a.pos.get(1).cloned().unwrap_or_default());
    let who = ws.identity.clone();
    let comes = Coming::of(ws, a, branch).await?;
    let into = comes.into.clone();
    let files = comes.files(ws)?;
    comes.leaves_main_whole(ws, &named).await?;
    let offered = offered::ask(ws, &into, json);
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
    let (got, failed) = match r.noop || files.is_empty() {
        true => (None, None),
        false => comes.bring(ws, &files, &who).await.map_or_else(|e| (None, Some(e)), |got| (Some(got), None)),
    };
    let mut v = to_v(&r);
    v["held"] = to_v(&held);
    let marks = got.as_ref().map(|got| Marks::of(&files, &got.pull)).unwrap_or_default();
    let mut first = vec![];
    if let Some(got) = &got {
        v["files"] = told(ws, look, &into, &files.iter().collect::<Vec<_>>(), &got.pull, false).1.into();
        first.extend(have_it(ws, look, &files, got));
        first.extend(marks.kept(look));
        first.extend(files.iter().zip(&got.pull.files).flat_map(|(f, got)| left_to(look, &into, &f.file, got, (false, false))));
        first.extend(got.besides(look, &into));
        first.extend(not_here(look, &into, &got.pull));
    }
    if let Some(e) = &failed {
        v["filesError"] = e.to_json();
    }
    let (met, before): (Vec<Held>, Vec<Held>) = held.into_iter().partition(|h| comes.changes.iter().any(|c| c.touches().contains_key(&h.name)));
    let is_open = !met.is_empty() || marks.is_open() || failed.is_some() || got.iter().flat_map(|got| &got.pull.files).any(|f| !f.both.is_empty());

    // Which of two versions a branch goes on with until somebody settles it is no news.
    let settled = |op: &PatchOp| !authored_moves(std::slice::from_ref(op)).iter().flat_map(Move::names).any(|n| met.iter().any(|h| h.name == n));
    let new = EditResult { ops: r.ops.iter().filter(|op| settled(op)).cloned().collect(), ..r.clone() };
    let more = !new.docs.is_empty() || !new.todos.is_empty() || !authored_moves(&new.ops).is_empty();
    if met.is_empty() || more {
        first.insert(0, format_edit(&mut ws.envs.cb, look, &into, what, &new).await?);
    }
    let mut parts = vec![first];
    if !before.is_empty() && !r.noop {
        parts.push(vec![format_held(&mut ws.envs.cb, look, &before).await?]);
    }
    parts.push(marks.says(look));
    let in_files = marks.held();
    let open: Vec<Held> = met.iter().filter(|h| !in_files.contains(&*h.name)).cloned().collect();
    if !open.is_empty() {
        parts.extend(comes.both(ws, look, &open).await?);
    }
    let is_written = failed.is_none();
    parts.extend(failed.map(|e| not_in_files(look, &e)));
    if !open.is_empty() || !met.is_empty() && got.is_none() {
        parts.push(settle(ws, look, &comes, (&open, &marks), (more, is_written)).await?);
    } else if marks.is_open() {
        parts.push(marks.next(look, "shadow save").into_iter().collect());
    } else if !r.noop && is_written {
        // Its request doesn't have this either.
        let next = if got.is_some() { None } else { switch::next(ws, &comes.from, &into) };
        match next {
            Some(next) => parts.push(vec![format!("Next: {}", look.bold(&next))]),
            None => parts[0].extend(offered.says(ws, look).await),
        }
    }
    if let Some(got) = got {
        let files: Vec<&str> = saving::paths(&files);
        got.pull.keep(&saving::notes(ws), &files, &into);
    }
    out(json, &joined(parts), v);
    Ok(u8::from(is_open))
}

/// Which files have what came to the branch.
fn have_it(ws: &Workspace, look: &Look, files: &[Source], got: &Brought) -> Option<String> {
    let changed = files.iter().zip(&got.pull.files).filter(|(_, got)| !got.took.is_empty() || !got.new.is_empty());
    let changed: Vec<String> = changed.map(|(f, _)| f.file.clone()).collect();
    let made: Vec<String> = got.pull.made.iter().map(|(f, _)| from_here(&project(ws).join(&f.path))).collect();
    let has = format!("{} {} it too", these(look, &changed, 40), if changed.len() == 1 { "has" } else { "have" });
    let is_new = format!("{} {} new", these(look, &made, 40), if made.len() == 1 { "is" } else { "are" });
    match (changed.is_empty(), made.is_empty()) {
        (true, true) => None,
        (false, true) => Some(look.done(&has)),
        (true, false) => Some(look.done(&is_new)),
        (false, false) => Some(look.done(&format!("{has}, and {is_new}"))),
    }
}

/// The branch has what came, and the files don't.
fn not_in_files(look: &Look, e: &Error) -> Vec<String> {
    let says = format!("{} Your files don't have it yet: {}", look.yellow("!"), e.message());
    vec![says, look.dim("  Once that is put right, shadow pull brings it into them")]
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

    /// The project's files, if the folder works on the branch: what comes to it goes into them. One
    /// that can't be read, as with a conflict that is still open, is put right before that.
    fn files(&self, ws: &Workspace) -> R<Vec<Source>> {
        if self.into != ws.branch() || !ws.root.ends_with(".shadow") {
            return Ok(vec![]);
        }
        let files = all_of(ws, &self.into)?;
        match files.iter().find_map(|f| saved::unreadable(&f.file())) {
            Some(mut e) => {
                e.notes.push(format!("{} is as it was", self.into));
                Err(e)
            }
            None => Ok(files),
        }
    }

    /// Whoever works on another branch leaves no conflict on `main`, which everybody starts from:
    /// it is settled on their own first, where their files are.
    async fn leaves_main_whole(&self, ws: &mut Workspace, named: &str) -> R<()> {
        if self.into != "main" || ws.branch() == "main" || self.heads.is_empty() {
            return Ok(());
        }
        let held = ws.envs.cb.preview(&self.into, &self.heads).await?.held;
        if held.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = held.iter().map(|h| line(&h.name)).collect();
        let (what, from) = if self.from.is_empty() { ("that change", quoted(named)) } else { (&*self.from, quoted(&self.from)) };
        let is_here = self.from == ws.branch();
        let switch = |to: &str| if is_here { String::new() } else { format!("shadow switch {to}`, then `") };
        let help = match self.from.is_empty() {
            true => format!("`{}shadow pick {from}` writes both versions into your files", switch("main")),
            false => {
                format!("`{}shadow merge main` writes both versions into your files. Once they are saved, `shadow merge {from}` goes through", switch(&from))
            }
        };
        Err(err_help("conflict", format!("{what} and main both changed {}, so main is as it was", these(&Look::default(), &names, 60)), "S0502", &[&help]))
    }

    /// Bring what came into the files, with every version of what is in conflict.
    async fn bring(&self, ws: &mut Workspace, files: &[Source], me: &str) -> R<Brought> {
        let changes: Vec<String> = self.changes.iter().map(|c| c.id.clone()).collect();
        let mark = (!changes.is_empty()).then_some(Came { from: &self.from, changes: &changes });
        bring_to(ws, files, &Pulling { branch: &self.into, from: None, me, bring: Bring::New, mark }).await
    }

    /// The names that both sides changed, and what the other one did to them.
    async fn both(&self, ws: &mut Workspace, look: &Look, open: &[Held]) -> R<Vec<Vec<String>>> {
        let names: Vec<String> = open.iter().map(|h| h.name.clone()).collect();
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

/// How to have both sides' changes in one version, step by step: of the conflicts that no file here
/// has both versions of, and of those that one has. `more`: something else is new on the branch too.
/// `is_written`: the files have what they can have of it.
async fn settle(ws: &mut Workspace, look: &Look, comes: &Coming, (open, marks): (&[Held], &Marks<'_>), (more, is_written): (bool, bool)) -> R<Vec<String>> {
    let into = &comes.into;
    let is_here = into == ws.branch();
    let (mut steps, mut names) = (vec![], vec![]);
    // The files of the folder may have it all already, but not those of another branch.
    steps.extend(switch::next(ws, &comes.from, into).filter(|_| more || !is_here));
    for h in open {
        match ws.envs.cb.held_library(h).await? {
            Some(what) => steps.push(what),
            None => names.push(line(&h.name)),
        }
    }
    let files = if is_here || comes.from == ws.branch() { files_with(ws, &names) } else { vec![] };
    if !files.is_empty() {
        let these_files = files.iter().map(|(file, _)| quoted(file)).collect::<Vec<_>>().join(" ");
        let inside: Vec<String> = files.iter().map(|(file, names)| format!("{} in {file}", these(look, names, 40))).collect();
        if is_here && is_written {
            steps.push(format!("put both changes into {}", list(&inside)));
        } else {
            steps.push(format!("shadow pull {these_files}"));
            steps.push(format!("write {} as {} should be", list(&inside), if names.len() == 1 { "it" } else { "they" }));
        }
        steps.push(format!("shadow save {these_files}"));
    } else if !names.is_empty() {
        steps.push(format!("save {} on {into} as {} should be", these(look, &names, 40), if names.len() == 1 { "it" } else { "they" }));
    }
    if marks.is_open() {
        steps.extend(marks.write().map(String::from));
        steps.retain(|step| !step.starts_with("shadow save "));
        steps.push("shadow save".into());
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
