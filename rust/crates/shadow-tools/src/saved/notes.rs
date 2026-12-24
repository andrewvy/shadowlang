//! What a project notes about its files when they are saved: `.shadow/saved`.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use shadow_core::hash::sha256_hex;
use std::cmp::Reverse;
use std::collections::HashSet;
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
    /// What it said for the ones of these that were saved with what the branch had newer in them:
    /// the branch has both changes, and the file only its own.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub(super) own: IndexMap<String, String>,
    /// The ones that it had once and the branch still has, with the version it had them from.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub(super) gone: IndexMap<String, At>,
    /// The ones of these that nobody was told about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) untold: Vec<String>,
    /// The ones that it has from nobody knows which version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) unsure: Vec<String>,
    /// The ones that the branch has several versions of, all of which the file got to decide on.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub(super) asked: IndexMap<String, Asked>,
}

/// A definition that a branch has several versions of, as a file got them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Asked {
    /// What the branch calls the ones that are open: one that somebody renamed has its older name.
    pub(super) names: Vec<String>,
    /// The changes that the versions are from.
    pub(super) of: Vec<String>,
}

impl Saved {
    /// What the file said for a definition, and the version that this went with.
    pub(super) fn of(&self, key: &str) -> Option<(&str, &At)> {
        Some((self.said.get(key)?, self.behind.get(key).unwrap_or(&self.at)))
    }

    /// Everything that the file had, then or before.
    pub(super) fn had(&self) -> impl Iterator<Item = &String> {
        self.gone.keys().chain(self.said.keys())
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
    /// The store that the branches are in. Those of another one are other branches.
    #[serde(default)]
    store: String,
    pub(super) branches: IndexMap<String, Saved>,
}

/// The version of a branch that a project has all of, but for what it had in no file then.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Seen {
    #[serde(flatten)]
    pub(super) at: At,
    /// When that was: a file that was saved before it says nothing more about what is new.
    #[serde(default)]
    pub(super) time: i64,
    /// What no file could have, as it still used older versions: that is to come yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) left: Vec<String>,
}

/// These, for each branch.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct AllSeen {
    v: u32,
    #[serde(default)]
    store: String,
    seen: IndexMap<String, Seen>,
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64)
}

/// The notes about the files of a project.
pub struct Notes {
    dir: PathBuf,
    /// The folder that the files are in.
    project: PathBuf,
    store: String,
}

impl Notes {
    /// `workspace`: the `.shadow` folder. `store`: the address of its store, empty for its own.
    pub fn new(workspace: &Path, store: &str) -> Notes {
        let root = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.into());
        let project = root.parent().unwrap_or(&root).into();
        Notes { dir: workspace.join("saved"), project, store: store.into() }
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

    fn each(&self) -> impl Iterator<Item = Note> {
        let files = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        files.filter_map(|f| self.read(&f.path()))
    }

    /// What a file was saved to a branch as.
    pub(super) fn saved(&self, path: &str, branch: &str) -> Option<Saved> {
        self.of(path).branches.swap_remove(branch)
    }

    /// Each file that was saved to a branch, and as what.
    pub(super) fn all(&self, branch: &str) -> Vec<(String, Saved)> {
        self.each().filter_map(|mut n| Some((n.file, n.branches.swap_remove(branch)?))).collect()
    }

    /// Have as much noted about a branch as about the one that it is made from, or nothing.
    pub fn renew(&self, branch: &str, from: Option<&str>) {
        for mut note in self.each().collect::<Vec<_>>() {
            let was = note.branches.shift_remove(branch);
            let saved = from.and_then(|from| note.branches.get(from).cloned());
            if was.is_some() || saved.is_some() {
                note.branches.extend(saved.map(|saved| (branch.to_string(), saved)));
                self.put(note);
            }
        }
        let mut all = self.all_seen();
        let was = all.seen.shift_remove(branch);
        let seen = from.and_then(|from| all.seen.get(from).cloned());
        if was.is_some() || seen.is_some() {
            all.seen.extend(seen.map(|seen| (branch.to_string(), seen)));
            self.write(&self.seen_place(), &all);
        }
    }

    /// Branches are in another store too now, each by the name that `named` gives: what is noted about
    /// these holds there.
    pub fn go_along(&self, store: &str, named: &dyn Fn(&str) -> Option<String>) {
        let there = Notes { dir: self.dir.clone(), project: self.project.clone(), store: store.into() };
        for note in self.each().collect::<Vec<_>>() {
            let branches = note.branches.into_iter().filter_map(|(branch, saved)| Some((named(&branch)?, saved))).collect();
            there.put(Note { store: store.into(), branches, ..note });
        }
        let all = self.all_seen();
        let seen = all.seen.into_iter().filter_map(|(branch, seen)| Some((named(&branch)?, seen))).collect();
        there.write(&there.seen_place(), &AllSeen { store: store.into(), seen, ..all });
    }

    /// The files that were saved to a branch.
    pub fn files(&self, branch: &str) -> Vec<String> {
        let mut names: Vec<String> = self.all(branch).into_iter().map(|(file, _)| file).collect();
        names.sort();
        names
    }

    /// The files that were saved to a branch and are there no more, each with what it was.
    pub(super) fn away(&self, branch: &str) -> Vec<(String, Saved)> {
        let mut away: Vec<(String, Saved)> = self.all(branch).into_iter().filter(|(file, _)| !self.is_there(file)).collect();
        away.sort_by(|(a, _), (b, _)| a.cmp(b));
        away
    }

    pub(super) fn is_there(&self, path: &str) -> bool {
        self.project.join(path).exists()
    }

    /// All that the files which are there, `but` these, said when they were saved to a branch.
    pub(super) fn here(&self, branch: &str, but: &[&str]) -> HashSet<String> {
        let there = self.all(branch).into_iter().filter(|(file, _)| !but.contains(&&**file) && self.is_there(file));
        there.flat_map(|(_, saved)| saved.said.into_keys()).collect()
    }

    /// What the other files of the project were saved as on a branch, the last one first.
    pub(super) fn others(&self, path: &str, branch: &str) -> Vec<Saved> {
        let mut others: Vec<Saved> = self.all(branch).into_iter().filter(|(file, _)| file != path).map(|(_, saved)| saved).collect();
        others.sort_by_key(|s| Reverse(s.time));
        others
    }

    fn seen_place(&self) -> PathBuf {
        self.dir.join("seen.json")
    }

    fn all_seen(&self) -> AllSeen {
        let seen = std::fs::read_to_string(self.seen_place()).ok().and_then(|text| serde_json::from_str::<AllSeen>(&text).ok());
        seen.filter(|s| s.v == 1 && s.store == self.store).unwrap_or_else(|| AllSeen { v: 1, store: self.store.clone(), ..Default::default() })
    }

    /// The version of a branch that the project was last brought up to date with, as a whole.
    pub(super) fn seen(&self, branch: &str) -> Option<Seen> {
        self.all_seen().seen.swap_remove(branch)
    }

    /// The version of a branch that any file of the project had last.
    pub(super) fn last(&self, branch: &str) -> Option<At> {
        let seen = self.seen(branch).map(|seen| (seen.time, seen.at));
        let saved = self.all(branch).into_iter().map(|(_, saved)| (saved.time, saved.at));
        saved.chain(seen).max_by_key(|(time, _)| *time).map(|(_, at)| at)
    }

    pub(super) fn see(&self, branch: &str, at: At, left: Vec<String>) {
        let mut all = self.all_seen();
        if all.seen.get(branch).is_none_or(|was| (&was.at, &was.left) != (&at, &left)) {
            all.seen.insert(branch.into(), Seen { at, left, time: now() });
            self.write(&self.seen_place(), &all);
        }
    }

    /// Before files are saved to a branch that none was saved to yet: what it has now is new to
    /// the project only if somebody asks for it.
    pub(super) fn begin(&self, branch: &str, at: &At) {
        if self.seen(branch).is_none() && self.all(branch).is_empty() {
            self.see(branch, at.clone(), vec![]);
        }
    }

    /// Note what a file is on a branch.
    pub(super) fn keep(&self, path: &str, branch: &str, saved: Saved) {
        let mut note = self.of(path);
        note.branches.shift_remove(branch);
        note.branches.insert(branch.into(), Saved { time: now(), ..saved });
        self.put(note);
    }

    fn put(&self, mut note: Note) {
        let old = note.branches.len().saturating_sub(BRANCHES);
        note.branches.drain(..old);
        self.write(&self.place(&note.file), &note);
    }

    /// Without its note the next save knows less, and nothing else fails.
    fn write(&self, place: &Path, note: &impl Serialize) {
        let part = place.with_extension(format!("{}.part", std::process::id()));
        let text = serde_json::to_string(note).unwrap_or_default();
        let _ = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(&part, text)).and_then(|()| std::fs::rename(&part, place));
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
