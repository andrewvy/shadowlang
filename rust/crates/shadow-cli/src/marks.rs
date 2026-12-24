//! Definitions that two sides changed, in the files of whoever decides what becomes of them: which
//! ones, where each stands, and what comes next.

use crate::flags::quoted;
use crate::format::fitted;
use crate::saving::{Source, defined_in};
use crate::workspace::{R, Workspace};
use shadow_codebase::Held;
use shadow_core::text::counted as count;
use shadow_deploy::look::{Look, fit};
use shadow_deploy::requests::title_of;
use shadow_lang::typecheck::list;
use shadow_tools::requestview::these;
use shadow_tools::saved::{Marked, Pull, Pulled};
use std::collections::HashSet;

/// Rows of an answer, at most.
const SHOWN: usize = 12;

/// What files got of these definitions, each with its file.
#[derive(Default)]
pub struct Marks<'a>(Vec<(&'a str, &'a Marked)>);

impl<'a> Marks<'a> {
    pub fn of(files: &'a [Source], pull: &'a Pull) -> Marks<'a> {
        let its = |(f, got): (&'a Source, &'a Pulled)| got.marked.iter().map(move |m| (&*f.file, m));
        Marks(files.iter().zip(&pull.files).flat_map(its).collect())
    }

    /// The names that the branch has several versions of for them.
    pub fn held(&self) -> HashSet<&'a str> {
        self.0.iter().flat_map(|(_, m)| &m.held).map(String::as_str).collect()
    }

    /// The ones that somebody has to decide on. The others are done: the file has both changes, its
    /// own and the branch's.
    fn open(&self) -> impl Iterator<Item = &(&'a str, &'a Marked)> {
        self.0.iter().filter(|(_, m)| m.spots > 0 || !m.held.is_empty())
    }

    pub fn is_open(&self) -> bool {
        self.open().next().is_some()
    }

    /// The definitions of which a file has its own change and the branch's now.
    pub fn kept(&self, look: &Look) -> Option<String> {
        let names: Vec<String> = self.0.iter().filter(|(_, m)| m.spots == 0 && m.held.is_empty()).map(|(_, m)| m.name.clone()).collect();
        (!names.is_empty()).then(|| look.done(&format!("kept both changes to {}", these(look, &names, 28))))
    }

    /// Where the open ones stand, and what the other side of each did.
    pub fn says(&self, look: &Look) -> Vec<String> {
        let open: Vec<_> = self.open().collect();
        if open.is_empty() {
            return vec![];
        }
        let mut files: Vec<String> = open.iter().map(|(file, _)| file.to_string()).collect();
        files.dedup();
        let marked = if open.iter().any(|(_, m)| m.spots > 0) { ", marked" } else { "" };
        let head = format!("{} {}{marked} in {}:", look.yellow("!"), count(open.len(), "conflict"), files_in(&files));
        let row = |(file, m): &&(&str, &Marked)| {
            let theirs = || m.sides.iter().skip(1).map(|side| side.label(look)).collect::<Vec<_>>();
            let what = match m.spots {
                0 if m.joined => "both changes are in it, but don't check together yet".into(),
                0 => "as the file has it, once that is saved".into(),
                _ => list(&theirs()),
            };
            vec![format!("  {file}:{}", m.line), m.name.clone(), what]
        };
        let rows = fitted(look, open.iter().take(SHOWN).map(row).collect(), 2);
        let more = open.len().saturating_sub(SHOWN);
        let rest = (more > 0).then(|| look.dim(&format!("  and {more} more")));
        std::iter::once(head).chain(rows).chain(rest).collect()
    }

    /// What to do in the files before they are saved. None: they say already what somebody wants.
    pub fn write(&self) -> Option<&'static str> {
        match self.open().filter(|(_, m)| m.spots > 0 || m.joined).count() {
            0 => None,
            1 => Some("write it as it should be"),
            _ => Some("write them as they should be"),
        }
    }

    /// What comes next, if any is open. `save`: the command that saves the files.
    pub fn next(&self, look: &Look, save: &str) -> Option<String> {
        let save = look.bold(save);
        self.is_open().then(|| match self.write() {
            Some(write) => format!("Next: {write}, then {save}"),
            None => format!("Next: {save}"),
        })
    }
}

/// Files by their names, as many as fit on a line.
fn files_in(files: &[String]) -> String {
    if files.len() <= 3 { list(files) } else { fit(files, 48) }
}

/// What a save or a pull says of the names in these files that the branch still has two versions of,
/// but for those in `marked`. `can`: a pull that names the file could write them all into it.
pub async fn still_open(ws: &mut Workspace, look: &Look, branch: &str, files: &[Source], marked: &HashSet<&str>, can: bool) -> R<Vec<String>> {
    let held = ws.envs.cb.held(branch).await?;
    if held.is_empty() {
        return Ok(vec![]);
    }
    let mut lines = vec![];
    for file in files {
        let names = defined_in(&file.text);
        let its: Vec<&Held> = held.iter().filter(|h| names.contains(&h.name) && !marked.contains(&*h.name)).collect();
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
            let (them, the_ones) = if its.len() == 1 { ("it", "the one") } else { ("them", "the ones") };
            let (name, on) = (quoted(&file.file), look.on(branch));
            let how = match &*file.file {
                "-" => format!("saving {them} without other changes settles {them}"),
                _ if can => format!("shadow pull {name}{on} writes both into the file, shadow save {name}{on} keeps {the_ones} that it has"),
                _ => format!("shadow save {name}{on} settles {them}, as the file has {them}"),
            };
            lines.push(look.dim(&format!("    {how}")));
        }
    }
    Ok(lines)
}
