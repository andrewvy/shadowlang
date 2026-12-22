//! Which impl a text is about. `impl Show<Size>` has no name of its own. It is stored under one
//! made of what its text calls the trait and the type, `Show.Size`, and another text may call
//! them something else: the `Size` that a file imports is `shapes.Size` in full, as
//! `shadow view` shows it, and either of them can be renamed. A trait has one such impl for a
//! type, so a text that gives one is about the one that is there, whatever it calls the two.

use crate::env::{impl_key, key_for};
use crate::names::Refs;
use crate::{CbResult, Codebase, Kind, NsMap, obj};
use serde_json::json;
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_lang::resolve::impl_for;
use shadow_lang::surface::{Decl, Import};
use std::collections::HashMap;

/// Is this an impl without a name of its own?
pub(crate) fn unnamed(d: &Decl) -> bool {
    matches!(d, Decl::Impl { named: false, .. })
}

impl Codebase {
    /// What the impl `name` of `ns` is for (`trait|type`), if it has no name of its own.
    pub(crate) fn is_for(&self, ns: &NsMap, name: &str) -> Option<String> {
        let h = ns.get(name).filter(|h| self.kind_of(h) == Some(Kind::Impl))?;
        impl_key(&*self.term(h)?)
    }

    /// Is this an impl without a name of its own?
    pub(crate) fn nameless(&self, hash: &str) -> bool {
        self.kind_of(hash) == Some(Kind::Impl) && self.term(hash).is_some_and(|d| impl_key(&d).is_some())
    }

    /// The impls without a name of their own that are `ns`'s, with what each is for.
    fn unnamed_impls<'a>(&self, ns: &'a NsMap) -> impl Iterator<Item = (&'a str, String)> {
        ns.keys().filter(|n| !self.is_pinned(ns, n)).filter_map(|n| Some((n.as_str(), self.is_for(ns, n)?)))
    }

    /// Call each impl of a text that has no name of its own what `ns`, which is loaded, calls the
    /// one of that trait for that type. The answer is what the text called those that go by
    /// another name here, with that name.
    pub fn name_impls(&self, ns: &NsMap, decls: &mut [Decl], imports: &[Import]) -> HashMap<String, String> {
        let mut said = HashMap::new();
        if !decls.iter().any(unnamed) {
            return said;
        }
        let naming = self.naming(ns);
        let ctx = naming.ctx(self, imports);
        for d in decls.iter_mut().filter(|d| unnamed(d)) {
            let Some(key) = impl_for(d, &ctx).and_then(|(trait_, ty)| key_for(&trait_, &ty)) else { continue };
            if self.is_for(ns, d.name()).as_ref() == Some(&key) {
                continue;
            }
            if let Some((here, _)) = self.unnamed_impls(ns).find(|(_, k)| *k == key)
                && let Decl::Impl { name, .. } = d
            {
                said.insert(std::mem::replace(name, here.to_string()), here.to_string());
            }
        }
        said
    }

    /// An impl that is new to `ns` can't take the place of another one that has the same name, as
    /// where a type that a file imports is called `Size` too: its text doesn't say that this one
    /// goes. It does replace one whose name comes from something else than its type is called now,
    /// as when that was left on the older version of a type.
    pub(crate) fn check_impl_is_free(&self, ns: &NsMap, refs: &Refs, d: &Decl, imports: &[Import]) -> CbResult<()> {
        let name = d.name();
        let Some(key) = self.is_for(ns, name).filter(|_| unnamed(d)) else { return Ok(()) };
        let of = impl_for(d, &self.naming(ns).ctx(self, imports)).and_then(|(trait_, ty)| key_for(&trait_, &ty));
        let called = |h: &str| if self.is_type_hash(h) { refs.follows(name, h, 0).map(str::to_string) } else { Some(h.to_string()) };
        let Some((trait_, ty)) = key.split_once('|').filter(|_| of.as_ref() != Some(&key)).and_then(|(t, h)| Some((called(t)?, called(h)?))) else {
            return Ok(());
        };
        let ends = |full: &str, part: &str| full.strip_suffix(part).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
        if !name.match_indices('.').any(|(i, _)| ends(&trait_, &name[..i]) && ends(&ty, &name[i + 1..])) {
            return Ok(());
        }
        let short = trait_.rsplit('.').next().unwrap_or(&trait_);
        let free = |n: &String| n != name && !ns.contains_key(n) && !self.is_pinned(ns, n);
        let to = Some(format!("{short}.{ty}")).filter(free).unwrap_or_else(|| format!("{name}Alt"));
        Err(Box::new(ShadowError::new(
            "exists",
            format!("`{name}` is already the impl of `{trait_}` for `{ty}`"),
            Some(d.pos()),
            obj(&[("name", json!(name))]),
            DiagParts::default()
                .id("S0505")
                .label("this one would take its place")
                .help(vec![Help::msg(format!("to have both, call that one something else first: `shadow rename {name} {to}`"))]),
        )))
    }

    /// `renames`, and with those of types and traits the impls that are called after them:
    /// `Show.Size` becomes `Show.Length` with `Size`. Not the ones that `but` has.
    pub(crate) fn rename_impls(&self, ns: &NsMap, renames: &[(String, String)], but: &[String]) -> Vec<(String, String)> {
        let mut out = vec![];
        let mut impls: Option<Vec<(String, String)>> = None;
        for (from, to) in renames {
            out.push((from.clone(), to.clone()));
            let Some(h) = ns.get(from).filter(|h| self.is_type_hash(h)) else { continue };
            let left = |n: &str| !but.iter().chain(renames.iter().flat_map(|(a, b)| [a, b])).any(|x| x == n);
            let impls = impls.get_or_insert_with(|| self.unnamed_impls(ns).filter(|(n, _)| left(n)).map(|(n, k)| (n.to_string(), k)).collect());
            for (name, key) in impls {
                let Some((trait_, ty)) = key.split_once('|') else { continue };
                let after = |s: &str| s.strip_prefix(from.as_str()).filter(|r| r.starts_with('.')).map(|r| format!("{to}{r}"));
                let before = |s: &str| s.strip_suffix(from.as_str()).filter(|r| r.ends_with('.')).map(|r| format!("{r}{to}"));
                let new = if trait_ == h { after(name) } else { None }.or_else(|| if ty == h { before(name) } else { None });
                if let Some(new) = new.filter(|n| !ns.contains_key(n) && !out.iter().any(|(_, x)| x == n)) {
                    out.push((std::mem::replace(name, new.clone()), new));
                }
            }
        }
        out
    }
}
