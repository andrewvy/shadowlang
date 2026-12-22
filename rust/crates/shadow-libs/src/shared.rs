//! The libraries that another one needs beside it, because its API uses their types: they come
//! along when it is pinned (see `shadow_codebase::shared`).

use crate::*;
pub use shadow_codebase::shared::{SharedType, check_pin_shared, check_shared, public_deps};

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
