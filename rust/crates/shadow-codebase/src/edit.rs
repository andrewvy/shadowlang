//! Edits: hash, check and store a patch's definitions, propagate them to
//! dependents, and move a branch with compare-and-swap.

use crate::env::{Ctx, Env, EnvBase, NsNames, Pend, Pending, impl_index, table_type};
use crate::{BranchPtr, CbResult, Codebase, NsMap, err, err_with, lib_alias_of, obj, store_err};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shadow_core::ast::{Def, Expr, ExprKind, Migration, StoredDef, TableDef, TermDef, Type, TypeDef};
use shadow_core::error::{DiagParts, Help, Label as ELabel, ShadowError, Span};
use shadow_core::hash::utf16_cmp;
use shadow_core::{canonical, hash_of, short_hash};
use shadow_lang::core::{def_hash, direct_deps, map_expr, map_term_types, map_type, walk_expr, walk_type};
use shadow_lang::lint::{Finding, LintConfig, LintEnv, apply_levels, lint_term, lint_type};
use shadow_lang::print::print_type;
use shadow_lang::resolve::{ResolvedTable, resolve_table_decl, resolve_term_decl, resolve_type_decl};
use shadow_lang::surface::Import;
use shadow_lang::surface::{Decl, SType};
use shadow_lang::typecheck::check_term;
use shadow_lang::{parse_program, parse_program_imports};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum PatchOp {
    Add { name: String, hash: String },
    Replace { name: String, from: String, to: String },
    Propagate { name: String, from: String, to: String },
    Rename { from: String, to: String, hash: String },
    Delete { name: String, hash: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub name: String,
    pub hash: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hole {
    pub def: String,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchObj {
    pub v: u32,
    pub base: String,
    pub result: String,
    pub parent: Option<String>,
    pub author: String,
    pub intent: String,
    pub time: String,
    pub ops: Vec<PatchOp>,
    pub todos: Vec<Todo>,
    pub holes: Vec<Hole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebased_from: Option<String>,
    /// The branch's change set after this patch (patches written before change sets have none,
    /// and each of those is read as a change itself: see `changes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<crate::changes::SetInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibChange {
    pub alias: String,
    pub def: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct EditRequest {
    pub source: Option<String>,
    pub renames: Vec<(String, String)>,
    pub deletes: Vec<String>,
    pub author: String,
    pub intent: String,
    /// The namespace hash the author built this edit against. Defaults to the branch head.
    pub base: Option<String>,
    /// Lint levels for this edit. Defaults apply when absent.
    pub lints: Option<LintConfig>,
    /// Pin, re-pin or unpin libraries (only `shadow lib` sets this).
    pub libs: Vec<LibChange>,
    /// The files that `asset name = "path"` declarations in `source` name: (path as written, bytes).
    pub assets: Vec<(String, Vec<u8>)>,
    /// Leave the source's `///` docs out: the toolchain builds std's code and, only when
    /// something reads them, its docs.
    pub skip_docs: bool,
    /// Guides written in this edit: (name, Markdown). Empty Markdown removes the guide.
    pub guides: Vec<(String, String)>,
}

fn asset_error(msg: String, pos: shadow_core::error::Pos, label: &str) -> Box<ShadowError> {
    Box::new(ShadowError::new("resolve", msg, Some(pos), Map::new(), DiagParts::default().id("S0105").label(label)))
}

impl Codebase {
    /// `asset name = "path"`: sniff the file the edit carries, keep its bytes in the code store
    /// by sha256, and make the declaration. `"sha256:<hex>"` names an asset already stored
    /// (that is how a printed asset declaration reads back).
    async fn asset_decl(&mut self, name: &str, path: &str, pos: shadow_core::error::Pos, files: &[(String, Vec<u8>)]) -> CbResult<TypeDef> {
        use shadow_core::asset::{asset_body, asset_key, ext_for, read_asset_body, sniff};
        let meta = if let Some(sha) = path.strip_prefix("sha256:") {
            let key = asset_key(sha);
            let o = self.store.get(&key).await.map_err(store_err)?;
            let Some(o) = o else {
                return Err(asset_error(format!("no asset with sha256 {sha} in this code store"), pos, "add the file itself: `asset name = \"path/to/file\"`"));
            };
            let (media, bytes) = read_asset_body(&key, &o.body).map_err(|e| asset_error(e, pos, "the stored asset is damaged"))?;
            sniff(&format!("stored.{}", ext_for(&media)), &bytes).map_err(|e| asset_error(e, pos, "not an asset"))?
        } else {
            let Some((_, bytes)) = files.iter().find(|(p, _)| p == path) else {
                return Err(asset_error(
                    format!("asset `{name}`: {path} was not sent with this edit"),
                    pos,
                    "`shadow edit <file>` reads it, relative to the source file",
                ));
            };
            let meta = sniff(path, bytes).map_err(|e| asset_error(e, pos, "this file can't be an asset"))?;
            self.put_object(asset_key(&meta.sha256), asset_body(&meta.media, bytes));
            meta
        };
        Ok(TypeDef {
            name: name.to_string(),
            params: None,
            record: None,
            variants: None,
            trait_: false,
            opaque: None,
            effect: false,
            origin: None,
            labels: None,
            asset: Some(meta),
        })
    }
}

/// What computing an edit produced, before any branch moves.
#[derive(Debug, Clone, Default)]
pub struct Edited {
    pub ns: NsMap,
    pub ops: Vec<PatchOp>,
    pub unchanged: Vec<String>,
    pub todos: Vec<Todo>,
    pub holes: Vec<Hole>,
    /// Lint warnings on the edited definitions. Not part of the patch.
    pub warnings: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditResult {
    pub noop: bool,
    pub patch: Option<String>,
    pub base: String,
    pub result: String,
    pub ops: Vec<PatchOp>,
    pub unchanged: Vec<String>,
    pub todos: Vec<Todo>,
    pub holes: Vec<Hole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebased_from: Option<String>,
    pub warnings: Vec<Value>,
    /// Names whose `///` doc this edit wrote, changed or removed (docs are not part of the patch).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<String>,
}

/// A rewritten reference keeps the dictionaries the checker chose for it.
fn dicts_of(e: &ExprKind) -> Option<Vec<Expr>> {
    match e {
        ExprKind::Ref { d, .. } | ExprKind::CRef { d, .. } | ExprKind::BRef { d, .. } | ExprKind::Builtin { d, .. } => d.clone(),
        _ => None,
    }
}

fn reref(from: &Expr, h: String) -> Expr {
    from.keep(ExprKind::Ref { h, d: dicts_of(&from.k) })
}

fn rebref(from: &Expr, name: String) -> Expr {
    from.keep(ExprKind::BRef { name, d: dicts_of(&from.k) })
}

fn recref(from: &Expr, i: i64) -> Expr {
    from.keep(ExprKind::CRef { i, d: dicts_of(&from.k) })
}

fn with_body(d: &TermDef, f: &mut dyn FnMut(Expr) -> Expr) -> TermDef {
    let mut nd = d.clone();
    nd.body = map_expr(d.body.clone(), f);
    nd
}

fn term_def(d: TermDef, test: bool) -> Def {
    if test { Def::Test(d) } else { Def::Fn(d) }
}

fn comp_of(h: &str) -> Option<&str> {
    h.rfind('.').map(|i| &h[..i])
}

/// Replace named types by the map `m` (old hash -> new hash), everywhere in a type.
fn sub_type(t: &Type, m: &IndexMap<String, String>) -> Type {
    map_type(t.clone(), &mut |x| match x {
        Type::Named { h, args } if m.contains_key(&h) => Type::Named { h: m[&h].clone(), args },
        x => x,
    })
}

fn touches(t: &Type, m: &IndexMap<String, String>) -> bool {
    let mut hit = false;
    map_type(t.clone(), &mut |x| {
        if let Type::Named { h, .. } = &x
            && m.contains_key(h)
        {
            hit = true;
        }
        x
    });
    hit
}

fn type_refs(t: &SType, out: &mut IndexSet<String>) {
    match t {
        SType::Fn { params, ret, .. } => {
            for p in params {
                type_refs(p, out);
            }
            type_refs(ret, out);
        }
        SType::Name { name, args, .. } => {
            out.insert(name.clone());
            for a in args {
                type_refs(a, out);
            }
        }
    }
}

/// Type declarations in dependency order.
fn topo_types<'a>(decls: &[&'a Decl]) -> CbResult<Vec<&'a Decl>> {
    let by_name: HashMap<&str, &'a Decl> = decls.iter().map(|d| (d.name(), *d)).collect();
    let mut out: Vec<&'a Decl> = vec![];
    let mut state: HashMap<String, bool> = HashMap::new(); // false: visiting, true: done
    fn visit<'a>(d: &'a Decl, by_name: &HashMap<&str, &'a Decl>, state: &mut HashMap<String, bool>, out: &mut Vec<&'a Decl>) -> CbResult<()> {
        match state.get(d.name()) {
            Some(true) => return Ok(()),
            Some(false) => {
                return Err(Box::new(ShadowError::new(
                    "resolve",
                    format!("types {} and others refer to each other; mutually recursive types are not supported yet", d.name()),
                    Some(d.pos()),
                    Map::new(),
                    DiagParts::default(),
                )));
            }
            None => {}
        }
        state.insert(d.name().to_string(), false);
        let mut refs = IndexSet::new();
        match d {
            Decl::Trait { methods, .. } => {
                for m in methods {
                    for p in &m.params {
                        type_refs(&p.ty, &mut refs);
                    }
                    type_refs(&m.ret, &mut refs);
                }
            }
            Decl::Type { record, variants, .. } => {
                for (_, t) in record.iter().flatten() {
                    type_refs(t, &mut refs);
                }
                for (_, ts) in variants.iter().flatten() {
                    for t in ts {
                        type_refs(t, &mut refs);
                    }
                }
            }
            _ => {}
        }
        for r in &refs {
            if r != d.name()
                && let Some(x) = by_name.get(r.as_str())
            {
                visit(x, by_name, state, out)?;
            }
        }
        state.insert(d.name().to_string(), true);
        out.push(d);
        Ok(())
    }
    for d in decls {
        visit(d, &by_name, &mut state, &mut out)?;
    }
    Ok(out)
}

/// Tarjan's SCC algorithm; components come out dependencies-first, each sorted.
fn tarjan(nodes: &[String], edges: &HashMap<String, IndexSet<String>>) -> Vec<Vec<String>> {
    struct T<'a> {
        edges: &'a HashMap<String, IndexSet<String>>,
        index: usize,
        idx: HashMap<String, usize>,
        low: HashMap<String, usize>,
        stack: Vec<String>,
        on: HashSet<String>,
        out: Vec<Vec<String>>,
    }
    fn strong(t: &mut T, v: &str) {
        t.idx.insert(v.to_string(), t.index);
        t.low.insert(v.to_string(), t.index);
        t.index += 1;
        t.stack.push(v.to_string());
        t.on.insert(v.to_string());
        let ws: Vec<String> = t.edges.get(v).map(|s| s.iter().cloned().collect()).unwrap_or_default();
        for w in ws {
            if !t.idx.contains_key(&w) {
                strong(t, &w);
                let m = t.low[v].min(t.low[&w]);
                t.low.insert(v.to_string(), m);
            } else if t.on.contains(&w) {
                let m = t.low[v].min(t.idx[&w]);
                t.low.insert(v.to_string(), m);
            }
        }
        if t.low[v] == t.idx[v] {
            let mut comp = vec![];
            loop {
                let w = t.stack.pop().unwrap();
                t.on.remove(&w);
                let done = w == v;
                comp.push(w);
                if done {
                    break;
                }
            }
            comp.sort_by(|a, b| utf16_cmp(a, b));
            t.out.push(comp);
        }
    }
    let mut t = T { edges, index: 0, idx: HashMap::new(), low: HashMap::new(), stack: vec![], on: HashSet::new(), out: vec![] };
    for n in nodes {
        if !t.idx.contains_key(n) {
            strong(&mut t, n);
        }
    }
    t.out
}

fn check_err(table: &str, msg: String, pos: Option<shadow_core::error::Pos>) -> Box<ShadowError> {
    Box::new(ShadowError::new("check", format!("table `{table}`: {msg}"), pos, obj(&[("def", json!(table))]), DiagParts::default()))
}

/// `new Date().toISOString()`.
pub fn iso_now() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let ms = d.as_millis() as i64;
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // civil from days (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{milli:03}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn touched_names(req: &EditRequest) -> CbResult<Vec<String>> {
    let mut out: IndexSet<String> = IndexSet::new();
    if let Some(s) = req.source.as_deref().filter(|s| !s.is_empty()) {
        for d in parse_program(s)? {
            out.insert(d.name().to_string());
        }
    }
    for (a, b) in &req.renames {
        out.insert(a.clone());
        out.insert(b.clone());
    }
    out.extend(req.deletes.iter().cloned());
    out.extend(req.libs.iter().map(|l| l.alias.clone()));
    Ok(out.into_iter().collect())
}

/// A plain term edit checked and hashed ahead of its callers (see `early_cutoff`).
struct Early {
    /// The edited terms, checked.
    pending: Pending,
    holes: Vec<Hole>,
    findings: Vec<(String, Finding)>,
    /// The edited names whose hash moved (or that are new).
    changed: IndexSet<String>,
}

/// The names whose definitions an edit reads directly: the ones it touches, and the names its
/// `use` lines bring in (whose current definitions decide what a short name means).
fn edit_names(req: &EditRequest) -> CbResult<Vec<String>> {
    let mut out: IndexSet<String> = touched_names(req)?.into_iter().collect();
    if let Some(s) = req.source.as_deref().filter(|s| !s.is_empty()) {
        let (_, imports) = parse_program_imports(s)?;
        for i in imports {
            out.insert(i.short);
            out.insert(i.full);
        }
    }
    Ok(out.into_iter().collect())
}

/// Record a name's new hash as an op.
fn record(ns: &mut NsMap, ops: &mut Vec<PatchOp>, unchanged: &mut Vec<String>, name: &str, h: &str, edit: bool) {
    match ns.get(name) {
        Some(old) if old == h => {
            if edit {
                unchanged.push(name.to_string());
            }
        }
        Some(old) => {
            let (name, from, to) = (name.to_string(), old.clone(), h.to_string());
            ops.push(if edit { PatchOp::Replace { name, from, to } } else { PatchOp::Propagate { name, from, to } });
        }
        None => ops.push(PatchOp::Add { name: name.to_string(), hash: h.to_string() }),
    }
    ns.insert(name.to_string(), h.to_string());
}

impl Codebase {
    /// Hash, check and store an edit's definitions without moving any branch.
    pub async fn compute_edit(&mut self, base: &NsMap, req: &EditRequest) -> CbResult<Edited> {
        let r = self.compute_edit_held(base, req).await;
        if r.is_err() {
            // Definitions written before the failure are harmless, but none are needed.
            self.unsent.clear();
        }
        let r = r?;
        self.flush().await?;
        Ok(r)
    }

    fn name_ctx<'a>(
        &'a self,
        ns: &'a NsMap,
        batch_terms: &'a IndexSet<String>,
        batch_types: &'a IndexMap<String, String>,
        imports: &'a [Import],
        used: &'a std::sync::Mutex<HashSet<String>>,
    ) -> Ctx<'a> {
        Ctx { cb: self, ns, batch_terms, batch_types, imports, used: Some(used) }
    }

    fn guard(&self, base: &NsMap, name: &str, what: &str, pos: Option<shadow_core::error::Pos>) -> CbResult<()> {
        let Some(alias) = lib_alias_of(base, name, self) else { return Ok(()) };
        let Def::Lib(lib) = &*self.def(&base[&alias]) else { return Ok(()) };
        let first = if name == alias {
            format!("to stop using it: `shadow lib remove {alias}`")
        } else {
            format!("define your own version under another name, such as `my.{}`", &name[alias.len() + 1..])
        };
        Err(Box::new(ShadowError::new(
            "lib",
            format!("`{name}` belongs to the library `{alias}` ({} {}), which this codebase cannot {what}", lib.name, lib.version),
            pos,
            obj(&[("name", json!(name)), ("alias", json!(alias))]),
            DiagParts::default()
                .id("S0901")
                .label("inside a library")
                .notes(vec!["library code changes only by upgrading the library, so every codebase that pins a release runs exactly what was published".into()])
                .help(vec![Help::msg(first), Help::msg(format!("to move to a newer release: `shadow lib upgrade {alias}`"))]),
        )))
    }

    async fn compute_edit_held(&mut self, base: &NsMap, req: &EditRequest) -> CbResult<Edited> {
        self.compute_edit_inner(base, req, &IndexMap::new()).await
    }

    /// Re-derive the callers of moved definitions: `ns` already holds the moved names, and
    /// `rebind` maps each hash moved away from to the hash that replaces it. Every definition
    /// that reaches an old hash is re-pointed, checked and re-hashed exactly as an edit
    /// propagates to its dependents; one that no longer checks keeps its old hash, as a to-do.
    /// Writes are held back until the next `flush`.
    pub(crate) async fn derive_callers(&mut self, ns: &NsMap, rebind: &IndexMap<String, String>) -> CbResult<Edited> {
        if rebind.is_empty() {
            return Ok(Edited { ns: ns.clone(), ..Default::default() });
        }
        self.preload(rebind.keys().chain(rebind.values())).await?;
        self.compute_edit_inner(ns, &EditRequest::default(), rebind).await
    }

    async fn compute_edit_inner(&mut self, base: &NsMap, req: &EditRequest, seed: &IndexMap<String, String>) -> CbResult<Edited> {
        let names = edit_names(req)?;
        if !self.load_partial(base, &names).await? {
            self.load_ns(base).await?;
        }
        let lib_defs: Vec<String> = req.libs.iter().filter_map(|l| l.def.clone()).collect();
        if !lib_defs.is_empty() {
            self.preload(lib_defs).await?;
        }
        let mut ns: NsMap = base.clone();
        for (from, to) in &req.renames {
            self.guard(base, from, "rename", None)?;
            self.guard(base, to, "rename into", None)?;
        }
        for n in &req.deletes {
            self.guard(base, n, "delete", None)?;
        }

        // Libraries: unmount the old release, mount the new one, and remember which exports moved.
        let mut term_rebind: IndexMap<String, String> = IndexMap::new();
        let mut type_rebind: IndexMap<String, String> = IndexMap::new();
        let mut ops: Vec<PatchOp> = vec![];
        let mut dropped: Vec<(String, String)> = vec![];
        let mut unpinned: IndexSet<String> = IndexSet::new();
        for ch in &req.libs {
            let old_h = ns.get(&ch.alias).cloned();
            let old = old_h.as_ref().map(|h| self.def(h));
            if let Some(o) = &old
                && !matches!(**o, Def::Lib(_))
            {
                return Err(err_with(
                    "exists",
                    format!("`{}` is already a name in this codebase", ch.alias),
                    obj(&[("name", json!(ch.alias))]),
                    DiagParts::default().id("S0910").help(vec![Help::msg("pick another alias with `--as`")]),
                ));
            }
            let next = match &ch.def {
                Some(h) => match &*self.def(h) {
                    Def::Lib(l) => Some(l.clone()),
                    _ => return Err(err("internal", "internal: not a lib definition")),
                },
                None => None,
            };
            let mut before: IndexMap<String, String> = IndexMap::new();
            if let Some(o) = &old
                && let Def::Lib(l) = &**o
            {
                for (n, h) in &l.exports {
                    before.insert(format!("{}.{n}", ch.alias), h.clone());
                }
            }
            let mut after: IndexMap<String, String> = IndexMap::new();
            if let Some(l) = &next {
                for (n, h) in &l.exports {
                    after.insert(format!("{}.{n}", ch.alias), h.clone());
                }
            }
            for n in before.keys() {
                ns.shift_remove(n);
            }
            ns.shift_remove(&ch.alias);
            for (n, h) in &after {
                if ns.contains_key(n) {
                    return Err(err_with(
                        "exists",
                        format!("`{n}` is already a name in this codebase, so the library cannot be mounted as `{}`", ch.alias),
                        obj(&[("name", json!(n))]),
                        DiagParts::default().id("S0910").help(vec![Help::msg(format!("pick another alias with `--as`, or rename `{n}`"))]),
                    ));
                }
                ns.insert(n.clone(), h.clone());
            }
            if next.is_some() {
                ns.insert(ch.alias.clone(), ch.def.clone().unwrap());
            }
            match (&old_h, &ch.def) {
                (Some(o), Some(d)) => {
                    if o != d {
                        ops.push(PatchOp::Replace { name: ch.alias.clone(), from: o.clone(), to: d.clone() });
                    }
                }
                (None, Some(d)) => ops.push(PatchOp::Add { name: ch.alias.clone(), hash: d.clone() }),
                (Some(o), None) => ops.push(PatchOp::Delete { name: ch.alias.clone(), hash: o.clone() }),
                (None, None) => {}
            }
            let all: IndexSet<&String> = before.keys().chain(after.keys()).collect();
            for n in all {
                let (a, b) = (before.get(n), after.get(n));
                if a == b {
                    continue;
                }
                match (a, b) {
                    (Some(a), Some(b)) => {
                        ops.push(PatchOp::Replace { name: n.clone(), from: a.clone(), to: b.clone() });
                        if self.is_type_hash(a) {
                            type_rebind.insert(a.clone(), b.clone());
                        } else {
                            term_rebind.insert(a.clone(), b.clone());
                        }
                    }
                    (None, Some(b)) => ops.push(PatchOp::Add { name: n.clone(), hash: b.clone() }),
                    (Some(a), None) => {
                        ops.push(PatchOp::Delete { name: n.clone(), hash: a.clone() });
                        dropped.push((n.clone(), a.clone()));
                    }
                    (None, None) => {}
                }
            }
            if next.is_none() {
                unpinned.insert(ch.alias.clone());
            }
        }
        // Hashes moved away from elsewhere (a change set being applied): callers follow them too.
        for (a, b) in seed {
            if self.is_type_hash(a) {
                type_rebind.insert(a.clone(), b.clone());
            } else {
                term_rebind.insert(a.clone(), b.clone());
            }
        }
        let mut unchanged: Vec<String> = vec![];
        let mut todos: Vec<Todo> = vec![];
        let mut holes: Vec<Hole> = vec![];
        let mut warnings: Vec<Value> = vec![];
        let mut findings: Vec<(String, Finding)> = vec![];

        for (from, to) in &req.renames {
            let looks_hash = (from.starts_with('#') || shadow_core::hash::has_hash_prefix(from)) && {
                let rest = match from.strip_prefix('#') {
                    Some(r) => r,
                    None => shadow_core::hash::split_hash(from).map_or(from.as_str(), |(_, hex)| hex),
                };
                rest.chars().next().is_some_and(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
            };
            if !ns.contains_key(from) && looks_hash {
                // Naming a stored definition that has no name any more, such as the old shape of a
                // type that was edited in place: a table migration needs to refer to it.
                let h = self.hash_by_prefix(from).await?;
                if ns.contains_key(to) {
                    return Err(err("exists", format!("cannot name {} '{to}': name already in use", short_hash(&h))));
                }
                ns.insert(to.clone(), h.clone());
                ops.push(PatchOp::Add { name: to.clone(), hash: h });
                continue;
            }
            let Some(h) = ns.get(from).cloned() else { return Err(err("missing", format!("cannot rename '{from}': no such name"))) };
            if ns.contains_key(to) {
                return Err(err("exists", format!("cannot rename to '{to}': name already in use")));
            }
            ns.shift_remove(from);
            ns.insert(to.clone(), h.clone());
            ops.push(PatchOp::Rename { from: from.clone(), to: to.clone(), hash: h });
        }

        let source = req.source.as_deref().unwrap_or("");
        if !source.is_empty() || !term_rebind.is_empty() || !type_rebind.is_empty() {
            let (decls, imports) = parse_program_imports(source)?;
            for d in &decls {
                self.guard(base, d.name(), "edit", Some(d.pos()))?;
            }
            check_imports(self, &ns, &decls, &imports)?;
            let used_imports = std::sync::Mutex::new(HashSet::new());
            let mut seen: HashSet<&str> = HashSet::new();
            for d in &decls {
                if seen.contains(d.name()) {
                    let first = decls.iter().find(|x| x.name() == d.name()).unwrap();
                    return Err(Box::new(ShadowError::new(
                        "resolve",
                        format!("`{}` is defined twice in this patch", d.name()),
                        Some(d.pos()),
                        Map::new(),
                        DiagParts::default()
                            .id("S0205")
                            .label("second definition")
                            .labels(vec![ELabel { span: Span::start(first.pos()), message: "first defined here".into() }])
                            .help(vec![Help::msg("keep one of the two; to replace a stored definition, send only the new version")]),
                    )));
                }
                seen.insert(d.name());
            }
            let type_decls: Vec<&Decl> = decls.iter().filter(|d| matches!(d, Decl::Type { .. } | Decl::Trait { .. })).collect();
            let term_decls: Vec<&Decl> = decls.iter().filter(|d| matches!(d, Decl::Fn { .. } | Decl::Test { .. } | Decl::Impl { .. })).collect();
            let table_decls: Vec<&Decl> = decls.iter().filter(|d| matches!(d, Decl::Table { .. })).collect();

            // 1. Types, in dependency order.
            let mut batch_types: IndexMap<String, String> = IndexMap::new();
            let none_terms: IndexSet<String> = IndexSet::new();
            for d in topo_types(&type_decls)? {
                let td = match d {
                    Decl::Type { name, asset: Some(path), pos, .. } => self.asset_decl(name, path, *pos, &req.assets).await?,
                    _ => resolve_type_decl(d, &self.name_ctx(&ns, &none_terms, &batch_types, &imports, &used_imports))?,
                };
                // An asset is a value, named like one: the type-name lint is not for it.
                if !td.trait_ && td.asset.is_none() {
                    let ctors: Vec<String> = td.variants.iter().flatten().map(|(c, _)| c.clone()).collect();
                    for f in lint_type(d.name(), &ctors, Some(d.pos()), req.source.as_deref()) {
                        findings.push((d.name().to_string(), f));
                    }
                }
                let def = Def::Type(td);
                let h = def_hash(&def);
                self.put_def(&h, StoredDef::One { v: 1, def });
                batch_types.insert(d.name().to_string(), h);
            }
            // replaced type hash: old -> new (library upgrades start it)
            let mut m: IndexMap<String, String> = type_rebind.clone();
            for (n, h) in &batch_types {
                if let Some(old) = ns.get(n)
                    && old != h
                {
                    m.insert(old.clone(), h.clone());
                }
                record(&mut ns, &mut ops, &mut unchanged, n, h, true);
            }

            // 2. Types that mention replaced types are re-hashed too.
            let mut changed = !m.is_empty();
            while changed {
                changed = false;
                let snap: Vec<(String, String)> = ns.iter().map(|(a, b)| (a.clone(), b.clone())).collect();
                for (n, h) in snap {
                    if !self.is_type_hash(&h) {
                        continue;
                    }
                    let d = self.def(&h);
                    let Def::Type(td) = &*d else { continue };
                    if batch_types.contains_key(&n) || m.contains_key(&h) {
                        continue;
                    }
                    if !direct_deps(&d).1.iter().any(|t| m.contains_key(t)) {
                        continue;
                    }
                    let mut nd: TypeDef = td.clone();
                    nd.record = td.record.as_ref().map(|r| r.iter().map(|(f, t)| (f.clone(), sub_type(t, &m))).collect());
                    nd.variants = td.variants.as_ref().map(|v| v.iter().map(|(c, ts)| (c.clone(), ts.iter().map(|t| sub_type(t, &m)).collect())).collect());
                    let def = Def::Type(nd);
                    let nh = def_hash(&def);
                    self.put_def(&nh, StoredDef::One { v: 1, def });
                    m.insert(h.clone(), nh.clone());
                    record(&mut ns, &mut ops, &mut unchanged, &n, &nh, false);
                    changed = true;
                }
            }

            // 2b. Tables: declared in this patch, or stored tables whose key or row type was replaced.
            let mut batch_tables: IndexMap<String, Option<TableDef>> = IndexMap::new();
            for d in &table_decls {
                batch_tables.insert(d.name().to_string(), None);
            }
            for (n, h) in ns.clone() {
                if self.kind_of(&h) != Some(crate::Kind::Table) {
                    continue;
                }
                let d = self.def(&h);
                let Def::Table(t) = &*d else { continue };
                if batch_tables.contains_key(&n) {
                    continue;
                }
                if !touches(&t.key, &m) && !touches(&t.row, &m) {
                    continue;
                }
                let mut nt = t.clone();
                nt.key = sub_type(&t.key, &m);
                nt.row = sub_type(&t.row, &m);
                batch_tables.insert(n, Some(nt));
            }

            // 3. Dependents: unedited terms that reach an edited term, a replaced type or a changed table.
            let edited: IndexSet<String> = term_decls.iter().map(|d| d.name().to_string()).collect();
            let env_base = EnvBase::new(self, &ns);
            let mut seeds: IndexSet<String> = m.keys().chain(term_rebind.keys()).cloned().collect();
            for n in batch_tables.keys() {
                if let Some(h) = ns.get(n) {
                    seeds.insert(h.clone());
                }
            }
            // Early cutoff: in a plain edit of terms, the edited terms are checked and hashed
            // first, and only those whose hash moved send their callers through again.
            let mut early: Option<Early> = None;
            if seeds.is_empty() && !edited.is_empty() && edited.iter().any(|n| ns.contains_key(n)) {
                early = self.early_cutoff(&term_decls, &edited, &ns, &batch_types, &imports, &used_imports, &env_base, req).await?;
            }
            let moved = |early: &Option<Early>| -> IndexSet<String> {
                let mut dirty = seeds.clone();
                for n in &edited {
                    if early.as_ref().is_none_or(|e| e.changed.contains(n))
                        && let Some(h) = ns.get(n)
                    {
                        dirty.insert(h.clone());
                    }
                }
                dirty
            };
            let mut s = self.dependents(&ns, &edited, moved(&early));
            // A checked edited term that refers to a caller about to move (mutual recursion across
            // the file's edge, or an impl the elaborated code picked) needs that caller in the
            // batch: back to treating every edited term as moved.
            if let Some(e) = &early {
                let moving: HashSet<&String> = s.iter().map(|n| &ns[n]).collect();
                let mut hit = false;
                for p in e.pending.values() {
                    walk_expr(&p.d.body, &mut |x| {
                        if let ExprKind::Ref { h, .. } = &x.k
                            && moving.contains(h)
                        {
                            hit = true;
                        }
                    });
                }
                if hit {
                    early = None;
                    s = self.dependents(&ns, &edited, moved(&early));
                }
            }

            // 4. One pending batch: edited terms (from text) plus dependents (converted back to by-name refs).
            self.load_shallow(s.iter().map(|n| ns[n].clone()).collect::<Vec<_>>()).await?;
            let batch_names: IndexSet<String> = edited.iter().chain(s.iter()).chain(batch_tables.keys()).cloned().collect();
            let mut old_by_hash: HashMap<String, String> = HashMap::new();
            for n in &batch_names {
                if let Some(h) = ns.get(n)
                    && !self.is_type_hash(h)
                {
                    old_by_hash.insert(h.clone(), n.clone());
                }
            }
            let mut pending: Pending = IndexMap::new();
            let mut resolved_tables: IndexMap<String, ResolvedTable> = IndexMap::new();
            {
                let ctx = self.name_ctx(&ns, &batch_names, &batch_types, &imports, &used_imports);
                // Resolve every definition before reporting, so one typo does not hide the next.
                let mut unresolved: Vec<Box<ShadowError>> = vec![];
                if let Some(e) = &early {
                    pending = e.pending.clone();
                }
                for d in term_decls.iter().filter(|_| early.is_none()) {
                    match resolve_term_decl(d, &ctx) {
                        Ok((td, test)) => {
                            pending.insert(d.name().to_string(), Pend { d: Arc::new(td), test });
                        }
                        Err(mut e) => {
                            e.detail.entry("def").or_insert(json!(d.name()));
                            unresolved.push(e);
                        }
                    }
                }
                if unresolved.len() == 1 {
                    return Err(unresolved.pop().unwrap());
                }
                if !unresolved.is_empty() {
                    let errors: Vec<Value> = unresolved.iter().map(|e| e.to_json()).collect();
                    let lines: Vec<String> =
                        unresolved.iter().map(|e| format!("  - {}: {}", e.detail.get("def").and_then(|v| v.as_str()).unwrap_or(""), e.message())).collect();
                    return Err(err_with(
                        "check",
                        format!("patch rejected: {} definition(s) failed to resolve\n{}", errors.len(), lines.join("\n")),
                        obj(&[("errors", Value::Array(errors))]),
                        DiagParts::default(),
                    ));
                }
            }
            let mut old_hash: HashMap<String, String> = HashMap::new();
            for n in &s {
                let h = ns[n].clone();
                old_hash.insert(n.clone(), h.clone());
                let comp = comp_of(&h).map(|c| c.to_string());
                let dd = self.def(&h);
                let test = matches!(*dd, Def::Test(_));
                let t = dd.as_term().unwrap();
                let mut d = map_term_types(t, &mut |x| match x {
                    Type::Named { h, args } if m.contains_key(&h) => Type::Named { h: m[&h].clone(), args },
                    x => x,
                });
                d = with_body(&d, &mut |e| match &e.k {
                    ExprKind::Ref { h, .. } if old_by_hash.contains_key(h) => rebref(&e, old_by_hash[h].clone()),
                    ExprKind::Ref { h, .. } if term_rebind.contains_key(h) => reref(&e, term_rebind[h].clone()),
                    ExprKind::CRef { i, .. } if comp.is_some() => {
                        let member = format!("{}.{i}", comp.as_ref().unwrap());
                        match old_by_hash.get(&member) {
                            Some(name) => rebref(&e, name.clone()),
                            None => reref(&e, member),
                        }
                    }
                    _ => e,
                });
                pending.insert(n.clone(), Pend { d: Arc::new(d), test });
            }

            // Each trait has at most one canonical impl per type on a branch.
            let to_check: Vec<Arc<TermDef>> = pending.values().map(|p| p.d.clone()).collect();
            self.load_callees(to_check.iter().map(|d| &**d)).await?;
            impl_index(self, &ns, &pending, true)?;

            // Tables declared here: their types now, their hashes once their migrations are hashed.
            {
                let ctx = self.name_ctx(&ns, &batch_names, &batch_types, &imports, &used_imports);
                for d in &table_decls {
                    match resolve_table_decl(d, &ctx) {
                        Ok(t) => {
                            resolved_tables.insert(d.name().to_string(), t);
                        }
                        Err(mut e) => {
                            e.detail.entry("def").or_insert(json!(d.name()));
                            return Err(e);
                        }
                    }
                }
            }
            let mut table_types: IndexMap<String, Type> = IndexMap::new();
            for (n, t) in &batch_tables {
                let ty = match t {
                    Some(t) => table_type(&t.key, &t.row),
                    None => {
                        let r = &resolved_tables[n];
                        table_type(&r.key, &r.row)
                    }
                };
                table_types.insert(n.clone(), ty);
            }

            // 5. Check. Edited definitions must check or the patch is rejected.
            let errors: Vec<Value> = match early.take() {
                Some(e) => {
                    holes.extend(e.holes);
                    findings.extend(e.findings);
                    vec![]
                }
                None => self.check_edited(&edited, &mut pending, &ns, &table_types, &env_base, req, &mut findings, &mut holes),
            };
            // `unused_import`: a `use` line no name in the file went through.
            let used = used_imports.lock().map(|u| u.clone()).unwrap_or_default();
            for i in imports.iter().filter(|i| !used.contains(&i.short)) {
                let span = shadow_core::error::Span::new(i.pos, shadow_core::error::Pos::new(i.pos.line, i.pos.col + i.full.len() as u32));
                let f = Finding::make("unused_import", format!("`{}` is imported but never used", i.short), Some(span), "never used")
                    .with_help(Help::msg("remove it from the `use` line"));
                findings.push((i.short.clone(), f));
            }
            let report = apply_levels(&findings, &req.lints.clone().unwrap_or_default(), &mut HashSet::new());
            warnings.extend(report.warnings.iter().cloned());
            if errors.is_empty() && !report.denied.is_empty() {
                let lines: Vec<String> = report
                    .denied
                    .iter()
                    .map(|d| format!("  - {}: {} [{}]", d["def"].as_str().unwrap_or(""), d["message"].as_str().unwrap_or(""), d["lint"].as_str().unwrap_or("")))
                    .collect();
                return Err(err_with(
                    "check",
                    format!("patch rejected: {} lint error(s)\n{}", report.denied.len(), lines.join("\n")),
                    obj(&[("errors", Value::Array(report.denied.clone())), ("lintDenied", json!(true)), ("warnings", Value::Array(report.warnings.clone()))]),
                    DiagParts::default(),
                ));
            }
            if !errors.is_empty() {
                let lines: Vec<String> = errors
                    .iter()
                    .map(|e| {
                        let s = |k: &str| e.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let label = e.get("label").and_then(|v| v.as_str()).map(|l| format!(": {l}")).unwrap_or_default();
                        let at = e.get("span").and_then(|sp| sp.get("start")).map(|p| format!(" (line {}, col {})", p["line"], p["col"])).unwrap_or_default();
                        let help: String = e
                            .get("help")
                            .and_then(|h| h.as_array())
                            .map(|hs| hs.iter().map(|h| format!("\n    help: {}", h["message"].as_str().unwrap_or(""))).collect())
                            .unwrap_or_default();
                        format!("  - {}: {}{label}{at}{help}", s("def"), s("message"))
                    })
                    .collect();
                return Err(err_with(
                    "check",
                    format!("patch rejected: {} definition(s) failed to check\n{}", errors.len(), lines.join("\n")),
                    obj(&[("errors", Value::Array(errors))]),
                    DiagParts::default(),
                ));
            }
            // Dependents: a failure reverts that dependent to its old hash, which may break others.
            let mut failed = true;
            while failed {
                failed = false;
                for n in &s {
                    let Some(p) = pending.get(n).cloned() else { continue };
                    let r = {
                        let env = Env::with_base(self, &ns, &pending, &table_types, &env_base);
                        check_term(n, &p.d, p.test, &env)
                    };
                    match r {
                        Ok(r) => {
                            pending.insert(n.clone(), Pend { d: Arc::new(r.def), test: p.test });
                        }
                        Err(e) => {
                            let oh = old_hash[n].clone();
                            todos.push(Todo { name: n.clone(), hash: oh.clone(), error: e.message() });
                            pending.shift_remove(n);
                            for (_, md) in pending.iter_mut() {
                                let nd = with_body(&md.d, &mut |x| match &x.k {
                                    ExprKind::BRef { name, .. } if name == n => reref(&x, oh.clone()),
                                    _ => x,
                                });
                                md.d = Arc::new(nd);
                            }
                            failed = true;
                        }
                    }
                }
            }

            // 6. Hash everything and record the changes. Terms that use a table in this batch are
            // hashed after it, and the table after its migration functions.
            let mut reaches_table: IndexSet<String> = IndexSet::new();
            let mut grew = true;
            while grew {
                grew = false;
                for (n, p) in &pending {
                    if reaches_table.contains(n) {
                        continue;
                    }
                    let mut hit = false;
                    walk_expr(&p.d.body, &mut |e| {
                        if let ExprKind::BRef { name, .. } = &e.k
                            && (batch_tables.contains_key(name) || reaches_table.contains(name))
                        {
                            hit = true;
                        }
                    });
                    if hit {
                        reaches_table.insert(n.clone());
                        grew = true;
                    }
                }
            }
            let first: Pending = pending.iter().filter(|(n, _)| !reaches_table.contains(*n)).map(|(a, b)| (a.clone(), b.clone())).collect();
            let second: Pending = pending.iter().filter(|(n, _)| reaches_table.contains(*n)).map(|(a, b)| (a.clone(), b.clone())).collect();
            let mut hashes = self.hash_terms(&first, &IndexMap::new())?;
            let mut table_hashes: IndexMap<String, String> = IndexMap::new();
            for (n, t) in &batch_tables {
                let td = match t {
                    Some(t) => t.clone(),
                    None => {
                        let rt = &resolved_tables[n];
                        let first_pos = rt.from.first().map(|f| f.pos);
                        let lookup = |name: &str| -> CbResult<Option<String>> {
                            if reaches_table.contains(name) {
                                return Err(check_err(
                                    n,
                                    format!("migration function `{name}` uses a table changed in this patch; migrations convert rows and never read tables"),
                                    first_pos,
                                ));
                            }
                            Ok(hashes.get(name).or_else(|| ns.get(name)).cloned())
                        };
                        self.table_from(rt, &lookup).await?
                    }
                };
                let def = Def::Table(td);
                let h = hash_of(&serde_json::to_value(&def).unwrap());
                self.put_def(&h, StoredDef::One { v: 1, def });
                table_hashes.insert(n.clone(), h);
            }
            let fixed: IndexMap<String, String> = hashes.iter().chain(table_hashes.iter()).map(|(a, b)| (a.clone(), b.clone())).collect();
            for (n, h) in self.hash_terms(&second, &fixed)? {
                hashes.insert(n, h);
            }
            for (n, h) in &table_hashes {
                let edit = batch_tables[n].is_none();
                record(&mut ns, &mut ops, &mut unchanged, n, h, edit);
            }
            for d in &term_decls {
                let h = hashes[d.name()].clone();
                record(&mut ns, &mut ops, &mut unchanged, d.name(), &h, true);
            }
            for n in &s {
                if let Some(h) = hashes.get(n).cloned() {
                    record(&mut ns, &mut ops, &mut unchanged, n, &h, false);
                }
            }
        }

        for name in &req.deletes {
            let Some(h) = ns.shift_remove(name) else { return Err(err("missing", format!("cannot delete '{name}': no such name"))) };
            ops.push(PatchOp::Delete { name: name.clone(), hash: h });
        }
        if !req.deletes.is_empty() {
            let deleted: HashSet<String> = ops.iter().filter_map(|o| if let PatchOp::Delete { hash, .. } = o { Some(hash.clone()) } else { None }).collect();
            let still_live: HashSet<&String> = ns.values().collect();
            let mut users: Vec<String> = vec![];
            for (n, h) in &ns {
                let info = self.info(h).ok_or_else(|| err("internal", format!("internal: {} is not loaded", short_hash(h))))?;
                for d in &info.deps {
                    if deleted.contains(d) && !still_live.contains(d) {
                        users.push(format!("{n} uses {}", short_hash(d)));
                    }
                }
            }
            if !users.is_empty() {
                return Err(err_with(
                    "dangling",
                    format!("cannot delete: still referenced ({}). Replace or delete the dependents in the same patch.", users.join("; ")),
                    obj(&[("dependents", json!(users))]),
                    DiagParts::default(),
                ));
            }
        }
        // Code that uses something a library no longer exports: removing the library is refused,
        // and an upgrade leaves those definitions on the old version, as to-dos.
        if !dropped.is_empty() {
            let live: HashSet<&String> = ns.values().collect();
            let gone: IndexMap<String, String> = dropped.iter().filter(|(_, h)| !live.contains(h)).map(|(n, h)| (h.clone(), n.clone())).collect();
            let mut users: Vec<(String, String)> = vec![];
            for (n, h) in &ns {
                let info = self.info(h).ok_or_else(|| err("internal", format!("internal: {} is not loaded", short_hash(h))))?;
                if info.kind == crate::Kind::Lib {
                    continue;
                }
                for x in &info.deps {
                    if let Some(g) = gone.get(x) {
                        users.push((n.clone(), g.clone()));
                    }
                }
            }
            if !users.is_empty() && !unpinned.is_empty() {
                let alias = unpinned[0].clone();
                let list: Vec<String> = users.iter().map(|(n, u)| format!("`{n}` uses `{u}`")).collect();
                let deps: Vec<Value> = users.iter().map(|(n, u)| json!({ "name": n, "uses": u })).collect();
                return Err(err_with(
                    "lib",
                    format!("cannot remove the library `{alias}`: {}", list.join(", ")),
                    obj(&[("dependents", Value::Array(deps))]),
                    DiagParts::default()
                        .id("S0908")
                        .label("still used")
                        .help(vec![Help::msg("replace or delete those definitions first; `shadow callers <name>` lists every user")]),
                ));
            }
            for (n, u) in users {
                let hash = ns[&n].clone();
                todos.push(Todo {
                    name: n,
                    hash,
                    error: format!("uses `{u}`, which the new release no longer exports; it keeps running the old version until you change it"),
                });
            }
        }
        Ok(Edited { ns, ops, unchanged, todos, holes, warnings })
    }

    /// Check the edited terms in `pending`, in order: each one that checks replaces its entry
    /// with the checked definition, and adds its holes and lint findings. Returns the errors.
    #[allow(clippy::too_many_arguments)]
    fn check_edited(
        &self,
        edited: &IndexSet<String>,
        pending: &mut Pending,
        ns: &NsMap,
        table_types: &IndexMap<String, Type>,
        env_base: &EnvBase,
        req: &EditRequest,
        findings: &mut Vec<(String, Finding)>,
        holes: &mut Vec<Hole>,
    ) -> Vec<Value> {
        let mut errors: Vec<Value> = vec![];
        for n in edited {
            let p = pending[n].clone();
            let r = {
                let env = Env::with_base(self, ns, pending, table_types, env_base);
                check_term(n, &p.d, p.test, &env)
            };
            match r {
                Ok(r) => {
                    for (name, ty) in &r.holes {
                        holes.push(Hole { def: n.clone(), name: name.clone(), ty: ty.clone() });
                    }
                    pending.insert(n.clone(), Pend { d: Arc::new(r.def), test: p.test });
                    let effects_of = |f: &Expr| -> Option<Vec<String>> {
                        let sig = match &f.k {
                            ExprKind::BRef { name, .. } => pending.get(name).map(|p| p.d.sig.clone()),
                            ExprKind::Ref { h, .. } => self.term(h).map(|t| t.sig.clone()),
                            _ => None,
                        };
                        match sig {
                            Some(Type::Fn { eff, .. }) => Some(eff),
                            _ => None,
                        }
                    };
                    let lenv = LintEnv { effects_of: &effects_of, source: req.source.as_deref(), performed: Some(&r.performed) };
                    for f in lint_term(n, &p.d, p.test, &lenv) {
                        findings.push((n.clone(), f));
                    }
                }
                Err(e) => {
                    let mut o = Map::new();
                    o.insert("def".into(), json!(n));
                    if let Value::Object(j) = e.to_json() {
                        o.extend(j);
                    }
                    errors.push(Value::Object(o));
                }
            }
        }
        errors
    }

    /// Resolve, check and hash a plain term edit's definitions ahead of their callers, to learn
    /// which of them really change. None when anything fails: the full edit then reports it.
    #[allow(clippy::too_many_arguments)]
    async fn early_cutoff(
        &mut self,
        term_decls: &[&Decl],
        edited: &IndexSet<String>,
        ns: &NsMap,
        batch_types: &IndexMap<String, String>,
        imports: &[Import],
        used_imports: &std::sync::Mutex<HashSet<String>>,
        env_base: &EnvBase,
        req: &EditRequest,
    ) -> CbResult<Option<Early>> {
        let mut pending: Pending = IndexMap::new();
        {
            let ctx = self.name_ctx(ns, edited, batch_types, imports, used_imports);
            for d in term_decls {
                let Ok((td, test)) = resolve_term_decl(d, &ctx) else { return Ok(None) };
                pending.insert(d.name().to_string(), Pend { d: Arc::new(td), test });
            }
        }
        let to_check: Vec<Arc<TermDef>> = pending.values().map(|p| p.d.clone()).collect();
        self.load_callees(to_check.iter().map(|d| &**d)).await?;
        let (mut findings, mut holes) = (vec![], vec![]);
        let errors = self.check_edited(edited, &mut pending, ns, &IndexMap::new(), env_base, req, &mut findings, &mut holes);
        if !errors.is_empty() {
            return Ok(None);
        }
        let hashes = self.hash_terms_with(&pending, &IndexMap::new(), false)?;
        let changed = edited.iter().filter(|n| ns.get(*n) != hashes.get(*n)).cloned().collect();
        Ok(Some(Early { pending, holes, findings, changed }))
    }

    /// The unedited terms that reach a moved hash, directly or through each other (and the
    /// other members of a moved cycle), in namespace order.
    fn dependents(&self, ns: &NsMap, edited: &IndexSet<String>, mut dirty: IndexSet<String>) -> IndexSet<String> {
        let mut s: IndexSet<String> = IndexSet::new();
        if dirty.is_empty() {
            return s;
        }
        // Each unedited term's dependencies (from the index, or its loaded definition).
        let candidates: Vec<(&String, &String, Arc<crate::index::Info>)> =
            ns.iter().filter(|(n, _)| !edited.contains(*n)).filter_map(|(n, h)| self.info(h).filter(|i| i.kind.is_term()).map(|i| (n, h, i))).collect();
        let mut comps: HashSet<String> = dirty.iter().filter_map(|x| comp_of(x)).map(str::to_string).collect();
        let mut grew = true;
        while grew {
            grew = false;
            for (n, h, info) in &candidates {
                if s.contains(*n) {
                    continue;
                }
                let comp = comp_of(h);
                let hit = info.deps.iter().any(|x| dirty.contains(x)) || comp.is_some_and(|c| comps.contains(c));
                if hit {
                    s.insert((*n).clone());
                    dirty.insert((*h).clone());
                    if let Some(c) = comp {
                        comps.insert(c.to_string());
                    }
                    grew = true;
                }
            }
        }
        s
    }

    /// Hash pending term definitions whose cross-references are by name. Strongly connected
    /// components are hashed as one unit, so mutual recursion gets hashes `<component>.<index>`.
    fn hash_terms(&mut self, pending: &Pending, fixed: &IndexMap<String, String>) -> CbResult<IndexMap<String, String>> {
        self.hash_terms_with(pending, fixed, true)
    }

    /// [`Codebase::hash_terms`], storing the definitions only with `put`.
    fn hash_terms_with(&mut self, pending: &Pending, fixed: &IndexMap<String, String>, put: bool) -> CbResult<IndexMap<String, String>> {
        let mut result: IndexMap<String, String> = IndexMap::new();
        let mut names: Vec<String> = pending.keys().cloned().collect();
        names.sort_by(|a, b| utf16_cmp(a, b));
        let mut edges: HashMap<String, IndexSet<String>> = HashMap::new();
        for n in &names {
            let mut s = IndexSet::new();
            walk_expr(&pending[n].d.body, &mut |e| {
                if let ExprKind::BRef { name, .. } = &e.k
                    && pending.contains_key(name)
                {
                    s.insert(name.clone());
                }
            });
            edges.insert(n.clone(), s);
        }
        for scc in tarjan(&names, &edges) {
            let in_scc: HashSet<&String> = scc.iter().collect();
            let subst = |d: &TermDef, inner: &dyn Fn(&str) -> i64, result: &IndexMap<String, String>| -> TermDef {
                with_body(d, &mut |e| match &e.k {
                    ExprKind::BRef { name, .. } if in_scc.contains(name) => recref(&e, inner(name)),
                    ExprKind::BRef { name, .. } if result.contains_key(name) => reref(&e, result[name].clone()),
                    ExprKind::BRef { name, .. } if fixed.contains_key(name) => reref(&e, fixed[name].clone()),
                    _ => e,
                })
            };
            let self_ref = scc.len() == 1 && edges[&scc[0]].contains(&scc[0]);
            if scc.len() == 1 && !self_ref {
                let p = &pending[&scc[0]];
                let d = subst(&p.d, &|_| unreachable!(), &result);
                let def = term_def(d, p.test);
                let h = def_hash(&def);
                if put {
                    self.put_term(&scc[0], &h, StoredDef::One { v: 1, def })?;
                }
                result.insert(scc[0].clone(), h);
                continue;
            }
            let mut keyed: Vec<(String, String)> = scc
                .iter()
                .map(|n| {
                    let p = &pending[n];
                    (n.clone(), def_hash(&term_def(subst(&p.d, &|_| -1, &result), p.test)))
                })
                .collect();
            keyed.sort_by(|a, b| utf16_cmp(&a.1, &b.1).then_with(|| utf16_cmp(&a.0, &b.0)));
            let pos: IndexMap<String, i64> = keyed.iter().enumerate().map(|(i, (n, _))| (n.clone(), i as i64)).collect();
            let members: Vec<Def> = keyed
                .iter()
                .map(|(n, _)| {
                    let p = &pending[n];
                    term_def(subst(&p.d, &|name| pos[name], &result), p.test)
                })
                .collect();
            let ms: Vec<Value> = members.iter().map(|m| shadow_core::strip_names_owned(serde_json::to_value(m).unwrap())).collect();
            let comp = hash_of(&json!({ "members": ms }));
            if put {
                self.put_term(&scc.join("`, `"), &comp, StoredDef::Members { v: 1, members })?;
            }
            for (n, i) in &pos {
                result.insert(n.clone(), format!("{comp}.{i}"));
            }
        }
        Ok(result)
    }

    /// A table definition from a resolved declaration. Each migration must be a pure, non-generic
    /// function of one argument, and every old shape must lead to the row type.
    async fn table_from(&mut self, t: &ResolvedTable, hash_of_name: &(dyn Fn(&str) -> CbResult<Option<String>> + Send + Sync)) -> CbResult<TableDef> {
        // Rows are data: no function may hide anywhere inside the row type.
        let mut named: Vec<String> = vec![];
        walk_type(&t.row, &mut |x| {
            if let Type::Named { h, .. } = x {
                named.push(h.clone());
            }
        });
        self.preload(named).await?;
        let empty = NsMap::new();
        let show = |cb: &Codebase, x: &Type| print_type(x, &NsNames::new(cb, &empty, &[]), None, &[]);
        fn has_fn(cb: &Codebase, x: &Type, seen: &mut HashSet<String>) -> bool {
            match x {
                Type::Fn { .. } => true,
                Type::List { a } | Type::Option { a } => has_fn(cb, a, seen),
                Type::Named { h, args } => {
                    for a in args.iter().flatten() {
                        if has_fn(cb, a, seen) {
                            return true;
                        }
                    }
                    if !seen.insert(h.clone()) {
                        return false;
                    }
                    let d = cb.def(h);
                    let Def::Type(td) = &*d else { return false };
                    for (_, ft) in td.record.iter().flatten() {
                        if has_fn(cb, ft, seen) {
                            return true;
                        }
                    }
                    for (_, ts) in td.variants.iter().flatten() {
                        for ft in ts {
                            if has_fn(cb, ft, seen) {
                                return true;
                            }
                        }
                    }
                    false
                }
                _ => false,
            }
        }
        if has_fn(self, &t.row, &mut HashSet::new()) {
            return Err(check_err(&t.name, format!("rows are data, and {} holds a function, which cannot be stored", show(self, &t.row)), None));
        }
        let fn_hash = |e: &Expr, pos| -> CbResult<String> {
            match &e.k {
                ExprKind::Ref { h, .. } => return Ok(h.clone()),
                ExprKind::BRef { name, .. } => {
                    if let Some(h) = hash_of_name(name)? {
                        return Ok(h);
                    }
                }
                _ => {}
            }
            Err(check_err(&t.name, "a migration must name a function".into(), Some(pos)))
        };
        fn pure(d: &Def, role: &str, fail: &dyn Fn(String) -> Box<ShadowError>) -> CbResult<(Vec<Type>, Type, Type)> {
            let Def::Fn(f) = d else { return Err(fail(format!("the {role} migration is not a function"))) };
            if f.tparams.as_ref().is_some_and(|t| !t.is_empty()) {
                return Err(fail(format!("the {role} migration must not be generic")));
            }
            let Type::Fn { params, ret, eff } = &f.sig else { return Err(fail(format!("the {role} migration is not a function"))) };
            if !eff.is_empty() {
                return Err(fail(format!(
                    "the {role} migration must be pure, but it has effects {{{}}}: migrations run whenever an old row is read, on any machine",
                    eff.join(", ")
                )));
            }
            if params.len() != 1 {
                return Err(fail(format!("the {role} migration takes {} arguments; it takes exactly one row", params.len())));
            }
            Ok((params.clone(), (**ret).clone(), f.sig.clone()))
        }
        let key = |x: &Type| canonical(&serde_json::to_value(x).unwrap());
        let mut from: Vec<Migration> = vec![];
        for mg in &t.from {
            let up = fn_hash(&mg.up, mg.pos)?;
            self.preload([up.clone()]).await?;
            let fail = |msg: String| check_err(&t.name, msg, Some(mg.pos));
            let (ups, upr, _) = pure(&self.def(&up), "up", &fail)?;
            if key(&ups[0]) != key(&mg.from) {
                return Err(fail(format!("the up migration takes {}, but the old shape is {}", show(self, &ups[0]), show(self, &mg.from))));
            }
            let mut step = Migration { from: mg.from.clone(), to: upr.clone(), up, down: None };
            if let Some(dn) = &mg.down {
                let down = fn_hash(dn, mg.pos)?;
                self.preload([down.clone()]).await?;
                let (dps, dpr, dsig) = pure(&self.def(&down), "down", &fail)?;
                if key(&dps[0]) != key(&upr) || key(&dpr) != key(&mg.from) {
                    return Err(fail(format!(
                        "the down migration must turn {} back into {}; it is {}",
                        show(self, &upr),
                        show(self, &mg.from),
                        show(self, &dsig)
                    )));
                }
                step.down = Some(down);
            }
            from.push(step);
        }
        // Every old shape must reach the row type through these migrations.
        let row_key = key(&t.row);
        for mg in &from {
            let mut seen: HashSet<String> = HashSet::new();
            let mut cur = vec![key(&mg.from)];
            while !cur.is_empty() && !seen.contains(&row_key) {
                for c in &cur {
                    seen.insert(c.clone());
                }
                cur = from.iter().filter(|x| cur.contains(&key(&x.from)) && !seen.contains(&key(&x.to))).map(|x| key(&x.to)).collect();
            }
            if !seen.contains(&row_key) {
                return Err(check_err(
                    &t.name,
                    format!("rows shaped as {} never reach {}: the up migrations stop at {}", show(self, &mg.from), show(self, &t.row), show(self, &mg.to)),
                    None,
                ));
            }
        }
        Ok(TableDef { name: t.name.clone(), key: t.key.clone(), row: t.row.clone(), from: if from.is_empty() { None } else { Some(from) }, aliases: None })
    }

    /// Apply an edit to a branch. The pointer moves with compare-and-swap. If the author's base
    /// is stale, the edit is rebased when none of the names it touches changed in between.
    pub async fn edit(&mut self, branch: &str, req: &EditRequest) -> CbResult<EditResult> {
        let touched = touched_names(req)?;
        let mut req = req.clone();
        for _ in 0..20 {
            let Some((cur, etag)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
            let cur_ns = self.get_ns(&cur.ns).await?;
            self.read_index(&cur.ns, &cur_ns);
            let mut rebased_from = None;
            if let Some(b) = req.base.clone().filter(|b| *b != cur.ns) {
                let base_ns = self.get_ns(&b).await?;
                let conflicts: Vec<&String> = touched.iter().filter(|n| base_ns.get(*n) != cur_ns.get(*n)).collect();
                if !conflicts.is_empty() {
                    let names: Vec<&str> = conflicts.iter().map(|s| s.as_str()).collect();
                    let detail: Vec<Value> = conflicts.iter().map(|n| json!({ "name": n, "expected": base_ns.get(*n), "actual": cur_ns.get(*n) })).collect();
                    return Err(err_with(
                        "stale",
                        format!("stale base: {} changed since {}. Re-read and re-plan.", names.join(", "), short_hash(&b)),
                        obj(&[("conflicts", Value::Array(detail)), ("current", json!(cur.ns))]),
                        DiagParts::default(),
                    ));
                }
                rebased_from = Some(b);
            }
            let mut r = match self.compute_edit_held(&cur_ns, &req).await {
                Ok(r) => r,
                Err(e) => {
                    self.unsent.clear();
                    return Err(e);
                }
            };
            // Docs: checked now, so a bad link rejects the edit; written beside the namespace after it.
            let written = match req.source.as_deref().filter(|_| !req.skip_docs).map(shadow_lang::parse_program_docs).transpose() {
                Ok(d) => {
                    let mut w = d.map(|d| d.1).unwrap_or_default();
                    w.extend(req.guides.iter().map(|(name, text)| shadow_lang::surface::SourceDoc {
                        target: shadow_lang::surface::DocTarget::Guide { name: name.clone() },
                        text: text.clone(),
                        pos: shadow_core::error::Pos::new(1, 1),
                    }));
                    w
                }
                Err(e) => {
                    self.unsent.clear();
                    return Err(e);
                }
            };
            let doc_base = self.doc_map(branch).await?;
            let doc_ctx = crate::docs::DocCtx { alias: doc_base.lib.as_deref().map(crate::docs::lib_alias) };
            let built = match self.build_docs(&r.ns, &written, &doc_ctx).await {
                Ok(mut b) => {
                    // Visibility comes from the source even when its docs are skipped (std).
                    if let Some(src) = req.source.as_deref().filter(|s| !s.is_empty()) {
                        let file = shadow_lang::parse_file(src)?;
                        for d in &file.decls {
                            b.visibility.insert(d.name().to_string(), file.public.iter().any(|p| p == d.name()));
                        }
                    }
                    b
                }
                Err(e) => {
                    self.unsent.clear();
                    return Err(e);
                }
            };
            let saved = match self.next_doc_map(&r.ns, &doc_base, &built, &r.ops) {
                Ok((_, saved)) => saved,
                Err(e) => {
                    self.unsent.clear();
                    return Err(e);
                }
            };
            r.warnings.extend(stale_warnings(&saved.stale, req.source.as_deref(), &req.lints.clone().unwrap_or_default()));
            let used = self.deprecated_uses(&r.ns, &doc_base, &built, &r.ops).await;
            r.warnings.extend(deprecated_warnings(&used, req.source.as_deref(), &req.lints.clone().unwrap_or_default()));
            let ns_hash = self.put_ns(&r.ns);
            if ns_hash == cur.ns {
                self.flush().await?;
                self.write_index(&ns_hash, &r.ns)?;
                let docs = self.write_docs(branch, &r.ns, &built, &r.ops).await?;
                return Ok(EditResult {
                    noop: docs.is_empty(),
                    patch: None,
                    base: cur.ns.clone(),
                    result: ns_hash,
                    ops: vec![],
                    unchanged: r.unchanged,
                    todos: r.todos,
                    holes: r.holes,
                    rebased_from: None,
                    warnings: r.warnings,
                    docs,
                });
            }
            let time = iso_now();
            // What the author wrote, as a change in the branch's set (callers are left out: they
            // are derived again wherever the change is applied).
            let set = match self.record_change(&cur, &cur_ns, &r, &req.author, &req.intent, &time).await {
                Ok(s) => s,
                Err(e) => {
                    self.unsent.clear();
                    return Err(e);
                }
            };
            let patch = PatchObj {
                v: 1,
                base: cur.ns.clone(),
                result: ns_hash.clone(),
                parent: cur.head.clone(),
                author: req.author.clone(),
                intent: req.intent.clone(),
                time,
                ops: r.ops.clone(),
                todos: r.todos.clone(),
                holes: r.holes.clone(),
                rebased_from: rebased_from.clone(),
                set: Some(set),
            };
            let ph = hash_of(&serde_json::to_value(&patch).unwrap());
            self.put_object(format!("patches/{ph}"), serde_json::to_string(&patch).unwrap());
            self.flush().await?;
            let next = BranchPtr { v: 1, ns: ns_hash.clone(), head: Some(ph.clone()), seq: cur.seq + 1 };
            let moved = self.store.put_if_match(&format!("refs/ns/{branch}"), &serde_json::to_string(&next).unwrap(), Some(&etag)).await.map_err(store_err)?;
            if moved.is_some() {
                self.write_index(&ns_hash, &r.ns)?;
                let docs = self.write_docs(branch, &r.ns, &built, &r.ops).await?;
                return Ok(EditResult {
                    noop: false,
                    patch: Some(ph),
                    base: cur.ns,
                    result: ns_hash,
                    ops: r.ops,
                    unchanged: r.unchanged,
                    todos: r.todos,
                    holes: r.holes,
                    rebased_from,
                    warnings: r.warnings,
                    docs,
                });
            }
            // Lost the race: retry against the new head, guarded by our base.
            if req.base.is_none() {
                req.base = Some(cur.ns.clone());
            }
        }
        Err(err("contention", format!("branch '{branch}' is too contended; try again")))
    }

    /// Names this edit added or changed that use a deprecated name, with the callout's text.
    async fn deprecated_uses(
        &mut self,
        ns: &NsMap,
        base: &crate::docs::DocMap,
        built: &crate::docs::BuiltDocs,
        ops: &[PatchOp],
    ) -> Vec<(String, String, String)> {
        let rev = crate::docs::reverse(ns);
        let mut out = vec![];
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        for op in ops {
            let (PatchOp::Add { name, .. } | PatchOp::Replace { name, .. }) = op else { continue };
            let Some(h) = ns.get(name) else { continue };
            let Some(d) = self.try_def(h) else { continue };
            let (terms, types) = direct_deps(&d);
            let mut used: Vec<String> = terms.into_iter().chain(types).filter_map(|x| rev.get(x.as_str()).map(|n| n.to_string())).collect();
            used.sort();
            used.dedup();
            for u in used {
                if &u == name {
                    continue;
                }
                let says = match seen.get(&u) {
                    Some(s) => s.clone(),
                    None => {
                        let s = self.deprecation_of(ns, base, built, &u).await;
                        seen.insert(u.clone(), s.clone());
                        s
                    }
                };
                if let Some(says) = says {
                    out.push((name.clone(), u, says));
                }
            }
        }
        out
    }

    /// What a name's doc says under `> Deprecated:`, when it says that.
    async fn deprecation_of(&mut self, ns: &NsMap, base: &crate::docs::DocMap, built: &crate::docs::BuiltDocs, name: &str) -> Option<String> {
        let part = match built.defs.get(name) {
            Some(Some(o)) => o.part.clone(),
            Some(None) => return None,
            None => self.find_doc(ns, base, name).await.ok()??.obj.part,
        };
        let blocks = shadow_docs::parse(&part.md);
        let q = blocks.iter().find(|b| matches!(b, shadow_docs::Block::Quote { callout: Some(c), .. } if c == "deprecated"))?;
        let shadow_docs::Block::Quote { blocks, .. } = q else { return None };
        let names: Vec<String> = part.links.iter().map(|l| l.name.clone()).collect();
        let r = shadow_docs::Resolved::default();
        let text =
            shadow_docs::plain(blocks, &|i| names.get(i).map(|n| shadow_docs::Resolved { name: n.clone(), ..Default::default() }).unwrap_or_else(|| r.clone()));
        Some(text.trim().to_string())
    }

    /// Move the branch's docs after its code moved: re-applied on the docs as they are now.
    async fn write_docs(&mut self, branch: &str, ns: &NsMap, built: &crate::docs::BuiltDocs, ops: &[PatchOp]) -> CbResult<Vec<String>> {
        let mut changed = vec![];
        self.update_docs(branch, &mut |cb, base| {
            let (m, saved) = cb.next_doc_map(ns, base, built, ops)?;
            changed = saved.changed;
            Ok(m)
        })
        .await?;
        Ok(changed)
    }
}

/// `stale_docs` warnings for definitions that changed while their docs did not.
fn stale_warnings(stale: &[String], source: Option<&str>, lints: &LintConfig) -> Vec<Value> {
    if stale.is_empty() {
        return vec![];
    }
    let findings: Vec<(String, Finding)> = stale
        .iter()
        .map(|n| {
            let span = source.and_then(|src| decl_span(src, n));
            let f = Finding::make("stale_docs", format!("`{n}` changed, but its doc did not"), span, "saved without a `///` doc")
                .with_help(Help::msg(format!("check `shadow doc {n}` still describes it, then save its `///` block again; an empty `///` removes the doc")));
            (n.clone(), f)
        })
        .collect();
    apply_levels(&findings, lints, &mut HashSet::new()).warnings
}

/// `deprecated` warnings: (definition, deprecated name it uses, what the callout says).
fn deprecated_warnings(used: &[(String, String, String)], source: Option<&str>, lints: &LintConfig) -> Vec<Value> {
    let findings: Vec<(String, Finding)> = used
        .iter()
        .map(|(n, d, says)| {
            let span = source.and_then(|src| decl_span(src, n));
            let mut f = Finding::make("deprecated", format!("`{n}` uses `{d}`, which is deprecated"), span, format!("uses `{d}`"));
            if !says.is_empty() {
                f = f.with_help(Help::msg(says.clone()));
            }
            (n.clone(), f)
        })
        .collect();
    apply_levels(&findings, lints, &mut HashSet::new()).warnings
}

/// A `use` line's name must exist (S0911), and the short name it brings in must not already
/// mean something else in the file: a definition on the branch or in the patch, a library's
/// alias, or another import (S0912). Imports never reach storage, so these are the only
/// checks they need; a short name that a prefix import makes ambiguous is S0913, at its use.
fn check_imports(cb: &Codebase, ns: &NsMap, decls: &[Decl], imports: &[Import]) -> CbResult<()> {
    let declared: HashSet<&str> = decls.iter().map(|d| d.name()).collect();
    let exists = |full: &str| -> bool {
        let under = format!("{full}.");
        ns.contains_key(full) || declared.contains(full) || ns.keys().any(|k| k.starts_with(&under)) || declared.iter().any(|k| k.starts_with(&under))
    };
    let span_of = |i: &Import, text: &str| Span::new(i.pos, shadow_core::error::Pos::new(i.pos.line, i.pos.col + shadow_lang::resolve::jlen(text)));
    for (k, i) in imports.iter().enumerate() {
        if !exists(&i.full) {
            // A library's name that its release does not export reads as private, not as a typo.
            let private = lib_alias_of(ns, &i.full, cb).filter(|a| a != &i.full).and_then(|a| match &*cb.def(&ns[&a]) {
                Def::Lib(l) => Some(l.name.clone()),
                _ => None,
            });
            let cands: Vec<String> = ns.keys().cloned().chain(declared.iter().map(|d| d.to_string())).collect();
            let near = shadow_lang::resolve::suggest(&i.full, &cands).into_iter().next();
            let (msg, label) = match &private {
                Some(lib) => (format!("`{}` is not something {lib} exports", i.full), "not exported".to_string()),
                None => (format!("cannot import `{}`: no such name", i.full), "no definition has this name, and no names start with it".to_string()),
            };
            let mut parts = DiagParts::default().id("S0911").span(span_of(i, &i.full)).label(label);
            if let Some(n) = near {
                parts = parts.help(vec![Help::msg(format!("did you mean `{n}`?"))]);
            } else if let Some(lib) = private {
                parts = parts.help(vec![Help::msg(format!("`shadow lib show {}` lists what it exports", lib_alias_of(ns, &i.full, cb).unwrap_or(lib)))]);
            }
            return Err(Box::new(ShadowError::new("resolve", msg, Some(i.pos), Map::new(), parts)));
        }
        let taken = if let Some(prev) = imports[..k].iter().find(|p| p.short == i.short && p.full != i.full) {
            Some(format!("an earlier `use` line already imports `{}` as `{}`", prev.full, prev.short))
        } else if declared.contains(i.short.as_str()) {
            Some(format!("this file defines `{}`", i.short))
        } else {
            ns.get(&i.short).map(|h| match &*cb.def(h) {
                Def::Lib(l) => format!("`{}` is the alias of the library {}", i.short, l.name),
                _ => format!("`{}` is already a name on this branch", i.short),
            })
        };
        if let Some(why) = taken {
            if i.full == i.short {
                continue;
            }
            let last = i.full.rsplit('.').next().unwrap_or(&i.full);
            let prev = i.full.rsplit('.').nth(1).unwrap_or("its");
            let suggestion = if last.starts_with(char::is_lowercase) {
                format!("{}{}", prev.to_lowercase(), capitalize(last))
            } else {
                format!("{}{last}", capitalize(prev))
            };
            return Err(Box::new(ShadowError::new(
                "resolve",
                format!("`use {}` would make `{}` mean two things", i.full, i.short),
                Some(i.pos),
                Map::new(),
                DiagParts::default().id("S0912").span(span_of(i, &i.full)).label(why).help(vec![
                    Help::msg(format!("import it under another name: `use {} as {suggestion}`", i.full)),
                    Help::msg(format!("or write `{}` in full where you use it", i.full)),
                ]),
            )));
        }
    }
    Ok(())
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Where a declaration's name is in the source, for pointing at it.
fn decl_span(src: &str, name: &str) -> Option<Span> {
    let decls = parse_program(src).ok()?;
    let d = decls.iter().find(|d| d.name() == name)?;
    let p = d.pos();
    Some(Span::new(p, shadow_core::error::Pos::new(p.line, p.col + 2)))
}
