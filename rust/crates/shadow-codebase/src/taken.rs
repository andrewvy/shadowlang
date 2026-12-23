//! What a definition may not be called.
//!
//! Code is stored by what it means and shown by names, so what it shows has to read as what it is.
//! It would not with two meanings for one name: next to a trait `Show` with a method `show`, a
//! function called `Show.show` is what code that calls the method seems to call, and does call
//! once somebody saves what they were shown. The same goes for a name that means something of the
//! language's, or that code can't write at all. So nothing can be given such a name (S0206). One
//! that an older build let through stays, and can still be edited.

use crate::names::Naming;
use crate::{CbResult, Codebase, NsMap, obj};
use indexmap::IndexSet;
use serde_json::json;
use shadow_core::ast::{Def, TypeDef};
use shadow_core::error::{DiagParts, Help, Pos, ShadowError};
use shadow_lang::core::{builtin, effect_info, is_builtin_type};
use shadow_lang::parser::{can_define, is_name};
use shadow_lang::resolve::{means_member, members};
use std::collections::HashMap;

fn taken(name: &str, text: String, at: Option<Pos>) -> Box<ShadowError> {
    let parts = DiagParts::default().id("S0206").label("this name").help(vec![Help::msg("pick another name")]);
    Box::new(ShadowError::new("exists", text, at, obj(&[("name", json!(name))]), parts))
}

/// Is this named like a type? An asset, an origin and a signal are named like values.
fn is_type(d: &Def) -> bool {
    matches!(d, Def::Type(t) if t.asset.is_none() && t.origin.is_none() && t.signal.is_none())
}

/// What `d` is.
fn sort(d: &Def) -> &'static str {
    match d {
        Def::Type(t) if t.trait_ => "a trait",
        Def::Type(t) if t.effect => "an effect",
        Def::Type(t) if t.asset.is_some() => "an asset",
        Def::Type(t) if t.origin.is_some() => "an origin",
        Def::Type(t) if t.signal.is_some() => "a signal",
        Def::Type(_) => "a type",
        Def::Table(_) => "a table",
        Def::Lib(_) => "a library",
        Def::Test(_) => "a test",
        Def::Fn(t) if t.impl_.is_some() => "an impl",
        Def::Fn(_) => "a function",
    }
}

/// What the parts are that code names after a type like this one.
fn part(t: &TypeDef) -> &'static str {
    match t {
        t if t.trait_ => "a method",
        t if t.effect => "an operation",
        _ => "a constructor",
    }
}

/// Why nothing like `d` can be called `name`, which means something of the language's, if so.
fn of_the_language(name: &str, d: &Def) -> Option<&'static str> {
    if name.split('.').next() == Some("builtin") {
        return Some("`builtin.` stands before the names that the language has");
    }
    if !can_define(name) {
        return Some("that is not a name");
    }
    let always = match d {
        Def::Type(t) if t.effect => effect_info(name).is_some(),
        Def::Type(t) if !t.trait_ && is_type(d) => is_builtin_type(name),
        Def::Test(_) | Def::Lib(_) | Def::Type(_) if is_type(d) || !matches!(d, Def::Type(_)) => false,
        _ => return (name == "resume").then_some("a handler's clause goes on with that"),
    };
    always.then_some("code that says so always means the language's own")
}

impl Codebase {
    /// Refuse to call `h`, which code may use by now, what code can't.
    pub(crate) fn check_renamed(&self, h: &str, to: &str) -> CbResult<()> {
        let Some(d) = self.try_def(h) else { return Ok(()) };
        let capital = to.rsplit('.').next().is_some_and(|last| last.starts_with(char::is_uppercase));
        let why = match &*d {
            Def::Test(_) => return Ok(()),
            _ if !is_name(to) => "code can't use that as a name",
            // `a` is a type parameter where a function has one of that name.
            d if is_type(d) && !capital => "it needs a capital letter",
            _ => return Ok(()),
        };
        Err(taken(to, format!("{} can't be called `{to}`: {why}", sort(&d)), None))
    }

    /// The names of `ns` that are not what they are in `before`, and what these are under: `Show`
    /// for `Show.show`. A library's names are its own business, all but its alias.
    fn moved_names<'n>(&self, before: &NsMap, ns: &'n NsMap) -> IndexSet<&'n str> {
        let own = |n: &str, h: &str| self.is_lib_hash(h) || !self.is_pinned(ns, n);
        let moved = ns.iter().filter(|(n, h)| before.get(*n) != Some(*h) && own(n, h));
        let names = moved.flat_map(|(n, _)| [Some(n.as_str()), n.rsplit_once('.').map(|(over, _)| over)]);
        names.flatten().filter(|n| ns.contains_key(*n)).collect()
    }

    /// Refuse the names that `ns` has and `before` hasn't, where code would take one for something
    /// else, or something else for it. `at`: where a text gives these definitions.
    pub(crate) async fn check_new_names(&mut self, before: &NsMap, ns: &NsMap, at: &HashMap<String, Pos>) -> CbResult<()> {
        let names = self.moved_names(before, ns);
        let hashes: Vec<String> = names.iter().flat_map(|n| [ns.get(*n), before.get(*n)]).flatten().cloned().collect();
        self.load_shallow(hashes).await?;
        self.names_mean_one_thing(before, ns, at)
    }

    fn names_mean_one_thing(&self, before: &NsMap, ns: &NsMap, at: &HashMap<String, Pos>) -> CbResult<()> {
        let def = |ns: &NsMap, name: &str| self.try_def(ns.get(name)?);
        let names = self.moved_names(before, ns);
        for name in &names {
            let Some(d) = def(ns, name) else { continue };
            let Some(why) = of_the_language(name, &d) else { continue };
            if def(before, name).is_none_or(|d| of_the_language(name, &d).is_none()) {
                return Err(taken(name, format!("{} can't be called `{name}`: {why}", sort(&d)), at.get(*name).copied()));
            }
        }

        // `Show.show`, for each trait `Show` that is new or changed, or has something new under it.
        let hidden = |naming: &Naming, of: &str| -> Vec<String> {
            let Some(d) = def(naming.ns, of) else { return vec![] };
            let Def::Type(t) = &*d else { return vec![] };
            let ctx = naming.ctx(self, &[]);
            // Asking what a name means reads all types, and one can have thousands of constructors.
            let free = |m: &str| t.variants.is_some() && !naming.ns.contains_key(&format!("{of}.{m}")) && builtin(&format!("{of}.{m}")).is_none();
            members(t).into_iter().filter(|m| !free(m) && !means_member(&ctx, of, &naming.ns[of], m)).map(str::to_string).collect()
        };
        let naming = self.naming(ns);
        for of in names {
            let now = hidden(&naming, of);
            if now.is_empty() {
                continue;
            }
            let was = hidden(&self.naming(before), of);
            let Some(m) = now.iter().find(|m| !was.contains(m)) else { continue };
            let Some(d) = def(ns, of) else { continue };
            let Def::Type(t) = &*d else { continue };
            let (full, kind) = (format!("{of}.{m}"), sort(&d).split(' ').next_back().unwrap_or_default());
            if ns.contains_key(&full) && !before.contains_key(&full) {
                let text = format!("`{full}` is {} of the {kind} `{of}`, so nothing else can be called that", part(t));
                return Err(taken(&full, text, at.get(&full).copied()));
            }
            let what = if ns.contains_key(&full) { "something else here" } else { "the language's own" };
            return Err(taken(of, format!("the {kind} `{of}` can't have {} `{m}`: `{full}` is {what}", part(t)), at.get(of).copied()));
        }
        Ok(())
    }
}
