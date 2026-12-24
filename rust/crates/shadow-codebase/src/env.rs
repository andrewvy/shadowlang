//! What name resolution and the checker see of a namespace.

use crate::impls::Chosen;
use crate::sorts::Declared;
use crate::{Codebase, NsMap, TableNames, err};
use indexmap::{IndexMap, IndexSet};
use shadow_core::ast::{Def, Expr, ExprKind, Param, TermDef, Type, TypeDef, plain_name};
use shadow_core::error::{Pos, Span};
use shadow_core::short_hash;
use shadow_lang::core::{function_names, is_builtin_typedef, library_table, map_expr, plain_encode, table_of, typedef_key, written_builtin};
use shadow_lang::lint::Queries;
use shadow_lang::print::{Names, print_sig, print_type};
use shadow_lang::resolve::NameCtx;
use shadow_lang::surface::Import;
use shadow_lang::typecheck::{Named, TResult, TypeEnv, dictionary, own_impl};
pub(crate) use shadow_lang::typecheck::{impl_key, key_for};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A definition of the patch being computed, not hashed yet.
#[derive(Debug, Clone)]
pub struct Pend {
    pub d: Arc<TermDef>,
    pub test: bool,
    /// The parameters that flow into its result, once that is worked out, for when it has no label
    /// facts to say so.
    pub flows: Option<Vec<u32>>,
}

impl Pend {
    /// A definition as resolved, or as stored, that is still to be checked.
    pub fn new(d: TermDef, test: bool) -> Pend {
        Pend { d: Arc::new(d), test, flows: None }
    }
}

pub type Pending = IndexMap<String, Pend>;

/// The type of a table value: `Table<Key, Row>`.
pub fn table_type(key: &Type, row: &Type) -> Type {
    Type::Named { h: "Table".into(), args: Some(vec![key.clone(), row.clone()]) }
}

/// The type a table has in code: `Table<Key, Row, {Db<made>}>`, with the effect of working on it.
pub fn table_value_type(key: &Type, row: &Type, made: &str) -> Type {
    table_of(key.clone(), row.clone(), vec![format!("Db<{made}>")])
}

/// A table of the patch being computed, not hashed yet.
#[derive(Debug, Clone)]
pub struct PendTable {
    /// Its type in code (see `table_value_type`).
    pub ty: Type,
    /// The name it is made with (`TableDef::name`).
    pub made: String,
}

pub type PendingTables = IndexMap<String, PendTable>;

/// Names for printing: the first name of each hash in a namespace.
pub struct NsNames<'a> {
    cb: &'a Codebase,
    rev: Arc<HashMap<String, String>>,
    tables: Arc<TableNames>,
}

impl<'a> NsNames<'a> {
    pub fn new(cb: &'a Codebase, ns: &NsMap, extra: &[(String, String)]) -> NsNames<'a> {
        let mut rev = HashMap::new();
        for (n, h) in ns {
            rev.entry(h.clone()).or_insert_with(|| n.clone());
        }
        for (h, n) in extra {
            rev.insert(h.clone(), n.clone());
        }
        // The language's own types that something else here is called like.
        for (n, _) in shadow_lang::core::tables().typedefs.iter().filter(|(n, _)| ns.contains_key(n)) {
            if let Some(key) = typedef_key(n) {
                rev.entry(key.to_string()).or_insert_with(|| format!("builtin.{n}"));
            }
        }
        NsNames { cb, rev: Arc::new(rev), tables: Arc::new(TableNames::new(cb, ns)) }
    }
}

impl Names for NsNames<'_> {
    fn term(&self, h: &str) -> Option<String> {
        self.rev.get(h).cloned()
    }
    fn type_(&self, h: &str) -> Option<String> {
        if let Some(n) = self.rev.get(h) {
            return Some(n.clone());
        }
        if is_builtin_typedef(h) {
            return Some(h.to_string());
        }
        match self.cb.try_def(h).as_deref() {
            Some(Def::Type(t)) => Some(plain_name(&t.name).to_string()),
            _ => None,
        }
    }
    fn table(&self, made: &str) -> Option<String> {
        Some(self.tables.called(made))
    }
    fn declared(&self, h: &str) -> Option<Arc<TypeDef>> {
        self.cb.type_def(h)
    }
}

fn is_type(cb: &Codebase, h: &str) -> bool {
    cb.is_type_hash(h)
}

/// Constructors by a name for them, each with its type.
type Ctors = HashMap<String, Vec<(String, String)>>;

/// What resolving a file's names went through.
#[derive(Debug, Default)]
pub struct Lookups {
    /// The places of the imports used (for the `unused_import` lint).
    imports: Mutex<HashSet<Pos>>,
    /// The full names each type was found by, since [`Lookups::types`] was last asked.
    types: Mutex<HashMap<String, IndexSet<String>>>,
    /// What each name for a constructor stands for, kept where the namespace stays as it is:
    /// finding it reads every type.
    ctors: Option<Mutex<Ctors>>,
}

impl Lookups {
    /// For a namespace that stays as it is.
    pub fn settled() -> Lookups {
        Lookups { ctors: Some(Mutex::default()), ..Lookups::default() }
    }

    pub fn imports(&self) -> HashSet<Pos> {
        self.imports.lock().map(|u| u.clone()).unwrap_or_default()
    }

    /// The name each type went by since this was last asked, for the types that went by one.
    pub fn types(&self) -> HashMap<String, String> {
        let found = self.types.lock().map(|mut t| std::mem::take(&mut *t)).unwrap_or_default();
        found.into_iter().filter(|(_, names)| names.len() == 1).filter_map(|(h, mut names)| Some((h, names.pop()?))).collect()
    }

    fn type_by(&self, h: &str, name: &str) {
        if let Ok(mut t) = self.types.lock() {
            t.entry(h.to_string()).or_default().insert(name.to_string());
        }
    }
}

/// Name resolution's view: the namespace plus the patch's own terms and types.
pub struct Ctx<'a> {
    pub cb: &'a Codebase,
    pub ns: &'a NsMap,
    pub batch_terms: &'a IndexSet<String>,
    pub batch_types: &'a IndexMap<String, String>,
    /// The tables of the patch, each with the name it is made with.
    pub batch_tables: &'a IndexMap<String, String>,
    /// All that the patch writes. Such a name never means what the namespace holds under it.
    pub declared: &'a Declared<'a>,
    /// The `use` lines of the file being edited.
    pub imports: &'a [Import],
    pub lookups: &'a Lookups,
}

/// The full names a name stands for through these `use` lines: `page` for `ui.page` under
/// `use ui.{page}`, `List.take` for `std.List.take` under `use std.List`.
pub(crate) fn expansions(imports: &[Import], name: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for i in imports {
        let full = if name == i.short {
            i.full.clone()
        } else if let Some(rest) = name.strip_prefix(i.short.as_str()).and_then(|r| r.strip_prefix('.')) {
            format!("{}.{rest}", i.full)
        } else {
            continue;
        };
        if !out.contains(&full) {
            out.push(full);
        }
    }
    out
}

impl Ctx<'_> {
    fn expansions(&self, name: &str) -> Vec<String> {
        expansions(self.imports, name)
    }

    /// Note the imports a name went through.
    fn note(&self, name: &str) {
        let Ok(mut used) = self.lookups.imports.lock() else { return };
        for i in self.imports {
            if name == i.short || name.strip_prefix(i.short.as_str()).is_some_and(|r| r.starts_with('.')) {
                used.insert(i.pos);
            }
        }
    }

    /// Does a full name exist on its own (a definition on the branch or in the patch)?
    fn exists_direct(&self, name: &str) -> bool {
        self.declared.contains_key(name) || self.term_direct(name).is_some() || self.type_named(name).is_some()
    }

    /// What the namespace holds under this name, unless the patch writes it.
    fn held(&self, name: &str) -> Option<&String> {
        self.ns.get(name).filter(|_| !self.declared.contains_key(name))
    }

    /// The standard library's name for one that nothing else in the file, on the branch or built
    /// in has: `std.List.take` for `List.take`. With a type of the branch's own at its head
    /// (`Date`), a name is never std's. `value`: whether it stands where a value does. There
    /// `Set` is a constructor, and where a type does it is std's.
    fn in_std(&self, name: &str, value: bool) -> Option<String> {
        let head = name.split('.').next().unwrap_or(name);
        let taken = written_builtin(name).is_some()
            || shadow_lang::core::builtin_typedef(name).is_some()
            || (value && shadow_lang::core::builtin_ctor(name).is_some())
            || self.own_type(head);
        (!taken && self.is_library("std")).then(|| format!("std.{name}"))
    }

    /// Is this name mounted from a pinned library (`std.Dec.Rounding` under the pin `std`)?
    fn is_lib_name(&self, name: &str) -> bool {
        name.split_once('.').is_some_and(|(alias, _)| self.ns.get(alias).is_some_and(|h| self.cb.is_lib_hash(h)))
    }

    /// Does the branch or the patch define a type with this name itself?
    fn own_type(&self, name: &str) -> bool {
        self.type_named(name).is_some()
    }
}

impl NameCtx for Ctx<'_> {
    fn term(&self, name: &str) -> Option<Expr> {
        self.term_direct(name).or_else(|| {
            let e = self.expansions(name).iter().find_map(|f| self.term_direct(f));
            if e.is_some() {
                self.note(name);
            }
            e.or_else(|| self.in_std(name, true).and_then(|f| self.term_direct(&f)))
        })
    }
    fn type_(&self, name: &str) -> Option<String> {
        self.type_direct(name).or_else(|| {
            let t = self.expansions(name).iter().find_map(|f| self.type_direct(f));
            if t.is_some() {
                self.note(name);
            }
            t.or_else(|| self.in_std(name, false).and_then(|f| self.type_direct(&f)))
        })
    }
    fn stands_for(&self, name: &str, full: &str) -> bool {
        let through = name != full && self.expansions(name).iter().any(|f| f == full) && self.ambiguous(name).is_none();
        if through {
            self.note(name);
        }
        name == full || through
    }
    fn is_library(&self, name: &str) -> bool {
        !name.contains('.') && self.ns.get(name).is_some_and(|h| self.cb.is_lib_hash(h))
    }
    fn ambiguous(&self, name: &str) -> Option<Vec<String>> {
        if self.imports.is_empty() {
            return None;
        }
        let through: Vec<String> = self.expansions(name).into_iter().filter(|f| self.exists_direct(f)).collect();
        if through.is_empty() {
            return None;
        }
        let mut cands: Vec<String> = vec![];
        if self.exists_direct(name) {
            cands.push(name.to_string());
        } else if shadow_lang::core::builtin(name).is_some() || typedef_key(name).is_some_and(is_builtin_typedef) {
            cands.push(format!("builtin.{name}"));
        }
        cands.extend(through);
        (cands.len() > 1).then_some(cands)
    }
    fn ctors(&self, name: &str) -> Vec<(String, String)> {
        let mut out = self.ctors_direct(name);
        for f in self.expansions(name) {
            let through = self.ctors_direct(&f);
            if !through.is_empty() {
                self.note(name);
            }
            for c in through {
                if !out.iter().any(|(ty, _)| *ty == c.0) {
                    out.push(c);
                }
            }
        }
        if out.is_empty()
            && name.contains('.')
            && let Some(f) = self.in_std(name, false)
        {
            out = self.ctors_direct(&f);
        }
        out
    }
    fn all_names(&self) -> Vec<String> {
        self.ns.keys().chain(self.batch_terms.iter()).chain(self.batch_types.keys()).cloned().chain(self.imports.iter().map(|i| i.short.clone())).collect()
    }
    fn signature(&self, name: &str) -> Option<String> {
        let names = NsNames::new(self.cb, self.ns, &[]);
        if let Some(b) = written_builtin(name) {
            return Some(print_type(&b.sig, &names, None, &[]));
        }
        let ExprKind::BRef { name, .. } = self.term(name)?.k else { return None };
        Some(print_sig(&*self.cb.term_for_error(self.ns.get(&name)?)?, &names))
    }
    fn type_arity(&self, h: &str) -> Option<usize> {
        if !self.cb.is_type_hash(h) {
            return Some(0);
        }
        match &*self.cb.def(h) {
            Def::Type(t) => Some(t.params.as_ref().map_or(0, |p| p.len())),
            _ => Some(0),
        }
    }
    fn type_def(&self, h: &str) -> Option<Arc<TypeDef>> {
        match self.cb.try_def(h).as_deref() {
            Some(Def::Type(t)) => Some(t.clone()),
            _ => None,
        }
    }
    fn table(&self, name: &str) -> Option<String> {
        self.table_direct(name).or_else(|| {
            let t = self.expansions(name).iter().find_map(|f| self.table_direct(f));
            if t.is_some() {
                self.note(name);
            }
            t
        })
    }
}

impl Ctx<'_> {
    /// The table with this full name, as the name it was made with.
    fn table_direct(&self, name: &str) -> Option<String> {
        if let Some(made) = self.batch_tables.get(name) {
            return Some(made.clone());
        }
        if let Some(Def::Table(t)) = self.held(name).and_then(|h| self.cb.try_def(h)).as_deref() {
            return Some(t.name.clone());
        }
        // An effect may name a library's tables that code can't: its private ones, and all of them.
        let (alias, rest) = name.split_once('.')?;
        let Some(Def::Lib(lib)) = self.ns.get(alias).and_then(|h| self.cb.try_def(h)).as_deref().cloned() else { return None };
        let (tables, made) = (lib.tables.as_ref()?, library_table(&lib.name, rest));
        (rest == "*" || tables.contains_key(&made)).then_some(made)
    }
    /// A definition by its full name: a reference stays the name it was written with until the
    /// patch is hashed.
    fn term_direct(&self, name: &str) -> Option<Expr> {
        let named = |n: String| Some(Expr::new(ExprKind::BRef { name: n, d: None }));
        if self.batch_terms.contains(name) {
            return named(name.to_string());
        }
        let h = self.ns.get(name)?;
        if is_type(self.cb, h) {
            return None;
        }
        named(name.to_string())
    }
    /// The hash of a type by its full name.
    fn type_named(&self, name: &str) -> Option<&String> {
        self.batch_types.get(name).or_else(|| self.held(name).filter(|h| is_type(self.cb, h)))
    }
    fn type_direct(&self, name: &str) -> Option<String> {
        let h = self.type_named(name)?;
        self.lookups.type_by(h, name);
        Some(h.clone())
    }
    fn ctors_direct(&self, name: &str) -> Vec<(String, String)> {
        let kept = self.lookups.ctors.as_ref().and_then(|c| c.lock().ok());
        let Some(mut kept) = kept else { return self.find_ctors(name) };
        kept.entry(name.to_string()).or_insert_with(|| self.find_ctors(name)).clone()
    }
    fn find_ctors(&self, name: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = vec![];
        let mut from_lib: Vec<bool> = vec![];
        let entries = self.ns.iter().filter(|(n, h)| is_type(self.cb, h) && !self.declared.contains_key(n.as_str())).chain(self.batch_types.iter());
        for (tn, h) in entries {
            let Some(d) = self.cb.try_def(h) else { continue };
            let Def::Type(t) = &*d else { continue };
            // A constructor answers to its own name, to `Type.Ctor`, and to the type's namespace
            // and its name: `ui.Command` for `ui.Line`'s `Command`, so a library's constructors
            // read like its other names.
            let space = tn.rsplit_once('.').map(|(ns, _)| ns);
            for (c, _) in t.variants.iter().flatten() {
                let in_space = space.is_some_and(|ns| {
                    name.len() == ns.len() + 1 + c.len() && name.starts_with(ns) && name[ns.len()..].starts_with('.') && name.ends_with(c.as_str())
                });
                let in_type = name == format!("{tn}.{c}");
                if in_type {
                    self.lookups.type_by(h, tn);
                }
                if (name == c || in_type || in_space) && !out.iter().any(|(ty, _)| ty == h) {
                    out.push((h.clone(), c.clone()));
                    from_lib.push(self.is_lib_name(tn));
                }
            }
        }
        // A bare constructor that this codebase's own types and a library's both have means the
        // codebase's own: a library (std included) adding a variant never breaks code that
        // already uses that name. The library's is still there qualified (`std.Dec.Rounding.Down`).
        if out.len() > 1 && from_lib.contains(&false) && from_lib.contains(&true) {
            out = out.into_iter().zip(from_lib).filter(|(_, lib)| !lib).map(|(c, _)| c).collect();
        }
        out
    }
}

/// The impl that code goes by for each trait and type (`trait|head`), of those of a namespace and a
/// patch. What the patch defines takes the place of what its name held. `ns_impls` are the entries
/// of `ns` that may be impls.
pub(crate) fn chosen_impls<'n>(
    cb: &Codebase,
    ns: &NsMap,
    ns_impls: impl Iterator<Item = (&'n String, &'n String)>,
    pending: &'n Pending,
) -> IndexMap<String, Chosen<'n, Arc<TermDef>>> {
    let stored = ns_impls.filter(|(n, _)| !pending.contains_key(*n)).filter_map(|(n, h)| Some((n.as_str(), cb.term(h)?)));
    let all = stored.chain(pending.iter().map(|(n, p)| (n.as_str(), p.d.clone())));
    cb.choose(ns, all.filter_map(|(n, d)| Some((n, impl_key(&d)?, d))))
}

/// Impls by what each is for (`trait|head`): how to refer to it, and its definition.
pub(crate) type ImplsFor = HashMap<String, (Expr, Arc<TermDef>)>;

/// The checker's view of a namespace. Code being checked refers to things by name: a table of
/// the patch, a term of the patch, or what the namespace holds under the name now. Who may look
/// inside an opaque type is up to the namespace. For the types that pinned libraries seal it is
/// `library:friend`, or just `library:`, which no definition here can be.
pub struct Env<'a> {
    pub cb: &'a Codebase,
    pub ns: &'a NsMap,
    pub pending: &'a Pending,
    pub tables: &'a PendingTables,
    names: NsNames<'a>,
    sealed: Arc<HashMap<String, String>>,
    /// The namespace's trait impls (name, hash), in namespace order.
    impls: Arc<Vec<(String, String)>>,
    /// The impl that code goes by for each trait and type: how to refer to it, and its definition.
    index: OnceCell<ImplsFor>,
    /// Those that only the code being checked goes by: no name has them any more.
    older: ImplsFor,
    done: Option<&'a Done>,
    /// The text that `pending` was read from.
    source: Option<&'a str>,
    /// See [`TypeEnv::saved_before`].
    saved_before: bool,
}

/// The definitions of a patch that have been checked and stay as they are.
pub(crate) struct Done {
    names: HashSet<String>,
    /// See [`TypeEnv::done`].
    state: u64,
}

impl Default for Done {
    fn default() -> Done {
        Done::new(HashSet::new())
    }
}

impl Done {
    pub(crate) fn new(names: HashSet<String>) -> Done {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Done { names, state: NEXT.fetch_add(1, Ordering::Relaxed) }
    }

    pub(crate) fn add<'n>(&mut self, names: impl IntoIterator<Item = &'n String>) {
        self.names.extend(names.into_iter().cloned());
    }

    /// These may change. If one was done, what is known of those that use it doesn't hold any more.
    pub(crate) fn reopen(&mut self, names: &[&String]) {
        let again = names.iter().filter(|n| self.names.remove(**n)).count();
        if again > 0 {
            *self = Done::new(std::mem::take(&mut self.names));
        }
    }
}

/// What an [`Env`] works out from the whole namespace (names by hash, sealed types), worked
/// out once for the many definitions an edit checks against the same namespace.
pub struct EnvBase {
    rev: Arc<HashMap<String, String>>,
    tables: Arc<TableNames>,
    sealed: Arc<HashMap<String, String>>,
    impls: Arc<Vec<(String, String)>>,
    queries: Option<Queries>,
}

/// The library that asks a database for some of a table's rows.
const QUERIES: &str = "shadowlang/db";

impl EnvBase {
    pub fn new(cb: &Codebase, ns: &NsMap) -> EnvBase {
        let queries = ns.iter().filter(|(n, h)| !n.contains('.') && cb.is_lib_hash(h)).find_map(|(n, h)| match cb.try_def(h).as_deref() {
            Some(Def::Lib(l)) if l.name == QUERIES => Some(Queries { alias: n.clone(), exists: l.exports.contains_key("exists") }),
            _ => None,
        });
        let impls = ns.iter().filter(|(_, h)| cb.kind_of(h) == Some(crate::Kind::Impl)).map(|(n, h)| (n.clone(), h.clone())).collect();
        let NsNames { rev, tables, .. } = NsNames::new(cb, ns, &[]);
        EnvBase { rev, tables, sealed: Arc::new(cb.sealed_types(ns)), impls: Arc::new(impls), queries }
    }

    pub(crate) fn queries(&self) -> Option<&Queries> {
        self.queries.as_ref()
    }

    /// The namespace's trait impls (name, hash), in namespace order.
    pub(crate) fn impls(&self) -> &[(String, String)] {
        &self.impls
    }

    /// What the tables of the namespace are called.
    pub(crate) fn tables(&self) -> &TableNames {
        &self.tables
    }
}

impl<'a> Env<'a> {
    pub fn new(cb: &'a Codebase, ns: &'a NsMap, pending: &'a Pending, tables: &'a PendingTables) -> Env<'a> {
        Env::with_base(cb, ns, pending, tables, &EnvBase::new(cb, ns))
    }

    /// [`Env::new`] from parts already worked out for this namespace.
    pub fn with_base(cb: &'a Codebase, ns: &'a NsMap, pending: &'a Pending, tables: &'a PendingTables, base: &EnvBase) -> Env<'a> {
        Env {
            cb,
            ns,
            pending,
            tables,
            names: NsNames { cb, rev: base.rev.clone(), tables: base.tables.clone() },
            sealed: base.sealed.clone(),
            impls: base.impls.clone(),
            index: OnceCell::new(),
            older: ImplsFor::new(),
            done: None,
            source: None,
            saved_before: false,
        }
    }

    /// While `pending` is being checked: these of it are done, and it was read from `source`.
    pub(crate) fn checking(self, done: &'a Done, source: Option<&'a str>) -> Env<'a> {
        Env { done: Some(done), source, ..self }
    }

    /// For code that is in the store, or was: see [`TypeEnv::saved_before`].
    pub(crate) fn for_saved(self, saved_before: bool) -> Env<'a> {
        Env { saved_before, ..self }
    }

    /// For code that goes by these impls where the namespace has none.
    pub(crate) fn with_older(self, older: ImplsFor) -> Env<'a> {
        Env { older, ..self }
    }

    /// Also seal these opaque types (hash -> owning library), as a dependency's are.
    pub fn with_sealed(mut self, extra: impl IntoIterator<Item = (String, String)>) -> Env<'a> {
        Arc::make_mut(&mut self.sealed).extend(extra);
        self
    }

    /// The function that code here calls `name`, by its whole name: its own, or one of std's.
    fn function(&self, name: &str) -> Option<String> {
        let is_function = |n: &str| match self.pending.get(n) {
            Some(p) => !p.test && p.d.impl_.is_none() && !self.tables.contains_key(n),
            None => self.ns.get(n).is_some_and(|h| self.cb.kind_of(h) == Some(crate::Kind::Fn)),
        };
        [name.to_string(), format!("std.{name}")].into_iter().find(|n| is_function(n))
    }

    /// The stored definition a reference stands for: by hash, or by a name that nothing in the
    /// patch has.
    pub(crate) fn stored<'e>(&'e self, e: &'e Expr) -> Option<&'e str> {
        match &e.k {
            ExprKind::Ref { h, .. } => Some(h),
            ExprKind::BRef { name, .. } if !self.tables.contains_key(name) && !self.pending.contains_key(name) => self.ns.get(name).map(String::as_str),
            _ => None,
        }
    }

    /// The program's own impl of `trait_` that code gets for a `t`: its name and its hash.
    pub fn own_impl(&self, trait_: &str, t: &Type) -> Option<(String, String)> {
        let r = own_impl(trait_, t, self)?;
        let ExprKind::BRef { name, .. } = &r.k else { return None };
        Some((name.clone(), self.stored(&r)?.to_string()))
    }
}

impl Codebase {
    /// The dictionary of `trait_` for `t` that code in `ns` (whose parts are in `base`) gets where
    /// `via` needs it, for a use outside of any definition.
    pub fn dictionary(&self, ns: &NsMap, base: &EnvBase, trait_: &str, t: &Type, via: &str) -> TResult<Expr> {
        let (pending, tables) = (Pending::default(), PendingTables::default());
        let env = Env::with_base(self, ns, &pending, &tables, base);
        Ok(map_expr(dictionary(trait_, t, via, &env)?, &mut |e| match (env.stored(&e).map(str::to_string), e.k) {
            (Some(h), ExprKind::BRef { d, .. }) => Expr { k: ExprKind::Ref { h, d }, span: e.span },
            (_, k) => Expr { k, span: e.span },
        }))
    }

    /// A function made to write a `t` as JSON the way code in `ns` does: `fn(x: t): Json { Json.from(x) }`.
    /// Fails where a `t` has no JSON.
    pub fn json_writer(&mut self, ns: &NsMap, t: &Type, via: &str) -> TResult<String> {
        let d = self.dictionary(ns, &EnvBase::new(self, ns), "Encode", t, via)?;
        let from = ExprKind::Builtin { name: "Json.from".into(), d: plain_encode(&d).is_none().then(|| vec![d]) };
        Ok(self.put_built(only_calls(from, t, Type::Json)))
    }

    /// The code of one that shows a `t`: `fn(x: t): Text { Show.show(x) }`. It is not stored.
    pub fn shower(&self, ns: &NsMap, base: &EnvBase, t: &Type, via: &str) -> TResult<Def> {
        let d = Some(Box::new(self.dictionary(ns, base, "Show", t, via)?));
        Ok(only_calls(ExprKind::Method { trait_: "Show".into(), m: "show".into(), d }, t, Type::Text))
    }
}

/// `fn(x: t): ret { f(x) }`
fn only_calls(f: ExprKind, t: &Type, ret: Type) -> Def {
    let call = ExprKind::Call { f: Box::new(Expr::new(f)), args: vec![Expr::new(ExprKind::Local { i: 0 })], using: None, pipe: false };
    let x = Param { n: "x".into(), t: t.clone(), inferred: false };
    let d = TermDef {
        sig: Type::Fn { params: vec![t.clone()], ret: Box::new(ret), eff: vec![] },
        body: Expr::new(ExprKind::Lam { params: vec![x], body: Box::new(Expr::new(call)) }),
        tparams: None,
        impl_: None,
        labels: None,
        spans: None,
    };
    Def::Fn(d.into())
}

impl TypeEnv for Env<'_> {
    fn term_sig(&self, e: &Expr) -> TResult<Type> {
        if let ExprKind::BRef { name, .. } = &e.k {
            if let Some(t) = self.tables.get(name) {
                return Ok(t.ty.clone());
            }
            if let Some(p) = self.pending.get(name) {
                return Ok(p.d.sig.clone());
            }
        }
        match self.stored(e) {
            Some(h) => match &*self.cb.def(h) {
                Def::Type(_) => Err(err("type", format!("{} is a type, not a value", short_hash(h)))),
                Def::Table(t) => Ok(table_value_type(&t.key, &t.row, &t.name)),
                Def::Lib(l) => Err(err(
                    "type",
                    format!(
                        "{} is a library, not a value: use one of its names, such as `{}.something`",
                        short_hash(h),
                        l.name.rsplit('/').next().unwrap_or(&l.name)
                    ),
                )),
                Def::Fn(t) | Def::Test(t) => Ok(t.sig.clone()),
            },
            None => Err(match &e.k {
                ExprKind::BRef { name, .. } => err("internal", format!("internal: no definition named {name}")),
                _ => err("internal", "internal: unexpected cref during check"),
            }),
        }
    }
    fn stored_hash(&self, e: &Expr) -> Option<String> {
        self.stored(e).map(str::to_string)
    }
    fn type_def(&self, h: &str) -> Option<Arc<TypeDef>> {
        let d = self.cb.try_def(h)?;
        let Def::Type(t) = &*d else { return None };
        let Some(stored) = &t.opaque else { return Some(t.clone()) };
        let friends = match self.sealed.get(h) {
            Some(owner) if stored.is_empty() => vec![format!("{owner}:")],
            Some(owner) => stored.iter().map(|f| format!("{owner}:{f}")).collect(),
            None => self.ns.friends_of(t).to_vec(),
        };
        Some(Arc::new(TypeDef { opaque: Some(friends), ..TypeDef::clone(t) }))
    }
    fn type_name(&self, h: &str) -> String {
        self.names.type_(h).unwrap_or_else(|| short_hash(h))
    }
    fn in_library(&self, h: &str) -> bool {
        self.sealed.contains_key(h) || self.ns.iter().any(|(n, x)| x == h && self.cb.is_pinned(self.ns, n))
    }
    fn outdated(&self, h: &str) -> Option<String> {
        let name = self.names.type_(h)?;
        let alias = name.split('.').next()?;
        let d = self.cb.try_def(self.ns.get(alias)?)?;
        // std comes with the toolchain and has its version.
        matches!(&*d, Def::Lib(l) if l.name == "shadowlang/std" && l.version != env!("CARGO_PKG_VERSION")).then(|| alias.to_string())
    }
    fn saved_before(&self) -> bool {
        self.saved_before
    }
    fn term_name(&self, e: &Expr) -> Option<String> {
        match &e.k {
            ExprKind::BRef { name, .. } => Some(name.clone()),
            ExprKind::Ref { h, .. } => self.names.term(h),
            _ => None,
        }
    }
    fn term_def(&self, e: &Expr) -> Option<Arc<TermDef>> {
        match &e.k {
            // What is pending under a table's name is its rules.
            ExprKind::BRef { name, .. } if self.tables.contains_key(name) => None,
            ExprKind::BRef { name, .. } if self.pending.contains_key(name) => self.pending.get(name).map(|p| p.d.clone()),
            _ => self.cb.term(self.stored(e)?),
        }
    }
    fn flows(&self, e: &Expr) -> Option<Vec<u32>> {
        let ExprKind::BRef { name, .. } = &e.k else { return None };
        self.pending.get(name)?.flows.clone()
    }
    fn impl_for(&self, trait_: &str, head: &str) -> Option<(Expr, Arc<TermDef>)> {
        let index = self.index.get_or_init(|| {
            let named = |c: Chosen<_>| (Expr::new(ExprKind::BRef { name: c.name.to_string(), d: None }), c.what);
            chosen_impls(self.cb, self.ns, self.impls.iter().map(|(n, h)| (n, h)), self.pending).into_iter().map(|(k, c)| (k, named(c))).collect()
        });
        let key = format!("{trait_}|{head}");
        index.get(&key).or_else(|| self.older.get(&key)).cloned()
    }
    fn table_name(&self, e: &Expr) -> Option<String> {
        if let ExprKind::BRef { name, .. } = &e.k
            && let Some(t) = self.tables.get(name)
        {
            return Some(t.made.clone());
        }
        match &*self.cb.def(self.stored(e)?) {
            Def::Table(t) => Some(t.name.clone()),
            _ => None,
        }
    }
    fn table_called(&self, made: &str) -> Option<String> {
        Names::table(self, made)
    }
    fn is_test(&self, e: &Expr) -> bool {
        match (&e.k, self.stored(e)) {
            (_, Some(h)) => self.cb.kind_of(h) == Some(crate::Kind::Test),
            (ExprKind::BRef { name, .. }, None) => self.pending.get(name).is_some_and(|p| p.test),
            _ => false,
        }
    }
    fn done(&self, name: &str) -> Option<u64> {
        self.done.filter(|d| d.names.contains(name)).map(|d| d.state)
    }
    fn is_named(&self, name: &str) -> bool {
        self.function(name).is_some() || written_builtin(name).is_some()
    }
    fn named(&self, name: &str) -> Option<Named> {
        let Some(own) = self.function(name) else {
            let b = written_builtin(name)?;
            return Some(Named { sig: b.sig.clone(), written: print_type(&b.sig, self, None, &[]) });
        };
        let d = self.pending.get(&own).map(|p| p.d.clone()).or_else(|| self.cb.term_for_error(self.ns.get(&own)?))?;
        Some(Named { sig: d.sig.clone(), written: print_sig(&d, self) })
    }
    fn text(&self, at: &Span) -> Option<String> {
        self.source.map(|s| shadow_lang::lint::text_at(s, at))
    }
    fn all_names(&self) -> Vec<String> {
        let own = self.ns.keys().chain(self.pending.keys()).map(|n| n.strip_prefix("std.").unwrap_or(n));
        let mut names: Vec<String> = own.map(str::to_string).chain(function_names().map(str::to_string)).collect();
        names.sort();
        names.dedup();
        names
    }
}

/// How the code being checked reads, for messages: the namespace's names, and the patch's own
/// for the tables it makes.
impl Names for Env<'_> {
    fn term(&self, h: &str) -> Option<String> {
        self.names.term(h)
    }
    fn type_(&self, h: &str) -> Option<String> {
        self.names.type_(h)
    }
    fn table(&self, made: &str) -> Option<String> {
        self.tables.iter().find(|(_, t)| t.made == made).map(|(n, _)| n.clone()).or_else(|| self.names.table(made))
    }
    fn declared(&self, h: &str) -> Option<Arc<TypeDef>> {
        self.names.declared(h)
    }
}
