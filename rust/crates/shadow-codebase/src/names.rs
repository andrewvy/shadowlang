//! A namespace, and the names its code was written with.
//!
//! A definition refers to others by hash. Names whose definitions have the same body hold the
//! same hash, so the hash can't say which of them a caller was written with, and an edit of one
//! of them must reach that name's callers and nobody else's. So a namespace keeps, beside its
//! names, what its definitions call the hashes they refer to ([`Written`]).
//!
//! Only what the names leave open is kept. A definition is taken to call a hash by the first
//! name (in UTF-16 order) that holds it, and itself by its own name; what it was written with is
//! kept where that is another one. A namespace whose names all hold different code, and that has
//! no to-dos, keeps nothing, and is stored and hashed as it was before namespaces kept this.
//!
//! A name that is kept and holds another hash by now, or is gone, marks code that was left on an
//! older version (a to-do): it is shown as a hash, and never follows another name that holds it
//! or comes to hold it. It follows the name it was written with again once it fits what that
//! holds (see [`crate::behind`]). If that is gone, this takes somebody who gives the name to
//! something while nothing has it. Where something else has it already, what is gone is kept
//! under a name that nothing can have ([`gone_name`]), so the code stays on it.
//!
//! A library's code is nobody's to edit here. What it calls things is not kept either: it is
//! read with the library's own names, never with this codebase's.

use crate::edit::comp_of;
use crate::env::{Ctx, Lookups};
use crate::sorts::Declared;
use crate::{Codebase, Kind, NsMap};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use shadow_core::ast::{Def, Expr, ExprKind, TableDef, TermDef, TypeDef, plain_name};
use shadow_core::hash::{is_hash_like, utf16_cmp};
use shadow_core::short_hash;
use shadow_lang::attributes::{impl_name, of_impl};
use shadow_lang::core::{direct_deps, library_table, map_expr, origin_eff, rules_in, rules_term, table_eff, table_library, typedef_name};
use shadow_lang::print::{Names, print_def, print_def_at, print_head, print_type_with, shorten, values_of};
use shadow_lang::resolve::{NameCtx, type_named};
use shadow_lang::surface::Import;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

/// What a definition calls one hash it refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Called {
    /// By one name.
    By(String),
    /// By several: a name for each time it refers to the hash, in the order its code is walked.
    Each(Vec<String>),
}

impl Called {
    fn nth(&self, i: usize) -> Option<&str> {
        match self {
            Called::By(n) => Some(n),
            Called::Each(ns) => ns.get(i).map(String::as_str),
        }
    }

    /// Every name in it, in order.
    pub fn names(&self) -> &[String] {
        match self {
            Called::By(n) => std::slice::from_ref(n),
            Called::Each(ns) => ns,
        }
    }
}

/// Definition name -> hash it refers to -> what it calls it.
pub type Written = IndexMap<String, IndexMap<String, Called>>;

/// What one definition refers to: each hash, and the name it goes by there (None: just the
/// hash). One entry stands for every reference to the hash; several are one each, in the order
/// the code is walked.
pub(crate) type Uses = IndexMap<String, Vec<Option<String>>>;

/// The names of a library's own code: the first name of each hash in each library, and in any.
#[derive(Default)]
struct LibNames<'a> {
    of: HashMap<&'a str, HashMap<&'a str, &'a str>>,
    any: HashMap<&'a str, &'a str>,
}

/// What the tables of a namespace are called. A table keeps the name it was made with when it
/// is renamed: its rows are kept under that name, and effects and grants name the table by it.
#[derive(Debug, Clone, Default)]
pub struct TableNames {
    /// The name a table was made with -> its names now, in order. Only one, but for branches
    /// that made a table each under one name, or an older build that let two names have one.
    called: HashMap<String, Vec<String>>,
    names: HashSet<String>,
}

impl TableNames {
    pub fn new(cb: &Codebase, ns: &NsMap) -> TableNames {
        let mut out = TableNames::default();
        for (n, h) in ns.iter().filter(|(_, h)| cb.kind_of(h) == Some(Kind::Table)) {
            if let Some(Def::Table(t)) = cb.try_def(h).as_deref() {
                out.called.entry(t.name.clone()).or_default().push(n.clone());
                out.names.insert(n.clone());
            }
        }
        // A library's private tables have no name here, but effects and grants name them.
        for (alias, h) in ns.iter().filter(|(n, h)| !n.contains('.') && cb.is_lib_hash(h)) {
            let Some(Def::Lib(lib)) = cb.try_def(h).as_deref().cloned() else { continue };
            let Some(tables) = &lib.tables else { continue };
            for made in tables.keys().chain([&library_table(&lib.name, "*")]) {
                if let Some(rest) = made.strip_prefix(&lib.name) {
                    out.called.entry(made.clone()).or_insert_with(|| vec![format!("{alias}{rest}")]);
                }
            }
        }
        out.called.values_mut().for_each(|ns| ns.sort_by(|a, b| utf16_cmp(a, b)));
        out
    }

    /// The names of the table made as `made`.
    pub fn of(&self, made: &str) -> &[String] {
        self.called.get(made).map(Vec::as_slice).unwrap_or_default()
    }

    /// The name that the table called `name` was made with.
    pub fn made(&self, name: &str) -> Option<&str> {
        self.called.iter().find(|(_, names)| names.iter().any(|n| n == name)).map(|(made, _)| made.as_str())
    }

    /// What all tables are called. `acme.*` are those of the library `acme`.
    pub fn all(&self) -> Vec<String> {
        let mut all: Vec<String> = self.called.values().flatten().cloned().collect();
        all.sort_by(|a, b| utf16_cmp(a, b));
        all
    }

    /// What the table made as `made` is called. One that is gone is called what it was made as,
    /// with a number where another table has that name by now.
    pub fn called(&self, made: &str) -> String {
        match self.of(made).first() {
            Some(n) => n.clone(),
            None if self.names.contains(made) => format!("{made}~1"),
            None => made.to_string(),
        }
    }

    /// An effect as code that uses these tables writes it: `Db<memos>` for `Db<notes>`, once
    /// `notes` was renamed to `memos`.
    pub fn effect(&self, e: &str) -> String {
        table_eff(e).map_or_else(|| e.to_string(), |made| format!("Db<{}>", self.called(made)))
    }

    /// An effect as an environment grants it, with the table it is for if that is called
    /// something else now: "Db<notes> (the table `memos`)".
    pub fn grant(&self, e: &str) -> String {
        // A library's table goes by its library's name, whatever that is called here.
        match table_eff(e).filter(|made| table_library(made).is_none()).and_then(|made| self.of(made).first().filter(|n| *n != made)) {
            Some(now) => format!("{e} (the table `{now}`)"),
            None => e.to_string(),
        }
    }
}

/// An effect as an environment grants it: the hash of an origin in it becomes the origin's
/// address, `Net<https://api.example.com>`. The origin has to be loaded.
pub fn grant_form(cb: &Codebase, e: &str) -> String {
    if let Some((base, h)) = origin_eff(e).filter(|(_, h)| is_hash_like(h))
        && let Some(Def::Type(t)) = cb.try_def(h).as_deref()
        && let Some(origin) = &t.origin
    {
        return format!("{base}<{origin}>");
    }
    e.to_string()
}

/// What the definitions of a namespace call the hashes they refer to.
pub struct Naming<'a> {
    pub(crate) ns: &'a NsMap,
    /// The first name of each hash.
    first: HashMap<&'a str, &'a str>,
    /// The libraries pinned here, by alias.
    libs: Vec<(&'a str, Option<Arc<Def>>)>,
    lib_names: OnceLock<LibNames<'a>>,
    tables: OnceLock<TableNames>,
    unedited: Unedited,
}

/// What an edit would add to a namespace, for reading it as it is.
struct Unedited {
    terms: IndexSet<String>,
    /// By name: the types, and the tables.
    names: IndexMap<String, String>,
    declared: Declared<'static>,
    lookups: Lookups,
}

/// Is what a namespace has under a pinned library's name (`held`) what `lib` exports as `name`?
/// It is, unless an older build let the namespace keep a name of its own there. Taken to be so
/// where nothing says otherwise: the name is free, or the library is not loaded.
pub(crate) fn exports(lib: Option<&Def>, name: &str, held: Option<&String>) -> bool {
    match (lib, held) {
        (Some(Def::Lib(l)), Some(h)) => l.exports.get(name) == Some(h),
        _ => true,
    }
}

/// Keep the earlier of two names of one hash.
fn earlier<'a>(map: &mut HashMap<&'a str, &'a str>, h: &'a str, n: &'a str) {
    map.entry(h).and_modify(|f| *f = if utf16_cmp(n, f).is_lt() { n } else { *f }).or_insert(n);
}

impl<'a> Naming<'a> {
    pub fn new(cb: &Codebase, ns: &'a NsMap) -> Naming<'a> {
        let mut first = HashMap::with_capacity(ns.len());
        let mut libs = vec![];
        for (n, h) in ns {
            if !n.contains('.') && cb.is_lib_hash(h) {
                libs.push((n.as_str(), cb.try_def(h)));
            }
            earlier(&mut first, h, n);
        }
        let unedited = Unedited { terms: IndexSet::new(), names: IndexMap::new(), declared: Declared::new(), lookups: Lookups::settled() };
        Naming { ns, first, libs, lib_names: OnceLock::new(), tables: OnceLock::new(), unedited }
    }

    /// What names stand for in a file with these `use` lines.
    pub(crate) fn ctx<'b>(&'b self, cb: &'b Codebase, imports: &'b [Import]) -> Ctx<'b> {
        let Unedited { terms, names, declared, lookups } = &self.unedited;
        Ctx { cb, ns: self.ns, batch_terms: terms, batch_types: names, batch_tables: names, declared, imports, lookups }
    }

    /// The alias of the library a name is mounted from.
    fn library(&self, name: &str) -> Option<&'a str> {
        let (alias, export) = name.split_once('.').map_or((name, None), |(a, n)| (a, Some(n)));
        let (alias, lib) = self.libs.iter().find(|(a, _)| *a == alias)?;
        export.is_none_or(|n| exports(lib.as_deref(), n, self.ns.get(name))).then_some(*alias)
    }

    /// What the tables are called.
    pub(crate) fn tables(&self, cb: &Codebase) -> &TableNames {
        self.tables.get_or_init(|| TableNames::new(cb, self.ns))
    }

    /// Is this name a pinned library's: its alias, or one that it exports?
    pub fn is_library(&self, name: &str) -> bool {
        self.library(name).is_some()
    }

    fn lib_names(&self) -> &LibNames<'a> {
        self.lib_names.get_or_init(|| {
            let mut out = LibNames::default();
            for (n, h) in self.ns {
                if let Some(alias) = self.library(n) {
                    earlier(out.of.entry(alias).or_default(), h, n);
                    earlier(&mut out.any, h, n);
                }
            }
            out
        })
    }

    /// The name `of` is taken to call `h` by when nothing says otherwise.
    pub(crate) fn assumed(&self, of: &str, h: &str) -> Option<&'a str> {
        let ns: &'a NsMap = self.ns;
        if let Some((n, own)) = ns.get_key_value(of)
            && own == h
        {
            return Some(n);
        }
        match self.library(of) {
            None => self.first.get(h).copied(),
            Some(alias) => {
                let l = self.lib_names();
                l.of.get(alias).and_then(|m| m.get(h)).or_else(|| l.any.get(h)).copied()
            }
        }
    }

    /// What is kept for the `i`-th time `of` refers to `h`.
    fn kept(&self, of: &str, h: &str, i: usize) -> Option<&'a str> {
        let ns: &'a NsMap = self.ns;
        ns.written().get(of)?.get(h)?.nth(i)
    }

    /// The name `of` calls `h` by, the `i`-th time it refers to it (from 0). None when it has
    /// none: the name it was written with holds another version now or is gone, or no name holds
    /// the hash.
    pub fn name(&self, of: &str, h: &str, i: usize) -> Option<&'a str> {
        let ns: &'a NsMap = self.ns;
        let name = match self.kept(of, h, i) {
            Some(n) => Some(n).filter(|n| ns.get(*n).is_some_and(|now| now == h)),
            None => self.assumed(of, h),
        };
        name.map(|n| ns.shown(n))
    }

    /// What `of` calls `h`: as [`Naming::name`] for each entry, but with the name of an older
    /// version, or one that is gone, where that is what is kept.
    pub(crate) fn called(&self, of: &str, h: &str) -> Vec<Option<&'a str>> {
        let ns: &'a NsMap = self.ns;
        match ns.written().get(of).and_then(|m| m.get(h)) {
            Some(c) => c.names().iter().map(|n| Some(n.as_str())).collect(),
            None => vec![self.assumed(of, h)],
        }
    }

    /// What `name`, which is gone and held `h`, is called now if it was a library's that is pinned
    /// under another alias.
    pub(crate) fn realiased(&self, name: &str, h: &str) -> Option<&'a str> {
        let (_, export) = name.split_once('.')?;
        let ns: &'a NsMap = self.ns;
        let mut names = self.libs.iter().filter_map(|(alias, _)| ns.get_key_value(&format!("{alias}.{export}")));
        names.find(|(_, now)| *now == h).map(|(n, _)| n.as_str())
    }

    /// The names `of` refers to `h` by now, each once (None: just the hash).
    pub fn names(&self, of: &str, h: &str) -> Vec<Option<&'a str>> {
        let times = self.ns.written().get(of).and_then(|m| m.get(h)).map_or(1, |c| c.names().len());
        let mut out = vec![];
        for n in (0..times).map(|i| self.name(of, h, i)) {
            if !out.contains(&n) {
                out.push(n);
            }
        }
        out
    }

    /// How a definition's types and tables read: by the names it was written with.
    pub fn of<'b>(&'b self, cb: &'b Codebase, name: &'b str) -> WrittenNames<'b, 'a> {
        self.imported(cb, name, &[])
    }

    /// [`Naming::of`], as a file with these `use` lines writes them: `ui.page` prints `page` under
    /// `use ui.{page}`, `std.List.take` prints `List.take` under `use std.List`.
    fn imported<'b>(&'b self, cb: &'b Codebase, name: &'b str, imports: &'b [Import]) -> WrittenNames<'b, 'a> {
        WrittenNames { naming: self, of: name, ctx: self.ctx(cb, imports) }
    }

    /// What must be kept of what `of` calls things for it to read back from this namespace.
    pub(crate) fn keep<'b>(&'b self, of: &str, uses: &'b Uses) -> IndexMap<String, Called> {
        let mut out = IndexMap::new();
        for (h, names) in uses {
            let assumed = self.assumed(of, h);
            let now = |n: &'b str| {
                // Nothing has the name any more that it was.
                let n = if self.ns.contains_key(plain_name(n)) { n } else { plain_name(n) };
                if self.ns.contains_key(n) { n } else { self.realiased(n, h).unwrap_or(n) }
            };
            let names: Option<Vec<&str>> = names.iter().map(|n| n.as_deref().map(now).or(assumed)).collect();
            let Some(names) = names.filter(|names| names.iter().any(|n| Some(*n) != assumed)) else { continue };
            let called = if names.iter().all(|n| *n == names[0]) {
                Called::By(names[0].to_string())
            } else {
                Called::Each(names.into_iter().map(str::to_string).collect())
            };
            out.insert(h.clone(), called);
        }
        out.sort_by(|a, _, b, _| utf16_cmp(a, b));
        out
    }
}

/// The definitions that changes wrote, by name, with what each calls the hashes it refers to.
#[derive(Debug, Clone, Default)]
pub(crate) struct Came {
    pub calls: HashMap<String, HashMap<String, Called>>,
}

impl Came {
    /// The definitions that call something by a name that `ns` doesn't have, each with that name, in
    /// order.
    pub(crate) fn lost(&self, ns: &NsMap) -> BTreeSet<(&str, &str)> {
        let calls = self.calls.iter().flat_map(|(of, m)| m.values().flat_map(Called::names).map(move |n| (of.as_str(), n.as_str())));
        calls.filter(|(_, n)| !ns.contains_key(*n)).collect()
    }

    fn says(&self, of: &str, h: &str) -> &[String] {
        self.calls.get(of).and_then(|m| m.get(h)).map(Called::names).unwrap_or_default()
    }
}

/// What became of the names that something had before.
#[derive(Debug, Clone, Default)]
pub(crate) struct Renamed {
    /// Those that it doesn't have any more, each with its name now.
    pub names: IndexMap<String, String>,
    /// Those of what is gone, each with what the code that uses it calls it from then on: another name
    /// that it has, or a [`gone_name`].
    pub gone: IndexMap<String, String>,
}

impl From<IndexMap<String, String>> for Renamed {
    fn from(names: IndexMap<String, String>) -> Renamed {
        Renamed { names, gone: IndexMap::new() }
    }
}

/// What the code that stays on something calls it which is gone while something else has its name:
/// nothing can have this one, so the code never comes to use that instead. People read it as the
/// name that it was ([`plain_name`]).
pub(crate) fn gone_name(name: &str) -> String {
    format!("{}~1", plain_name(name))
}

/// Is this what code calls something that is gone?
pub(crate) fn is_gone_name(name: &str) -> bool {
    plain_name(name) != name
}

/// Where names end up that are renamed in this order.
pub(crate) fn renamed(renames: &[(String, String)]) -> IndexMap<String, String> {
    let mut was: HashMap<&String, &String> = HashMap::new();
    for (from, to) in renames {
        let first = was.remove(from).unwrap_or(from);
        was.insert(to, first);
    }
    was.into_iter().map(|(now, was)| (was.clone(), now.clone())).collect()
}

/// What code calls the hashes it refers to, as an edit finds it: what the namespace before the
/// edit says, moved along with the names the edit renames.
pub(crate) struct Refs<'a> {
    before: Naming<'a>,
    /// A name before the edit -> the one that code goes by now that uses it, where that is another.
    now: IndexMap<String, String>,
    /// A name now -> the one it had before.
    was: HashMap<String, String>,
    /// Definitions that came with names of their own (changes being applied to a namespace).
    came: Came,
    /// Whether what was left on an older version of something follows the names it was written with
    /// again, all but these. None: it stays on that.
    but: Option<HashSet<String>>,
    /// Names that the edit takes away.
    leaving: HashSet<String>,
    /// Names that nothing had before the edit, with what they hold after it.
    given: HashMap<String, String>,
    /// What some definitions don't follow (see `changes/parts.rs`).
    pub(crate) stays: Stays,
}

/// By definition, the names that it stays on the older version of.
pub(crate) type Stays = HashMap<String, HashSet<String>>;

impl<'a> Refs<'a> {
    pub(crate) fn new(before: Naming<'a>, renamed: Renamed, came: Came) -> Refs<'a> {
        let was = renamed.names.iter().map(|(was, now)| (now.clone(), was.clone())).collect();
        let now = renamed.names.into_iter().chain(renamed.gone).collect();
        Refs { before, now, was, came, but: None, leaving: HashSet::new(), given: HashMap::new(), stays: Stays::new() }
    }

    /// What used the name `was`, which goes, uses another one from now on.
    pub(crate) fn goes_by(&mut self, was: &str, now: &str) {
        self.now.insert(was.into(), now.into());
        if !self.before.ns.contains_key(now) {
            self.was.entry(now.into()).or_insert(was.into());
        }
    }

    /// The namespace before the edit.
    pub(crate) fn before(&self) -> &Naming<'a> {
        &self.before
    }

    /// What a name from before the edit is now.
    pub(crate) fn now<'b>(&'b self, name: &'b str) -> &'b str {
        self.now.get(name).map_or(name, String::as_str)
    }

    /// The names that nothing had before the edit, by what they hold in `ns`, which it leaves.
    pub(crate) fn give(&mut self, ns: &NsMap) {
        self.given = ns.iter().filter(|(n, _)| !self.before.ns.contains_key(*n)).map(|(n, h)| (n.clone(), h.clone())).collect();
    }

    /// Was `of` written with the name `n` of something that is gone, as far as the edit finds it?
    fn is_gone(&self, n: &str) -> bool {
        !self.before.ns.contains_key(n) && !self.now.contains_key(n)
    }

    /// Does `of`, which stayed on something that is gone, go on with what has the name from this edit
    /// on (`here` says which names there are)? Nobody can tell from the older changes, so the edit
    /// says it.
    pub(crate) fn goes_on(&self, of: &str, here: &dyn Fn(&str) -> bool) -> bool {
        let names = self.kept(of).into_iter().flat_map(|kept| kept.values()).flat_map(Called::names);
        self.catches_up(of) && names.into_iter().any(|n| n != of && self.is_gone(n) && here(n))
    }

    /// The same of one that the name holds the same code for: it was written for that, whatever became
    /// of it since.
    pub(crate) fn has_again(&self, of: &str, h: &str) -> bool {
        let kept = self.kept(of).and_then(|kept| kept.get(h)).map(Called::names).unwrap_or_default();
        !self.came(of) && kept.iter().any(|n| n != of && self.is_gone(n) && self.given.get(n).is_some_and(|now| now == h))
    }

    /// What a name of now was before the edit.
    pub(crate) fn was<'b>(&'b self, name: &'b str) -> &'b str {
        self.was.get(name).map_or(name, String::as_str)
    }

    /// Have what was left on an older version of something follow the names it was written with, all
    /// `but` these definitions. What is `leaving` neither follows nor is followed.
    pub(crate) fn catch_up(mut self, but: HashSet<String>, leaving: &[String]) -> Refs<'a> {
        self.but = Some(but);
        self.leaving = leaving.iter().cloned().collect();
        self
    }

    /// Does `of` follow every name it was written with, also one that holds another version than it
    /// refers to?
    pub(crate) fn catches_up(&self, of: &str) -> bool {
        self.but.as_ref().is_some_and(|but| !but.contains(of)) && !self.leaves(of) && !self.came(of) && self.kept(of).is_some()
    }

    /// `of` stays on the older versions that it refers to after all.
    pub(crate) fn hold_back(&mut self, of: &str) {
        self.but.iter_mut().for_each(|but| _ = but.insert(of.to_string()));
    }

    /// `of` follows the names that it was written with after all.
    pub(crate) fn let_go(&mut self, of: &str) {
        self.but.iter_mut().for_each(|but| _ = but.remove(of));
    }

    /// Does the edit take this name away?
    pub(crate) fn leaves(&self, name: &str) -> bool {
        self.leaving.contains(name)
    }

    /// The name `of` follows where it refers to `h` for the `i`-th time. None where it follows
    /// nothing: it stays on an older version, or no name held the hash.
    pub(crate) fn follows(&self, of: &str, h: &str, i: usize) -> Option<&str> {
        self.may_follow(of, h, i).filter(|n| self.stays.get(of).is_none_or(|stays| !stays.contains(*n)))
    }

    fn may_follow(&self, of: &str, h: &str, i: usize) -> Option<&str> {
        if self.came(of) {
            let names = self.came.says(of, h);
            return names.get(i).or(names.first()).map(String::as_str);
        }
        // What it was written for is not itself, even if it has the name by now.
        let other = |n: &&str| *n != of || !self.is_gone(n);
        let written = || self.before.kept(self.was(of), h, i).filter(other).map(|n| self.now(n)).filter(|n| !self.leaves(n));
        self.catches_up(of).then(written).flatten().or_else(|| self.holds(of, h, i))
    }

    /// The name that `of`, which was here before the edit, calls `h` by where it refers to it for the
    /// `i`-th time, if that held it.
    pub(crate) fn holds(&self, of: &str, h: &str, i: usize) -> Option<&str> {
        self.before.name(self.was(of), h, i).map(|n| self.now(n))
    }

    /// What `of` calls `h`, also where the name holds another version of it.
    pub(crate) fn called(&self, of: &str, h: &str) -> Vec<Option<String>> {
        if self.came(of) {
            let names = self.came.says(of, h);
            return if names.is_empty() { vec![None] } else { names.iter().cloned().map(Some).collect() };
        }
        let now = |n: &str| {
            // Something else may get the name of what is gone. This stays on what it was written for.
            let is_that = n != of && (self.catches_up(of) || self.given.get(n).is_some_and(|now| now == h));
            if self.is_gone(n) && !is_that { gone_name(n) } else { self.now(n).to_string() }
        };
        self.before.called(self.was(of), h).into_iter().map(|n| n.map(now)).collect()
    }

    /// Did this definition come with names of its own?
    pub(crate) fn came(&self, of: &str) -> bool {
        self.came.calls.contains_key(of)
    }

    pub(crate) fn any_came(&self) -> bool {
        !self.came.calls.is_empty()
    }

    /// The names that the definitions which came call things by, each with what.
    pub(crate) fn came_with(&self) -> impl Iterator<Item = (&str, &String)> {
        let calls = self.came.calls.values().flatten();
        calls.flat_map(|(h, c)| c.names().iter().map(move |n| (n.as_str(), h)))
    }

    /// What the namespace before the edit keeps of what `of` calls things.
    pub(crate) fn kept(&self, of: &str) -> Option<&IndexMap<String, Called>> {
        self.before.ns.written().get(self.was(of))
    }

    /// How many entries say what `of` calls `h`; None where it is taken to call it by the first
    /// name that holds it.
    pub(crate) fn says(&self, of: &str, h: &str) -> Option<usize> {
        if self.came(of) {
            return Some(self.came.says(of, h).len());
        }
        self.kept(of)?.get(h).map(|c| c.names().len())
    }

    /// The hash a name of now held before the edit.
    pub(crate) fn held(&self, name: &str) -> Option<&'a String> {
        self.had(name).map(|(_, h)| h)
    }

    /// What a name of now was before the edit, and what it held.
    pub(crate) fn had<'b>(&'b self, name: &'b str) -> Option<(&'b str, &'a String)> {
        let (was, ns) = (self.was(name), self.before.ns);
        Some((was, ns.get(was)?))
    }

    /// Is this what something is called now that was there before the edit?
    pub(crate) fn was_there(&self, name: &str) -> bool {
        self.held(name).is_some() || self.now.iter().any(|(was, now)| now == name && self.before.ns.contains_key(was))
    }

    /// The table that was made as `made`, before the edit: what that name is now, and its hash.
    pub(crate) fn table(&self, cb: &Codebase, made: &str) -> Option<(&str, &str)> {
        let (n, h) = self.before.ns.get_key_value(self.before.tables(cb).of(made).first()?)?;
        Some((self.now(n), h))
    }

    /// Was this the name, before the edit, that code which says nothing else is taken to call `h` by?
    pub(crate) fn stood_for(&self, was: &str, h: &str) -> bool {
        self.before.first.get(h).is_some_and(|n| *n == was)
    }

    /// The names from before the edit that `ns` has no more, each with what it held.
    pub(crate) fn gone<'b>(&'b self, ns: &'b NsMap) -> impl Iterator<Item = (&'b str, &'b str)> {
        self.before.ns.iter().map(|(n, h)| (self.now(n), h.as_str())).filter(|(n, _)| !ns.contains_key(*n))
    }

    /// The names that hold another hash in `ns` than before the edit: what each was before, with that
    /// hash, and what it is now.
    pub(crate) fn moved<'b>(&'b self, ns: &'b NsMap) -> impl Iterator<Item = (&'b str, &'b String, &'b str)> {
        self.before.ns.iter().map(|(n, h)| (n.as_str(), h, self.now(n))).filter(|(_, h, now)| ns.get(*now).is_some_and(|is| is != *h))
    }

    /// The hashes whose first name in `after` is not the one they had: code that says nothing
    /// about them is now taken to call them something else.
    pub(crate) fn reassumed<'b>(&self, after: &'b Naming) -> HashSet<&'b str> {
        after.first.iter().filter(|(h, n)| self.before.first.get(*h).is_some_and(|b| self.now(b) != **n)).map(|(h, _)| *h).collect()
    }
}

/// The names one definition was written with, for printing it.
pub struct WrittenNames<'a, 'n> {
    naming: &'a Naming<'n>,
    of: &'a str,
    /// What a name stands for where it prints.
    ctx: Ctx<'a>,
}

impl WrittenNames<'_, '_> {
    fn short(&self, full: &str) -> String {
        shorten(full, self.ctx.imports)
    }
}

impl Names for WrittenNames<'_, '_> {
    fn term(&self, h: &str) -> Option<String> {
        self.naming.name(self.of, h, 0).map(|n| self.short(n))
    }
    fn type_(&self, h: &str) -> Option<String> {
        let mut ways = match self.naming.name(self.of, h, 0) {
            Some(n) => vec![self.short(n), n.to_string()],
            None if let Some(n) = typedef_name(h) => vec![n.to_string(), format!("builtin.{n}")],
            None => match self.ctx.cb.try_def(h).as_deref() {
                Some(Def::Type(t)) => vec![self.short(plain_name(&t.name))],
                _ => return None,
            },
        };
        let reads = |n: &String| self.ctx.ambiguous(n).is_none() && type_named(&self.ctx, n).as_deref() == Some(h);
        Some(ways.swap_remove(ways.iter().position(reads).unwrap_or(0)))
    }
    fn table(&self, made: &str) -> Option<String> {
        Some(self.short(self.naming.ns.shown(&self.naming.tables(self.ctx.cb).called(made))))
    }
    fn written(&self, name: &str) -> String {
        self.short(name)
    }
    fn declared(&self, h: &str) -> Option<Arc<TypeDef>> {
        self.ctx.cb.type_def(h)
    }
    fn reader(&self) -> Option<&dyn NameCtx> {
        Some(&self.ctx)
    }
}

/// The names a definition is printed with that is no namespace's: what it `calls` the hashes it
/// refers to. What it has no name for prints as a hash, which can't be saved again.
struct CalledNames<'a, 'n> {
    calls: &'a HashMap<String, Called>,
    others: WrittenNames<'a, 'n>,
}

impl CalledNames<'_, '_> {
    fn called(&self, h: &str) -> Option<&str> {
        self.calls.get(h)?.nth(0)
    }
}

impl Names for CalledNames<'_, '_> {
    fn term(&self, h: &str) -> Option<String> {
        self.called(h).map(|n| self.others.short(n))
    }
    fn type_(&self, h: &str) -> Option<String> {
        if typedef_name(h).is_some() {
            return self.others.type_(h);
        }
        let (full, ctx) = (self.called(h)?, &self.others.ctx);
        let short = Some(self.others.short(full)).filter(|n| ctx.ambiguous(n).is_none() && type_named(ctx, n) == type_named(ctx, full));
        short.or_else(|| Some(full.to_string()))
    }
    fn table(&self, made: &str) -> Option<String> {
        self.others.table(made)
    }
    fn written(&self, name: &str) -> String {
        self.others.written(name)
    }
    fn declared(&self, h: &str) -> Option<Arc<TypeDef>> {
        self.others.declared(h)
    }
    fn reader(&self) -> Option<&dyn NameCtx> {
        self.others.reader()
    }
}

/// The hash a reference in code stored as `own` stands for (a member of its own cycle is
/// written by position).
pub fn hash_in(own: &str, e: &Expr) -> Option<String> {
    match &e.k {
        ExprKind::Ref { h, .. } => Some(h.clone()),
        ExprKind::CRef { i, .. } => own.rfind('.').map(|dot| format!("{}.{i}", &own[..dot])),
        _ => None,
    }
}

/// `d`, stored as `own`, with what it refers to written by name (`BRef`). `name` is asked for
/// each reference in the order the code is walked, with its hash and how many references to
/// that hash came before it; where it knows none, the reference stays a hash.
pub(crate) fn by_name(d: &TermDef, own: &str, name: &mut dyn FnMut(&str, usize) -> Option<String>) -> TermDef {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out = d.clone();
    out.body = map_expr(out.body, &mut |e| {
        let Some(h) = hash_in(own, &e) else { return e };
        let i = seen.entry(h.clone()).or_default();
        *i += 1;
        let d = match &e.k {
            ExprKind::Ref { d, .. } | ExprKind::CRef { d, .. } => d.clone(),
            _ => None,
        };
        e.keep(match name(&h, *i - 1) {
            Some(name) => ExprKind::BRef { name, d },
            None => ExprKind::Ref { h, d },
        })
    });
    out
}

impl Codebase {
    /// What the code of a namespace calls things.
    pub fn naming<'a>(&self, ns: &'a NsMap) -> Naming<'a> {
        Naming::new(self, ns)
    }

    /// Does the code of `name`, which is what it was `before`, call something by another name now?
    pub(crate) fn reworded(&self, before: &Refs, now: &Naming, name: &str) -> bool {
        let refers = now.ns.get(name).map(|h| self.refers_to(h)).unwrap_or_default();
        refers.iter().any(|h| before.called(name, h).iter().map(Option::as_deref).ne(now.called(name, h)))
    }

    /// Whose names an older version of `name` is read with: the current one's are not its own.
    fn reads_as<'b>(naming: &Naming, name: &'b str, hash: &str) -> &'b str {
        if naming.ns.get(name).is_some_and(|h| h == hash) { name } else { "" }
    }

    /// Does the definition at `hash` refer to `x`? Any two of one cycle are taken to.
    pub(crate) fn uses(&self, hash: &str, x: &str) -> bool {
        self.info(hash).is_some_and(|i| i.deps.iter().any(|d| d == x)) || comp_of(hash).is_some_and(|c| comp_of(x) == Some(c))
    }

    /// What the definition at `hash` refers to directly: terms, then types, then the others of
    /// its own cycle. Empty if it is not loaded.
    pub(crate) fn refers_to(&self, hash: &str) -> Vec<String> {
        let Some(d) = self.try_def(hash) else { return vec![] };
        let (terms, types) = direct_deps(&d);
        terms.into_iter().chain(types).chain(self.members_used(hash)).collect()
    }

    /// What the definition of `name` at `hash` refers to directly: each hash, and the names the
    /// code calls it by now, None where it is left on a version no name holds.
    pub fn refers<'a>(&self, naming: &Naming<'a>, name: &str, hash: &str) -> Vec<(String, Vec<Option<&'a str>>)> {
        let of = Codebase::reads_as(naming, name, hash);
        let used = self.refers_to(hash).into_iter().map(|h| (naming.names(of, &h), h)).map(|(names, h)| (h, names));
        let tables = self.tables_named(naming, hash).into_iter().map(|(n, h)| (h.to_string(), vec![Some(n)]));
        used.chain(tables).collect()
    }

    /// What the code of `name` still uses an older version of, by the names that it was written
    /// with, and which. Its text can't be read back: that has a hash there, or a name that means
    /// another one.
    pub fn uses_old(&self, naming: &Naming, name: &str) -> IndexMap<String, String> {
        let mut old = IndexMap::new();
        let Some(hash) = naming.ns.get(name) else { return old };
        for (h, names) in self.refers(naming, name, hash) {
            if !names.contains(&None) {
                continue;
            }
            for called in naming.called(name, &h) {
                let called = match (called, self.try_def(&h).as_deref()) {
                    (Some(n), _) if naming.ns.get(n) == Some(&h) => continue,
                    (Some(n), _) => plain_name(n).to_string(),
                    (None, Some(Def::Type(t))) => plain_name(&t.name).to_string(),
                    (None, _) => short_hash(&h),
                };
                old.insert(called, h.clone());
            }
        }
        old
    }

    /// Whether the code of `name` still uses an older version of something ([`Codebase::uses_old`]).
    pub fn is_behind(&self, naming: &Naming, name: &str) -> bool {
        !self.uses_old(naming, name).is_empty()
    }

    /// The names whose code refers to `hash` directly, in order. With `name`, only the code that
    /// calls it that: another name may hold the same code.
    pub(crate) fn callers_of(&self, naming: &Naming, name: Option<&str>, hash: &str) -> Vec<String> {
        let calls = |n: &str| name.is_none_or(|name| naming.names(n, hash).contains(&Some(name)));
        let refers = |n: &str, h: &str| self.refers_to(h).iter().any(|x| x == hash) && calls(n) || self.tables_named(naming, h).iter().any(|(_, x)| *x == hash);
        naming.ns.iter().filter(|(n, h)| refers(n, h)).map(|(n, _)| n.clone()).collect()
    }

    /// How the source of the function `name` at `hash` begins: its parameters, and what it gives.
    /// None for anything else, and if the definition is not loaded.
    pub fn head(&self, naming: &Naming, name: &str, hash: &str) -> Option<String> {
        match &*self.try_def(hash)? {
            Def::Fn(t) if t.impl_.is_none() => Some(print_head(name, t, &naming.of(self, Codebase::reads_as(naming, name, hash)))),
            _ => None,
        }
    }

    /// The code of `name` at `hash` as it was written: each thing it refers to by the name it
    /// was written with, shortened as a file with these `use` lines has it. None if the
    /// definition is not loaded.
    pub fn print(&self, naming: &Naming, name: &str, hash: &str, imports: &[Import]) -> Option<String> {
        let of = Codebase::reads_as(naming, name, hash);
        Some(print_def(name, &self.named_def(naming, name, hash)?, hash, &naming.imported(self, of, imports)))
    }

    /// [`Codebase::print`], and where in the text the expression is that `path` leads to
    /// (`print_def_at`).
    pub(crate) fn print_at(&self, naming: &Naming, name: &str, hash: &str, path: &[usize]) -> Option<(String, Option<Range<usize>>)> {
        let of = Codebase::reads_as(naming, name, hash);
        Some(print_def_at(name, &self.named_def(naming, name, hash)?, hash, &naming.imported(self, of, &[]), path))
    }

    /// [`Codebase::print`] for someone who may save the text again: a type has its attributes in
    /// it, which `ns` keeps beside it.
    pub fn written(&self, naming: &Naming, name: &str, hash: &str, imports: &[Import]) -> Option<String> {
        let attributes = || {
            let beside = self.attributes_of(naming.ns, name).filter(|_| naming.ns.get(name).is_some_and(|h| h == hash))?;
            let h = &naming.ns[&beside];
            let Def::Fn(d) = self.named_def(naming, &beside, h)? else { return None };
            values_of(&d, h, &naming.imported(self, Codebase::reads_as(naming, &beside, h), imports))
        };
        let Some(attributes) = attributes() else { return self.print(naming, name, hash, imports) };
        let Def::Type(d) = self.named_def(naming, name, hash)? else { return None };
        Some(print_type_with(name, &d, &naming.imported(self, Codebase::reads_as(naming, name, hash), imports), &attributes))
    }

    /// The impl of `ns` that holds the attributes of its type `name`.
    pub fn attributes_of(&self, ns: &NsMap, name: &str) -> Option<String> {
        let h = ns.get(name).filter(|h| self.is_type_hash(h))?;
        let beside = match name.split_once('.') {
            Some((alias, export)) if self.is_pinned(ns, name) => format!("{alias}.{}", impl_name(export)),
            _ => impl_name(name),
        };
        let is_for = self.is_for(ns, &beside)?;
        (is_for.split_once('|') == Some(("Attributes", h.as_str())) && of_impl(&*self.term(&ns[&beside])?).is_some()).then_some(beside)
    }

    /// [`Codebase::print`] for a version of `name` that `ns` may not have, where it `calls` the
    /// hashes it refers to so. Tables, and who may look inside a type, are as `ns` has them.
    pub(crate) fn print_called(&self, naming: &Naming, (name, hash): (&str, &str), calls: &HashMap<String, Called>, imports: &[Import]) -> Option<String> {
        let names = CalledNames { calls, others: naming.imported(self, "", imports) };
        Some(print_def(name, &self.def_called(naming.ns, name, hash, &|h, i| calls.get(h)?.nth(i))?, hash, &names))
    }

    /// A definition with each thing it refers to by the name it was written with.
    fn named_def(&self, naming: &Naming, name: &str, hash: &str) -> Option<Def> {
        let of = Codebase::reads_as(naming, name, hash);
        self.def_called(naming.ns, name, hash, &|h, i| naming.name(of, h, i))
    }

    /// The definition of `name` at `hash` with each thing it refers to by name: `called` says the
    /// one it has for a hash when it refers to it for the `i`-th time.
    fn def_called<'b>(&self, ns: &NsMap, name: &'b str, hash: &str, called: &dyn Fn(&str, usize) -> Option<&'b str>) -> Option<Def> {
        let d = self.try_def(hash)?;
        let mut named = |h: &str, i: usize| {
            let n = if h == hash { Some(name) } else { called(h, i) };
            Some(n.map_or_else(|| short_hash(h), str::to_string))
        };
        Some(match &*d {
            Def::Fn(t) => Def::Fn(by_name(t, hash, &mut named).into()),
            Def::Test(t) => Def::Test(by_name(t, hash, &mut named).into()),
            Def::Table(t) if let Some(rules) = rules_term(t) => {
                Def::Table(TableDef { rules: rules_in(by_name(&rules, hash, &mut named)), ..TableDef::clone(t) }.into())
            }
            // Who may look inside is up to the namespace; for a library's type, to the library.
            Def::Type(t) if t.opaque.is_some() && !self.sealed_types(ns).contains_key(hash) => {
                Def::Type(TypeDef { opaque: Some(ns.friends_of(t).to_vec()), ..TypeDef::clone(t) }.into())
            }
            other => other.clone(),
        })
    }
}
