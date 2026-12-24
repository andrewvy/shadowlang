//! Files as one edit of a branch.

use super::File;
use super::parts::blank;
use super::placed::{Placed, Places};
use crate::nav::Result;
use indexmap::IndexMap;
use serde_json::Value;
use shadow_codebase::{Codebase, EditRequest, EditResult, SourceFile, Todo};
use shadow_core::error::ShadowError;
use shadow_lang::lint::Level;
use std::collections::HashSet;
use std::ops::Range;

/// What a file changes on a branch. What the branch left on an older version of something, and
/// nobody changed since, comes along where it fits the one of now.
#[derive(Clone, Debug, Default)]
pub struct Edit {
    pub(super) label: String,
    /// All that the file says, and what of that is saved.
    pub(super) text: String,
    pub(super) saves: String,
    /// Something in it stays as the branch has it.
    pub(super) partial: bool,
    pub(super) assets: Vec<(String, Vec<u8>)>,
    pub(super) guide: Option<String>,
    /// What it defines.
    pub(super) names: Vec<String>,
    /// The parts that were left so, by name, and where they stand.
    pub(super) stayed: Vec<(String, Range<usize>)>,
    /// The branch has all of it.
    pub(super) there: bool,
}

/// What of its files an edit is made of.
struct Shares {
    /// Of these, only what others use of them.
    idle: Vec<bool>,
    /// What goes on on an older version, and why.
    stay: IndexMap<String, String>,
}

impl Edit {
    /// With all of a file.
    pub(super) fn of(f: &File<'_>) -> Edit {
        let (text, saves, guide) = (f.text.to_string(), f.text.to_string(), f.guide.map(str::to_string));
        Edit { label: f.label.into(), text, saves, assets: f.assets.to_vec(), guide, ..Default::default() }
    }

    /// Make files one edit: all of it is there afterwards, or nothing. `with` has what they don't
    /// say. A file that the branch has as it is takes part once something in it doesn't go along
    /// with what the others change: what is saved together has to fit together. What was left on an
    /// older version and still doesn't fit the one of now goes on as it is, a to-do as before.
    pub async fn make(files: &[&Edit], cb: &mut Codebase, branch: &str, with: &EditRequest) -> Result<EditResult> {
        Ok(Edit::made(files, cb, Some(branch), with).await?.expect("a branch has a result"))
    }

    /// Whether these files would make an edit of the version that `with` is based on.
    pub(super) async fn check(files: &[&Edit], cb: &mut Codebase, with: &EditRequest) -> Result<()> {
        Edit::made(files, cb, None, with).await.map(|_| ())
    }

    async fn made(files: &[&Edit], cb: &mut Codebase, branch: Option<&str>, with: &EditRequest) -> Result<Option<EditResult>> {
        let mut shares = Shares { idle: files.iter().map(|f| f.there && files.len() > 1).collect(), stay: IndexMap::new() };
        let mut first: Option<(HashSet<String>, Box<ShadowError>)> = None;
        loop {
            let (request, places) = together(files, &shares, with);
            let tried = match branch {
                Some(branch) => cb.edit(branch, &request).await.map(Some),
                None => {
                    let base = cb.get_ns(with.base.as_deref().unwrap_or_default()).await?;
                    cb.compute_edit(&base, &request).await.map(|_| None)
                }
            };
            let e = match tried {
                Ok(None) => return Ok(None),
                Ok(Some(mut done)) => {
                    places.each(&mut done.warnings);
                    return with_todos(cb, done, shares.stay).await.map(Some);
                }
                Err(e) if e.code == "behind" => {
                    let names: Vec<&str> = e.detail["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    for (file, idle) in files.iter().zip(&mut shares.idle) {
                        *idle &= !file.names.iter().any(|n| names.contains(&&**n));
                    }
                    continue;
                }
                Err(e) => places.error(e),
            };
            let mut wrong = wrong_in(&e);
            let left = files.iter().flat_map(|f| &f.stayed).map(|(n, _)| n);
            let more: Vec<&String> = left.filter(|n| wrong.contains_key(*n) && !shares.stay.contains_key(*n)).collect();
            if more.is_empty() {
                // What is wrong only since they stay is not what has to be changed.
                return Err(match first {
                    Some((names, first)) if wrong.keys().any(|n| !names.contains(n)) => first,
                    _ => e,
                });
            }
            let names = wrong.keys().cloned().collect();
            shares.stay.extend(more.into_iter().filter_map(|n| Some((n.clone(), wrong.shift_remove(n)?))));
            first.get_or_insert((names, e));
        }
    }
}

/// The edit that these files are, and where each is in it.
fn together<'a>(files: &[&'a Edit], shares: &Shares, with: &EditRequest) -> (EditRequest, Places<'a>) {
    let mut edit = with.clone();
    let mut placed = vec![];
    let place = |f: &'a Edit, above: u32| Placed { label: &f.label, text: &f.text, names: &f.names, above };
    let (idle, working): (Vec<_>, Vec<_>) = files.iter().zip(&shares.idle).partition(|(_, idle)| **idle);
    edit.along = idle.into_iter().flat_map(|(f, _)| f.names.iter().cloned()).collect();
    let (guides, sources): (Vec<&Edit>, Vec<&Edit>) = working.into_iter().map(|(f, _)| *f).partition(|f| f.guide.is_some());
    let mut all: Vec<String> = vec![];
    let mut above = 0;
    for f in &sources {
        let stays: Vec<Range<usize>> = f.stayed.iter().filter(|(n, _)| shares.stay.contains_key(n)).map(|(_, at)| at.clone()).collect();
        let text = if stays.is_empty() { f.saves.clone() } else { blank(&f.saves, &stays) };
        if f.partial || !stays.is_empty() {
            // What is left out may be all that uses a name from the top of the file.
            let lints = edit.lints.get_or_insert_default();
            lints.levels.get_or_insert_default().insert("unused_import".into(), Level::Allow);
        }
        edit.files.push(SourceFile { above, assets: f.assets.clone() });
        placed.push(place(f, above));
        above += text.matches('\n').count() as u32 + 1;
        all.push(text);
    }
    if let [_] = &sources[..] {
        edit.assets = std::mem::take(&mut edit.files).remove(0).assets;
    }
    edit.source = (!all.is_empty()).then(|| all.join("\n"));
    // Of a guide, all is saved or nothing.
    let guides: Vec<&Edit> = guides.into_iter().filter(|f| !f.partial).collect();
    edit.guides = guides.iter().filter_map(|f| Some((f.guide.clone()?, f.saves.clone()))).collect();
    placed.extend(guides.into_iter().zip(edit.above_guides()).map(|(f, above)| place(f, above)));
    (edit, Places(placed))
}

/// An edit with these as to-dos: definitions that stay on an older version, and why.
async fn with_todos(cb: &mut Codebase, mut done: EditResult, stay: IndexMap<String, String>) -> Result<EditResult> {
    if stay.is_empty() {
        return Ok(done);
    }
    let ns = cb.get_ns(&done.result).await?;
    for (name, error) in stay {
        if let Some(hash) = ns.get(&name).filter(|_| done.todos.iter().all(|t| t.name != name)) {
            done.todos.push(Todo { hash: hash.clone(), name, error });
        }
    }
    Ok(done)
}

/// The definitions that an error is about, and what is wrong with each.
fn wrong_in(e: &ShadowError) -> IndexMap<String, String> {
    let several = !e.files.is_empty();
    let one = |e: &ShadowError, file: Option<&str>| Some((e.detail.get("def")?.as_str()?.to_string(), e.in_a_line(file.filter(|_| several))));
    match e.detail.get("errors").and_then(Value::as_array) {
        Some(all) => all.iter().filter_map(|x| one(&ShadowError::from_json(x), x["file"].as_str())).collect(),
        None => one(e, e.file.as_deref()).into_iter().collect(),
    }
}
