//! What a process holds for all of its codebases: a library's definitions, namespaces and docs,
//! each parsed and checked once. The toolchain's standard library is given to them this way. A
//! codebase looks on its shelves before it asks its store, so a library there costs it no more
//! than what it uses of it, and nothing of it is written to the store.

use crate::docs::DocMap;
use crate::{CbResult, Checked, Codebase, NsMap, check_one, err, read_ns};
use serde_json::Value;
use shadow_core::ast::StoredDef;
use shadow_core::short_hash;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub struct Shelf {
    pub(crate) defs: HashMap<String, Arc<StoredDef>>,
    pub(crate) namespaces: HashMap<String, NsMap>,
    /// Doc objects by key.
    pub(crate) docs: HashMap<String, Value>,
    /// Doc maps by release hash.
    pub(crate) lib_docs: HashMap<String, Arc<DocMap>>,
}

impl Shelf {
    /// Put definitions and namespaces there (a stored object's key and JSON), each checked
    /// against its hash. Objects of other kinds are left out.
    pub fn put_code(&mut self, objects: &[(String, String)]) -> CbResult<()> {
        for (key, body) in objects {
            match key.split_once('/') {
                Some(("ns", h)) => _ = self.namespaces.insert(h.to_string(), read_ns(h, body)?),
                Some(("defs", h)) => match check_one(h, Some(body)) {
                    Checked::Ok(o) => _ = self.defs.insert(h.to_string(), o),
                    _ => return Err(err("integrity", format!("definition {} does not hash to its key; refusing to load it", short_hash(h)))),
                },
                _ => {}
            }
        }
        Ok(())
    }

    /// Put the docs of these releases of a library there: the doc map with this hash, and the
    /// docs it names, each checked against its hash. A doc is marked where the code it was
    /// written for is not the code in the release it is shown for.
    pub fn put_docs(&mut self, releases: &[&str], map: &str, objects: Vec<(String, Value)>) -> CbResult<()> {
        for (key, v) in objects {
            if !shadow_core::hash::hashes_to(key.rsplit('/').next().unwrap_or_default(), &v) {
                return Err(err("integrity", format!("doc object {key} does not hash to its key")));
            }
            self.docs.insert(key, v);
        }
        let v = self.docs.get(&format!("docmaps/{map}")).ok_or_else(|| err("missing", format!("doc map {} was not given", short_hash(map))))?;
        let m: DocMap = serde_json::from_value(v.clone()).map_err(|e| err("integrity", format!("doc map {} is unreadable: {e}", short_hash(map))))?;
        let m = Arc::new(m);
        self.lib_docs.extend(releases.iter().map(|r| (r.to_string(), m.clone())));
        Ok(())
    }
}

impl Codebase {
    /// Look on this shelf before asking the store.
    pub fn use_shelf(&mut self, shelf: &Arc<Shelf>) {
        if !self.shelves.iter().any(|s| Arc::ptr_eq(s, shelf)) {
            self.shelves.push(shelf.clone());
        }
    }

    pub(crate) fn on_shelf<'a, T>(&'a self, find: impl Fn(&'a Shelf) -> Option<&'a T>) -> Option<&'a T> {
        self.shelves.iter().find_map(|s| find(s))
    }
}
