//! What an edit knows about a definition without loading it: its kind and the hashes it uses
//! directly, by hash. An edit reads these to find the callers of what it changed and to tell
//! types from terms, and loads only the definitions it reaches (see `Codebase::load_partial`).
//!
//! The facts are worked out from checked definitions on this machine and kept beside the
//! workspace (`<workspace>/.shadow/cache/nsindex/<namespace hash>.json`), never in a store: a
//! cache, like a build folder. A file must list every hash of its namespace, or it is not used.
//! A wrong entry could only make an edit miss a caller (which then keeps its old hash, like a
//! to-do); every definition an edit loads is still checked against its key.

use crate::{CbResult, Codebase, NsMap};
use serde::{Deserialize, Serialize};
use shadow_core::ast::Def;
use shadow_lang::core::direct_deps;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How many namespace indexes a workspace keeps (the newest).
const KEEP: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Type,
    Table,
    Lib,
    /// A function that is a trait impl.
    Impl,
    Fn,
    Test,
}

impl Kind {
    pub(crate) fn of(d: &Def) -> Kind {
        match d {
            Def::Type(_) => Kind::Type,
            Def::Table(_) => Kind::Table,
            Def::Lib(_) => Kind::Lib,
            Def::Fn(t) if t.impl_.is_some() => Kind::Impl,
            Def::Fn(_) => Kind::Fn,
            Def::Test(_) => Kind::Test,
        }
    }

    /// What to call one.
    pub(crate) fn called(self) -> &'static str {
        match self {
            Kind::Type => "a type",
            Kind::Table => "a table",
            Kind::Lib => "a library",
            Kind::Impl => "an impl",
            Kind::Fn => "a function",
            Kind::Test => "a test",
        }
    }

    fn code(self) -> char {
        match self {
            Kind::Type => 'y',
            Kind::Table => 'b',
            Kind::Lib => 'l',
            Kind::Impl => 'i',
            Kind::Fn => 'f',
            Kind::Test => 't',
        }
    }

    fn from_code(c: char) -> Option<Kind> {
        Some(match c {
            'y' => Kind::Type,
            'b' => Kind::Table,
            'l' => Kind::Lib,
            'i' => Kind::Impl,
            'f' => Kind::Fn,
            't' => Kind::Test,
            _ => return None,
        })
    }

    /// Must an edit hold every definition of this kind (name lookup, constructors, impls and
    /// library pins read them all)?
    pub fn always_loaded(self) -> bool {
        matches!(self, Kind::Type | Kind::Table | Kind::Lib | Kind::Impl)
    }

    pub fn is_term(self) -> bool {
        matches!(self, Kind::Impl | Kind::Fn | Kind::Test)
    }
}

/// One definition's kind and the hashes it uses directly: terms, then types, each sorted (as
/// `direct_deps` gives them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub kind: Kind,
    pub deps: Vec<String>,
}

impl Info {
    pub fn of(d: &Def) -> Info {
        let (terms, types) = direct_deps(d);
        Info { kind: Kind::of(d), deps: terms.into_iter().chain(types).collect() }
    }
}

/// The file: hashes once each, then one entry per hash of the namespace.
#[derive(Serialize, Deserialize)]
struct IndexFile {
    v: u32,
    ns: String,
    hashes: Vec<String>,
    /// `[hash, kind, deps...]` as positions in `hashes`, kind as a one-letter code's char value.
    defs: Vec<Vec<u32>>,
}

fn file_for(dir: &Path, ns_hash: &str) -> PathBuf {
    dir.join(format!("{ns_hash}.json"))
}

fn encode(ns_hash: &str, entries: &[(&str, &Info)]) -> String {
    let mut pos: HashMap<String, u32> = HashMap::new();
    let mut hashes: Vec<String> = vec![];
    let mut at = |h: &str| -> u32 {
        if let Some(i) = pos.get(h) {
            return *i;
        }
        let i = hashes.len() as u32;
        hashes.push(h.to_string());
        pos.insert(h.to_string(), i);
        i
    };
    let mut defs = Vec::with_capacity(entries.len());
    for (h, info) in entries {
        let mut row = vec![at(h), info.kind.code() as u32];
        for d in &info.deps {
            row.push(at(d));
        }
        defs.push(row);
    }
    serde_json::to_string(&IndexFile { v: 1, ns: ns_hash.to_string(), hashes, defs }).expect("index json")
}

fn decode(ns_hash: &str, body: &str) -> Option<HashMap<String, Arc<Info>>> {
    let f: IndexFile = serde_json::from_str(body).ok()?;
    if f.v != 1 || f.ns != ns_hash {
        return None;
    }
    let get = |i: &u32| f.hashes.get(*i as usize).cloned();
    let mut out = HashMap::with_capacity(f.defs.len());
    for row in &f.defs {
        let (h, kind) = (get(row.first()?)?, Kind::from_code(char::from_u32(*row.get(1)?)?)?);
        let deps = row[2..].iter().map(get).collect::<Option<Vec<String>>>()?;
        out.insert(h, Arc::new(Info { kind, deps }));
    }
    Some(out)
}

impl Codebase {
    /// Keep namespace indexes in this folder, so an edit can load only what it reaches.
    /// Without one, every edit loads its whole namespace.
    pub fn set_index_dir(&mut self, dir: Option<PathBuf>) {
        self.index_dir = dir;
    }

    /// A definition's kind and direct dependencies, from the index or its loaded definition.
    pub(crate) fn info(&self, h: &str) -> Option<Arc<Info>> {
        if let Some(i) = self.info.get(h) {
            return Some(i.clone());
        }
        self.try_def(h).map(|d| Arc::new(Info::of(&d)))
    }

    /// Keep the facts about a namespace's loaded definitions: a merge asks for them once for
    /// each change it brings, and working them out walks all their code.
    pub(crate) fn describe(&mut self, ns: &NsMap) {
        for h in ns.values() {
            if !self.info.contains_key(h)
                && let Some(d) = self.defs.get(h)
            {
                self.info.insert(h.clone(), Arc::new(Info::of(d)));
            }
        }
    }

    /// A definition's kind, from its loaded definition or the index.
    pub fn kind_of(&self, h: &str) -> Option<Kind> {
        match self.defs.get(h) {
            Some(d) => Some(Kind::of(d)),
            None => self.info.get(h).map(|i| i.kind),
        }
    }

    pub fn is_type_hash(&self, h: &str) -> bool {
        self.kind_of(h) == Some(Kind::Type)
    }

    pub fn is_lib_hash(&self, h: &str) -> bool {
        self.kind_of(h) == Some(Kind::Lib)
    }

    /// Does the index (or what is loaded) describe every definition of this namespace?
    pub(crate) fn covers(&self, ns: &NsMap) -> bool {
        self.index_dir.is_some() && ns.values().all(|h| self.info.contains_key(h) || self.is_loaded(h))
    }

    /// Read the index kept for a namespace, if there is a whole one.
    pub(crate) fn read_index(&mut self, ns_hash: &str, ns: &NsMap) {
        let Some(dir) = &self.index_dir else { return };
        if ns.values().all(|h| self.info.contains_key(h) || self.is_loaded(h)) {
            return;
        }
        let Ok(body) = std::fs::read_to_string(file_for(dir, ns_hash)) else { return };
        let Some(entries) = decode(ns_hash, &body) else { return };
        if !ns.values().all(|h| entries.contains_key(h)) {
            return;
        }
        self.info.extend(entries);
    }

    /// Keep the index of a namespace whose definitions this codebase can describe. Best effort:
    /// a cache that cannot be written is only slower next time.
    pub(crate) fn write_index(&mut self, ns_hash: &str, ns: &NsMap) -> CbResult<()> {
        let Some(dir) = self.index_dir.clone() else { return Ok(()) };
        let mut infos: Vec<(String, Arc<Info>)> = Vec::with_capacity(ns.len());
        let mut seen = std::collections::HashSet::new();
        for h in ns.values() {
            if !seen.insert(h.as_str()) {
                continue;
            }
            let Some(i) = self.info(h) else { return Ok(()) };
            infos.push((h.clone(), i));
        }
        for (h, i) in &infos {
            self.info.entry(h.clone()).or_insert_with(|| i.clone());
        }
        let path = file_for(&dir, ns_hash);
        if path.exists() {
            return Ok(());
        }
        let entries: Vec<(&str, &Info)> = infos.iter().map(|(h, i)| (h.as_str(), &**i)).collect();
        let body = encode(ns_hash, &entries);
        if std::fs::create_dir_all(&dir).is_err() {
            return Ok(());
        }
        let tmp = dir.join(format!(".{ns_hash}.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, body).is_err() || std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Ok(());
        }
        prune(&dir);
        Ok(())
    }
}

/// Keep the newest few indexes.
fn prune(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= KEEP {
        return;
    }
    files.sort();
    for (_, p) in &files[..files.len() - KEEP] {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_reads_back_as_written() {
        let a = Info { kind: Kind::Fn, deps: vec!["sh2_b".into(), "sh2_t".into()] };
        let b = Info { kind: Kind::Type, deps: vec![] };
        let c = Info { kind: Kind::Impl, deps: vec!["sh2_a".into(), "sh2_x.1".into()] };
        let body = encode("sh2_ns", &[("sh2_a", &a), ("sh2_b", &b), ("sh2_c", &c)]);
        let back = decode("sh2_ns", &body).unwrap();
        assert_eq!(back.len(), 3);
        assert_eq!(*back["sh2_a"], a);
        assert_eq!(*back["sh2_b"], b);
        assert_eq!(*back["sh2_c"], c);
        // Another namespace's file is not this one's.
        assert!(decode("sh2_other", &body).is_none());
    }
}
