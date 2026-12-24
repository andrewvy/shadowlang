//! Reading a codebase: lookup, view, ls, deps, callers, closures, context packs,
//! history, and bundles (merges are in `changes`).

use crate::edit::{PatchObj, PatchOp};
use crate::env::{Env, EnvBase, Pending, chosen_impls, table_type};
use crate::names::Naming;
use crate::{CbResult, Codebase, Kind, NsMap, err, err_with, key_of, store_err};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, json};
use shadow_core::ast::{Def, Expr, ExprKind, StoredDef};
use shadow_core::error::{DiagParts, Help};
use shadow_core::text::counted;
use shadow_core::{nested, short_hash};
use shadow_lang::core::{by_hash, direct_deps, each_term, signal_type, walk_expr};
use shadow_lang::lint::{LintConfig, LintEnv, LintReport, apply_levels, lint_endless, lint_term, lint_type};
use shadow_lang::print::{Names, print_effect, print_sig, print_type};
use shadow_lang::resolve::suggest;
use shadow_lang::typecheck::check_term;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// One line of `shadow ls`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Listed {
    pub name: String,
    pub hash: String,
    pub kind: String,
    pub sig: String,
}

/// A patch with its own hash, as `shadow log` lists it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Logged {
    #[serde(flatten)]
    pub patch: PatchObj,
    pub hash: String,
}

/// Some of a version's tests, such as those that reach a function. A review asks for them for
/// thousands of functions at once, so all of these share the names.
#[derive(Debug, Clone, Default)]
pub struct Tests {
    all: Arc<Vec<String>>,
    /// A bit for each of `all`.
    some: Vec<u64>,
}

impl Tests {
    pub fn len(&self) -> usize {
        self.some.iter().map(|bits| bits.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Their names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let has = |i: usize| self.some.get(i / 64).is_some_and(|bits| bits >> (i % 64) & 1 == 1);
        self.all.iter().enumerate().filter(move |(i, _)| has(*i)).map(|(_, n)| n.as_str())
    }
}

/// How many patches `name_history` reads at most.
pub const HISTORY_WALK: usize = 500;

/// One version of a name, as `name_history` lists it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NameVersion {
    /// 1 for the oldest version found. A rename or a delete keeps the number of the version it acts on.
    pub v: u32,
    /// add, replace, propagate, rename or delete.
    pub op: String,
    /// The name after this op (for a delete, the name deleted).
    pub name: String,
    /// The definition's hash after this op (for a delete, the hash deleted).
    pub hash: String,
    /// The hash before, for replace and propagate.
    pub from: Option<String>,
    /// For a rename: the name before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    /// The patch that made this version, and the namespaces before and after it: what else it
    /// changed is what lies between them.
    pub patch: String,
    pub base: String,
    pub result: String,
    pub time: String,
    pub author: String,
    pub intent: String,
}

/// The versions of one name, newest first.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct NameHistory {
    pub name: String,
    pub versions: Vec<NameVersion>,
    /// How many versions were found (`versions` may be cut to a limit).
    pub total: usize,
    /// The walk reached the op that added the name, or the branch's first patch.
    pub complete: bool,
    /// How many patches were read.
    pub walked: usize,
}

/// What the patch `po`, stored as `hash`, did to the name `cur`, newest first. `cur` is then the
/// name it had before, None if the patch added it.
fn versions_in(po: &PatchObj, hash: &str, cur: &mut Option<String>) -> Vec<NameVersion> {
    let mut out = vec![];
    for op in po.ops.iter().rev() {
        let Some(name) = cur.as_deref() else { break };
        let hit = match op {
            PatchOp::Add { name: n, hash } if n == name => Some(("add", n, hash, None, None)),
            PatchOp::Replace { name: n, from, to } if n == name => Some(("replace", n, to, Some(from), None)),
            PatchOp::Propagate { name: n, from, to } if n == name => Some(("propagate", n, to, Some(from), None)),
            PatchOp::Delete { name: n, hash } if n == name => Some(("delete", n, hash, None, None)),
            // Renamed to the name followed (or away from it): either way, older versions had `from`.
            PatchOp::Rename { from, to, hash } if to == name || from == name => Some(("rename", to, hash, None, Some(from))),
            _ => None,
        };
        let Some((op, n, now, from, renamed_from)) = hit else { continue };
        out.push(NameVersion {
            v: 0,
            op: op.into(),
            name: n.clone(),
            hash: now.clone(),
            from: from.cloned(),
            renamed_from: renamed_from.cloned(),
            patch: hash.to_string(),
            base: po.base.clone(),
            result: po.result.clone(),
            time: po.time.clone(),
            author: po.author.clone(),
            intent: po.intent.clone(),
        });
        if op == "add" {
            *cur = None;
        } else if let Some(f) = renamed_from {
            *cur = Some(f.clone());
        }
    }
    out
}

fn kind(d: &Def) -> &'static str {
    match d {
        Def::Fn(_) => "fn",
        Def::Test(_) => "test",
        Def::Type(_) => "type",
        Def::Table(_) => "table",
        Def::Lib(_) => "lib",
    }
}

pub fn bundle_key(roots: &[String]) -> String {
    shadow_core::verify::bundle_key(roots.iter().map(String::as_str))
}

impl Codebase {
    /// Store one object holding every definition these entry points reach, so a server
    /// can load a whole version with one read. Returns false if it was already there.
    pub async fn put_bundle<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, entries: I) -> CbResult<bool> {
        let roots: Vec<String> = entries.into_iter().map(|s| s.as_ref().to_string()).collect::<BTreeSet<_>>().into_iter().collect();
        let mut roots = roots;
        roots.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        let key = bundle_key(&roots);
        let mut keys: Vec<String> = self.storage_closure(roots.iter()).await?.into_iter().collect();
        keys.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        let mut defs = Map::new();
        for k in keys {
            if let Some(o) = self.stored_object(&k) {
                defs.insert(k, serde_json::to_value(o).unwrap_or_default());
            }
        }
        let body = serde_json::to_string(&json!({ "v": 1, "roots": roots, "defs": defs })).unwrap_or_default();
        self.store.put_if_absent(&key, &body).await.map_err(store_err)
    }

    /// Load the bundle for these entry points if there is one, then anything it lacked.
    pub async fn load_bundle<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, entries: I) -> CbResult<bool> {
        let mut roots: Vec<String> = entries.into_iter().map(|s| s.as_ref().to_string()).collect::<BTreeSet<_>>().into_iter().collect();
        roots.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        let o = self.store.get(&bundle_key(&roots)).await.ok().flatten();
        let mut bundled = false;
        if let Some(o) = o
            && let Ok(v) = nested::from_str::<serde_json::Value>(&o.body)
            && let Some(defs) = v.get("defs").and_then(|d| d.as_object())
        {
            bundled = true;
            for (k, d) in defs {
                if self.stored_object(k).is_none()
                    && let Ok(sd) = serde_json::from_value::<StoredDef>(d.clone())
                {
                    // a bad entry is skipped, then read on its own
                    self.accept_stored(k, sd);
                }
            }
        }
        self.preload(roots.iter()).await?;
        Ok(bundled)
    }

    /// Lint every definition of a namespace that is its own, and not a library's.
    pub async fn lint_namespace(&mut self, ns: &NsMap, cfg: &LintConfig) -> CbResult<LintReport> {
        self.load_ns(ns).await?;
        let mut findings = Vec::new();
        let mut names: Vec<(&String, &String)> = ns.iter().collect();
        names.sort_by(|a, b| shadow_core::hash::utf16_cmp(a.0, b.0));
        let pending = Pending::new();
        let tables = IndexMap::new();
        let base = EnvBase::new(self, ns);
        let env = Env::with_base(self, ns, &pending, &tables, &base).for_saved(true);
        let naming = Naming::new(self, ns);
        names.retain(|(n, _)| !naming.is_library(n));
        let effects_of = |f: &Expr| -> Option<Vec<String>> {
            match &f.k {
                ExprKind::Ref { h, .. } => match self.try_def(h).as_deref() {
                    Some(Def::Fn(t)) | Some(Def::Test(t)) => match &t.sig {
                        shadow_core::ast::Type::Fn { eff, .. } => Some(eff.clone()),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            }
        };
        let mut told: HashSet<String> = HashSet::new();
        for (name, h) in names {
            let d = self.def(h);
            match &*d {
                Def::Type(td) => {
                    let ctors: Vec<String> = td.variants.iter().flatten().map(|(c, _)| c.clone()).collect();
                    for f in lint_type(name, &ctors, None, None) {
                        findings.push((name.clone(), f));
                    }
                }
                Def::Fn(t) | Def::Test(t) => {
                    let is_test = matches!(&*d, Def::Test(_));
                    let checked = check_term(name, &by_hash(h, t), is_test, &env).ok();
                    let lenv = LintEnv {
                        effects_of: &effects_of,
                        source: None,
                        performed: checked.as_ref().map(|r| &r.performed[..]),
                        never: checked.as_ref().map_or(&[], |r| &r.never),
                        misnamed: checked.as_ref().map_or(&[], |r| &r.misnamed),
                        thrown_away: checked.as_ref().map_or(&[], |r| &r.thrown_away),
                        names: &env,
                        queries: base.queries(),
                    };
                    findings.extend(lint_term(name, t, is_test, &lenv).into_iter().map(|f| (name.clone(), f)));
                    // Definitions that call each other are stored as one.
                    let near = |e: &Expr| matches!(&e.k, ExprKind::Ref { h: x, .. } if key_of(x) == key_of(h));
                    if !told.contains(h)
                        && let Some((f, through)) = lint_endless(name, &Expr::new(ExprKind::Ref { h: h.clone(), d: None }), &env, &near)
                    {
                        findings.push((name.clone(), f));
                        told.extend(through);
                    }
                }
                _ => {}
            }
        }
        findings.extend(self.shadowed(ns, &chosen_impls(self, ns, ns.iter(), &pending), &|_| true, &|_| None));
        Ok(apply_levels(&findings, cfg, &mut HashSet::new()))
    }

    pub async fn log(&self, branch: &str, limit: usize) -> CbResult<Vec<Logged>> {
        let Some((b, _)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
        let mut out = Vec::new();
        let mut p = b.head;
        while let Some(h) = p {
            if out.len() >= limit {
                break;
            }
            let po = self.get_patch(&h).await?;
            p = po.parent.clone();
            out.push(Logged { patch: po, hash: h });
        }
        Ok(out)
    }

    // ---------- queries ----------

    pub async fn lookup(&mut self, ns: &NsMap, name_or_hash: &str) -> CbResult<(String, String)> {
        if let Some(h) = ns.get(name_or_hash) {
            return Ok((name_or_hash.to_string(), h.clone()));
        }
        let prefix = name_or_hash.strip_prefix('#').unwrap_or(name_or_hash);
        if let Some((n, h)) =
            ns.iter().find(|(_, h)| shadow_core::hash::split_hash(h).map_or(h.as_str(), |(_, hex)| hex).starts_with(prefix) || *h == name_or_hash)
        {
            return Ok((n.clone(), h.clone()));
        }
        // An old #hash from before `shadow store rehash`: the definition it named, by its name now.
        if name_or_hash.starts_with('#')
            && let Ok(h) = self.hash_by_prefix(name_or_hash).await
        {
            let now = crate::rehash::moved_to(self.store.as_ref(), &h).await?.unwrap_or_else(|| h.clone());
            if let Some((n, h)) = ns.iter().find(|(_, x)| **x == now) {
                return Ok((n.clone(), h.clone()));
            }
            return Ok((short_hash(&now), now));
        }
        if shadow_core::hash::has_hash_prefix(name_or_hash) {
            self.get_def(name_or_hash).await?;
            return Ok((short_hash(name_or_hash), name_or_hash.to_string()));
        }
        let known: Vec<String> = ns.keys().cloned().collect();
        let close = suggest(name_or_hash, &known);
        let help = match close.first() {
            Some(c) => Help::msg(format!("a definition with a similar name exists: `{c}`")),
            None => Help::msg("`shadow ls` lists every name; `shadow find <text>` searches by name, type or effect"),
        };
        let mut detail = Map::new();
        detail.insert("suggestions".into(), json!(close));
        Err(err_with("missing", format!("no definition named '{name_or_hash}'"), detail, DiagParts::default().id("S0201").help(vec![help])))
    }

    pub async fn view(&mut self, ns: &NsMap, name_or_hash: &str) -> CbResult<String> {
        let (name, hash) = self.lookup(ns, name_or_hash).await?;
        self.load_named(ns, &name, &hash).await?;
        self.written(&self.naming(ns), &name, &hash, &[]).ok_or_else(|| err("missing", format!("definition {} is not in the store", short_hash(&hash))))
    }

    pub async fn signature(&mut self, ns: &NsMap, name: &str) -> CbResult<String> {
        let (name, h) = self.lookup(ns, name).await?;
        self.load_named(ns, &name, &h).await?;
        let d = self.def(&h);
        let naming = self.naming(ns);
        let names = naming.of(self, &name);
        Ok(match &*d {
            Def::Type(_) => format!("type {name}"),
            Def::Test(_) => format!("test {name}"),
            Def::Table(t) => format!("table {name} : {}", print_type(&table_type(&t.key, &t.row), &names, None, &[])),
            Def::Lib(l) => format!("library {name} = {} {}", l.name, l.version),
            Def::Fn(t) => format!("{name} : {}", print_sig(t, &names)),
        })
    }

    /// The names of `ns` that are its own, not a pinned library's. Reads only what may be a pin
    /// (a name without a dot), so asking costs little in a large namespace.
    pub async fn own_names(&mut self, ns: &NsMap) -> CbResult<Vec<String>> {
        let tops = ns.iter().filter(|(n, h)| !n.contains('.') && !self.is_loaded(h));
        let keys: IndexSet<String> = tops.map(|(_, h)| key_of(h).to_string()).collect();
        self.fetch(keys.into_iter().collect()).await?;
        let naming = self.naming(ns);
        Ok(ns.keys().filter(|n| !naming.is_library(n)).cloned().collect())
    }

    pub async fn ls(&mut self, ns: &NsMap) -> CbResult<Vec<Listed>> {
        self.load_ns(ns).await?;
        let naming = self.naming(ns);
        Ok(ns.iter().map(|(name, hash)| self.listed_row(&naming.of(self, name), name, hash)).collect())
    }

    /// One `ls` row for a loaded definition, its types named as in `ns`.
    pub fn listed(&self, ns: &NsMap, name: &str, hash: &str) -> Listed {
        self.listed_row(&self.naming(ns).of(self, name), name, hash)
    }

    /// The `ls` rows of some of `ns`'s names, whose definitions are loaded.
    pub fn ls_of<'a>(&self, ns: &NsMap, names: impl IntoIterator<Item = &'a str>) -> Vec<Listed> {
        let naming = self.naming(ns);
        names.into_iter().filter_map(|n| ns.get(n).map(|h| self.listed_row(&naming.of(self, n), n, h))).collect()
    }

    fn listed_row(&self, names: &dyn Names, name: &str, hash: &str) -> Listed {
        let d = self.def(hash);
        let sig = match &*d {
            Def::Type(t) => t.signal.as_ref().map(|t| print_type(&signal_type(t), names, None, &[])).unwrap_or_default(),
            Def::Table(t) => print_type(&table_type(&t.key, &t.row), names, None, &[]),
            Def::Lib(l) => format!("{} {}", l.name, l.version),
            Def::Fn(t) | Def::Test(t) => print_sig(t, names),
        };
        Listed { name: name.to_string(), hash: hash.to_string(), kind: kind(&d).into(), sig }
    }

    /// The versions of one name on a branch, newest first: every patch op that added, changed,
    /// renamed or deleted it, following renames back to the name it had before. The walk reads
    /// at most `HISTORY_WALK` patches and stops at the op that added the name; versions are
    /// numbered from the oldest one found (v1). At most `limit` versions are returned.
    pub async fn name_history(&self, branch: &str, name: &str, limit: usize) -> CbResult<NameHistory> {
        Ok(self.name_histories(branch, &[name.to_string()], limit).await?.swap_remove(0))
    }

    /// [`Codebase::name_history`] of each of these names, from one walk.
    pub async fn name_histories(&self, branch: &str, names: &[String], limit: usize) -> CbResult<Vec<NameHistory>> {
        let Some((b, _)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
        // Each with the name it goes by as far back as the walk is, None once its first version is found.
        let mut found: Vec<(Option<String>, NameHistory)> =
            names.iter().map(|n| (Some(n.clone()), NameHistory { name: n.clone(), complete: true, ..Default::default() })).collect();
        let mut p = b.head;
        let mut walked = 0;
        while let Some(h) = p {
            if found.iter().all(|(cur, _)| cur.is_none()) {
                break;
            }
            if walked >= HISTORY_WALK {
                found.iter_mut().for_each(|(cur, history)| history.complete = cur.is_none());
                break;
            }
            walked += 1;
            let po = self.get_patch(&h).await?;
            let about: HashSet<&str> = po.ops.iter().flat_map(PatchOp::names).collect();
            for (cur, history) in &mut found {
                let Some(name) = cur.as_deref() else { continue };
                history.walked = walked;
                if about.contains(name) {
                    history.versions.extend(versions_in(&po, &h, cur));
                }
            }
            p = po.parent.clone();
        }
        for (_, history) in &mut found {
            // Number from the oldest: a new version per add, replace or propagate; a rename or a
            // delete keeps the number of the version it acts on.
            let mut n = 0;
            for v in history.versions.iter_mut().rev() {
                if matches!(v.op.as_str(), "add" | "replace" | "propagate") || n == 0 {
                    n += 1;
                }
                v.v = n;
            }
            history.total = history.versions.len();
            history.versions.truncate(limit);
        }
        Ok(found.into_iter().map(|(_, history)| history).collect())
    }

    /// Direct dependencies of a definition, by name where possible.
    pub async fn deps(&mut self, ns: &NsMap, name: &str) -> CbResult<Vec<String>> {
        let (name, hash) = self.lookup(ns, name).await?;
        self.load_named(ns, &name, &hash).await?;
        let mut out: Vec<String> = self.calls(&self.naming(ns), &name, &hash).into_iter().map(|(n, _)| n).collect();
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// What `name` at `hash` refers to directly, each by the name it goes by there: its hash
    /// (or, for a type, the name it was made with) where no name holds it.
    fn calls(&self, naming: &Naming, name: &str, hash: &str) -> Vec<(String, String)> {
        let nameless = |h: &str| naming.of(self, "").type_(h).unwrap_or_else(|| short_hash(h));
        let mut out = vec![];
        for (h, names) in self.refers(naming, name, hash) {
            out.extend(names.into_iter().map(|n| (n.map_or_else(|| nameless(&h), str::to_string), h.clone())));
        }
        out
    }

    /// The code of a name, "" if the namespace lacks it: [`Codebase::view`] for someone who reads
    /// many names of one namespace, and has loaded it (`load_ns`).
    pub fn source(&self, naming: &Naming, name: &str) -> String {
        naming.ns.get(name).and_then(|h| self.written(naming, name, h, &[])).unwrap_or_default()
    }

    /// A function's type (`(a: Int) -> Int / {Db}`, generics first) and the effects it allows,
    /// for a review to compare two versions of a name. None for types, tables and libraries. The
    /// namespace is loaded (`load_ns`).
    pub fn term_facts(&self, naming: &Naming, name: &str) -> Option<(String, Vec<String>)> {
        let d = self.try_def(naming.ns.get(name)?)?;
        let names = naming.of(self, name);
        match &*d {
            Def::Fn(t) | Def::Test(t) => {
                let tps: Vec<String> =
                    t.tparams.iter().flatten().enumerate().map(|(i, x)| if x.n.is_empty() { format!("t{i}") } else { x.n.clone() }).collect();
                let effects = match &t.sig {
                    shadow_core::ast::Type::Fn { eff, .. } => eff.iter().map(|x| print_effect(x, &tps, Some(&names))).collect(),
                    _ => vec![],
                };
                Some((print_sig(t, &names), effects))
            }
            _ => None,
        }
    }

    /// For each of these functions, by hash, the tests of `ns` that reach it, directly or through
    /// what they call. Functions that call each other are all reached as one is.
    pub async fn tests_reaching(&mut self, ns: &NsMap, functions: &HashSet<String>) -> CbResult<HashMap<String, Tests>> {
        self.load_ns(ns).await?;
        if functions.is_empty() {
            return Ok(HashMap::new());
        }
        let mut tests: Vec<(&String, &String)> = ns.iter().filter(|(_, h)| self.kind_of(h) == Some(Kind::Test)).collect();
        tests.sort_by(|(a, _), (b, _)| shadow_core::hash::utf16_cmp(a, b));
        // What tests reach and what each of that calls, and all of it in an order in which callers
        // come last.
        let mut calls: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut order: Vec<&str> = vec![];
        let mut todo: Vec<(&str, bool)> = tests.iter().map(|(_, h)| (h.as_str(), false)).collect();
        while let Some((key, below_done)) = todo.pop() {
            if below_done {
                order.push(key);
            } else if !calls.contains_key(key) {
                let called = self.called_under(key);
                todo.push((key, true));
                todo.extend(called.iter().map(|c| (*c, false)));
                calls.insert(key, called);
            }
        }
        // Then from the callers down: who reaches one reaches all that it calls.
        let none = vec![0; tests.len().div_ceil(64)];
        let mut reached: HashMap<&str, Vec<u64>> = HashMap::new();
        for (i, (_, h)) in tests.iter().enumerate() {
            reached.entry(h).or_insert_with(|| none.clone())[i / 64] |= 1 << (i % 64);
        }
        for key in order.iter().rev() {
            let Some(by) = reached.get(key).cloned() else { continue };
            for c in &calls[key] {
                reached.entry(c).or_insert_with(|| none.clone()).iter_mut().zip(&by).for_each(|(all, more)| *all |= more);
            }
        }
        let all: Arc<Vec<String>> = Arc::new(tests.into_iter().map(|(n, _)| n.clone()).collect());
        let of = |h: &String| Some((h.clone(), Tests { all: all.clone(), some: reached.get(key_of(h))?.clone() }));
        Ok(functions.iter().filter_map(of).collect())
    }

    /// The functions and tables that the code stored as `key` refers to: a definition, or all of a
    /// cycle, whose own members are left out. Each by its key, once.
    fn called_under<'a>(&'a self, key: &'a str) -> Vec<&'a str> {
        let mut called = vec![];
        let mut add = |d: &'a Def| each_term(d, &mut |h| called.push(key_of(h)));
        match self.defs.get(key) {
            Some(d) => add(d),
            None => (0..).map_while(|i| self.defs.get(&format!("{key}.{i}"))).for_each(|d| add(d)),
        }
        called.sort_unstable();
        called.dedup();
        called.retain(|c| *c != key);
        called
    }

    /// Who refers to this definition directly. Asked for by its name, only the code that calls
    /// it that: another name may hold the same code.
    pub async fn callers(&mut self, ns: &NsMap, name: &str) -> CbResult<Vec<String>> {
        let (_, hash) = self.lookup(ns, name).await?;
        if self.load_partial(ns, &[]).await? {
            let users: Vec<String> = ns.values().filter(|h| self.uses(h, &hash)).cloned().collect();
            self.load_shallow(users).await?;
        } else {
            self.load_ns(ns).await?;
        }
        let mut out = self.callers_of(&self.naming(ns), ns.contains_key(name).then_some(name), &hash);
        out.sort();
        Ok(out)
    }

    /// `name` at `hash` and everything it refers to, directly and through others, nearest first:
    /// each definition by the name the code calls it by, with its hash.
    pub async fn reach(&mut self, ns: &NsMap, name: &str, hash: &str) -> CbResult<Vec<(String, String)>> {
        self.load_named(ns, name, hash).await?;
        let mut order = IndexSet::new();
        let mut frontier = vec![(name.to_string(), hash.to_string())];
        while !frontier.is_empty() {
            self.preload(frontier.iter().map(|(_, h)| h)).await?;
            let naming = self.naming(ns);
            let mut next = Vec::new();
            for (n, h) in frontier {
                if order.insert((n.clone(), h.clone())) {
                    next.extend(self.calls(&naming, &n, &h));
                }
            }
            frontier = next;
        }
        Ok(order.into_iter().collect())
    }

    /// Transitive closure of term hashes reachable from `roots` (including the roots).
    pub async fn closure(&mut self, roots: &[String]) -> CbResult<IndexSet<String>> {
        self.preload(roots.iter()).await?;
        let mut seen = IndexSet::new();
        let mut todo: Vec<String> = roots.to_vec();
        while let Some(h) = todo.pop() {
            if seen.contains(&h) {
                continue;
            }
            seen.insert(h.clone());
            let d = self.def(&h);
            if matches!(&*d, Def::Type(_)) {
                continue;
            }
            todo.extend(direct_deps(&d).0);
            if let Some(i) = h.rfind('.')
                && let Def::Fn(t) | Def::Test(t) = &*d
            {
                let comp = &h[..i];
                walk_expr(&t.body, &mut |e| {
                    if let ExprKind::CRef { i, .. } = &e.k {
                        todo.push(format!("{comp}.{i}"));
                    }
                });
            }
        }
        Ok(seen)
    }

    /// Holes reachable from these entry points.
    pub async fn reachable_holes(&mut self, roots: &[String]) -> CbResult<Vec<(String, String)>> {
        let mut out = Vec::new();
        for h in self.closure(roots).await? {
            if let Def::Fn(t) | Def::Test(t) = &*self.def(&h) {
                walk_expr(&t.body, &mut |e| {
                    if let ExprKind::Hole { name } = &e.k {
                        out.push((h.clone(), name.clone()));
                    }
                });
            }
        }
        Ok(out)
    }

    /// A definition plus its dependency closure, rendered as text, nearest dependencies
    /// first, cut off at a character budget.
    pub async fn context_pack(&mut self, ns: &NsMap, name: &str, budget: usize) -> CbResult<String> {
        let (name, hash) = self.lookup(ns, name).await?;
        let order = self.reach(ns, &name, &hash).await?;
        let naming = self.naming(ns);
        let mut out = String::new();
        let mut omitted = 0;
        for (n, h) in &order {
            let text = format!("// {}\n{}\n\n", short_hash(h), self.written(&naming, n, h, &[]).unwrap_or_default());
            let len = |s: &str| s.encode_utf16().count();
            if len(&out) + len(&text) > budget {
                omitted += 1;
            } else {
                out.push_str(&text);
            }
        }
        if omitted > 0 {
            out.push_str(&format!("// {} omitted to fit the budget\n", counted(omitted, "more definition")));
        }
        Ok(out)
    }
}
