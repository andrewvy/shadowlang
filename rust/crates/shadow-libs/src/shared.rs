//! Shared dependencies. A library's dependency is *public* when one of its types shows in the
//! library's exports (`ui.page(style: css.Style)`): callers must hand the library values of that
//! type, so the codebase that pins the library must pin the dependency too, and both must mean
//! the same type. They are compared by type hash, not version: a codebase may pin css 0.3.0
//! while ui was built on css 0.2.0, as long as every css type ui's API mentions hashes the same
//! in both. A dependency that never shows in the API is private, and may differ freely.

use crate::*;
use std::collections::HashSet;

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
pub async fn public_deps(cb: &mut Codebase, release: &str) -> Result<Vec<SharedType>> {
    let signed = load_release(cb.store.as_ref(), release).await?;
    let r = Release(signed["release"].clone());
    let lns = cb.get_ns(r.ns()).await?;
    cb.load_ns(&lns).await?;
    let pins = shadow_codebase::libs_of(&lns, cb);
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
        let exports: Vec<String> = r.exports().into_values().collect();
        let reach = closure_of(cb, &exports).await?;
        for (alias, pin) in kept {
            for (made, h) in pin.tables.iter().flatten().filter(|(_, h)| reach.contains(*h)) {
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
            shadow_lang::core::walk_type(t, &mut |x| {
                if let shadow_core::ast::Type::Named { h: th, .. } = x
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
pub async fn check_shared(cb: &mut Codebase, pins: &IndexMap<String, Arc<LibDef>>) -> Result<()> {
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
pub async fn check_pin_shared(cb: &mut Codebase, alias: &str, pin: &LibDef, pins: &IndexMap<String, Arc<LibDef>>) -> Result<()> {
    {
        let shared = public_deps(cb, &pin.release).await?;
        for st in &shared {
            match pins.iter().find(|(_, p)| p.name == st.name) {
                None => {
                    return Err(shared_error(
                        format!("`{alias}` ({}) uses `{}` from {} in its API, but this codebase does not pin {}", pin.name, st.written(), st.name, st.name),
                        &[&format!("pin it: `shadow lib add {} --version {}`", st.name, st.version), &format!("or remove `{alias}`")],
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
                        &[
                            &format!("move `{a2}` to a release whose `{}` matches (`shadow lib upgrade {a2} --version {}`)", st.ty, st.version),
                            &format!("or upgrade `{alias}` to a release built on {} {}", p2.name, p2.version),
                        ],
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
                &[
                    &format!("move `{a2}` to the release it was built on (`shadow lib upgrade {a2} --version {}`)", st.version),
                    &format!("or upgrade `{alias}` to a release built on {} {}", p2.name, p2.version),
                ],
                "all code has to agree on a type's `Eq`, `Order` and `Hash`: a `std.Map` filled in one order can't be read in another",
                st,
                alias,
            ));
        }
    }
    Ok(())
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

fn shared_error(message: String, help: &[&str], note: &str, st: &SharedType, alias: &str) -> Error {
    let mut e = lib_error("S0915", message, help, &[note]);
    e.detail.insert("library".into(), json!(alias));
    e.detail.insert("shared".into(), json!(st));
    e
}

/// A dependency pinned for you because another library's API uses it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct AlsoPinned {
    pub alias: String,
    pub name: String,
    pub version: String,
    pub release: String,
    /// The library whose API needed it, and the type that did (`ui`, `css.Style`).
    pub for_: String,
    pub because: String,
    pub publisher: String,
    /// Whether a registry says that the name is its publisher's.
    pub listed: bool,
}

impl std::fmt::Display for AlsoPinned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let AlsoPinned { alias, name, version, for_, because, publisher, .. } = self;
        write!(f, "also pinned {alias}: {name} {version} ({}), because {for_}'s API uses `{because}`", short_hash(&self.release))?;
        if !self.listed {
            write!(f, "\n  no registry here has {name}, so nothing says that the name belongs to {publisher}, which signed it")?;
        }
        Ok(())
    }
}

/// The public dependencies that `new` pins (and theirs, in turn) which `pins` lacks, pinned
/// as pins of their own: under the alias the library used, or the default alias if that is
/// taken. Adds each to `pins` and returns the changes to make.
pub async fn pin_public_deps(
    cb: &mut Codebase,
    ns: &NsMap,
    pins: &mut IndexMap<String, Arc<LibDef>>,
    new: &str,
    allow: &[String],
    require_human: bool,
) -> Result<(Vec<LibChange>, Vec<AlsoPinned>)> {
    let mut changes = vec![];
    let mut also = vec![];
    let mut queue = vec![new.to_string()];
    let mut memo = HashMap::new();
    while let Some(alias) = queue.pop() {
        let Some(pin) = pins.get(&alias).cloned() else { continue };
        for st in public_deps(cb, &pin.release).await? {
            if pins.values().any(|p| p.name == st.name) {
                continue;
            }
            let free = |a: &str| !ns.contains_key(a) && !pins.contains_key(a) && !ns.keys().any(|n| n.starts_with(&format!("{a}.")));
            let a = if free(&st.dep) {
                st.dep.clone()
            } else if free(&default_alias(&st.name)) {
                default_alias(&st.name)
            } else {
                return Err(lib_error(
                    "S0910",
                    format!(
                        "`{alias}`'s API uses `{}` from {}, which needs a pin here, but `{}` is already a name in this codebase",
                        st.written(),
                        st.name,
                        st.dep
                    ),
                    &[&format!("pin it under another alias first: `shadow lib add {} --version {} --as <alias>`", st.name, st.version)],
                    &[],
                ));
            };
            let v = verify_release(cb, &st.release, &mut memo).await?;
            let h = make_pin(cb, &v, allow, require_human, pin.source.as_deref())?;
            let Def::Lib(l) = &*cb.def(&h) else { unreachable!("make_pin stores a lib") };
            pins.insert(a.clone(), l.clone());
            changes.push(LibChange { alias: a.clone(), def: Some(h) });
            also.push(AlsoPinned {
                alias: a.clone(),
                name: st.name.clone(),
                version: st.version.clone(),
                release: st.release.clone(),
                for_: alias.clone(),
                because: st.written(),
                publisher: v.publisher,
                listed: true,
            });
            queue.push(a);
        }
    }
    Ok((changes, also))
}
