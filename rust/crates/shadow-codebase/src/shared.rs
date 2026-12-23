//! Shared dependencies. A library's dependency is *public* when one of its types shows in the
//! library's exports (`ui.page(style: css.Style)`): callers must hand the library values of that
//! type, so the codebase that pins the library must pin the dependency too, and both must mean
//! the same type. They are compared by type hash, not version: a codebase may pin css 0.3.0
//! while ui was built on css 0.2.0, as long as every css type ui's API mentions hashes the same
//! in both. A dependency that never shows in the API is private, and may differ freely.

use crate::release::{Release, api_types, lib_error, load_release};
use crate::{CbResult, Codebase, libs_of};
use indexmap::{IndexMap, IndexSet};
use serde_json::json;
use shadow_core::ast::{Def, LibDef, Type};
use shadow_core::error::ShadowError;
use shadow_lang::core::{library_table, table_library, walk_type};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// One dependency type that a release's exports mention, or a table of a dependency's that its
/// code uses.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SharedType {
    /// The alias the library pins the dependency under (`css`).
    pub dep: String,
    /// The dependency's library name (`shadowlang/css`).
    pub name: String,
    pub version: String,
    pub release: String,
    /// The type's export name in the dependency (`Style`), or the table's name there.
    pub ty: String,
    pub hash: String,
}

impl SharedType {
    /// How the library itself writes the type: `css.Style`.
    pub fn written(&self) -> String {
        format!("{}.{}", self.dep, self.ty)
    }

    /// What `pin`, a release of the same dependency, has under this name.
    fn of<'a>(&self, pin: &'a LibDef) -> Option<&'a String> {
        let table = || pin.tables.as_ref()?.get(&library_table(&pin.name, &self.ty));
        pin.exports.get(&self.ty).or_else(table)
    }
}

/// The dependency types a release's exports mention, in export order. The release (and its
/// dependencies) must already be in the codebase's store.
pub async fn public_deps(cb: &mut Codebase, release: &str) -> CbResult<Vec<SharedType>> {
    let signed = load_release(cb.store.as_ref(), release).await?;
    let r = Release(signed["release"].clone());
    let lns = cb.get_ns(r.ns()).await?;
    cb.load_ns(&lns).await?;
    let pins = libs_of(&lns, cb);
    // Each dependency type by hash: (alias, pin, export name).
    let mut by_hash: HashMap<String, (String, Arc<LibDef>, String)> = HashMap::new();
    for (alias, pin) in &pins {
        for (n, h) in &pin.exports {
            if matches!(cb.try_def(h).as_deref(), Some(Def::Type(_))) {
                by_hash.entry(h.clone()).or_insert_with(|| (alias.clone(), pin.clone(), n.clone()));
            }
        }
    }
    let mut out: Vec<SharedType> = vec![];
    // The tables its code uses that a dependency keeps: there is one of each in an app, whoever
    // uses it.
    let kept: Vec<(&String, &Arc<LibDef>)> = pins.iter().filter(|(_, p)| p.tables.is_some()).collect();
    if !kept.is_empty() {
        let exports: IndexSet<String> = r.exports().into_values().collect();
        let reach = cb.load_reached(exports, false).await?;
        let used = cb.tables_used(&lns, &reach).tables;
        for (alias, pin) in kept {
            for (made, h) in pin.tables.iter().flatten().filter(|(made, h)| used.get(*made).is_some_and(|u| u.contains(*h))) {
                let Some((_, table)) = table_library(made).filter(|(lib, _)| *lib == pin.name) else { continue };
                out.push(SharedType {
                    dep: alias.clone(),
                    name: pin.name.clone(),
                    version: pin.version.clone(),
                    release: pin.release.clone(),
                    ty: table.to_string(),
                    hash: h.clone(),
                });
            }
        }
    }
    if by_hash.is_empty() {
        return Ok(out);
    }
    for h in r.exports().values() {
        let Some(d) = cb.try_def(h) else { continue };
        for t in &api_types(&d) {
            walk_type(t, &mut |x| {
                if let Type::Named { h: th, .. } = x
                    && let Some((alias, pin, n)) = by_hash.get(th.as_str())
                    && !out.iter().any(|s| &s.hash == th)
                {
                    out.push(SharedType {
                        dep: alias.clone(),
                        name: pin.name.clone(),
                        version: pin.version.clone(),
                        release: pin.release.clone(),
                        ty: n.clone(),
                        hash: th.clone(),
                    });
                }
            });
        }
    }
    Ok(out)
}

const SAME_TYPES: &str =
    "libraries must agree on the types they hand each other; they are compared by type hash, so versions may differ as long as the types do not";

/// S0915: every library pinned here must agree with the others on the types they share. For
/// each pin, each dependency type its API mentions must be pinned here too, under any alias,
/// with the same hash.
pub async fn check_shared(cb: &mut Codebase, pins: &IndexMap<String, Arc<LibDef>>) -> CbResult<()> {
    for (alias, pin) in pins {
        check_pin_shared(cb, alias, pin, pins).await?;
    }
    // One library pinned twice, under two aliases.
    let mut kept: HashMap<&String, (&String, &String)> = HashMap::new();
    for (alias, pin) in pins {
        for (made, h) in pin.tables.iter().flatten() {
            let (other, of) = *kept.entry(made).or_insert((alias, h));
            if differs(of, h) {
                return Err(lib_error(
                    "S0915",
                    format!("`{other}` and `{alias}` use two versions of the table `{made}`"),
                    &["pin one version of the library that keeps it"],
                    &["an app has one of each of a library's tables, whoever uses it"],
                ));
            }
        }
    }
    Ok(())
}

/// S0915 for one pin: the dependency types its API mentions are pinned in `pins` with the same
/// hash, and with the `Eq`, `Order` and `Hash` its code uses for them.
pub async fn check_pin_shared(cb: &mut Codebase, alias: &str, pin: &LibDef, pins: &IndexMap<String, Arc<LibDef>>) -> CbResult<()> {
    {
        let shared = public_deps(cb, &pin.release).await?;
        for st in &shared {
            match pins.iter().find(|(_, p)| p.name == st.name) {
                None => {
                    return Err(shared_error(
                        format!("`{alias}` ({}) uses `{}` from {} in its API, but this codebase does not pin {}", pin.name, st.written(), st.name, st.name),
                        &[&format!("pin it: `shadow lib add {}@{}`", st.name, st.version), &format!("or remove `{alias}`")],
                        SAME_TYPES,
                        st,
                        alias,
                    ));
                }
                Some((a2, p2)) if st.of(p2).is_none_or(|h| differs(h, &st.hash)) => {
                    let what = if st.of(p2).is_some() { "a different" } else { "no" };
                    return Err(shared_error(
                        format!(
                            "`{alias}` ({} {}) was built on {} {}, and its API uses `{}`; `{a2}` here is {} {}, which has {what} `{}`",
                            pin.name,
                            pin.version,
                            st.name,
                            st.version,
                            st.written(),
                            p2.name,
                            p2.version,
                            st.ty
                        ),
                        &[&settle(alias, a2, p2, st)],
                        SAME_TYPES,
                        st,
                        alias,
                    ));
                }
                Some(_) => {}
            }
        }
        if shared.is_empty() {
            return Ok(());
        }
        let signed = load_release(cb.store.as_ref(), &pin.release).await?;
        let lns = cb.get_ns(Release(signed["release"].clone()).ns()).await?;
        for (a2, p2) in pins {
            let types: HashSet<&str> = shared.iter().filter(|st| st.name == p2.name).map(|st| st.hash.as_str()).collect();
            if types.is_empty() {
                continue;
            }
            let Some((user, trait_, ty)) = cb.on_other_impl(&lns, &types, p2.exports.values()) else { continue };
            let st = shared.iter().find(|st| st.hash == ty).expect("one of the types");
            // A library's own trait goes by its name here.
            let named = |(a, p): (&String, &Arc<LibDef>)| p.exports.iter().find(|(_, h)| **h == trait_).map(|(n, _)| format!("{a}.{n}"));
            let trait_ = pins.iter().find_map(named).unwrap_or(trait_);
            return Err(shared_error(
                format!(
                    "`{user}` in `{alias}` ({} {}) uses the `{trait_}` that `{}` has in {} {}; `{a2}` here is {} {}, which has another",
                    pin.name,
                    pin.version,
                    st.written(),
                    st.name,
                    st.version,
                    p2.name,
                    p2.version
                ),
                &[&settle(alias, a2, p2, st)],
                "all code has to agree on a type's `Eq`, `Order` and `Hash`: a `std.Map` filled in one order can't be read in another",
                st,
                alias,
            ));
        }
    }
    Ok(())
}

/// What to do about `alias`, which was built on another release than `here`, pinned as `a2`: an
/// upgrade never goes back, so the one that is behind moves.
fn settle(alias: &str, a2: &str, here: &LibDef, st: &SharedType) -> String {
    let parts = |v: &str| v.split('.').map(|n| n.parse::<u64>().unwrap_or_default()).collect::<Vec<_>>();
    if parts(&here.version) < parts(&st.version) {
        format!("move `{a2}` to the release that `{alias}` was built on: `shadow lib upgrade {a2}@{}`", st.version)
    } else {
        format!("move `{alias}` to a release that was built on {} {}", here.name, here.version)
    }
}

/// Two hashes of one type differ, unless they were written by different hash versions (a
/// codebase partway through a move from sh1 to sh2): those can't be compared until the move
/// rehashes both.
fn differs(a: &str, b: &str) -> bool {
    use shadow_core::hash::split_hash;
    match (split_hash(a), split_hash(b)) {
        (Some((va, _)), Some((vb, _))) if va.name != vb.name => false,
        _ => a != b,
    }
}

fn shared_error(message: String, help: &[&str], note: &str, st: &SharedType, alias: &str) -> Box<ShadowError> {
    let mut e = lib_error("S0915", message, help, &[note]);
    e.detail.insert("library".into(), json!(alias));
    e.detail.insert("shared".into(), json!(st));
    e
}
