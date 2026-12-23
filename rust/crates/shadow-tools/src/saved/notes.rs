//! What a project notes about its files when they are saved: `.shadow/saved`.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use shadow_core::hash::sha256_hex;
use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Branches that a note keeps, the ones saved last.
const BRANCHES: usize = 20;

/// A version of a branch, and of its docs ([`shadow_codebase::DocMap::hash`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct At {
    pub(super) ns: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) docs: String,
}

/// A file as it was when it was last saved to a branch, or brought up to date with it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Saved {
    #[serde(flatten)]
    pub(super) at: At,
    /// When that was, in microseconds: a script saves several files in one millisecond.
    #[serde(default)]
    pub(super) time: i64,
    /// What it said for each of its definitions, as a digest.
    pub(super) said: IndexMap<String, String>,
    /// The definitions that it has from an older version than `at`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub(super) behind: IndexMap<String, At>,
    /// The ones that it had once and the branch still has, with the version it had them from.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub(super) gone: IndexMap<String, At>,
    /// The ones that it has from nobody knows which version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) unsure: Vec<String>,
}

impl Saved {
    /// What the file said for a definition, and the version that this went with.
    pub(super) fn of(&self, key: &str) -> Option<(&str, &At)> {
        Some((self.said.get(key)?, self.behind.get(key).unwrap_or(&self.at)))
    }

    /// Whether the file had the branch's version of a definition then.
    pub(super) fn had_the_newest(&self, key: &str) -> bool {
        self.said.contains_key(key) && !self.behind.contains_key(key) && !self.unsure.iter().any(|k| k == key)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Note {
    v: u32,
    file: String,
    /// The store that the branches are in: a folder that moves to a Hub starts over.
    #[serde(default)]
    store: String,
    pub(super) branches: IndexMap<String, Saved>,
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64)
}

/// The notes about the files of a project.
pub struct Notes {
    dir: PathBuf,
    store: String,
}

impl Notes {
    /// `workspace`: the `.shadow` folder. `store`: the address of its store, empty for its own.
    pub fn new(workspace: &Path, store: &str) -> Notes {
        Notes { dir: workspace.join("saved"), store: store.into() }
    }

    fn place(&self, path: &str) -> PathBuf {
        self.dir.join(format!("{}.json", &sha256_hex(path)[..16]))
    }

    fn read(&self, at: &Path) -> Option<Note> {
        let note: Note = serde_json::from_str(&std::fs::read_to_string(at).ok()?).ok()?;
        (note.v == 1 && note.store == self.store).then_some(note)
    }

    pub(super) fn of(&self, path: &str) -> Note {
        let new = || Note { v: 1, file: path.into(), store: self.store.clone(), ..Default::default() };
        self.read(&self.place(path)).filter(|n| n.file == path).unwrap_or_else(new)
    }

    /// The files that were saved to a branch.
    pub fn files(&self, branch: &str) -> Vec<String> {
        let files = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let mut names: Vec<String> = files.filter_map(|f| self.read(&f.path())).filter(|n| n.branches.contains_key(branch)).map(|n| n.file).collect();
        names.sort();
        names
    }

    /// What the other files of the project were saved as on a branch, the last one first.
    pub(super) fn others(&self, path: &str, branch: &str) -> Vec<Saved> {
        let files = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let notes = files.filter_map(|f| self.read(&f.path())).filter(|n| n.file != path);
        let mut others: Vec<Saved> = notes.filter_map(|mut n| n.branches.swap_remove(branch)).collect();
        others.sort_by_key(|s| Reverse(s.time));
        others
    }

    /// Note what a file is on a branch.
    pub(super) fn keep(&self, path: &str, branch: &str, saved: Saved) {
        let mut note = self.of(path);
        note.branches.shift_remove(branch);
        note.branches.insert(branch.into(), Saved { time: now(), ..saved });
        let old = note.branches.len().saturating_sub(BRANCHES);
        note.branches.drain(..old);
        self.write(&note);
    }

    /// Without its note the next save knows less, and nothing else fails.
    fn write(&self, note: &Note) {
        let place = self.place(&note.file);
        let part = place.with_extension(format!("{}.part", std::process::id()));
        let text = serde_json::to_string(note).unwrap_or_default();
        let _ = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(&part, text)).and_then(|()| std::fs::rename(&part, &place));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_saved_right_after_each_other_are_in_that_order() {
        let dir = tempfile::tempdir().unwrap();
        let notes = Notes::new(dir.path(), "");
        for n in 0..9 {
            notes.keep(&format!("fix{n}.shd"), "main", Saved { unsure: vec![n.to_string()], ..Default::default() });
        }
        let order: String = notes.others("app.shd", "main").into_iter().flat_map(|s| s.unsure).collect();
        assert_eq!(order, "876543210");
    }
}
