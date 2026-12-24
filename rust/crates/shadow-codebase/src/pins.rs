//! Libraries where branches meet.
//!
//! What is under a library's alias is what the pin there exports, and nothing else. An edit keeps
//! it so (see `edit.rs`), and so does whatever applies changes: a pin takes its names with it.
//! Where changes that know nothing of each other each moved one, the alias is held as a conflict,
//! and its names are those of the pin that it follows. They are no conflicts of their own.
//!
//! What a pin is refused for, changes that bring the same together are refused for.

use crate::changes::{Graph, Held, Move};
use crate::edit::Stranded;
use crate::shared::check_shared;
use crate::{CbResult, Codebase, Kind, NsMap, err_with, libs_of, obj};
use indexmap::IndexMap;
use serde_json::json;
use shadow_core::ast::{Def, LibDef};
use shadow_core::error::{DiagParts, Help, ShadowError};
use std::collections::HashSet;
use std::sync::Arc;

/// The alias a name would be under, if that were a library's.
fn alias_of(name: &str) -> &str {
    name.split_once('.').map_or(name, |(alias, _)| alias)
}

fn in_the_way(name: &str, alias: &str, lib: &LibDef) -> Box<ShadowError> {
    err_with(
        "exists",
        format!("`{name}` is one of this codebase's own names, and `{alias}` is the library {}", lib.name),
        obj(&[("name", json!(name)), ("alias", json!(alias))]),
        DiagParts::default()
            .id("S0910")
            .notes(vec![format!("every name that starts with `{alias}.` is the library's")])
            .help(vec![Help::msg(format!("rename it on its own branch first: `shadow rename {name} <new name>`"))]),
    )
}

impl Codebase {
    /// The library that this hash pins, if it pins one.
    pub(crate) async fn pin(&mut self, h: &str) -> CbResult<Option<Arc<LibDef>>> {
        if self.kind_of(h).is_some_and(|k| k != Kind::Lib) {
            return Ok(None);
        }
        self.load_shallow([h]).await?;
        Ok(match &*self.def(h) {
            Def::Lib(l) => Some(l.clone()),
            _ => None,
        })
    }

    /// Whether this hash is a library's, which its alias has.
    pub async fn is_library(&mut self, h: &str) -> CbResult<bool> {
        Ok(self.pin(h).await?.is_some())
    }

    /// Leave the names out that only follow the pin of a library.
    pub(crate) async fn hold_pins_whole(&mut self, g: &Graph, held: &mut Vec<Held>) -> CbResult<()> {
        for h in std::mem::take(held) {
            if !self.follows_a_pin(g, &h).await? {
                held.push(h);
            }
        }
        Ok(())
    }

    /// Is all that independent changes left under this name what the pins that they put at its
    /// alias export?
    async fn follows_a_pin(&mut self, g: &Graph, held: &Held) -> CbResult<bool> {
        let Some((alias, export)) = held.name.split_once('.') else { return Ok(false) };
        let left = held.candidates.iter().filter_map(|c| Some((&g.nodes[&c.change], c.hash.as_ref()?)));
        for (change, h) in left {
            let pin = match change.touches().swap_remove(alias).and_then(|(_, left)| left) {
                Some(pin) => self.pin(&pin).await?,
                None => None,
            };
            if pin.is_none_or(|l| l.exports.get(export) != Some(h)) {
                return Ok(false);
            }
        }
        Ok(held.candidates.iter().any(|c| c.hash.is_some()))
    }

    /// What a conflict over a library is between, and how to settle it. None where the held name
    /// is no library's.
    pub async fn held_library(&mut self, held: &Held) -> CbResult<Option<String>> {
        let mut sides = vec![];
        for c in &held.candidates {
            sides.push(match &c.hash {
                Some(h) => Some(self.pin(h).await?),
                None => None,
            });
        }
        if !sides.iter().any(|s| matches!(s, Some(Some(_)))) {
            return Ok(None);
        }
        let alias = &held.name;
        // The first is the one that is here.
        let settle = match sides[0] {
            Some(Some(_)) => format!("`shadow lib upgrade {alias} --version <version>` or `shadow lib remove {alias}`"),
            Some(None) => format!("writing `{alias}` again, or deleting it,"),
            None => format!("`shadow lib add <library> --as {alias}` or `shadow delete {alias}`"),
        };
        let mut said: Vec<String> =
            sides.into_iter().map(|s| s.map_or("none".into(), |l| l.map_or("a name of your own".into(), |l| format!("{} {}", l.name, l.version)))).collect();
        said.dedup();
        Ok(Some(format!("{}; {settle} settles it", said.join(" or "))))
    }

    /// Put the names under the aliases that `moves` touch in order, now that `ns` has all of these:
    /// under each alias, what the pin there exports. False if they were.
    pub(crate) async fn remount(&mut self, before: &NsMap, ns: &mut NsMap, moves: &[&Move], held: &[Held]) -> CbResult<bool> {
        // What each alias was: here, and as each of the moves left it.
        let mut was: IndexMap<&str, Vec<&String>> = IndexMap::new();
        for m in moves {
            for alias in m.names().into_iter().map(alias_of) {
                was.entry(alias).or_insert_with(|| before.get(alias).into_iter().collect());
            }
            if let Some((name, h)) = m.leaves().filter(|(n, _)| !n.contains('.')) {
                was[name].push(h);
            }
        }
        let unknown: Vec<&String> = was.values().flatten().filter(|h| self.kind_of(h).is_none()).copied().collect();
        self.load_shallow(unknown).await?;
        let mut moved = false;
        for (alias, was) in was {
            let mut pins = vec![];
            for h in was {
                pins.extend(self.pin(h).await?);
            }
            if pins.is_empty() {
                continue;
            }
            let pin = match ns.get(alias).cloned() {
                Some(h) => self.pin(&h).await?,
                None => None,
            };
            let under = format!("{alias}.");
            let names: Vec<(String, String)> = ns.iter().filter(|(n, _)| n.starts_with(&under)).map(|(n, h)| (n.clone(), h.clone())).collect();
            for (name, h) in names {
                let export = &name[under.len()..];
                let is = |l: &Arc<LibDef>| l.exports.get(export) == Some(&h);
                if pin.as_ref().is_some_and(is) {
                    continue;
                }
                if pins.iter().any(is) {
                    ns.shift_remove(&name);
                    moved = true;
                    continue;
                }
                // This codebase's own. An older build let it be under the alias of a library.
                let stays = before.get(alias) == ns.get(alias) && before.get(&name) == Some(&h);
                if let Some(lib) = pin.as_ref().filter(|_| !stays) {
                    return Err(in_the_way(&name, alias, lib));
                }
            }
            let Some(lib) = pin else { continue };
            if let Some(h) = held.iter().find(|h| h.name.starts_with(&under)) {
                return Err(in_the_way(&h.name, alias, &lib));
            }
            for (export, h) in &lib.exports {
                let name = format!("{under}{export}");
                if ns.get(&name) != Some(h) {
                    ns.insert(name, h.clone());
                    moved = true;
                }
            }
        }
        Ok(moved)
    }

    /// Refuse to leave code of this codebase's own on a library that it no longer pins, as an
    /// edit does. It may stay on another version of one that is pinned, or whose alias is held as
    /// a conflict.
    pub(crate) async fn check_left(&mut self, ns: &NsMap, g: &Graph, held: &[Held], stranded: &[Stranded]) -> CbResult<()> {
        for s in stranded {
            let alias = alias_of(&s.uses);
            if alias == s.uses || held.iter().any(|h| h.name == alias) {
                continue;
            }
            let mut pins = vec![];
            for h in g.nodes.values().flat_map(|c| &c.moves).filter(|m| m.names().contains(&alias)).flat_map(Move::hashes) {
                pins.extend(self.pin(h).await?);
            }
            self.check_pinned(ns, s, &pins).await?;
        }
        Ok(())
    }

    /// Refuse what changes bring together that `shadow lib add` refuses: an opaque type with two
    /// owners, and libraries that don't agree on what they share. `ns` has all their moves.
    pub(crate) async fn check_met(&mut self, before: &NsMap, ns: &NsMap, applied: &[&Move], held: &[Held]) -> CbResult<()> {
        let names: HashSet<&str> = applied.iter().flat_map(|m| m.names()).filter(|n| before.get(*n) != ns.get(*n)).collect();
        let moved: HashSet<&String> = names.iter().flat_map(|n| before.get(*n).into_iter().chain(ns.get(*n))).collect();
        let unread: Vec<&String> = moved.iter().filter(|h| self.kind_of(h).is_none_or(|k| k == Kind::Type)).copied().collect();
        self.load_shallow(unread).await?;
        let moves = |k: Kind| moved.iter().any(|h| self.kind_of(h) == Some(k));
        let (pins, types) = (moves(Kind::Lib), moves(Kind::Type));
        if pins {
            self.load_for_checks(ns).await?;
        } else if types {
            let libs = ns.iter().filter(|(n, h)| !n.contains('.') && self.kind_of(h).is_none_or(|k| k == Kind::Lib));
            self.load_shallow(libs.map(|(_, h)| h.clone()).collect::<Vec<_>>()).await?;
        } else {
            return Ok(());
        }
        let both = |mut e: Box<ShadowError>| {
            e.notes.push("neither side has both; change it on one of them first".into());
            e
        };
        let libs = libs_of(ns, self);
        self.load_shallow(libs.values().flat_map(|l| l.sealed.iter().flatten()).map(|(h, _)| h)).await?;
        for (alias, lib) in &libs {
            self.check_sealed(ns, alias, lib).map_err(both)?;
        }
        if pins {
            self.check_agreed(ns, held).await.map_err(both)?;
        }
        Ok(())
    }

    /// Refuse libraries that don't agree on what they share, unless it is still open which ones
    /// `ns` has: one that is held as a conflict is looked at when that is settled.
    async fn check_agreed(&mut self, ns: &NsMap, held: &[Held]) -> CbResult<()> {
        for h in held.iter().filter(|h| !h.name.contains('.')) {
            for c in &h.candidates {
                if let Some(h) = &c.hash
                    && self.pin(h).await?.is_some()
                {
                    return Ok(());
                }
            }
        }
        let libs = libs_of(ns, self);
        check_shared(self, &libs).await
    }

    /// Whoever settles a conflict over a library with an edit is refused what a merge is
    /// ([`Codebase::check_left`]) and what a pin is. `left`: the conflicts that stay.
    pub(crate) async fn check_settled(&mut self, ns: &NsMap, settled: &[Held], left: &[Held]) -> CbResult<()> {
        let mut any = false;
        for held in settled {
            let mut pins = vec![];
            for h in held.candidates.iter().filter_map(|c| c.hash.as_ref()) {
                pins.extend(self.pin(h).await?);
            }
            any |= !pins.is_empty();
            let live: HashSet<&String> = ns.values().collect();
            let mut stranded = vec![];
            for (export, x) in pins.iter().flat_map(|l| &l.exports).filter(|(_, x)| !live.contains(x)) {
                for (n, _) in ns.iter().filter(|(n, h)| !self.is_pinned(ns, n) && self.info(h).is_some_and(|i| i.deps.contains(x))) {
                    stranded.push(Stranded { name: n.clone(), uses: format!("{}.{export}", held.name), hash: x.clone() });
                }
            }
            for s in &stranded {
                self.check_pinned(ns, s, &pins).await?;
            }
        }
        if any {
            self.check_agreed(ns, left).await?;
        }
        Ok(())
    }

    /// `was`: the libraries that the alias had.
    async fn check_pinned(&mut self, ns: &NsMap, s: &Stranded, was: &[Arc<LibDef>]) -> CbResult<()> {
        let (alias, export) = s.uses.split_once('.').expect("a library's name");
        let mut from: Vec<&String> = was.iter().filter(|l| l.exports.get(export) == Some(&s.hash)).map(|l| &l.name).collect();
        from.sort();
        let Some(lib) = from.first() else { return Ok(()) };
        if let Some(h) = ns.get(alias)
            && self.pin(h).await?.is_some_and(|l| from.contains(&&l.name))
        {
            return Ok(());
        }
        Err(err_with(
            "lib",
            format!("`{}` uses `{}` of {lib}, which would no longer be pinned", s.name, s.uses),
            obj(&[("dependents", json!([{ "name": s.name, "uses": s.uses }]))]),
            DiagParts::default().id("S0908").label("still used").help(vec![Help::msg(format!("change `{}` first, or keep the library", s.name))]),
        ))
    }
}
