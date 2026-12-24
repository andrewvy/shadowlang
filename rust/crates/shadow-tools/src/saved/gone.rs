//! What the files of a project had once and have no more, though the branch still does: whoever
//! takes something out of a file, or the file away, is told that this deletes nothing.

use super::compare::now;
use super::news::Version;
use super::notes::{At, Notes, Saved};
use super::{File, Options, Sorted};
use crate::nav::Result;
use shadow_codebase::{Codebase, EditRequest, EditResult};
use std::collections::HashSet;

/// Note what the files say now that this edit is on the branch. Returns what they have no more,
/// and what files had that are gone, as [`super::Outcome`] has both.
pub(super) async fn remember(
    cb: &mut Codebase,
    notes: &Notes,
    files: &[File<'_>],
    all: &[Sorted],
    edit: &EditResult,
    o: &Options<'_>,
) -> (Vec<(usize, Vec<String>)>, Vec<(String, Vec<String>)>) {
    let at = At { ns: edit.result.clone(), docs: edit.doc_map.clone() };
    let mut new = vec![];
    for (i, f) in all.iter().enumerate() {
        let Some(said) = f.said.clone() else { continue };
        let stays = f.stayed.iter().filter(|(name, ..)| edit.todos.iter().any(|t| t.name == *name)).map(|(_, key, at)| (key, at));
        let open = f.open.iter().map(|(key, at)| (key, at));
        let left = f.left.iter().chain(f.joined.iter().map(|j| &j.since)).map(|(c, at)| (&c.name, at));
        let behind = left.chain(stays).chain(open).map(|(key, at)| (key.clone(), at.clone()));
        let mut note = Saved { at: at.clone(), said, behind: behind.collect(), ..Default::default() };
        note.own = f.saved.iter().flat_map(|old| old.own.clone()).filter(|(key, _)| note.behind.contains_key(key)).collect();
        note.own.extend(f.joined.iter().map(|j| (j.since.0.name.clone(), j.own.clone())));
        notes.keep(files[i].path, o.branch, note.clone());
        new.extend(f.saved.as_ref().map(|old| (i, old, note)));
    }
    let away = if o.all { notes.away(o.branch) } else { vec![] };
    let away: Vec<(String, Saved)> = away.into_iter().filter(|(_, old)| !old.said.is_empty() || !old.untold.is_empty()).collect();
    let (mut gone, mut with_files) = (vec![], vec![]);
    if away.is_empty() && !new.iter().any(|(_, old, note)| has_less(note, old)) {
        return (gone, with_files);
    }
    let Ok(Version { keys: there, .. }) = Version::read(cb, &at).await else { return (gone, with_files) };
    // What moved from one of them to another is not gone, and by now the notes say so.
    let here = notes.here(o.branch, None);
    for (i, old, mut note) in new {
        went(&there, &here, old, &mut note);
        // One that has the rest as it was lost them. One with something else in it was only ever a
        // place to write a change down, unless all files of the project are saved.
        let kept: Vec<bool> = old.said.iter().filter_map(|(key, said)| Some(note.said.get(key)? == said)).collect();
        let lost = o.all || kept.contains(&true) || kept.len() > note.untold.len();
        let told = if lost { std::mem::take(&mut note.untold) } else { vec![] };
        if !note.gone.is_empty() {
            notes.keep(files[i].path, o.branch, note);
        }
        if !told.is_empty() {
            gone.push((i, told));
        }
    }
    // A file that is gone is one with nothing in it.
    for (path, old) in away {
        let mut note = Saved { at: at.clone(), ..Default::default() };
        went(&there, &here, &old, &mut note);
        let told = std::mem::take(&mut note.untold);
        notes.keep(&path, o.branch, note);
        if !told.is_empty() {
            with_files.push((path, told));
        }
    }
    (gone, with_files)
}

fn has_less(new: &Saved, old: &Saved) -> bool {
    old.had().any(|key| !new.said.contains_key(key))
}

/// Note what a file has no more that is `there` on the branch, and not `here` in another file; and
/// what of that nobody was told about.
fn went(there: &HashSet<String>, here: &HashSet<String>, old: &Saved, new: &mut Saved) {
    let from = |key: &String| Some((key.clone(), old.gone.get(key).or_else(|| Some(old.of(key)?.1))?.clone()));
    new.gone = old.had().filter(|key| there.contains(*key) && !here.contains(*key) && !new.said.contains_key(*key)).filter_map(from).collect();
    new.untold = new.gone.keys().filter(|key| !old.gone.contains_key(*key) || old.untold.contains(key)).cloned().collect();
}

/// The same for a file that is only read, so that the next save tells it.
pub(super) async fn note_gone(cb: &mut Codebase, notes: &Notes, path: &str, branch: &str, old: &Saved, new: &mut Saved) {
    if has_less(new, old)
        && let Ok(version) = Version::read(cb, &new.at).await
    {
        went(&version.keys, &notes.here(branch, Some(path)), old, new);
    }
}

/// What the branch still has of a file that is gone, and no other file of the project does. None
/// if the file is there, or was never saved to that branch.
pub async fn left_of(cb: &mut Codebase, notes: &Notes, path: &str, branch: &str) -> Result<Option<Vec<String>>> {
    let Some((_, old)) = notes.away(branch).into_iter().find(|(file, _)| file == path) else { return Ok(None) };
    let Some(now) = now(cb, branch).await? else { return Ok(Some(vec![])) };
    let mut note = Saved::default();
    went(&Version::read(cb, &now).await?.keys, &notes.here(branch, None), &old, &mut note);
    Ok(Some(note.gone.into_keys().collect()))
}

/// The edit that takes these off a branch: definitions, `doc <name>` pages and `guide <name>`s.
pub fn without(these: &[String]) -> EditRequest {
    let mut edit = EditRequest::default();
    let mut pages = String::new();
    for key in these {
        match key.split_once(' ') {
            Some(("guide", name)) => edit.guides.push((name.into(), String::new())),
            Some(("doc", name)) => pages += &format!("///\ndoc {name}\n\n"),
            _ => edit.deletes.push(key.clone()),
        }
    }
    edit.source = (!pages.is_empty()).then_some(pages);
    edit
}
