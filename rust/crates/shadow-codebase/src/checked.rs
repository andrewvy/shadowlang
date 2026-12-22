//! Definitions this process has already parsed and checked against their keys. One command often
//! reads the same ones through several codebases (a release copied from a registry, then verified,
//! then pinned), and a server reads a library's for every program that pins it. The same key with
//! the same text needs no second check, and however many codebases have a definition, it is in
//! memory once.

use shadow_core::ast::StoredDef;
use shadow_store::recent::Recent;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, LazyLock, Mutex, Weak};

/// How much is held for whoever comes next, in bytes of definition text. Parsed, a definition
/// takes about four times as much.
const RECENT_BYTES: usize = 8 << 20;

/// Below this many, nobody looks for the ones that are gone.
const SWEEP_MIN: usize = 1024;

pub(crate) static CHECKED: LazyLock<Mutex<CheckedDefs>> = LazyLock::new(|| Mutex::new(CheckedDefs::new(RECENT_BYTES)));

/// What tells a text from any other: its length, and a hash under keys that only this process has.
pub(crate) type ReadFrom = (usize, u64);

pub(crate) fn read_from(body: &str) -> ReadFrom {
    static KEYS: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    (body.len(), KEYS.hash_one(body))
}

pub(crate) struct CheckedDefs {
    /// Every one that somebody holds, by key, and what it was read from. Those that nobody holds
    /// any more are let go once there are `sweep` in all.
    held: HashMap<String, (ReadFrom, Weak<StoredDef>)>,
    sweep: usize,
    /// The ones used last are held here.
    recent: Recent<String, Arc<StoredDef>>,
}

impl CheckedDefs {
    fn new(max: usize) -> CheckedDefs {
        CheckedDefs { held: HashMap::new(), sweep: SWEEP_MIN, recent: Recent::new(max) }
    }

    pub(crate) fn get(&mut self, key: &str, from: ReadFrom) -> Option<Arc<StoredDef>> {
        let (_, o) = self.held.get(key).filter(|(f, _)| *f == from)?;
        let o = o.upgrade()?;
        if self.recent.get(key).is_none() {
            self.recent.put(key.to_string(), o.clone(), from.0);
        }
        Some(o)
    }

    pub(crate) fn put(&mut self, key: &str, from: ReadFrom, o: &Arc<StoredDef>) {
        if self.held.len() >= self.sweep {
            self.held.retain(|_, (_, o)| o.strong_count() > 0);
            self.sweep = (2 * self.held.len()).max(SWEEP_MIN);
        }
        self.held.insert(key.to_string(), (from, Arc::downgrade(o)));
        self.recent.put(key.to_string(), o.clone(), from.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_core::ast::{Def, TypeDef};

    fn def(name: &str) -> Arc<StoredDef> {
        let d: TypeDef = serde_json::from_value(serde_json::json!({ "name": name })).unwrap();
        Arc::new(StoredDef::One { v: 1, def: Def::Type(d.into()) })
    }

    #[test]
    fn a_definition_is_found_for_as_long_as_somebody_holds_it() {
        let mut m = CheckedDefs::new(10);
        let (a, b) = (def("A"), def("B"));
        m.put("a", (5, 1), &a);
        m.put("b", (5, 2), &b);
        drop(b);
        assert!(m.get("b", (5, 2)).is_some(), "used last");
        for n in 0..10 {
            m.put(&format!("n{n}"), (5, n), &def("N"));
        }
        assert!(Arc::ptr_eq(&a, &m.get("a", (5, 1)).unwrap()), "held here");
        assert!(m.get("b", (5, 2)).is_none(), "held by nobody");
        assert!(m.get("a", (5, 2)).is_none() && m.get("a", (6, 1)).is_none(), "another text");
    }

    #[test]
    fn what_nobody_holds_leaves_nothing_behind() {
        let mut m = CheckedDefs::new(10);
        let a = def("A");
        m.put("a", (1, 1), &a);
        for n in 0..10 * SWEEP_MIN {
            m.put(&format!("n{n}"), (1, 1), &def("N"));
        }
        assert!(m.held.len() <= SWEEP_MIN, "{}", m.held.len());
        assert!(m.get("a", (1, 1)).is_some());
    }

    #[test]
    fn texts_are_told_apart() {
        assert_eq!(read_from("one"), read_from("one"));
        assert_ne!(read_from("one"), read_from("two"));
    }
}
