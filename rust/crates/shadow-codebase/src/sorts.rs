//! What sort of thing a name holds, for code that follows it.
//!
//! What a name holds can give way to anything: a type to a signal, a signal to a function. Code
//! that was written with the name goes on where what is there now fits as well. A function can't
//! take the place of a type, though, whatever either of them says, and there is nothing to check
//! it with. So such code stays on what it had, and says why.

use crate::names::Refs;
use crate::taken::sort;
use crate::{Codebase, Kind, NsMap};
use shadow_lang::surface::Decl;
use shadow_lang::typecheck::tick;
use std::collections::HashMap;

/// What the definitions are that an edit writes, by name.
pub(crate) type Declared<'a> = HashMap<&'a str, Kind>;

pub(crate) fn declared(decls: &[Decl]) -> Declared<'_> {
    let kind = |d: &Decl| match d {
        Decl::Type { .. } | Decl::Trait { .. } => Kind::Type,
        Decl::Table { .. } => Kind::Table,
        Decl::Impl { .. } => Kind::Impl,
        Decl::Test { .. } => Kind::Test,
        _ => Kind::Fn,
    };
    decls.iter().map(|d| (d.name(), kind(d))).collect()
}

/// Can one take the place of the other in code, if it fits?
fn alike(a: Kind, b: Kind) -> bool {
    a == b || a.is_term() && b.is_term()
}

impl Codebase {
    /// Why `n`, which is `h`, can't follow a name that it was written with, whatever that holds now
    /// says.
    pub(crate) fn apart(&self, ns: &NsMap, refs: &Refs, declared: &Declared, n: &str, h: &str) -> Option<String> {
        let used = self.info_of_code(h).into_iter().flat_map(|i| i.deps.clone()).chain(self.members_used(h));
        used.filter_map(|x| Some((self.kind_of(&x)?, x))).find_map(|(was, x)| self.other_sort(ns, refs, declared, n, (&x, was)))
    }

    /// Why `n` can't go on where it refers to `x`, which is a `was`: a name that it was written with
    /// holds another sort of thing now, in `ns` or among what the edit writes.
    pub(crate) fn other_sort(&self, ns: &NsMap, refs: &Refs, declared: &Declared, n: &str, (x, was): (&String, Kind)) -> Option<String> {
        let names = (0..refs.says(n, x).unwrap_or(1)).filter_map(|i| refs.follows(n, x, i));
        names.filter(|w| *w != n).find_map(|w| {
            let held = ns.get(w);
            let now = declared.get(w).copied().or_else(|| self.kind_of(held?))?;
            let sort_of = |h: Option<&String>, kind: Kind| h.and_then(|h| self.try_def(h)).filter(|d| Kind::of(d) == kind).map_or(kind.called(), |d| sort(&d));
            (!alike(was, now)).then(|| format!("{} is {} now, not {}", tick(w), sort_of(held, now), sort_of(Some(x), was)))
        })
    }
}
