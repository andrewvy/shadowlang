//! Who may look inside an opaque type.
//!
//! `opaque type Email = { raw: Text } for Email.parse, Email.show` lets two definitions see how
//! an `Email` is made, and nobody else. The list says who is trusted with the type, not what the
//! type is: rows and callers hold the same emails whoever is on it. So it is no part of the
//! type's hash. A namespace keeps it beside its names ([`Friends`]), and the change that moves
//! it says who was let in and who was taken off ([`Move::Open`], [`Move::Close`]).
//!
//! The list is kept by the name the type was made with, which stays when the type is renamed or
//! gets other fields. Definitions are on it by the names they have: renaming one renames it
//! there.
//!
//! A type stored before lists were kept here holds its own, as part of its hash. It stays the
//! type it is until something else about it changes, and its own list counts until the
//! namespace keeps another for it. A library's types say who may look inside in the library's
//! own namespace; to everyone else they are sealed (`LibDef::sealed`).

use crate::{CbResult, Codebase, Kind, Move, NsMap, PatchOp, err_with, obj};
use indexmap::IndexMap;
use serde_json::json;
use shadow_core::ast::{Def, LibDef, TypeDef, plain_name};
use shadow_core::error::{DiagParts, Help};
use shadow_core::hash::utf16_cmp;
use std::collections::HashMap;
use std::sync::Arc;

/// The name an opaque type was made with -> the definitions that may look inside it, in UTF-16
/// order.
pub type Friends = IndexMap<String, Vec<String>>;

/// What a change set says of who may look inside what: for each opaque type, by the name it was
/// made with, the definitions its changes let in (true) or took off (false) last. Everyone else
/// may if they are on the list the type is stored with.
pub(crate) type Lists = HashMap<String, IndexMap<String, bool>>;

const FOR: &str = " for ";

/// What a change set keeps "`by` may look inside the type made as `ty`" under, as if it were a
/// name (see [`crate::changes`]). No definition is called that: names have no spaces.
pub(crate) fn pair(ty: &str, by: &str) -> String {
    format!("{ty}{FOR}{by}")
}

pub(crate) fn is_pair(name: &str) -> bool {
    name.contains(FOR)
}

/// The type and the definition of a [`pair`].
pub(crate) fn in_pair(name: &str) -> Option<(&str, &str)> {
    name.split_once(FOR)
}

/// An opaque type of a codebase's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opaque {
    /// What it is called: its first name in UTF-16 order, should it have several.
    pub name: String,
    /// The definitions that may look inside it, in UTF-16 order.
    pub friends: Vec<String>,
    /// The list it was stored with itself: empty, but for old ones. None when it has several
    /// names whose definitions say different things.
    stored: Option<Vec<String>>,
}

impl NsMap {
    /// Who may look inside the opaque types that are this codebase's own, where the types'
    /// definitions don't say it.
    pub fn friends(&self) -> &Friends {
        &self.friends
    }

    /// The definitions that may look inside `t`, an opaque type of this codebase's own.
    pub fn friends_of<'a>(&'a self, t: &'a TypeDef) -> &'a [String] {
        self.friends.get(&t.name).or(t.opaque.as_ref()).map(Vec::as_slice).unwrap_or_default()
    }

    /// Let `names` look inside the type made as `made`, and nothing else.
    pub(crate) fn set_friends(&mut self, made: &str, mut names: Vec<String>) {
        names.sort_by(|a, b| utf16_cmp(a, b));
        names.dedup();
        self.friends.insert(made.to_string(), names);
    }
}

/// The names of `a` that are not in `b`.
fn without<'a>(a: &'a [String], b: &'a [String]) -> impl Iterator<Item = &'a String> {
    a.iter().filter(|x| !b.contains(x))
}

/// The opaque types that `libs` own, by hash, each with the library's name.
pub(crate) fn sealed_by<'a>(libs: impl Iterator<Item = &'a Arc<LibDef>>) -> HashMap<String, String> {
    libs.flat_map(|l| l.sealed.iter().flatten()).map(|(h, owner)| (h.clone(), owner.clone())).collect()
}

impl Codebase {
    /// The opaque types of the libraries `ns` pins, by hash, each with the library it is from.
    /// The pins must be loaded.
    pub fn sealed_types(&self, ns: &NsMap) -> HashMap<String, String> {
        sealed_by(crate::libs_of(ns, self).values())
    }

    /// The opaque types that are this codebase's own, by the name each was made with. The types
    /// of `ns` must be loaded.
    pub fn opaque_types(&self, ns: &NsMap) -> IndexMap<String, Opaque> {
        let mut out: IndexMap<String, Opaque> = IndexMap::new();
        let types = ns.iter().filter(|(_, h)| self.kind_of(h) == Some(Kind::Type)).filter_map(|(n, h)| Some((n, self.try_def(h)?)));
        let opaque = types.filter(|(_, d)| matches!(&**d, Def::Type(t) if t.opaque.is_some()));
        let mut found: Vec<(&String, Arc<Def>)> = opaque.filter(|(n, _)| !self.is_pinned(ns, n)).collect();
        found.sort_by(|a, b| utf16_cmp(a.0, b.0));
        for (name, d) in &found {
            let Def::Type(t) = &**d else { continue };
            let Some(stored) = &t.opaque else { continue };
            let friends = ns.friends_of(t).to_vec();
            match out.get_mut(&t.name) {
                None => {
                    out.insert(t.name.clone(), Opaque { name: name.to_string(), friends, stored: Some(stored.clone()) });
                }
                Some(o) => {
                    o.stored = o.stored.take().filter(|s| s == stored);
                    o.friends.extend(friends);
                    o.friends.sort_by(|a, b| utf16_cmp(a, b));
                    o.friends.dedup();
                }
            }
        }
        out
    }

    /// The types of both versions that not the same definitions may look inside of, by what
    /// `after` calls them. No hash shows it, though the types read differently.
    pub async fn relisted(&mut self, before: &NsMap, after: &NsMap) -> CbResult<Vec<String>> {
        let (was, is) = (self.load_opaque_types(before).await?, self.load_opaque_types(after).await?);
        Ok(is.into_iter().filter(|(made, t)| was.get(made).is_some_and(|w| w.friends != t.friends)).map(|(_, t)| t.name).collect())
    }

    /// Keep a list only where it says something: for an opaque type that is there, whose
    /// definition doesn't say the same.
    pub(crate) fn tidy_friends(&self, ns: &mut NsMap) {
        if ns.friends.is_empty() {
            return;
        }
        let types = self.opaque_types(ns);
        ns.friends.retain(|made, list| types.get(made).is_some_and(|t| t.stored.as_ref() != Some(list)));
    }

    /// Whoever let `from` look inside a type lets it by its new name.
    pub(crate) fn rename_friend(&self, ns: &mut NsMap, from: &str, to: &str) {
        for (made, t) in self.opaque_types(ns) {
            if t.friends.iter().any(|f| f == from) {
                let names = t.friends.into_iter().map(|f| if f == from { to.to_string() } else { f });
                ns.set_friends(&made, names.collect());
            }
        }
    }

    /// What a patch logs of who may look inside a type that is in both versions: who may now,
    /// and who no longer may. A definition that was only renamed is neither.
    pub(crate) fn friend_ops(&self, before: &IndexMap<String, Opaque>, after: &IndexMap<String, Opaque>, renames: &[(String, String)]) -> Vec<PatchOp> {
        let mut out = vec![];
        for (made, now) in after {
            let Some(was) = before.get(made) else { continue };
            let renamed = |f: &str, g: &str| renames.iter().any(|(from, to)| from == f && to == g);
            for by in without(&now.friends, &was.friends).filter(|g| !was.friends.iter().any(|f| renamed(f, g))) {
                out.push(PatchOp::Open { ty: now.name.clone(), by: by.clone() });
            }
            for by in without(&was.friends, &now.friends).filter(|f| !now.friends.iter().any(|g| renamed(f, g))) {
                out.push(PatchOp::Close { ty: now.name.clone(), by: by.clone() });
            }
        }
        out
    }

    /// What an edit's change says of who may look inside what, for `after` to be what the set
    /// it goes on top of then says (see [`Lists`]). `by` is what that set, which gives `before`,
    /// has moved so far. Whoever may no longer look inside is always said.
    pub(crate) fn friend_moves(&self, before: &NsMap, after: &NsMap, by: &NsMap) -> Vec<Move> {
        let was = self.opaque_types(before);
        let mut out = vec![];
        for (made, now) in self.opaque_types(after) {
            let was = was.get(&made).map(|t| t.friends.as_slice());
            let moved: Vec<&str> = by.keys().filter_map(|k| k.strip_prefix(made.as_str())?.strip_prefix(FOR)).collect();
            // Who the set would have there without a word: whoever it moved is where it left
            // them, which `before` tells of a type that is in it, and nobody else has moved.
            let mut left: Vec<String> = now.stored.unwrap_or_default();
            left.retain(|f| !moved.contains(&f.as_str()));
            let mut gone: Vec<String> = vec![];
            match was {
                Some(was) => {
                    left.extend(was.iter().filter(|f| moved.contains(&f.as_str())).cloned());
                    gone.extend(without(was, &now.friends).cloned());
                }
                None => gone.extend(moved.iter().map(|f| f.to_string()).filter(|f| !now.friends.contains(f))),
            }
            gone.extend(without(&left, &now.friends).cloned());
            gone.sort_by(|a, b| utf16_cmp(a, b));
            gone.dedup();
            out.extend(without(&now.friends, &left).map(|by| Move::Open { ty: made.clone(), by: by.clone() }));
            out.extend(gone.into_iter().map(|by| Move::Close { ty: made.clone(), by }));
        }
        out
    }

    /// [`Codebase::opaque_types`] of a version whose types may not be loaded yet.
    pub async fn load_opaque_types(&mut self, ns: &NsMap) -> CbResult<IndexMap<String, Opaque>> {
        self.load_for_checks(ns).await?;
        Ok(self.opaque_types(ns))
    }

    /// [`Codebase::friend_ops`] between any two versions, the later of which `renamed` some definitions.
    pub async fn list_ops(&mut self, before: &NsMap, after: &NsMap, renamed: &[(String, String)]) -> CbResult<Vec<PatchOp>> {
        if before.friends == after.friends {
            return Ok(vec![]);
        }
        let (before, after) = (self.load_opaque_types(before).await?, self.load_opaque_types(after).await?);
        Ok(self.friend_ops(&before, &after, renamed))
    }

    /// Once a change's moves (`applied`) took `before` to `ns`: let look inside its types whoever
    /// `lists` says. Nothing to do for a change that says nothing of it and moves no type.
    pub(crate) async fn bring_friends(&mut self, before: &NsMap, ns: &mut NsMap, applied: &[&Move], lists: &Lists) -> CbResult<()> {
        if lists.is_empty() && ns.friends.is_empty() {
            return Ok(());
        }
        if !applied.iter().any(|m| matches!(m, Move::Open { .. } | Move::Close { .. })) {
            let names = || applied.iter().flat_map(|m| m.names());
            let moved: Vec<&String> = names().filter_map(|n| before.get(n)).chain(names().filter_map(|n| ns.get(n))).collect();
            let unknown: Vec<&String> = moved.iter().filter(|h| self.kind_of(h).is_none()).copied().collect();
            self.load_shallow(unknown).await?;
            if !moved.iter().any(|h| self.kind_of(h) == Some(Kind::Type)) {
                return Ok(());
            }
        }
        for (made, t) in self.load_opaque_types(ns).await? {
            let Some(says) = lists.get(&made) else { continue };
            let mut names: Vec<String> = t.stored.unwrap_or_default();
            names.retain(|f| !says.contains_key(f));
            names.extend(says.iter().filter(|(_, open)| **open).map(|(f, _)| f.clone()));
            ns.set_friends(&made, names);
        }
        self.tidy_friends(ns);
        Ok(())
    }

    /// Refuse a pin that would make a type of one library also another's, or this codebase's
    /// own: each could make values the other takes for its own.
    pub(crate) fn check_sealed(&self, ns: &NsMap, alias: &str, lib: &LibDef) -> CbResult<()> {
        let sealed = lib.sealed.iter().flatten();
        let others = crate::libs_of(ns, self);
        let others = sealed_by(others.iter().filter(|(a, _)| *a != alias).map(|(_, l)| l));
        for (h, owner) in sealed {
            let own = ns.iter().find(|(n, x)| *x == h && !self.is_pinned(ns, n)).map(|(n, _)| n);
            let other = others.get(h).filter(|o| *o != owner);
            let whose = match (own, other) {
                (Some(n), _) => format!("this codebase's own `{n}`"),
                (None, Some(o)) => format!("one of {o}'s"),
                (None, None) => continue,
            };
            let name = match self.try_def(h).as_deref() {
                Some(Def::Type(t)) => plain_name(&t.name).to_string(),
                _ => shadow_core::short_hash(h),
            };
            let help = match own {
                Some(n) => format!("change the fields of `{n}` first: with other fields it is another type"),
                None => "pin only one of the two libraries".to_string(),
            };
            return Err(err_with(
                "lib",
                format!("`{alias}` cannot be pinned: {owner}'s opaque type `{name}` is the same type as {whose}"),
                obj(&[("name", json!(name)), ("alias", json!(alias))]),
                DiagParts::default()
                    .id("S0917")
                    .notes(vec![
                        "two types with the same name and the same fields are one type, so each side could make values that the other takes for its own".into(),
                    ])
                    .help(vec![Help::msg(help)]),
            ));
        }
        Ok(())
    }
}
