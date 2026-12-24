//! Edits: hash, check and store a patch's definitions, propagate them to
//! dependents, and move a branch with compare-and-swap.

use crate::batch::{Around, Batch, Reverted};
use crate::behind::{Behind, Why};
use crate::changes::settle::settling;
use crate::changes::{GoesOn, Held, Undo};
use crate::env::{Ctx, Env, EnvBase, Lookups, NsNames, Pend, PendTable, Pending, PendingTables, chosen_impls, expansions, key_for, table_value_type};
use crate::impls::OwnImpl;
use crate::names::{Came, Naming, Refs, Renamed, Stays, TableNames, Uses, by_name, exports, hash_in, renamed};
use crate::offer::NewNames;
use crate::rules::tables_by_name;
use crate::sorts::{Declared, declared};
use crate::unnamed::unnamed;
use crate::{BranchPtr, CbResult, Codebase, Kind, NsMap, Opaque, Written, err, err_with, lib_alias_of, obj, store_err};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shadow_core::ast::{Def, Expr, ExprKind, Label, Migration, StoredDef, TableDef, TermDef, Type, TypeDef};
use shadow_core::error::{DiagParts, Help, Label as ELabel, Pos, ShadowError, Span};
use shadow_core::hash::utf16_cmp;
use shadow_core::text::counted;
use shadow_core::{canonical, hash_of, short_hash};
use shadow_lang::Sources;
use shadow_lang::attributes::{any, impl_name, split};
use shadow_lang::core::{
    def_hash, direct_deps, library_table, map_expr, map_term_types, map_type, rules_in, spread_again, table_library, walk_expr, walk_term_types, walk_type,
};
use shadow_lang::fits::{Misfit, misfit, misfit_in};
use shadow_lang::kept::{Kept, SECRET, unkept};
use shadow_lang::lint::{Finding, LintConfig, apply_levels, lint_type};
use shadow_lang::print::print_type;
use shadow_lang::resolve::{ResolvedTable, check_constructors, impl_for, resolve_table_decl, resolve_term_decl, resolve_type_decl};
use shadow_lang::surface::{Decl, DocTarget, Import, ParsedFile, SEffect, SType};
use shadow_lang::typecheck::{TResult, check_term, list, tick};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum PatchOp {
    Add {
        name: String,
        hash: String,
    },
    Replace {
        name: String,
        from: String,
        to: String,
    },
    Propagate {
        name: String,
        from: String,
        to: String,
    },
    Rename {
        from: String,
        to: String,
        hash: String,
    },
    Delete {
        name: String,
        hash: String,
    },
    /// The definition `by` may look inside the opaque type `type` from now on.
    Open {
        #[serde(rename = "type")]
        ty: String,
        by: String,
    },
    /// It no longer may.
    Close {
        #[serde(rename = "type")]
        ty: String,
        by: String,
    },
}

impl PatchOp {
    /// What it did, as a line of an edit's summary.
    pub fn line(&self) -> String {
        match self {
            PatchOp::Add { name, hash } => format!("+ {name}  {}", short_hash(hash)),
            PatchOp::Replace { name, from, to } if from == to => format!("~ {name}  written again  (hash unchanged)"),
            PatchOp::Replace { name, from, to } => format!("~ {name}  {} -> {}", short_hash(from), short_hash(to)),
            PatchOp::Propagate { name, from, to } => format!("↻ {name}  {} -> {}  (dependency changed)", short_hash(from), short_hash(to)),
            PatchOp::Rename { from, to, .. } => format!("→ {from} renamed to {to}  (hash unchanged)"),
            PatchOp::Delete { name, .. } => format!("- {name}"),
            PatchOp::Open { ty, by } => format!("+ {by} may look inside {ty}"),
            PatchOp::Close { ty, by } => format!("- {by} may no longer look inside {ty}"),
        }
    }

    /// The names it is about: both of a rename, and the type whose list it changes.
    pub fn names(&self) -> Vec<&str> {
        match self {
            PatchOp::Add { name, .. } | PatchOp::Replace { name, .. } | PatchOp::Propagate { name, .. } | PatchOp::Delete { name, .. } => vec![name],
            PatchOp::Rename { from, to, .. } => vec![from, to],
            PatchOp::Open { ty, .. } | PatchOp::Close { ty, .. } => vec![ty],
        }
    }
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

/// One of the files that the source of an edit is.
#[derive(Debug, Clone, Default)]
pub struct SourceFile {
    /// How many lines of the source are above it.
    pub above: u32,
    /// As [`EditRequest::assets`], for its own declarations.
    pub assets: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, Clone, Default)]
pub struct EditRequest {
    pub source: Option<String>,
    /// The files that `source` is, where it is several: one below the other, with a line break
    /// after each but the last. A `use` line is for its own file.
    pub files: Vec<SourceFile>,
    /// Names that `source` uses as if it had a `use` line for them, for what is typed below others.
    pub imports: Vec<Import>,
    pub renames: Vec<(String, String)>,
    pub deletes: Vec<String>,
    pub author: String,
    /// Why, in the author's words. Empty: what it does (`Add hello`).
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
    /// Guides written in this edit: (name, Markdown). Empty Markdown removes the guide. Errors
    /// name places in them as if they stood below `source`, one after the other.
    pub guides: Vec<(String, String)>,
    /// Store who may look inside an opaque type with the type, as part of its hash, instead of
    /// with the namespace. Only for building what older versions built, to the same hashes.
    pub lists_in_types: bool,
    /// `source` is the text of code that was saved before, maybe by an earlier version. A built-in
    /// may get its arguments in the order it had then.
    pub saved_before: bool,
    /// Definitions that aren't in `source` and may not stay on an older version of what this
    /// changes: where one would, the edit is refused with the code `behind`.
    pub along: HashSet<String>,
    /// Definitions that stay on the older versions that they were left on, whatever this adds.
    pub stays: HashSet<String>,
    /// The definitions of which the branch has several versions, and that this decides on, each
    /// with the names that it had before somebody renamed it: those go, and what used them uses it.
    /// Without an `intent`, the change is called after these if it does nothing else.
    pub settles: Vec<(String, Vec<String>)>,
}

impl EditRequest {
    /// The source, file by file.
    fn sources(&self) -> Sources<'_> {
        Sources::split(self.source.as_deref().unwrap_or_default(), self.files.iter().map(|f| f.above))
    }

    /// How many lines are above each guide, where errors name places in them.
    pub fn above_guides(&self) -> Vec<u32> {
        let lines = |text: &str| text.matches('\n').count() as u32 + 1;
        let next = |above: &mut u32, (_, text): &(String, String)| Some(std::mem::replace(above, *above + lines(text)));
        self.guides.iter().scan(self.source.as_deref().map_or(0, lines), next).collect()
    }

    /// What was called so before somebody renamed it, and is settled under its name of now.
    fn older_names(&self) -> impl Iterator<Item = &String> {
        self.settles.iter().flat_map(|(_, older)| older)
    }

    /// The assets for what is declared at `pos`.
    fn assets_at(&self, pos: Pos) -> &[(String, Vec<u8>)] {
        self.files.iter().rfind(|f| f.above < pos.line).map_or(&self.assets, |f| &f.assets)
    }
}

/// The `use` lines of the files of an edit.
struct UseLines {
    /// In the order of the source.
    all: Vec<Import>,
    /// The lines above each file. None if it is one.
    above: Vec<u32>,
}

impl UseLines {
    fn of(req: &EditRequest, own: Vec<Import>) -> UseLines {
        let all = req.imports.iter().cloned().chain(own).collect();
        UseLines { all, above: req.files.iter().map(|f| f.above).collect() }
    }

    /// Which file a place is in.
    fn file(&self, pos: Pos) -> usize {
        self.above.partition_point(|above| *above < pos.line)
    }

    /// The ones that count at `pos`: those of its file.
    fn at(&self, pos: Pos) -> &[Import] {
        let file = self.file(pos);
        let from = self.all.partition_point(|i| self.file(i.pos) < file);
        let to = self.all.partition_point(|i| self.file(i.pos) <= file);
        &self.all[from..to]
    }
}

fn asset_error(msg: String, pos: shadow_core::error::Pos, label: &str) -> Box<ShadowError> {
    Box::new(ShadowError::new("resolve", msg, Some(pos), Map::new(), DiagParts::default().id("S0105").label(label)))
}

impl Codebase {
    /// What an edit does, as the title of a change: `Add hello`, `Change hello and 2 more`,
    /// `Add dice, change routes`. Its tests are left out unless it has nothing else.
    fn what(&self, ops: &[PatchOp], held: &[Held], settles: &[(String, Vec<String>)]) -> String {
        let written = |op: &&PatchOp| !matches!(op, PatchOp::Open { .. } | PatchOp::Close { .. } | PatchOp::Propagate { .. });
        if let Some(what) = settling(&ops.iter().filter(written).flat_map(PatchOp::names).collect(), held, settles) {
            return what;
        }
        let is_test = |h: &str| self.try_def(h).is_some_and(|d| matches!(&*d, Def::Test(_)));
        let done = ops.iter().filter_map(|op| {
            Some(match op {
                PatchOp::Add { name, hash } => ("add", name.clone(), is_test(hash)),
                PatchOp::Replace { name, to, .. } => ("change", name.clone(), is_test(to)),
                PatchOp::Open { ty, .. } | PatchOp::Close { ty, .. } => ("change", ty.clone(), false),
                PatchOp::Rename { from, to, hash } => ("rename", format!("{from} to {to}"), is_test(hash)),
                PatchOp::Delete { name, hash } => ("remove", name.clone(), is_test(hash)),
                PatchOp::Propagate { .. } => return None,
            })
        });
        let done: Vec<(&str, String, bool)> = done.collect();
        let only_tests = done.iter().all(|(_, _, test)| *test);
        let part = |verb: &str| {
            let names: IndexSet<&String> = done.iter().filter(|(v, _, test)| *v == verb && (only_tests || !test)).map(|(_, name, _)| name).collect();
            let first = names.first()?;
            Some(match names.len() {
                1 => format!("{verb} {first}"),
                2 => format!("{verb} {first} and {}", names[1]),
                n => format!("{verb} {first} and {} more", n - 1),
            })
        };
        let said = ["add", "change", "rename", "remove"].into_iter().filter_map(part).collect::<Vec<_>>().join(", ");
        let mut rest = said.chars();
        rest.next().map_or("Edit".into(), |c| c.to_uppercase().collect::<String>() + rest.as_str())
    }

    /// The file that the asset stored as `hash` is: its media type and its bytes. None if it is
    /// no asset.
    pub async fn asset(&mut self, hash: &str) -> CbResult<Option<(shadow_core::ast::AssetMeta, Vec<u8>)>> {
        self.preload([hash]).await?;
        let Some(meta) = (match self.try_def(hash).as_deref() {
            Some(Def::Type(t)) => t.asset.clone(),
            _ => None,
        }) else {
            return Ok(None);
        };
        let key = shadow_core::asset::asset_key(&meta.sha256);
        let Some(body) = self.store.get_body(&key).await.map_err(store_err)? else { return Err(err("missing", format!("{key} is not in the store"))) };
        let (_, bytes) = shadow_core::asset::read_asset_body(&key, &body).map_err(|e| err("integrity", e))?;
        Ok(Some((meta, bytes)))
    }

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
                    "`shadow save <file>` reads it, relative to the source file",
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
            signal: None,
            was: None,
            defaults: None,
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
    /// What the text calls impls that go by another name here, with that name (see `unnamed.rs`).
    pub impls: HashMap<String, String>,
    /// Definitions that changes left with something that has no name here any more.
    pub(crate) stranded: Vec<Stranded>,
    /// Definitions that it leaves where they were: on an older version of something.
    pub(crate) behind: Vec<Behind>,
    /// Of the to-dos that are fine themselves: what has to follow first.
    pub(crate) waits: HashMap<String, Vec<String>>,
    /// Of one that only takes changes back: which.
    pub(crate) undo: Option<Undo>,
    /// Changes that it comes after, whatever it writes.
    pub(crate) on: Vec<String>,
}

/// A definition that refers to something by a name that is gone.
#[derive(Debug, Clone)]
pub(crate) struct Stranded {
    pub name: String,
    /// The name that is gone, and what it held.
    pub uses: String,
    pub hash: String,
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
    /// Of a merge: the names that two changes each did something to, and that have both now.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub both: Vec<Held>,
    /// Of a merge: what one side deleted and the other gave a new name, which it has now.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub goes_on: Vec<GoesOn>,
    /// Of a merge: what the names of before are called now.
    #[serde(skip)]
    pub renamed: NewNames,
    /// The unchanged names that the branch still holds as conflicts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    pub todos: Vec<Todo>,
    pub holes: Vec<Hole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebased_from: Option<String>,
    pub warnings: Vec<Value>,
    /// Names whose `///` doc this edit wrote, changed or removed (docs are not part of the patch).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<String>,
    /// The docs of the branch after an edit ([`crate::DocMap::hash`]).
    #[serde(skip)]
    pub doc_map: String,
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

fn recref(from: &Expr, i: i64) -> Expr {
    from.keep(ExprKind::CRef { i, d: dicts_of(&from.k) })
}

fn with_body(d: &TermDef, f: &mut dyn FnMut(Expr) -> Expr) -> TermDef {
    let mut nd = d.clone();
    nd.body = map_expr(d.body.clone(), f);
    nd
}

fn term_def(d: TermDef, test: bool) -> Def {
    if test { Def::Test(d.into()) } else { Def::Fn(d.into()) }
}

pub(crate) fn comp_of(h: &str) -> Option<&str> {
    h.rfind('.').map(|i| &h[..i])
}

/// Replace named types by the map `m` (old hash -> new hash), everywhere in a type.
fn sub_type(t: &Type, m: &IndexMap<String, String>) -> Type {
    map_type(t.clone(), &mut |x| match x {
        Type::Named { h, args } if m.contains_key(&h) => Type::Named { h: m[&h].clone(), args },
        x => x,
    })
}

/// The types a type mentions, in the order they are written.
fn named_in(t: &Type, out: &mut IndexSet<String>) {
    walk_type(t, &mut |x| {
        if let Type::Named { h, .. } = x {
            out.insert(h.clone());
        }
    });
}

/// The names a type mentions: of types, of effects, and of what these are narrowed to.
fn type_refs(t: &SType, out: &mut IndexSet<String>) {
    match t {
        SType::Fn { params, ret, effects, .. } => {
            for p in params {
                type_refs(p, out);
            }
            type_refs(ret, out);
            effect_refs(effects, out);
        }
        SType::Name { name, args, .. } => {
            out.insert(name.clone());
            for a in args {
                type_refs(a, out);
            }
        }
        SType::Effects { effects, .. } => effect_refs(effects, out),
    }
}

/// As `type_refs`, for `Fail<Reason>` and `Net<stripe>`.
fn effect_refs(effects: &[SEffect], out: &mut IndexSet<String>) {
    for e in effects {
        out.insert(e.name().to_string());
        e.args.iter().for_each(|a| type_refs(a, out));
    }
}

/// `ring`: names that each need the next one, and the last one the first. `decls`: what the edit
/// says of them.
fn mutual_types<'a>(ring: &[String], mut decls: impl Iterator<Item = &'a Decl>) -> Box<ShadowError> {
    let msg = format!("{} refer to each other; mutually recursive types are not supported yet", list(&ring.iter().map(|n| tick(n)).collect::<Vec<_>>()));
    let first = decls.next();
    // An effect can't be given the type that it is in.
    let types = first.into_iter().chain(decls).all(|d| matches!(d, Decl::Type { signal: None, .. }));
    let help = match ring {
        [a, b] if types => vec![Help::msg(format!(
            "a type may refer to itself: give {} a type parameter for what it has of {}, as in `{b}<a>`, and write `{b}<{a}>` in {}",
            tick(b),
            tick(a),
            tick(a)
        ))],
        _ => vec![],
    };
    Box::new(ShadowError::new("resolve", msg, first.map(|d| d.pos()), Map::new(), DiagParts::default().id("S0310").help(help)))
}

/// Type declarations in dependency order, whether they are named in full or through a `use` line.
fn topo_types<'a>(decls: &[&'a Decl], uses: &UseLines) -> CbResult<Vec<&'a Decl>> {
    let by_name: HashMap<&str, &'a Decl> = decls.iter().map(|d| (d.name(), *d)).collect();
    let mut out: Vec<&'a Decl> = vec![];
    let mut state: HashMap<String, bool> = HashMap::new(); // false: visiting, true: done
    fn visit<'a>(
        d: &'a Decl,
        by_name: &HashMap<&str, &'a Decl>,
        uses: &UseLines,
        state: &mut HashMap<String, bool>,
        way: &mut Vec<String>,
        out: &mut Vec<&'a Decl>,
    ) -> CbResult<()> {
        match state.get(d.name()) {
            Some(true) => return Ok(()),
            Some(false) => {
                let ring = way.iter().position(|n| n == d.name()).map_or(&way[..], |i| &way[i..]);
                return Err(mutual_types(ring, ring.iter().map(|n| by_name[n.as_str()])));
            }
            None => {}
        }
        state.insert(d.name().to_string(), false);
        way.push(d.name().to_string());
        let mut refs = IndexSet::new();
        match d {
            Decl::Trait { methods, .. } => {
                for m in methods {
                    for p in &m.params {
                        type_refs(&p.ty, &mut refs);
                    }
                    type_refs(&m.ret, &mut refs);
                    effect_refs(&m.effects, &mut refs);
                }
            }
            Decl::Type { record, variants, signal, .. } => {
                for t in record.iter().flatten().map(|(_, t)| t).chain(signal) {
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
        for r in refs {
            for full in expansions(uses.at(d.pos()), &r).into_iter().chain([r]).filter(|f| f != d.name()) {
                if let Some(x) = by_name.get(full.as_str()) {
                    visit(x, by_name, uses, state, way, out)?;
                }
            }
        }
        way.pop();
        state.insert(d.name().to_string(), true);
        out.push(d);
        Ok(())
    }
    for d in decls {
        visit(d, &by_name, uses, &mut state, &mut vec![], &mut out)?;
    }
    Ok(out)
}

/// Tarjan's SCC algorithm; components come out dependencies-first, each sorted.
pub(crate) fn tarjan(nodes: &[String], edges: &HashMap<String, IndexSet<String>>) -> Vec<Vec<String>> {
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
    for d in req.sources().declared()?.0 {
        out.insert(d.name().to_string());
        if let Decl::Type { name, .. } = &d {
            out.insert(impl_name(name));
        }
    }
    for (a, b) in &req.renames {
        out.insert(a.clone());
        out.insert(b.clone());
    }
    out.extend(req.deletes.iter().cloned());
    out.extend(req.older_names().cloned());
    out.extend(req.libs.iter().map(|l| l.alias.clone()));
    Ok(out.into_iter().collect())
}

/// What [`touched_names`] of an edit are called in `ns`.
async fn touched_in(cb: &mut Codebase, ns: &NsMap, req: &EditRequest) -> CbResult<Vec<String>> {
    let mut names = touched_names(req)?;
    let (mut decls, imports) = req.sources().declared()?;
    if decls.iter().any(unnamed) {
        if !cb.load_partial(ns, &[]).await? {
            cb.load_ns(ns).await?;
        }
        let uses = UseLines::of(req, imports);
        let here = cb.name_impls(ns, &mut decls, |d| uses.at(d.pos()));
        names.iter_mut().for_each(|n| here.get(n).into_iter().for_each(|x| n.clone_from(x)));
    }
    Ok(names)
}

/// The name each edited definition's types went by in its source: definition -> type -> name.
type TypesWritten = HashMap<String, HashMap<String, String>>;

/// A plain term edit checked and hashed ahead of its callers (see `early_cutoff`).
struct Early {
    /// The edited terms, checked.
    batch: Batch,
    types: TypesWritten,
    /// The edited names whose hash moved (or that are new).
    changed: IndexSet<String>,
}

/// The names whose definitions an edit reads directly: the ones it touches, and the names its
/// `use` lines bring in (whose current definitions decide what a short name means).
fn edit_names(req: &EditRequest) -> CbResult<Vec<String>> {
    let mut out: IndexSet<String> = touched_names(req)?.into_iter().collect();
    for i in req.imports.iter().cloned().chain(req.sources().declared()?.1) {
        out.insert(i.short);
        out.insert(i.full);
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

/// What changes did to a namespace before the callers are derived.
pub(crate) struct Arrived<'a> {
    /// The namespace before the changes.
    pub before: &'a NsMap,
    pub renamed: Renamed,
    /// The definitions they wrote, with what those call the hashes they refer to.
    pub came: Came,
    /// What some definitions don't follow (see `changes/parts.rs`).
    pub stays: Stays,
}

/// What a definition refers to by name now, for the ones an edit wrote or derived again.
type Now = HashMap<String, Uses>;

/// Why `n` can't follow the types that it names where `to` says they went: one doesn't take what
/// it is given there.
fn cannot_follow(refs: &Refs, n: &str, to: &IndexMap<String, String>, bad: &Misfit) -> String {
    let called = to.iter().find(|(_, now)| **now == bad.of).and_then(|(x, _)| refs.follows(n, x, 0));
    bad.says(called.unwrap_or(&short_hash(&bad.of)))
}

/// Types hashed again because one they mention by name moved, in dependency order.
struct Retype<'a, 'b> {
    ns: &'a NsMap,
    refs: &'a Refs<'b>,
    written: &'a TypesWritten,
    declared: &'a Declared<'a>,
    /// The types that moved and the hash each has now, the edited ones first.
    moved: IndexMap<String, String>,
    /// The types being hashed, outermost first, each with the hash by which it refers to the next.
    open: Vec<(String, String)>,
    done: HashSet<String>,
    /// Types that would refer to themselves through others, and what says so.
    rings: HashMap<String, String>,
    /// The types that no longer fit one that they name, and stay as they are.
    stuck: Vec<Reverted>,
}

impl Retype<'_, '_> {
    fn at(&self, n: &str) -> Option<&String> {
        self.moved.get(n).or_else(|| self.ns.get(n))
    }

    /// Hash `n` again if it mentions a type that moved, those types first. The error is a ring
    /// of types that refer to each other, one of them edited.
    fn visit(&mut self, cb: &mut Codebase, n: &str) -> Result<(), Vec<String>> {
        if self.done.contains(n) || cb.is_pinned(self.ns, n) {
            return Ok(());
        }
        if let Some(i) = self.open.iter().position(|(o, _)| o == n) {
            return self.cut(i);
        }
        let Some(h) = self.at(n).cloned() else { return Ok(()) };
        let d = cb.def(&h);
        let Def::Type(td) = &*d else { return Ok(()) };
        let mut m: IndexMap<String, String> = IndexMap::new();
        for x in direct_deps(&d).1 {
            let written = self.written.get(n).and_then(|w| w.get(&x)).map(String::as_str);
            let Some(w) = written.or_else(|| self.refs.follows(n, &x, 0)).filter(|w| *w != n).map(str::to_string) else { continue };
            if written.is_none()
                && let Some(why) = cb.other_sort(self.ns, self.refs, self.declared, n, (&x, Kind::Type))
            {
                self.done.insert(n.to_string());
                self.stuck.push(Reverted::data(n, &h, why));
                return Ok(());
            }
            self.open.push((n.to_string(), x.clone()));
            let ring = self.visit(cb, &w);
            self.open.pop();
            ring?;
            if let Some(to) = self.at(&w).filter(|to| **to != x) {
                m.insert(x, to.clone());
            }
        }
        self.done.insert(n.to_string());
        if let Some(why) = self.rings.remove(n) {
            self.stuck.push(Reverted::data(n, &h, why));
            return Ok(());
        }
        if m.is_empty() {
            return Ok(());
        }
        let mut nd = TypeDef::clone(td);
        nd.record = td.record.as_ref().map(|r| r.iter().map(|(f, t)| (f.clone(), sub_type(t, &m))).collect());
        nd.variants = td.variants.as_ref().map(|v| v.iter().map(|(c, ts)| (c.clone(), ts.iter().map(|t| sub_type(t, &m)).collect())).collect());
        nd.signal = td.signal.as_ref().map(|t| sub_type(t, &m));
        if let Some(bad) = misfit_in(&nd, &|h| cb.type_def(h)) {
            self.stuck.push(Reverted::data(n, &h, cannot_follow(self.refs, n, &m, &bad)));
            return Ok(());
        }
        let def = Def::Type(nd.into());
        let nh = def_hash(&def);
        cb.put_def(&nh, StoredDef::One { v: def.form(), def });
        self.moved.insert(n.to_string(), nh);
        Ok(())
    }

    /// The types from the `i`-th open one on refer to each other. If one of them was left on an
    /// older version of the next, it stays there. If not, and one is being edited, they are the
    /// error. Otherwise a change brought them together: the last of them that refers to an older
    /// version of the next stays as it is.
    fn cut(&mut self, i: usize) -> Result<(), Vec<String>> {
        let ring: Vec<(&String, &String)> = self.open[i..].iter().map(|(n, x)| (n, x)).collect();
        let left = |&(n, x): &(&String, &String)| !self.written.contains_key(n) && !self.refs.came(n) && self.refs.holds(n, x, 0).is_none();
        let next = ring.iter().cycle().skip(1).map(|(n, _)| *n);
        let older = |((_, x), next): &((&String, &String), &String)| self.at(next) != Some(*x);
        let stays = ring.iter().rev().find(|t| left(t)).copied();
        let names = || ring.iter().map(|(n, _)| n.to_string()).collect::<Vec<String>>();
        if stays.is_none() && ring.iter().any(|(n, _)| self.written.contains_key(*n)) {
            return Err(names());
        }
        let Some((n, _)) = stays.or_else(|| ring.iter().copied().zip(next).filter(older).last().map(|(t, _)| t)) else { return Ok(()) };
        self.rings.insert(n.clone(), mutual_types(&names(), std::iter::empty()).message());
        Ok(())
    }
}

/// An unedited term of this codebase.
struct Candidate<'a> {
    name: &'a String,
    hash: &'a String,
    /// What it refers to, but for its own cycle.
    info: Arc<crate::index::Info>,
    /// If a change brought it: the others of its cycle that it refers to. A later change may have
    /// written them again without it.
    members: IndexSet<String>,
}

/// What moved, as the code that must follow it knows it.
#[derive(Default)]
struct Moving {
    names: HashSet<String>,
    /// The hashes that code which says nothing else is taken to call by one of `names`.
    hashes: HashSet<String>,
    /// The cycles those names' definitions were hashed in.
    comps: HashSet<String>,
}

impl Moving {
    fn add(&mut self, refs: &Refs, name: &str, now: Option<&String>) {
        self.add_from(refs, refs.had(name), name, now);
    }

    /// `was`: the name before the edit, with what it held.
    fn add_from(&mut self, refs: &Refs, was: Option<(&str, &String)>, name: &str, now: Option<&String>) {
        for h in was.iter().map(|(_, h)| *h).chain(now) {
            self.comps.extend(comp_of(h).map(str::to_string));
        }
        self.hashes.extend(was.filter(|(was, h)| refs.stood_for(was, h)).map(|(_, h)| h.clone()));
        self.names.insert(name.to_string());
    }
}

/// The candidates written with a name that moves, or that holds another hash than the one they
/// refer to: directly or through each other (and the other members of a cycle that moves).
/// `also` are candidates that move for another reason.
fn dependents<'a>(ns: &NsMap, refs: &Refs, candidates: &[Candidate], moving: impl Iterator<Item = &'a String>, also: &IndexSet<String>) -> IndexSet<String> {
    let mut m = Moving::default();
    refs.moved(ns).for_each(|(was, h, n)| m.add_from(refs, Some((was, h)), n, ns.get(n)));
    moving.for_each(|n| m.add(refs, n, ns.get(n)));
    also.iter().for_each(|n| m.add(refs, n, ns.get(n)));
    let mut s: IndexSet<String> = also.clone();
    if m.names.is_empty() && !refs.any_came() {
        return s;
    }
    let mut grew = true;
    while grew {
        grew = false;
        for Candidate { name: n, hash, info, members } in candidates {
            if s.contains(*n) {
                continue;
            }
            let follows = |x: &String| match refs.says(n, x) {
                Some(times) => (0..times).filter_map(|i| refs.follows(n, x, i)).any(|w| m.names.contains(w) || ns.get(w).is_some_and(|now| now != x)),
                None => m.hashes.contains(x),
            };
            if info.deps.iter().chain(members).any(follows) || comp_of(hash).is_some_and(|c| m.comps.contains(c)) {
                s.insert((*n).clone());
                m.add(refs, n, Some(hash));
                grew = true;
            }
        }
    }
    s
}

/// What `n` calls the type `x` it referred to before it was derived again: the hash the type
/// has now, and the name.
fn followed(ns: &NsMap, refs: &Refs, n: &str, x: &str) -> (String, Option<String>) {
    match refs.follows(n, x, 0).and_then(|w| ns.get_key_value(w)) {
        Some((w, h)) => (h.clone(), Some(w.clone())),
        None => (x.to_string(), refs.called(n, x).into_iter().next().flatten()),
    }
}

/// The names of the definitions that code refers to.
pub(crate) fn called_in(d: &TermDef) -> IndexSet<String> {
    let mut out = IndexSet::new();
    walk_expr(&d.body, &mut |e| out.extend(if let ExprKind::BRef { name, .. } = &e.k { Some(name.clone()) } else { None }));
    out
}

/// The names of the functions that a declared table migrates its rows with.
fn migrations_of(t: &ResolvedTable) -> impl Iterator<Item = String> + '_ {
    let fns = t.from.iter().flat_map(|m| std::iter::once(&m.up).chain(&m.down));
    fns.filter_map(|f| if let ExprKind::BRef { name, .. } = &f.k { Some(name.clone()) } else { None })
}

/// The terms that use one of `tables`, directly or through each other.
fn reaching(terms: &Pending, tables: &IndexSet<&String>) -> IndexSet<String> {
    let calls: Vec<(&String, IndexSet<String>)> = terms.iter().map(|(n, p)| (n, called_in(&p.d))).collect();
    let mut out: IndexSet<String> = IndexSet::new();
    loop {
        let more = |(n, called): &&(&String, IndexSet<String>)| !out.contains(*n) && called.iter().any(|c| tables.contains(c) || out.contains(c));
        let more: Vec<String> = calls.iter().filter(more).map(|(n, _)| n.to_string()).collect();
        if more.is_empty() {
            return out;
        }
        out.extend(more);
    }
}

/// What the code of a checked definition refers to: by name, or on a hash it was left on, which
/// `left` names.
fn uses_in(d: &TermDef, ns: &NsMap, left: &mut dyn FnMut(&str) -> Option<String>) -> Uses {
    let mut out = Uses::new();
    walk_expr(&d.body, &mut |e| match &e.k {
        ExprKind::BRef { name, .. } => {
            if let Some(h) = ns.get(name) {
                out.entry(h.clone()).or_default().push(Some(name.clone()));
            }
        }
        ExprKind::Ref { h, .. } => {
            let name = left(h);
            out.entry(h.clone()).or_default().push(name);
        }
        _ => {}
    });
    out
}

/// The references of `n`, stored as `old`, that follow nothing: for each hash, what they were
/// written with, in the order the code is walked.
fn left_on(d: &TermDef, old: &str, ns: &NsMap, refs: &Refs, n: &str) -> HashMap<String, VecDeque<Option<String>>> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out: HashMap<String, VecDeque<Option<String>>> = HashMap::new();
    walk_expr(&d.body, &mut |e| {
        let Some(x) = hash_in(old, e) else { return };
        let i = seen.entry(x.clone()).or_default();
        *i += 1;
        if refs.follows(n, &x, *i - 1).is_none_or(|w| !ns.contains_key(w)) {
            let names = refs.called(n, &x);
            let name = names.get(*i - 1).or(names.first()).cloned().flatten();
            out.entry(x).or_default().push_back(name);
        }
    });
    out
}

/// Are these the same names? (One entry stands for every reference; None says nothing.)
fn same_names(a: &[Option<String>], b: &[Option<String>]) -> bool {
    let at = |v: &[Option<String>], i: usize| v.get(i).or(v.first()).cloned().flatten();
    (0..a.len().max(b.len())).all(|i| match (at(a, i), at(b, i)) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    })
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

    /// The names whose code an edit of `ns` would change, however it is written: the ones that
    /// only follow are not among them. None if it doesn't go through. `library`: the name of the
    /// library that `ns` is, if it is one. Stores nothing.
    pub async fn would_change(&mut self, ns: &NsMap, library: Option<String>, req: &EditRequest) -> Option<HashSet<String>> {
        // What waits to be stored is of something else.
        let waiting = std::mem::take(&mut self.unsent);
        self.library = library;
        let r = self.compute_edit_held(ns, req).await;
        self.library = None;
        self.unsent = waiting;
        let changes = r.ok()?.ops.into_iter().filter(|o| !matches!(o, PatchOp::Propagate { .. }));
        Some(changes.flat_map(|o| o.names().into_iter().map(str::to_string).collect::<Vec<_>>()).collect())
    }

    #[allow(clippy::too_many_arguments)]
    fn name_ctx<'a>(
        &'a self,
        ns: &'a NsMap,
        batch_terms: &'a IndexSet<String>,
        batch_types: &'a IndexMap<String, String>,
        batch_tables: &'a IndexMap<String, String>,
        declared: &'a Declared<'a>,
        imports: &'a [Import],
        lookups: &'a Lookups,
    ) -> Ctx<'a> {
        Ctx { cb: self, ns, batch_terms, batch_types, batch_tables, declared, imports, lookups }
    }

    /// The names the types or tables declared here are made with (`TypeDef::name`,
    /// `TableDef::name`), by the names they have in `ns`. One that is there already keeps its
    /// own, whatever it is called now, so writing a renamed table again leaves it its rows. A
    /// new one is made with the name it is given, unless another one here was made with that
    /// and renamed since: then it is made as `name~2`, or the next number that is free, and so
    /// is a type or table of its own.
    fn made_as(&self, ns: &NsMap, kind: Kind, decls: &[&Decl]) -> IndexMap<String, String> {
        let made = |h: &String| match self.try_def(h).as_deref() {
            Some(Def::Type(t)) if kind == Kind::Type => Some(t.name.clone()),
            Some(Def::Table(t)) if kind == Kind::Table => Some(t.name.clone()),
            _ => None,
        };
        let mut holders: HashMap<String, Vec<&String>> = HashMap::new();
        if !decls.is_empty() {
            for (n, h) in ns.iter().filter(|(n, h)| self.kind_of(h) == Some(kind) && !self.is_pinned(ns, n)) {
                if let Some(m) = made(h) {
                    holders.entry(m).or_default().push(n);
                }
            }
        }
        let mut out = IndexMap::new();
        for name in decls.iter().map(|d| d.name()) {
            let taken = |m: &String| holders.get(m).is_some_and(|ns| ns.iter().any(|n| *n != name));
            let lib = self.library.as_deref().filter(|_| kind == Kind::Table);
            let first = lib.map_or_else(|| name.to_string(), |l| library_table(l, name));
            // Two names of one table (see `TableNames`): writing one again makes it its own. So
            // does writing one that was made before its branch had the name of a library.
            let ours = |m: &String| lib.is_none_or(|l| table_library(m).is_some_and(|(of, _)| of == l));
            let own = ns.get(name).and_then(made).filter(|m| kind == Kind::Type || !taken(m) && ours(m));
            let new = || std::iter::once(first.clone()).chain((2u32..).map(|i| format!("{first}~{i}"))).find(|m| !taken(m));
            out.insert(name.to_string(), own.or_else(new).unwrap_or(first));
        }
        out
    }

    fn guard(&self, base: &NsMap, name: &str, what: &str, pos: Option<shadow_core::error::Pos>) -> CbResult<()> {
        let Some(alias) = lib_alias_of(base, name, self) else { return Ok(()) };
        let def = self.def(&base[&alias]);
        let Def::Lib(lib) = &*def else { return Ok(()) };
        // Older builds let a codebase keep a name of its own under an alias. It may leave.
        let exported = name.split_once('.').is_none_or(|(_, n)| exports(Some(&def), n, base.get(name)));
        if matches!(what, "delete" | "rename") && !exported {
            return Ok(());
        }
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

    /// `req`, which deletes the attributes too of a type that it deletes, or writes without any.
    fn attributes_gone<'r>(&self, base: &NsMap, req: &'r EditRequest) -> CbResult<Cow<'r, EditRequest>> {
        let decls = req.sources().declared()?.0;
        let without = decls.iter().filter(|d| matches!(d, Decl::Type { .. }) && !any(d)).map(Decl::name);
        let mut gone: IndexSet<String> = req.deletes.iter().filter_map(|n| self.attributes_of(base, n)).collect();
        for name in without {
            let was = req.renames.iter().find(|(_, to)| to == name).map_or(name, |(from, _)| from.as_str());
            gone.extend(self.attributes_of(base, was).filter(|n| decls.iter().all(|d| d.name() != n)));
        }
        gone.retain(|n| !req.deletes.contains(n));
        if gone.is_empty() {
            return Ok(Cow::Borrowed(req));
        }
        let mut req = req.clone();
        req.deletes.extend(gone);
        Ok(Cow::Owned(req))
    }

    /// [`Codebase::compute_edit`], but what it stores is held back until the next `flush`.
    pub(crate) async fn compute_edit_held(&mut self, base: &NsMap, req: &EditRequest) -> CbResult<Edited> {
        self.compute_edit_whole(base, req, None).await
    }

    /// Work an edit out, or what follows what changes moved (`arrived`). With `but`, what was left
    /// on an older version of something before follows the names it was written with again, all but
    /// these definitions (see [`crate::behind`]).
    pub(crate) async fn compute_edit_once(
        &mut self,
        base: &NsMap,
        req: &EditRequest,
        arrived: Option<&Arrived<'_>>,
        but: Option<&HashSet<String>>,
    ) -> CbResult<Edited> {
        let first = self.compute_edit_inner(base, req, arrived, but).await;
        let unread = self.unread.get_mut().map(std::mem::take).unwrap_or_default();
        if arrived.is_some() || first.is_ok() || unread.is_empty() || self.load_shallow(unread).await.is_err() {
            return first;
        }
        self.compute_edit_inner(base, req, arrived, but).await
    }

    /// Derive the callers of what changes moved again: `ns` already holds the names as the
    /// changes left them. Every definition here that was written with a name that moved is
    /// pointed at what the name holds now, checked and hashed exactly as an edit propagates to
    /// its dependents; one that no longer checks keeps its old hash, as a to-do. Writes are
    /// held back until the next `flush`.
    pub(crate) async fn derive_callers(&mut self, ns: &NsMap, arrived: &Arrived<'_>) -> CbResult<Edited> {
        self.compute_edit_whole(ns, &EditRequest::default(), Some(arrived)).await
    }

    async fn compute_edit_inner(&mut self, base: &NsMap, req: &EditRequest, arrived: Option<&Arrived<'_>>, but: Option<&HashSet<String>>) -> CbResult<Edited> {
        let names = edit_names(req)?;
        if !self.load_partial(base, &names).await? {
            self.load_ns(base).await?;
        }
        let req = &*self.attributes_gone(base, req)?;
        let lib_defs: Vec<String> = req.libs.iter().filter_map(|l| l.def.clone()).collect();
        if !lib_defs.is_empty() {
            self.preload(lib_defs).await?;
        }
        let mut ns: NsMap = base.clone();
        let opaque = self.opaque_types(base);
        let moved_names = self.rename_impls(base, &req.renames, &req.deletes);
        for (from, to) in &moved_names {
            self.guard(base, from, "rename", None)?;
            self.guard(base, to, "rename into", None)?;
        }
        for n in req.deletes.iter().chain(req.older_names()) {
            self.guard(base, n, "delete", None)?;
        }

        // An impl that is deleted is gone for all that is checked here: the code that used it goes
        // by the one that is left then.
        let gone: IndexMap<String, String> =
            req.deletes.iter().filter(|n| self.is_for(base, n).is_some()).filter_map(|n| Some((n.clone(), ns.shift_remove(n)?))).collect();

        // Libraries: unmount the old release and mount the new one.
        let mut ops: Vec<PatchOp> = vec![];
        let mut dropped: Vec<(String, String)> = vec![];
        // Where the edit declares each name.
        let mut declared_at: HashMap<String, Pos> = HashMap::new();
        let mut unpinned: IndexSet<String> = IndexSet::new();
        // An export the new release holds under another name: code written with the old one uses it.
        let mut renames: Vec<(String, String)> = vec![];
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
            // All names under the alias are the library's: another one would pass for its code.
            let leaves = |n: &String| req.deletes.contains(n) || moved_names.iter().any(|(from, _)| from == n);
            let own = |n: &&String| n.split_once('.').is_some_and(|(a, _)| a == ch.alias) && (after.contains_key(*n) || !leaves(n));
            if next.is_some()
                && let Some(n) = ns.keys().find(own)
            {
                return Err(err_with(
                    "exists",
                    format!("`{n}` is already a name in this codebase, so the library cannot be mounted as `{}`", ch.alias),
                    obj(&[("name", json!(n))]),
                    DiagParts::default()
                        .id("S0910")
                        .notes(vec![format!("every name that starts with `{}.` is the library's", ch.alias)])
                        .help(vec![Help::msg(format!("pick another alias with `--as`, or rename `{n}`"))]),
                ));
            }
            ns.extend(after.iter().map(|(n, h)| (n.clone(), h.clone())));
            if let Some(l) = &next {
                ns.insert(ch.alias.clone(), ch.def.clone().unwrap());
                self.check_sealed(&ns, &ch.alias, l)?;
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
                    (Some(a), Some(b)) => ops.push(PatchOp::Replace { name: n.clone(), from: a.clone(), to: b.clone() }),
                    (None, Some(b)) => ops.push(PatchOp::Add { name: n.clone(), hash: b.clone() }),
                    (Some(a), None) => {
                        ops.push(PatchOp::Delete { name: n.clone(), hash: a.clone() });
                        match after.iter().find(|(_, h)| *h == a) {
                            Some((to, _)) => renames.push((n.clone(), to.clone())),
                            None => dropped.push((n.clone(), a.clone())),
                        }
                    }
                    (None, None) => {}
                }
            }
            if next.is_none() {
                unpinned.insert(ch.alias.clone());
            }
        }
        // The names of a library that this edit pins are taken from here on.
        if !req.libs.is_empty() {
            for (_, to) in &moved_names {
                self.guard(&ns, to, "rename into", None)?;
            }
        }
        renames.extend(moved_names.iter().cloned());
        let deriving = arrived.is_some();
        if let Some(a) = arrived {
            // Which names were a library's or an impl's before the change, too.
            let moved = |n: &String, h: &String| !n.contains('.') || ns.get(n) != Some(h);
            let unknown: Vec<&String> = a.before.iter().filter(|(n, h)| self.kind_of(h).is_none() && moved(n, h)).map(|(_, h)| h).collect();
            self.load_shallow(unknown).await?;
        }
        let own_before = self.own_impls(arrived.map_or(base, |a| a.before));
        let mut refs = match arrived {
            Some(a) => Refs::new(Naming::new(self, a.before), a.renamed.clone(), a.came.clone()),
            None => Refs::new(Naming::new(self, base), renamed(&renames).into(), Came::default()),
        };
        refs.stays = arrived.map(|a| a.stays.clone()).unwrap_or_default();
        if let Some(but) = but {
            refs = refs.catch_up(but.clone(), &req.deletes);
        }
        for (name, was) in req.settles.iter().flat_map(|(name, older)| older.iter().map(move |was| (name, was))) {
            if let Some(hash) = ns.shift_remove(was) {
                refs.goes_by(was, name);
                ops.push(PatchOp::Delete { name: was.clone(), hash });
            }
        }
        // Why what was left on an older version of something still doesn't fit the one of now.
        let mut stays: IndexMap<String, Why> = IndexMap::new();
        // What goes by another impl from now on.
        let mut by_impl: IndexSet<String> = IndexSet::new();
        let mut now = Now::new();
        let mut unchanged: Vec<String> = vec![];
        let mut todos: Vec<Todo> = vec![];
        let mut waits: HashMap<String, Vec<String>> = HashMap::new();
        let mut holes: Vec<Hole> = vec![];
        let mut warnings: Vec<Value> = vec![];
        let mut findings: Vec<(String, Finding)> = vec![];
        let mut impls = HashMap::new();

        for (from, to) in &moved_names {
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
                self.load_shallow([&h]).await?;
                if let Def::Table(t) = &*self.def(&h)
                    && let Some(now) = TableNames::new(self, &ns).of(&t.name).first()
                {
                    return Err(err_with(
                        "exists",
                        format!("cannot name {} '{to}': it is the table `{now}`, and a table has one name", short_hash(&h)),
                        obj(&[("name", json!(now))]),
                        DiagParts::default().help(vec![Help::msg(format!("to call the table something else: `shadow rename {now} {to}`"))]),
                    ));
                }
                self.check_renamed(&h, to)?;
                ns.insert(to.clone(), h.clone());
                ops.push(PatchOp::Add { name: to.clone(), hash: h });
                continue;
            }
            let Some(h) = ns.get(from).cloned() else { return Err(err("missing", format!("cannot rename '{from}': no such name"))) };
            if ns.contains_key(to) {
                return Err(err("exists", format!("cannot rename to '{to}': name already in use")));
            }
            self.check_renamed(&h, to)?;
            ns.shift_remove(from);
            ns.insert(to.clone(), h.clone());
            self.rename_friend(&mut ns, from, to);
            ops.push(PatchOp::Rename { from: from.clone(), to: to.clone(), hash: h });
        }

        let source = req.source.as_deref().unwrap_or("");
        if !source.is_empty() || !req.libs.is_empty() || deriving || !gone.is_empty() || but.is_some() {
            let ParsedFile { mut decls, imports, divided, .. } = req.sources().but_docs()?;
            let uses = UseLines::of(req, imports);
            let attributes: Vec<Decl> = decls.iter_mut().filter_map(|d| split(d).transpose()).collect::<Result<_, _>>()?;
            decls.extend(attributes);
            impls = self.name_impls(&ns, &mut decls, |d| uses.at(d.pos()));
            for d in &decls {
                if !moved_names.iter().any(|(_, to)| to == d.name()) {
                    self.check_impl_is_free(&ns, &refs, d, uses.at(d.pos()))?;
                }
                let guarded = [base, &ns].into_iter().try_for_each(|names| self.guard(names, d.name(), "edit", Some(d.pos())));
                guarded.map_err(|e| match d {
                    // It is this codebase's own, but goes by the trait's name as it is written.
                    Decl::Impl { named: false, trait_, .. } if let Some((lib, short)) = trait_.rsplit_once('.') => {
                        let help = Help::msg(format!("import the trait, and the impl is yours: `use {lib}.{{{short}}}`, then `impl {short}<...>`"));
                        Box::new(ShadowError { help: vec![help], ..*e })
                    }
                    _ => e,
                })?;
            }
            check_imports(self, &ns, &decls, &uses)?;
            declared_at.extend(decls.iter().map(|d| (d.name().to_string(), d.pos())));
            let lookups = Lookups::default();
            let mut written = TypesWritten::new();
            let mut seen: HashSet<&str> = HashSet::new();
            for d in &decls {
                if seen.contains(d.name()) {
                    let first = decls.iter().find(|x| x.name() == d.name()).unwrap();
                    let (defined, keep) = if uses.file(first.pos()) == uses.file(d.pos()) {
                        ("twice in this patch", "keep one of the two; to replace a stored definition, send only the new version")
                    } else {
                        ("in two files", "keep one of the two")
                    };
                    return Err(Box::new(ShadowError::new(
                        "resolve",
                        format!("`{}` is defined {defined}", d.name()),
                        Some(d.pos()),
                        Map::new(),
                        DiagParts::default()
                            .id("S0205")
                            .label("second definition")
                            .labels(vec![ELabel { span: Span::start(first.pos()), message: "first defined here".into() }])
                            .help(vec![Help::msg(keep)]),
                    )));
                }
                seen.insert(d.name());
            }
            let type_decls: Vec<&Decl> = decls.iter().filter(|d| matches!(d, Decl::Type { .. } | Decl::Trait { .. })).collect();
            let term_decls: Vec<&Decl> = decls.iter().filter(|d| matches!(d, Decl::Fn { .. } | Decl::Test { .. } | Decl::Impl { .. })).collect();
            let table_decls: Vec<&Decl> = decls.iter().filter(|d| matches!(d, Decl::Table { .. })).collect();

            // 1. Types, in dependency order.
            let mut made_types = self.made_as(&ns, Kind::Type, &type_decls);
            let made_tables = self.made_as(&ns, Kind::Table, &table_decls);
            let sealed = if type_decls.is_empty() { HashMap::new() } else { self.sealed_types(&ns) };
            // Who may look inside the opaque types declared here.
            let mut friends: IndexMap<String, Vec<String>> = IndexMap::new();
            let opaque_before = self.opaque_types(&ns);
            let mut batch_types: IndexMap<String, String> = IndexMap::new();
            let none_terms: IndexSet<String> = IndexSet::new();
            let declared = declared(&decls);
            for d in topo_types(&type_decls, &uses)? {
                let mut td = match d {
                    Decl::Type { name, asset: Some(path), pos, .. } => self.asset_decl(name, path, *pos, req.assets_at(*pos)).await?,
                    _ => resolve_type_decl(d, &self.name_ctx(&ns, &none_terms, &batch_types, &made_tables, &declared, uses.at(d.pos()), &lookups))?,
                };
                td.name = made_types[d.name()].clone();
                if !req.lists_in_types
                    && let Some(list) = td.opaque.as_mut().map(std::mem::take)
                {
                    friends.insert(d.name().to_string(), list);
                    // One stored with a list of its own stays the type it is.
                    if let Some(Def::Type(old)) = ns.get(d.name()).and_then(|h| self.try_def(h)).as_deref()
                        && old.opaque.is_some()
                        && **old == (TypeDef { opaque: old.opaque.clone(), ..td.clone() })
                    {
                        td.opaque = old.opaque.clone();
                    }
                }
                written.insert(d.name().to_string(), lookups.types());
                // An asset or a signal is a value, named like one: the type-name lint is not for it.
                if !td.trait_ && td.asset.is_none() && td.signal.is_none() {
                    let ctors: Vec<String> = td.variants.iter().flatten().map(|(c, _)| c.clone()).collect();
                    for f in lint_type(d.name(), &ctors, Some(d.pos()), req.source.as_deref()) {
                        findings.push((d.name().to_string(), f));
                    }
                }
                let mut def = Def::Type(td.into());
                let mut h = def_hash(&def);
                // A library's type of the same name and shape is the library's: this is another.
                for i in 2u32.. {
                    let Def::Type(td) = &mut def else { break };
                    if td.opaque.is_none() || !sealed.contains_key(&h) {
                        break;
                    }
                    let name = format!("{}~{i}", d.name());
                    if made_types.values().all(|m| *m != name) && !opaque_before.contains_key(&name) {
                        Arc::make_mut(td).name = name.clone();
                        made_types.insert(d.name().to_string(), name);
                        h = def_hash(&def);
                    }
                }
                self.put_def(&h, StoredDef::One { v: def.form(), def });
                batch_types.insert(d.name().to_string(), h);
            }
            // What isn't loaded is taken to fit, or to be new, so all types are.
            self.load_shallow(ns.values().filter(|h| self.is_type_hash(h)).cloned().collect::<Vec<_>>()).await?;
            // Text of a version that is saved can have what an older build let through.
            for d in type_decls.iter().filter(|_| !req.saved_before) {
                let was = refs.before().ns.get(d.name()).and_then(|h| self.try_def(h));
                let was = was.as_deref().and_then(|d| if let Def::Type(t) = d { Some(&**t) } else { None });
                let any = Lookups::default();
                check_constructors(d, was, &self.name_ctx(&ns, &none_terms, &batch_types, &made_tables, &declared, uses.at(d.pos()), &any))?;
            }
            // What the edit takes away follows nothing any more.
            let leaves = |n: &String| req.deletes.contains(n);
            // 2. Types that mention a type whose name holds another one now are hashed again too, where
            // they fit it.
            let follows = |n: &String| !batch_types.contains_key(n) && !leaves(n) && !self.is_pinned(&ns, n);
            let mut own_types: Vec<String> = ns.iter().filter(|(n, h)| self.is_type_hash(h) && follows(n)).map(|(n, _)| n.clone()).collect();
            // However this came about: which one stays, of some that refer to each other, goes by that.
            own_types.sort_by(|a, b| utf16_cmp(a, b));
            let (open, rings) = Default::default();
            let mut retype = Retype {
                ns: &ns,
                refs: &refs,
                written: &written,
                declared: &declared,
                moved: batch_types.clone(),
                open,
                done: HashSet::new(),
                rings,
                stuck: vec![],
            };
            for n in batch_types.keys().chain(&own_types) {
                retype.visit(self, n).map_err(|names| {
                    let written = type_decls.iter().copied().filter(|d| names.iter().any(|n| n == d.name()));
                    mutual_types(&names, written)
                })?;
            }
            let (moved_types, stuck_types) = (retype.moved, retype.stuck);
            let types_moved = moved_types.iter().any(|(n, h)| ns.get(n).is_some_and(|old| old != h));
            // What each definition derived again was before.
            let mut old_hash: HashMap<String, String> =
                moved_types.keys().filter(|n| !batch_types.contains_key(*n)).map(|n| (n.clone(), ns[n].clone())).collect();
            for (n, h) in &moved_types {
                let goes_on = refs.goes_on(n, &|w| ns.contains_key(w) || declared.contains_key(w));
                record(&mut ns, &mut ops, &mut unchanged, n, h, batch_types.contains_key(n) || goes_on);
            }
            for (n, h) in &mut batch_types {
                *h = ns[n].clone();
            }
            for (n, list) in friends {
                ns.set_friends(&made_types[&n], list);
            }

            // 2b. Tables: declared in this patch, or stored tables whose key or row type moved.
            let mut batch_tables: IndexMap<String, Option<TableDef>> = IndexMap::new();
            // Tables that stay on their old types: what holds their rows doesn't fit the new ones, or
            // could not be stored.
            let mut stuck_tables: Vec<Reverted> = vec![];
            for d in &table_decls {
                batch_tables.insert(d.name().to_string(), None);
            }
            for (n, h) in &ns {
                if self.kind_of(h) != Some(Kind::Table) || batch_tables.contains_key(n) || leaves(n) || self.is_pinned(&ns, n) {
                    continue;
                }
                let d = self.def(h);
                let Def::Table(t) = &*d else { continue };
                let mut types = IndexSet::new();
                named_in(&t.key, &mut types);
                named_in(&t.row, &mut types);
                if let Some(why) = types.iter().find_map(|x| self.other_sort(&ns, &refs, &declared, n, (x, Kind::Type))) {
                    stuck_tables.push(Reverted::data(n, h, why));
                    continue;
                }
                let m = self.moved_from(&ns, &refs, n, &types);
                if m.is_empty() {
                    continue;
                }
                let mut nt = TableDef::clone(t);
                nt.key = sub_type(&t.key, &m);
                nt.row = sub_type(&t.row, &m);
                let bad = [&nt.key, &nt.row].into_iter().find_map(|t| misfit(t, &|h| self.type_def(h)));
                let why = match bad {
                    Some(bad) => Some(cannot_follow(&refs, n, &m, &bad)),
                    None => self.unkept_row(&nt.row).await?,
                };
                match why {
                    Some(why) => stuck_tables.push(Reverted::data(n, h, why)),
                    None => _ = batch_tables.insert(n.clone(), Some(nt)),
                }
            }

            // 3. Dependents: unedited terms written with a name that moves, or that holds another
            // hash already (a type, or something a change or a library upgrade moved).
            let edited: IndexSet<String> = term_decls.iter().map(|d| d.name().to_string()).collect();
            self.describe(&ns);
            let env_base = EnvBase::new(self, &ns);
            let in_batch = |n: &String| edited.contains(n) || batch_tables.contains_key(n) || stuck_tables.iter().any(|t| t.name == *n);
            let own = ns.iter().filter(|(n, _)| !in_batch(n) && !leaves(n) && !self.is_pinned(&ns, n));
            let candidates: Vec<Candidate> = own
                .filter_map(|(name, hash)| {
                    let members = if refs.came(name) { self.members_used(hash) } else { IndexSet::new() };
                    Some(Candidate { name, hash, info: self.info_of_code(hash)?, members })
                })
                .collect();
            // What was left on an older version of something, and has the names of what is there now.
            let comes = |n: &str| declared.contains_key(n);
            let names = candidates.iter().map(|c| c.name);
            let mut goes_on: IndexSet<String> = names.filter(|n| refs.catches_up(n) && self.on_older(&ns, &refs, n, &comes)).cloned().collect();
            // Code on another impl of a type than the type has now: it moves too (see impls.rs).
            let other_impls = {
                let mut own = self.own_impls(&ns);
                for (n, now) in self.outdated_impls(&ns, &refs, &goes_on, env_base.impls()) {
                    match now {
                        Ok((key, of)) => _ = own.insert(key, OwnImpl { hash: None, of }),
                        Err(other) => {
                            goes_on.shift_remove(&n);
                            refs.hold_back(&n);
                            stays.insert(n, Why::new(format!("`{other}` is the impl for the type of now"), vec![]));
                        }
                    }
                }
                let lookups = Lookups::default();
                for d in term_decls.iter().filter(|d| matches!(d, Decl::Impl { named: false, .. })) {
                    let ctx = self.name_ctx(&ns, &edited, &batch_types, &made_tables, &declared, uses.at(d.pos()), &lookups);
                    let Some((k, of)) = impl_for(d, &ctx).and_then(|(t, of)| Some((key_for(&t, &of)?, of))) else { continue };
                    // It changes the one here, or takes the place of a library's.
                    let here = |h: &String| ns.iter().any(|(n, x)| x == h && !self.is_pinned(&ns, n));
                    let hash = own.get(&k).and_then(|i| i.hash.clone()).filter(here);
                    own.insert(k, OwnImpl { hash, of });
                }
                let terms: Vec<_> = candidates.iter().map(|c| (c.name, c.hash)).collect();
                let mut moved = self.on_other_impls(&terms, &own_before, &own, &|n| refs.came(n)).await?;
                moved.extend(self.on_gone_impls(&ns, &terms, &refs).await?);
                moved
            };
            let also: IndexSet<String> = goes_on.iter().chain(&other_impls).cloned().collect();
            by_impl = other_impls;
            // Early cutoff: in a plain edit of terms, the edited terms are checked and hashed
            // first, and only those whose hash moved send their callers through again.
            let mut early: Option<Early> = None;
            let quiet = !types_moved && batch_tables.is_empty() && stuck_tables.is_empty() && also.is_empty() && edited.iter().any(|n| ns.contains_key(n));
            if quiet && dependents(&ns, &refs, &candidates, std::iter::empty(), &also).is_empty() {
                early = self.early_cutoff(&term_decls, &edited, &ns, &refs, &batch_types, &declared, &uses, &lookups, &env_base, req).await?;
            }
            let reached = |early: &Option<Early>| {
                let edited = edited.iter().filter(|n| early.as_ref().is_none_or(|e| e.changed.contains(*n)));
                // Nothing calls what is new, unless it takes the place of an older name.
                let called = |n: &&String| ns.contains_key(*n) || refs.was(n) != *n;
                dependents(&ns, &refs, &candidates, batch_tables.keys().chain(edited).filter(called), &also)
            };
            let mut s = reached(&early);
            // A checked edited term that refers to a caller about to move (mutual recursion across
            // the file's edge, or an impl the elaborated code picked) needs that caller in the
            // batch: back to treating every edited term as moved.
            if let Some(e) = &early {
                let mut hit = false;
                for p in e.batch.pending.values() {
                    walk_expr(&p.d.body, &mut |x| {
                        if let ExprKind::BRef { name, .. } = &x.k
                            && s.contains(name)
                        {
                            hit = true;
                        }
                    });
                }
                if hit {
                    early = None;
                    s = reached(&early);
                }
            }

            // Tables whose rules call something that moves.
            for n in &s {
                if let Some(Def::Table(t)) = self.try_def(&ns[n]).as_deref() {
                    batch_tables.insert(n.clone(), Some(TableDef::clone(t)));
                }
            }
            s.retain(|n| !batch_tables.contains_key(n));

            // 4. One pending batch: edited terms (from text) plus dependents (converted back to by-name refs).
            self.load_shallow(s.iter().map(|n| ns[n].clone()).collect::<Vec<_>>()).await?;
            self.load_impls_used(s.iter().chain(batch_tables.keys()).filter_map(|n| ns.get(n)).collect()).await?;
            // What can't follow a name that it was written with, whatever that holds now says.
            let mut apart: HashMap<String, String> = HashMap::new();
            for n in s.iter().chain(batch_tables.iter().filter(|(_, t)| t.is_some()).map(|(n, _)| n)) {
                apart.extend(self.apart(&ns, &refs, &declared, n, &ns[n]).map(|why| (n.clone(), why)));
            }
            let batch_names: IndexSet<String> = edited.iter().chain(s.iter()).chain(batch_tables.keys()).cloned().collect();
            let checked = early.is_some();
            let mut batch = Batch::default();
            if let Some(e) = early {
                batch = e.batch;
                written.extend(e.types);
            }
            batch.reverted.extend(stuck_types);
            batch.reverted.extend(stuck_tables);
            let pending = &mut batch.pending;
            let mut resolved_tables: IndexMap<String, ResolvedTable> = IndexMap::new();
            {
                let ctx = |d: &Decl| self.name_ctx(&ns, &batch_names, &batch_types, &made_tables, &declared, uses.at(d.pos()), &lookups);
                // Resolve every definition before reporting, so one typo does not hide the next.
                let mut unresolved: Vec<Box<ShadowError>> = vec![];
                for d in term_decls.iter().filter(|_| !checked) {
                    let r = resolve_term_decl(d, &ctx(d));
                    written.insert(d.name().to_string(), lookups.types());
                    match r {
                        Ok((td, test)) => {
                            pending.insert(d.name().to_string(), Pend::new(td, test));
                        }
                        Err(mut e) => {
                            e.detail.entry("def").or_insert(json!(d.name()));
                            if e.id.as_deref() == Some("S0201") && decls.iter().any(|t| matches!(t, Decl::Type { name, .. } if impl_name(name) == d.name())) {
                                e.help.push(Help::msg(
                                    "before a field stands `#[was(\"oldName\")]`, or what a library made for it, such as `#[form.label(\"In stock\")]`",
                                ));
                            }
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
                        format!("{} failed to resolve; nothing was saved\n{}", counted(errors.len(), "definition"), lines.join("\n")),
                        obj(&[("errors", Value::Array(errors))]),
                        DiagParts::default(),
                    ));
                }
                // Tables declared here: their types now, their hashes once their migrations are hashed.
                for d in &table_decls {
                    let r = resolve_table_decl(d, &ctx(d));
                    written.insert(d.name().to_string(), lookups.types());
                    match r {
                        Ok(t) => {
                            resolved_tables.insert(d.name().to_string(), ResolvedTable { name: made_tables[d.name()].clone(), ..t });
                        }
                        Err(mut e) => {
                            e.detail.entry("def").or_insert(json!(d.name()));
                            return Err(e);
                        }
                    }
                }
            }
            old_hash.extend(s.iter().chain(batch_tables.keys()).filter_map(|n| Some((n.clone(), ns.get(n)?.clone()))));
            for n in &s {
                let h = &old_hash[n];
                let dd = self.def(h);
                let test = matches!(*dd, Def::Test(_));
                pending.insert(n.clone(), Pend::new(self.derived(&ns, &refs, n, h, dd.as_term().unwrap(), &comes), test));
            }
            // The rules of a table, under its name.
            for (n, t) in &batch_tables {
                let rules = match t {
                    None => resolved_tables[n].rules.clone(),
                    Some(_) => {
                        let h = &old_hash[n];
                        let named = |made: &str| match made_tables.iter().find(|(_, m)| *m == made) {
                            Some((n, _)) => Some(n.clone()),
                            None => env_base.tables().of(made).first().filter(|n| ns.contains_key(*n)).cloned(),
                        };
                        self.code(h).map(|rules| tables_by_name(self.derived(&ns, &refs, n, h, &rules, &comes), &named))
                    }
                };
                if let Some(rules) = rules {
                    pending.insert(n.clone(), Pend::new(rules, false));
                }
            }

            // Each trait has one impl for a type that code goes by.
            let to_check: Vec<Arc<TermDef>> = pending.values().map(|p| p.d.clone()).collect();
            self.load_callees(&ns, to_check.iter().map(|d| &**d)).await?;
            let shadowed = {
                let chosen = chosen_impls(self, &ns, env_base.impls().iter().map(|(n, h)| (n, h)), pending);
                self.one_each(&ns, &chosen)?;
                let news = |n: &str| edited.contains(n) || !base.contains_key(n);
                self.shadowed(&ns, &chosen, &news, &|n| pending.get(n)?.d.spans.as_ref().map(|s| s.name))
            };

            for (n, t) in &batch_tables {
                let (made, key, row) = match t {
                    Some(t) => (&t.name, &t.key, &t.row),
                    None => {
                        let r = &resolved_tables[n];
                        (&r.name, &r.key, &r.row)
                    }
                };
                batch.tables.insert(n.clone(), PendTable { ty: table_value_type(key, row, made), made: made.clone() });
            }

            // 5. Check. Edited definitions must check or the patch is rejected; a dependent that
            // doesn't stays on its old hash, which its name still holds.
            let older = self.load_followed(&ns, &refs, to_check).await?;
            self.load_reached_by(&ns, &batch.pending, &batch.tables, &env_base, &older.iter().collect::<Vec<_>>()).await?;
            let has_code = |n: &str| edited.contains(n) || resolved_tables.get(n).is_some_and(|t| t.rules.is_some());
            let own_code = decls.iter().map(|d| d.name()).filter(|n| has_code(n)).map(str::to_string).collect();
            let around = Around::new(self, &ns, &refs, &env_base, &own_code, &apart, req);
            if !checked {
                batch.check_edited(&around);
            }
            if !batch.hopeless() {
                batch.check_dependents(&around);
            }
            let errors = batch.errors(&around);
            batch.found(&around, &mut holes, &mut findings);
            findings.extend(shadowed);
            // `unused_import`: a `use` line no name in the file went through.
            let used = lookups.imports();
            for i in uses.all.iter().filter(|i| !used.contains(&i.pos) && !req.imports.contains(i)) {
                let span = shadow_core::error::Span::new(i.pos, shadow_core::error::Pos::new(i.pos.line, i.pos.col + i.full.len() as u32));
                let f = Finding::make("unused_import", format!("`{}` is imported but never used", i.short), Some(span), "never used")
                    .with_help(Help::msg("remove it from the `use` line"));
                findings.push((i.short.clone(), f));
            }
            for (name, at) in divided {
                let (slashes, help) = shadow_lang::foreign::divide(at);
                let message = "`//` starts a comment, so nothing is divided here".to_string();
                findings.push((name, Finding::make("division_as_comment", message, Some(slashes), "from here on the line is not code").with_help(help)));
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
                    format!("{}; nothing was saved\n{}", counted(report.denied.len(), "lint error"), lines.join("\n")),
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
                    format!("{} failed to check; nothing was saved\n{}", counted(errors.len(), "definition"), lines.join("\n")),
                    obj(&[("errors", Value::Array(errors))]),
                    DiagParts::default(),
                ));
            }
            let Batch { pending, reverted, tables: table_types, .. } = batch;
            batch_tables.retain(|n, _| table_types.contains_key(n));
            let tables = reverted.iter().filter(|r| !s.contains(&r.name));
            for r in tables.chain(s.iter().filter_map(|n| reverted.iter().find(|r| r.name == *n))) {
                if goes_on.contains(&r.name) || refs.catches_up(&r.name) && self.on_older(&ns, &refs, &r.name, &|_| false) {
                    stays.insert(r.name.clone(), Why::new(r.error.clone(), r.waits.clone()));
                } else {
                    waits.extend((!r.waits.is_empty()).then(|| (r.name.clone(), r.waits.clone())));
                    todos.push(Todo { name: r.name.clone(), hash: r.hash.clone(), error: r.error.clone() });
                }
            }
            if !type_decls.is_empty() {
                self.check_shut_out(&ns, &pending, &table_types, &env_base, &opaque_before, &type_decls).await?;
            }

            // 6. Hash everything and record the changes. Code that uses a table in this batch is
            // hashed after it, and the table after its migration functions and what its rules call.
            let (rules, pending): (Pending, Pending) = pending.into_iter().partition(|(n, _)| table_types.contains_key(n));
            let mut hashes: IndexMap<String, String> = IndexMap::new();
            let mut left_terms = pending.clone();
            let mut left_tables: IndexSet<&String> = batch_tables.keys().collect();
            loop {
                let waiting = reaching(&left_terms, &left_tables);
                let ready: Pending;
                (left_terms, ready) = left_terms.into_iter().partition(|(n, _)| waiting.contains(n));
                hashes.extend(self.hash_terms(&ready, &hashes, &ns)?);
                if left_tables.is_empty() {
                    break;
                }
                let needs =
                    |n: &String| resolved_tables.get(n).into_iter().flat_map(migrations_of).chain(rules.get(n).into_iter().flat_map(|p| called_in(&p.d)));
                let (next, later): (IndexSet<&String>, IndexSet<&String>) = left_tables.iter().partition(|n| !needs(n).any(|f| left_terms.contains_key(&f)));
                if next.is_empty() {
                    let n = left_tables[0];
                    return Err(
                        match resolved_tables.get(n).and_then(|t| Some((migrations_of(t).find(|f| left_terms.contains_key(f))?, t.from.first()?.pos))) {
                            Some((f, pos)) => {
                                let uses = "uses a table changed in this patch; migrations convert rows and never read tables";
                                check_err(n, format!("migration function `{f}` {uses}"), Some(pos))
                            }
                            None => {
                                let f = needs(n).find(|f| left_terms.contains_key(f)).unwrap_or_default();
                                let mut e = check_err(n, format!("one of its rules calls `{f}`, which uses a table that has to be saved after this one"), None);
                                e.help.push(Help::msg("name that table above this one, and not in a function: `#[db.references(.customer, customers)]`"));
                                e
                            }
                        },
                    );
                }
                for n in next {
                    let mut td = match &batch_tables[n] {
                        Some(t) => t.clone(),
                        None => self.table_from(&resolved_tables[n], &|name| hashes.get(name).or_else(|| ns.get(name)).cloned()).await?,
                    };
                    if let Some(p) = rules.get(n) {
                        td.rules = self.stored_rules(&p.d, &ns, &hashes, &table_types);
                    }
                    let def = Def::Table(td.into());
                    let h = def_hash(&def);
                    self.put_def(&h, StoredDef::One { v: def.form(), def });
                    hashes.insert(n.clone(), h);
                }
                left_tables = later;
            }
            // What goes on with something else than it was written for says so.
            let again = batch_tables.iter().filter(|(_, t)| t.is_some()).map(|(n, _)| n).chain(&s);
            let go_on: HashSet<String> = again.filter(|n| refs.goes_on(n, &|w| ns.contains_key(w) || declared.contains_key(w))).cloned().collect();
            for (n, t) in &batch_tables {
                let h = hashes[n].clone();
                record(&mut ns, &mut ops, &mut unchanged, n, &h, t.is_none() || go_on.contains(n));
            }
            for d in &term_decls {
                let h = hashes[d.name()].clone();
                record(&mut ns, &mut ops, &mut unchanged, d.name(), &h, true);
            }
            for n in &s {
                if let Some(h) = hashes.get(n).cloned() {
                    record(&mut ns, &mut ops, &mut unchanged, n, &h, go_on.contains(n));
                }
            }

            // 7. What each of them refers to by name, now that every name holds its hash.
            for n in batch_types.keys().chain(resolved_tables.keys()).chain(&edited) {
                let names = written.get(n).into_iter().flat_map(|w| w.values());
                let mut uses = self.type_uses(&ns[n], names.filter_map(|w| Some((ns.get(w)?.clone(), Some(w.clone())))));
                if let Some(p) = pending.get(n) {
                    uses.extend(uses_in(&p.d, &ns, &mut |_| None));
                }
                for f in resolved_tables.get(n).into_iter().flat_map(migrations_of) {
                    if let Some(h) = ns.get(&f) {
                        uses.insert(h.clone(), vec![Some(f)]);
                    }
                }
                if let Some(p) = rules.get(n) {
                    uses.extend(self.uses_in_rules(&p.d, &ns, &mut |_| None));
                }
                now.insert(n.clone(), uses);
            }
            // One that goes by another impl refers to it by another name, even if it is the same code.
            let moved = |n: &String, old: &String| ns.get(n) != Some(old) || by_impl.contains(n) && hashes.contains_key(n);
            for (n, old) in old_hash.iter().filter(|(n, old)| moved(n, old) && !now.contains_key(*n)).collect::<Vec<_>>() {
                let info = self.info(old).ok_or_else(|| err("internal", format!("internal: {} is not loaded", short_hash(old))))?;
                let (types, terms): (Vec<&String>, Vec<&String>) = info.deps.iter().partition(|x| self.is_type_hash(x));
                let mut uses = self.type_uses(&ns[n], types.iter().map(|x| followed(&ns, &refs, n, x)));
                let has = self.info(&ns[n]).map(|i| i.deps.clone()).unwrap_or_default();
                // The older version of a type, too, that something it calls still gives it.
                for x in types.into_iter().filter(|x| has.contains(x)) {
                    uses.entry(x.clone()).or_insert_with(|| refs.called(n, x));
                }
                match pending.get(n) {
                    Some(p) => {
                        let d = self.def(old);
                        let mut left = d.as_term().map(|d| left_on(d, old, &ns, &refs, n)).unwrap_or_default();
                        uses.extend(uses_in(&p.d, &ns, &mut |h| left.get_mut(h).and_then(VecDeque::pop_front).flatten()));
                    }
                    // A type or a table. The old shapes of a table and the functions of its migrations
                    // stay as they are.
                    None => {
                        let by_rules = self.called_by_rules(old);
                        for x in terms.into_iter().filter(|x| !by_rules.contains(*x) && has.contains(x)) {
                            uses.entry(x.clone()).or_insert_with(|| refs.called(n, x));
                        }
                        if let Some((p, was)) = rules.get(n).zip(self.code(old)) {
                            let mut left = left_on(&was, old, &ns, &refs, n);
                            uses.extend(self.uses_in_rules(&p.d, &ns, &mut |h| left.get_mut(h).and_then(VecDeque::pop_front).flatten()));
                        }
                    }
                }
                now.insert(n.clone(), uses);
            }
            // The same code by other names is a change too: later edits follow the new ones.
            unchanged.retain(|n| {
                let h = &ns[n];
                let same = now[n].iter().all(|(x, names)| same_names(&refs.called(n, x), names));
                if !same {
                    ops.push(PatchOp::Replace { name: n.clone(), from: h.clone(), to: h.clone() });
                }
                same
            });
        }

        let deleted: IndexMap<String, String> = req.deletes.iter().filter_map(|n| Some((n.clone(), ns.get(n).or_else(|| gone.get(n))?.clone()))).collect();
        for name in &req.deletes {
            let Some(h) = ns.shift_remove(name).or_else(|| gone.get(name).cloned()) else {
                return Err(err("missing", format!("cannot delete '{name}': no such name")));
            };
            ops.push(PatchOp::Delete { name: name.clone(), hash: h });
        }
        // What was written for something that is gone goes by what has its name from now on, if that is
        // the same code.
        if !deriving {
            refs.give(&ns);
            for n in refs.before().ns.written().keys().map(|was| refs.now(was)).filter(|n| !declared_at.contains_key(*n)) {
                let Some(h) = ns.get(n).filter(|h| refs.kept(n).is_some_and(|kept| kept.keys().any(|x| self.uses(h, x) && refs.has_again(n, x)))) else {
                    continue;
                };
                if !ops.iter().any(|o| matches!(o, PatchOp::Replace { name, .. } if name == n)) {
                    ops.retain(|o| !matches!(o, PatchOp::Propagate { name, .. } if name == n));
                    ops.push(PatchOp::Replace { name: n.to_string(), from: refs.held(n).unwrap_or(h).clone(), to: h.clone() });
                }
            }
        }
        let calls = |n: &str, x: &str| -> Vec<Option<String>> {
            match now.get(n) {
                Some(uses) => uses.get(x).cloned().unwrap_or_else(|| vec![None]),
                None => refs.called(n, x),
            }
        };
        if !deleted.is_empty() {
            // The other members of their cycles, to know which of them each refers to.
            self.load_members(&ns, &deleted.values().map(String::as_str).collect()).await?;
            let live: HashSet<&String> = ns.values().collect();
            // Whatever uses an impl for an earlier version of its type was left behind with it.
            let old = |n: &String, h: &String| gone.contains_key(n) && self.term(h).is_some_and(|d| self.outdated(&ns, &refs, n, &d).is_some());
            let deleted: IndexMap<&String, &String> = deleted.iter().filter(|(n, h)| !old(n, h)).collect();
            let mut users: Vec<(String, String)> = vec![];
            let mut why: Option<String> = None;
            for (n, h) in &ns {
                if self.is_pinned(&ns, n) {
                    continue;
                }
                let info = self.info(h).ok_or_else(|| err("internal", format!("internal: {} is not loaded", short_hash(h))))?;
                let by_rules = self.called_by_rules(h);
                for x in info.deps.iter().cloned().chain(self.members_used(h)).chain(self.named_by_rules(h, deleted.values().copied())) {
                    let names: Vec<&String> = deleted.iter().filter(|(_, d)| ***d == x).map(|(n, _)| *n).collect();
                    if names.is_empty() {
                        continue;
                    }
                    // A table names the functions of its migrations by hash: any name will do.
                    let by_hash = info.kind == Kind::Table && !self.is_type_hash(&x) && !by_rules.contains(&x);
                    let gone = |w: &&Option<String>| w.as_ref().filter(|_| !by_hash).map_or(!live.contains(&x), |w| names.contains(&w));
                    let Some(called) = calls(n, &x).iter().find(gone).cloned() else { continue };
                    let name = called.as_ref().filter(|w| names.contains(w)).unwrap_or(names[0]);
                    users.push((n.clone(), name.to_string()));
                    // It was checked without the impl.
                    if let Some(t) = todos.iter().find(|t| why.is_none() && t.name == *n && self.kind_of(&x) == Some(Kind::Impl)) {
                        why = Some(format!("`{n}` doesn't check without `{name}`: {}", t.error));
                    }
                }
            }
            if !users.is_empty() {
                return Err(still_used(&users, &req.deletes, why));
            }
        }
        // Code that uses something a library no longer exports: removing the library is refused,
        // and an upgrade leaves those definitions on the old version, as to-dos.
        if !dropped.is_empty() {
            let live: HashSet<&String> = ns.values().collect();
            let mut users: Vec<(String, String)> = vec![];
            for (n, h) in &ns {
                let info = self.info(h).ok_or_else(|| err("internal", format!("internal: {} is not loaded", short_hash(h))))?;
                let pinned = self.is_pinned(&ns, n);
                // Another library's code is not this codebase's to change after an upgrade.
                if info.kind == Kind::Lib || (pinned && unpinned.is_empty()) {
                    continue;
                }
                for x in info.deps.iter().chain(&self.named_by_rules(h, dropped.iter().map(|(_, h)| h))) {
                    let names: Vec<&String> = dropped.iter().filter(|(_, h)| h == x).map(|(n, _)| n).collect();
                    let Some(first) = names.first() else { continue };
                    let used = match pinned {
                        true => (!live.contains(x)).then_some(*first),
                        false => calls(n, x).iter().find_map(|w| match w {
                            Some(w) => names.iter().find(|n| **n == w).copied(),
                            None => (!live.contains(x)).then_some(*first),
                        }),
                    };
                    if let Some(u) = used {
                        users.push((n.clone(), u.clone()));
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
                let now = shadow_lang::foreign::names::now(&u).map(|n| format!(" ({n})")).unwrap_or_default();
                let error = format!("uses `{u}`, which the new release no longer exports{now}; it keeps running the old version until you change it");
                // It may not fit the rest of the new release either: this is what to begin with.
                match todos.iter_mut().find(|t| t.name == n) {
                    Some(t) => t.error = error,
                    None => todos.push(Todo { hash: ns[&n].clone(), name: n, error }),
                }
            }
        }
        self.check_new_names(refs.before().ns, &ns, &declared_at).await?;
        if deriving {
            self.load_named_by_rules(&ns, &refs).await?;
        } else {
            self.check_named_by_rules(base, &ns)?;
        }
        for (n, table, e) in self.rules_apart(&ns, &refs).await? {
            if let Some(at) = declared_at.get(&table) {
                return Err(Box::new(ShadowError::new(
                    "check",
                    format!("a rule of the table `{n}` names `{table}`, and does not fit its new type"),
                    Some(*at),
                    obj(&[("def", json!(table)), ("by", json!(n))]),
                    DiagParts::default()
                        .id("S0302")
                        .label(format!("`{n}` points at this"))
                        .notes(vec![e.message()])
                        .help(vec![Help::msg(format!("change `{n}` in the same edit"))]),
                )));
            }
            if todos.iter().all(|t| t.name != n) {
                let error = format!("a rule of it no longer fits `{table}`: {}", e.label.as_ref().unwrap_or(&e.text));
                todos.push(Todo { hash: ns[&n].clone(), name: n, error });
            }
        }
        let behind = self.still_behind(&ns, &refs, &|n| declared_at.contains_key(n), &by_impl, &mut stays);
        // What these were left behind on is as they know it again, and something else is not.
        todos.extend(stays.into_iter().map(|(name, why)| Todo { hash: ns[&name].clone(), name, error: why.text }));
        let mut stranded = vec![];
        if deriving {
            // Of its own cycle only the code of a definition says what it uses.
            self.load_members(&ns, &refs.gone(&ns).map(|(_, h)| h).collect()).await?;
            stranded = self.stranded(&ns, &refs, &calls)?;
        }
        let left = todos.iter().map(|t| t.name.as_str()).chain(stranded.iter().map(|s| s.name.as_str())).chain(behind.iter().map(|b| b.name.as_str()));
        let left = left.chain(refs.stays.keys().map(String::as_str)).collect();
        let written = self.settle(&ns, &refs, &now, &left).await?;
        ns.set_written(written);
        self.tidy_friends(&mut ns);
        // A name that something else has by now reads the same and means another definition.
        if !deriving && moved_names.is_empty() {
            let older = req.settles.iter().flat_map(|(name, older)| older.iter().map(move |was| (was, name)));
            self.set_apart_what_follows((&refs, &older.collect::<Vec<_>>()), &ns, &mut ops);
        }
        let lists = self.friend_ops(&opaque, &self.opaque_types(&ns), &req.renames);
        unchanged.retain(|n| !lists.iter().any(|o| o.names().contains(&n.as_str())));
        ops.extend(lists);
        Ok(Edited { ns, ops, unchanged, todos, holes, warnings, impls, stranded, behind, waits, undo: None, on: vec![] })
    }

    /// Whoever saves a file writes everything in it, also what they left as it was. A definition
    /// that reads as before, and has a new hash only because something it uses changed, is no
    /// change of theirs: it follows, like the callers that the file doesn't have. (As a change it
    /// would be in conflict with every real one that somebody else makes to it.) `older`: names that
    /// go, each with the one that its users go by now.
    fn set_apart_what_follows(&self, (refs, older): (&Refs, &[(&String, &String)]), ns: &NsMap, ops: &mut [PatchOp]) {
        if ops.len() < 2 {
            return;
        }
        let (before, after) = (refs.before(), Naming::new(self, ns));
        let goes_on = |name: &str| refs.goes_on(name, &|n| ns.contains_key(n));
        // As it was, with those names of now.
        let mut named = before.ns.clone();
        for (was, name) in older {
            if let Some(h) = named.shift_remove(*was) {
                named.insert((*name).clone(), h);
            }
        }
        let named = Naming::new(self, &named);
        let reads = |naming: &Naming, name: &str, hash: &str, text: &String| self.print(naming, name, hash, &[]).as_ref() == Some(text);
        // The ones that read as before, each with the names it uses.
        let mut same: IndexMap<String, Vec<&str>> = IndexMap::new();
        for o in ops.iter() {
            if let PatchOp::Replace { name, from, to } = o
                && from != to
                && !goes_on(name)
                && let Some(text) = self.print(&after, name, to, &[])
                && (reads(before, name, from, &text) || !older.is_empty() && reads(&named, name, from, &text))
            {
                same.insert(name.clone(), self.refers(&after, name, to).into_iter().flat_map(|(_, names)| names).flatten().collect());
            }
        }
        // What they follow is a change of this edit, or follows one.
        let written = ops.iter().flat_map(PatchOp::names).chain(older.iter().map(|(_, name)| name.as_str()));
        let mut moved: HashSet<String> = written.filter(|n| !same.contains_key(*n)).map(str::to_string).collect();
        let mut follow: HashSet<String> = HashSet::new();
        loop {
            let (next, rest): (IndexMap<_, _>, IndexMap<_, _>) = same.into_iter().partition(|(_, uses)| uses.iter().any(|n| moved.contains(*n)));
            if next.is_empty() {
                break;
            }
            moved.extend(next.keys().cloned());
            follow.extend(next.into_keys());
            same = rest;
        }
        for o in ops {
            if let PatchOp::Replace { name, from, to } = o
                && follow.contains(name)
            {
                *o = PatchOp::Propagate { name: name.clone(), from: from.clone(), to: to.clone() };
            }
        }
    }

    /// The definitions that changes left with a name that is gone: one side took it away, and the
    /// other's code uses it. Whoever left others behind before has said so.
    fn stranded(&self, ns: &NsMap, refs: &Refs, calls: &dyn Fn(&str, &str) -> Vec<Option<String>>) -> CbResult<Vec<Stranded>> {
        let after = Naming::new(self, ns);
        let mut out = vec![];
        for (n, h) in ns {
            let info = self.info(h).ok_or_else(|| err("internal", format!("internal: {} is not loaded", short_hash(h))))?;
            if info.kind == Kind::Lib || self.is_pinned(ns, n) {
                continue;
            }
            // The old rows of a table and the functions of its migrations need no name.
            let by_rules = self.called_by_rules(h);
            for x in info.deps.iter().filter(|x| info.kind != Kind::Table || by_rules.contains(*x)).cloned().chain(self.members_used(h)) {
                let gone = |w: &String| !ns.contains_key(w) && (refs.came(n) || refs.was_there(w)) && after.realiased(w, &x).is_none();
                if let Some(uses) = calls(n, &x).into_iter().flatten().find(gone) {
                    out.push(Stranded { name: n.clone(), uses, hash: x });
                }
            }
            if let Some((uses, hash)) = self.gone_from_rules(refs, &after, n, h) {
                out.push(Stranded { name: n.clone(), uses, hash });
            }
        }
        Ok(out)
    }

    /// The types `n` refers to by a name that holds another type now, each with that type.
    fn moved_from(&self, ns: &NsMap, refs: &Refs, n: &str, types: &IndexSet<String>) -> IndexMap<String, String> {
        let moved = |x: &String| ns.get(refs.follows(n, x, 0)?).filter(|to| *to != x && self.is_type_hash(to)).map(|to| (x.clone(), to.clone()));
        types.iter().filter_map(moved).collect()
    }

    /// What the code `t` of `n`, stored as `h`, is by now: with the types that its names hold,
    /// and with what it refers to by name, also a name that the edit adds (`comes`).
    pub(crate) fn derived(&self, ns: &NsMap, refs: &Refs, n: &str, h: &str, t: &TermDef, comes: &dyn Fn(&str) -> bool) -> TermDef {
        let mut types = IndexSet::new();
        walk_term_types(t, &mut |x| {
            if let Type::Named { h, .. } = x {
                types.insert(h.clone());
            }
        });
        let m = self.moved_from(ns, refs, n, &types);
        let d = map_term_types(t, &mut |x| match x {
            Type::Named { h, args } if m.contains_key(&h) => Type::Named { h: m[&h].clone(), args },
            x => x,
        });
        let moved_to: HashSet<&String> = m.values().collect();
        let d = spread_again(&d, &|t| match &*self.try_def(t).filter(|_| moved_to.contains(&t.to_string()))? {
            Def::Type(td) => Some(td.record.as_ref()?.iter().map(|(f, _)| f.clone()).collect()),
            _ => None,
        });
        by_name(&d, h, &mut |x, i| refs.follows(n, x, i).filter(|w| ns.contains_key(*w) || comes(w)).map(str::to_string))
    }

    /// Check a definition that an edit leaves as it is against the rest of the edit.
    pub(crate) async fn check_stored(
        &mut self,
        n: &str,
        h: &str,
        ns: &NsMap,
        pending: &Pending,
        tables: &PendingTables,
        base: &EnvBase,
    ) -> CbResult<TResult<()>> {
        self.load_shallow([h]).await?;
        let Some(d) = self.code(h) else { return Ok(Ok(())) };
        let named = |made: &str| {
            let here = tables.iter().find(|(_, t)| t.made == made).map(|(n, _)| n);
            here.or_else(|| base.tables().of(made).first().filter(|n| ns.contains_key(*n))).cloned()
        };
        let d = tables_by_name(by_name(&d, h, &mut |_, _| None), &named);
        self.load_callees(ns, [&d]).await?;
        self.load_reached_by(ns, pending, tables, base, &[&d]).await?;
        let test = self.kind_of(h) == Some(Kind::Test);
        Ok(check_term(n, &d, test, &Env::with_base(self, ns, pending, tables, base).for_saved(true)).map(|_| ()))
    }

    /// The tables with a rule that no longer fits a table that it names, each with that one and
    /// what is wrong. A rule says by its name which table it points at, so it stays as it is when
    /// that one has another type of key from now on.
    async fn rules_apart(&mut self, ns: &NsMap, refs: &Refs<'_>) -> CbResult<Vec<(String, String, Box<ShadowError>)>> {
        let mut due = vec![];
        let naming = Naming::new(self, ns);
        for (n, h) in ns.iter().filter(|(n, h)| self.points_at_others(h) && !self.is_pinned(ns, n)) {
            let named = self.tables_named(&naming, h);
            let other = named.iter().find(|(t, h)| refs.held(t).is_none_or(|was| was != h));
            if let Some((t, _)) = other.or(named.first().filter(|_| refs.came(n))) {
                due.push((n.clone(), t.to_string()));
            }
        }
        let mut out = vec![];
        if !due.is_empty() {
            let (pending, tables, base) = (Pending::default(), PendingTables::default(), EnvBase::new(self, ns));
            for (n, t) in due {
                if let Err(e) = self.check_stored(&n, &ns[&n], ns, &pending, &tables, &base).await? {
                    out.push((n, t, e));
                }
            }
        }
        Ok(out)
    }

    /// The rules of a table as they are stored, from the checked function that gives them: what
    /// they call by its hash, and tables by the names they were made with.
    fn stored_rules(&self, d: &TermDef, ns: &NsMap, hashes: &IndexMap<String, String>, tables: &PendingTables) -> Vec<Expr> {
        let made = |name: &str| match tables.get(name) {
            Some(t) => Some(t.made.clone()),
            None => match self.try_def(ns.get(name)?).as_deref() {
                Some(Def::Table(t)) => Some(t.name.clone()),
                _ => None,
            },
        };
        rules_in(with_body(d, &mut |e| match &e.k {
            ExprKind::BRef { name, .. } => match (made(name), hashes.get(name).or_else(|| ns.get(name))) {
                (Some(name), _) => e.keep(ExprKind::Table { name }),
                (None, Some(h)) => reref(&e, h.clone()),
                (None, None) => e,
            },
            _ => e,
        }))
    }

    /// [`uses_in`], for the rules of a table: the tables that they name are not uses.
    fn uses_in_rules(&self, d: &TermDef, ns: &NsMap, left: &mut dyn FnMut(&str) -> Option<String>) -> Uses {
        let mut out = uses_in(d, ns, left);
        out.retain(|h, _| self.kind_of(h) != Some(Kind::Table));
        out
    }

    /// Whoever the edit takes off the list of an opaque type may not look inside it any more. A
    /// definition that the edit writes, or derives again, was checked with the rest; one that
    /// stays as it is has to check without the list too.
    async fn check_shut_out(
        &mut self,
        ns: &NsMap,
        pending: &Pending,
        tables: &PendingTables,
        base: &EnvBase,
        before: &IndexMap<String, Opaque>,
        decls: &[&Decl],
    ) -> CbResult<()> {
        let after = self.opaque_types(ns);
        for (was, now) in before.iter().filter_map(|(made, was)| Some((was, after.get(made)?))) {
            for f in was.friends.iter().filter(|f| !now.friends.contains(f) && !pending.contains_key(*f)) {
                let Some(h) = ns.get(f) else { continue };
                let Err(e) = self.check_stored(f, h, ns, pending, tables, base).await? else { continue };
                let ty = &now.name;
                let how = if e.id.as_deref() == Some("S0326") { "still looks inside it" } else { "does not check without that" };
                let mut stay = now.friends.clone();
                stay.push(f.clone());
                return Err(Box::new(ShadowError::new(
                    "check",
                    format!("`{f}` is no longer on the list of `{ty}`, but {how}"),
                    decls.iter().find(|d| d.name() == ty).map(|d| d.pos()),
                    obj(&[("def", json!(ty)), ("by", json!(f))]),
                    DiagParts::default().id("S0326").label(format!("`{f}` is not on this list")).notes(vec![e.text.clone()]).help(vec![
                        Help::msg(format!("change `{f}` in the same edit")),
                        Help::msg(format!("or leave it on the list: `opaque type {ty} = ... for {}`", stay.join(", "))),
                    ]),
                )));
            }
        }
        Ok(())
    }

    /// Is this name a pinned library's? Where `ns` has something under it, that is what the
    /// library exports: see [`Codebase::guard`].
    pub(crate) fn is_pinned(&self, ns: &NsMap, name: &str) -> bool {
        let (alias, export) = name.split_once('.').map_or((name, None), |(a, n)| (a, Some(n)));
        ns.get(alias).is_some_and(|h| self.is_lib_hash(h) && export.is_none_or(|n| exports(self.try_def(h).as_deref(), n, ns.get(name))))
    }

    /// What the definition `h` calls its types, from (type, name) pairs. A type that went by
    /// two names is left to the one it is taken to have.
    fn type_uses(&self, h: &str, names: impl Iterator<Item = (String, Option<String>)>) -> Uses {
        let deps = self.info(h);
        let mut out = Uses::new();
        for (x, name) in names.filter(|(x, _)| deps.as_ref().is_some_and(|i| i.deps.contains(x))) {
            match out.entry(x) {
                indexmap::map::Entry::Vacant(e) => {
                    e.insert(vec![name]);
                }
                indexmap::map::Entry::Occupied(mut e) if e.get()[0] != name => {
                    e.insert(vec![None]);
                }
                _ => {}
            }
        }
        out
    }

    /// The other members of its own cycle that `h` refers to (which its dependencies leave
    /// out), when it is loaded.
    pub(crate) fn members_used(&self, h: &str) -> IndexSet<String> {
        let mut out = IndexSet::new();
        if let Some(d) = comp_of(h).and_then(|_| self.term(h)) {
            walk_expr(&d.body, &mut |e| {
                if let ExprKind::CRef { .. } = &e.k {
                    out.extend(hash_in(h, e).filter(|x| x != h));
                }
            });
        }
        out
    }

    /// Load every term of `ns` that was hashed in one cycle with one of `hashes`.
    pub(crate) async fn load_members(&mut self, ns: &NsMap, hashes: &HashSet<&str>) -> CbResult<()> {
        let comps: HashSet<&str> = hashes.iter().filter_map(|h| comp_of(h)).collect();
        if comps.is_empty() {
            return Ok(());
        }
        let members: Vec<String> = ns.values().filter(|h| comp_of(h).is_some_and(|c| comps.contains(c))).cloned().collect();
        self.load_shallow(members).await
    }

    /// What must be kept of what the code of `ns` calls things (see [`crate::names`]): what an
    /// edit wrote or derived again is in `now`, what it `left` behind calls things as before, and
    /// so does the rest.
    async fn settle(&mut self, ns: &NsMap, refs: &Refs<'_>, now: &Now, left: &HashSet<&str>) -> CbResult<Written> {
        let after = Naming::new(self, ns);
        let other = refs.reassumed(&after);
        self.load_members(ns, &other).await?;
        let mut out = Written::new();
        for (n, h) in ns {
            if after.is_library(n) {
                continue;
            }
            let whole = refs.came(n) || left.contains(n.as_str());
            let mut uses: Uses = match now.get(n) {
                Some(uses) => uses.clone(),
                None if other.is_empty() && !whole && refs.kept(n).is_none() => continue,
                None => {
                    let info = self.info(h).ok_or_else(|| err("internal", format!("internal: {} is not loaded", short_hash(h))))?;
                    let deps = info.deps.iter().cloned().chain(self.members_used(h)).filter(|x| whole || other.contains(x.as_str()));
                    let kept = refs.kept(n).filter(|_| !refs.came(n)).into_iter().flat_map(|k| k.keys().filter(|x| self.uses(h, x)).cloned());
                    deps.chain(kept).map(|x| (x.clone(), refs.called(n, &x))).collect()
                }
            };
            // A table doesn't follow its old shapes and migrations: any name that holds them will do.
            if let Some(Def::Table(t)) = self.try_def(h).as_deref() {
                let mut follows: IndexSet<String> = self.called_by_rules(h).into_iter().collect();
                named_in(&t.key, &mut follows);
                named_in(&t.row, &mut follows);
                for (x, names) in uses.iter_mut().filter(|(x, _)| !follows.contains(*x)) {
                    names.iter_mut().for_each(|w| *w = w.take().filter(|w| ns.get(w) == Some(x)));
                }
            }
            let kept = after.keep(n, &uses);
            if !kept.is_empty() {
                out.insert(n.clone(), kept);
            }
        }
        Ok(out)
    }

    /// Resolve, check and hash a plain term edit's definitions ahead of their callers, to learn
    /// which of them really change. None when anything fails: the full edit then reports it.
    #[allow(clippy::too_many_arguments)]
    async fn early_cutoff(
        &mut self,
        term_decls: &[&Decl],
        edited: &IndexSet<String>,
        ns: &NsMap,
        refs: &Refs<'_>,
        batch_types: &IndexMap<String, String>,
        declared: &Declared<'_>,
        uses: &UseLines,
        lookups: &Lookups,
        env_base: &EnvBase,
        req: &EditRequest,
    ) -> CbResult<Option<Early>> {
        let mut batch = Batch::default();
        let mut types = TypesWritten::new();
        {
            let no_tables = IndexMap::new();
            for d in term_decls {
                let ctx = self.name_ctx(ns, edited, batch_types, &no_tables, declared, uses.at(d.pos()), lookups);
                let Ok((td, test)) = resolve_term_decl(d, &ctx) else { return Ok(None) };
                types.insert(d.name().to_string(), lookups.types());
                batch.pending.insert(d.name().to_string(), Pend::new(td, test));
            }
        }
        let to_check: Vec<Arc<TermDef>> = batch.pending.values().map(|p| p.d.clone()).collect();
        self.load_callees(ns, to_check.iter().map(|d| &**d)).await?;
        let older = self.load_followed(ns, refs, to_check).await?;
        self.load_reached_by(ns, &batch.pending, &batch.tables, env_base, &older.iter().collect::<Vec<_>>()).await?;
        let apart = HashMap::new();
        let around = Around::new(self, ns, refs, env_base, edited, &apart, req);
        batch.check_edited(&around);
        if !batch.errors(&around).is_empty() {
            return Ok(None);
        }
        let hashes = self.hash_terms_with(&batch.pending, &IndexMap::new(), ns, false)?;
        let changed = edited.iter().filter(|n| ns.get(*n) != hashes.get(*n)).cloned().collect();
        Ok(Some(Early { batch, types, changed }))
    }

    /// Hash pending term definitions, whose references are by name: to each other, to what is
    /// `fixed`, or to what `ns` holds. Strongly connected components are hashed as one unit, so
    /// mutual recursion gets hashes `<component>.<index>`.
    fn hash_terms(&mut self, pending: &Pending, fixed: &IndexMap<String, String>, ns: &NsMap) -> CbResult<IndexMap<String, String>> {
        self.hash_terms_with(pending, fixed, ns, true)
    }

    /// [`Codebase::hash_terms`], storing the definitions only with `put`.
    fn hash_terms_with(&mut self, pending: &Pending, fixed: &IndexMap<String, String>, ns: &NsMap, put: bool) -> CbResult<IndexMap<String, String>> {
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
                    ExprKind::BRef { name, .. } => match result.get(name).or_else(|| fixed.get(name)).or_else(|| ns.get(name)) {
                        Some(h) => reref(&e, h.clone()),
                        None => e,
                    },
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

    /// Why no table can have rows of type `row`, if that is so. Rows are data: nothing that a
    /// table can't hold may hide anywhere inside them.
    async fn unkept_row(&mut self, row: &Type) -> CbResult<Option<String>> {
        let mut named = IndexSet::new();
        named_in(row, &mut named);
        self.preload(named).await?;
        let type_def = |h: &str| match &*self.def(h) {
            Def::Type(td) => Some(td.clone()),
            _ => None,
        };
        let Some(bad) = unkept(row, Kept::Row, &type_def) else { return Ok(None) };
        let instead = if bad == SECRET { ": keep the text that `Seal.seal` gives, and open it with `Seal.open` where it is used" } else { "" };
        let row = print_type(row, &NsNames::new(self, &NsMap::new(), &[]), None, &[]);
        Ok(Some(format!("rows are data, and {row} holds {bad}, which cannot be stored{instead}")))
    }

    /// A table definition from a resolved declaration. Each migration must be a pure, non-generic
    /// function of one argument, and every old shape must lead to the row type.
    async fn table_from(&mut self, t: &ResolvedTable, hash_of_name: &(dyn Fn(&str) -> Option<String> + Send + Sync)) -> CbResult<TableDef> {
        if let Some(why) = self.unkept_row(&t.row).await? {
            return Err(check_err(&t.name, why, None));
        }
        let empty = NsMap::new();
        let show = |cb: &Codebase, x: &Type| print_type(x, &NsNames::new(cb, &empty, &[]), None, &[]);
        let fn_hash = |e: &Expr, pos| -> CbResult<String> {
            match &e.k {
                ExprKind::Ref { h, .. } => return Ok(h.clone()),
                ExprKind::BRef { name, .. } => {
                    if let Some(h) = hash_of_name(name) {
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
        // What a migration gives back becomes a row, which has the labels of its fields.
        let unlabelled = |cb: &Codebase, h: &str, role: &str, row: &Type, pos| -> CbResult<()> {
            let d = cb.def(h);
            let Def::Fn(f) = &*d else { return Ok(()) };
            let Some(l) = f.labels.as_ref().and_then(|l| l.ret).filter(|l| *l > Label::Public) else { return Ok(()) };
            let (l, row) = (format!("{l:?}").to_lowercase(), show(cb, row));
            let mut e = check_err(&t.name, format!("the {role} migration gives back {l} data without its label"), Some(pos));
            e.id = Some("S0347".into());
            e.notes.push("what is read back from a table has the labels of its row's fields, and no others".into());
            e.help.push(Help::msg(format!("label the field that it is in, in `{row}`")));
            e.help.push(Help::msg("to take a label off, promote that on its own first: rows need no migration for that, and its review says it"));
            Err(e)
        };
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
            unlabelled(self, &up, "up", &upr, mg.pos)?;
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
                unlabelled(self, &down, "down", &dpr, mg.pos)?;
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
        let from = (!from.is_empty()).then_some(from);
        Ok(TableDef { name: t.name.clone(), key: t.key.clone(), row: t.row.clone(), from, aliases: None, rules: vec![] })
    }

    /// Apply an edit to a branch. The pointer moves with compare-and-swap. If the author's base
    /// is stale, the edit is rebased when none of the names it touches changed in between.
    pub async fn edit(&mut self, branch: &str, req: &EditRequest) -> CbResult<EditResult> {
        if req.source.as_deref().is_some_and(|s| s.contains("table")) {
            self.library = self.doc_map(branch).await?.lib;
        }
        let done = self.edit_named(branch, req).await;
        self.library = None;
        done
    }

    /// Make the tables of a branch again that were made before it had its library's name
    /// (`shadow lib name`), and say which. Rows saved under their old names stay there.
    pub async fn name_tables(&mut self, branch: &str, author: &str) -> CbResult<Vec<String>> {
        let docs = self.doc_map(branch).await?;
        let Some(lib) = &docs.lib else { return Ok(vec![]) };
        let ns = self.get_ns(&self.ns_hash_of(branch).await?).await?;
        self.load_ns(&ns).await?;
        let own: Vec<(&String, &String)> = ns.iter().filter(|(n, _)| !self.is_pinned(&ns, n)).collect();
        let mut old = vec![];
        // How stored code says a table it uses: its hash, the effect, and its name in a rule.
        let mut said = vec![];
        for (n, h) in &own {
            if let Some(Def::Table(t)) = self.try_def(h).as_deref()
                && table_library(&t.name).is_none_or(|(of, _)| of != lib)
            {
                old.push(n.to_string());
                let in_rules = serde_json::to_string(&Expr::new(ExprKind::Table { name: t.name.clone() })).unwrap_or_default();
                said.extend([h.to_string(), format!("Db<{}>", t.name), in_rules]);
            }
        }
        if old.is_empty() {
            return Ok(old);
        }
        let uses = |h: &String| serde_json::to_string(&*self.def(h)).is_ok_and(|d| said.iter().any(|x| d.contains(x)));
        let again: Vec<&String> = own.into_iter().filter(|(n, h)| old.contains(n) || uses(h)).map(|(n, _)| n).collect();
        let mut source = vec![];
        for n in again {
            source.push(self.view_with_docs(&ns, &docs, n).await?);
        }
        let intent = format!("Make the tables of {lib} its own");
        self.edit(branch, &EditRequest { source: Some(source.join("\n\n")), author: author.into(), intent, ..Default::default() }).await?;
        Ok(old)
    }

    async fn edit_named(&mut self, branch: &str, req: &EditRequest) -> CbResult<EditResult> {
        let mut req = req.clone();
        for _ in 0..20 {
            let Some((cur, etag)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
            let cur_ns = self.get_ns(&cur.ns).await?;
            self.read_index(&cur.ns, &cur_ns);
            let touched = touched_in(self, &cur_ns, &req).await?;
            let mut rebased_from = None;
            if let Some(b) = req.base.clone().filter(|b| *b != cur.ns) {
                let base_ns = self.get_ns(&b).await?;
                let lists = self.other_friends(&base_ns, &cur_ns, &touched).await?;
                let conflicts: Vec<&String> = touched.iter().filter(|n| base_ns.get(*n) != cur_ns.get(*n) || lists.contains(*n)).collect();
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
            let set = self.branch_set(&cur).await?;
            // Deleting a conflicted name that is not here, as one side deleted it, settles it so.
            let other = |name: &String| set.held.iter().find(|h| h.name == *name)?.candidates.iter().find_map(|c| c.hash.clone());
            let gone = |name: &String| if cur_ns.contains_key(name) { None } else { other(name) };
            let away = req.deletes.iter().chain(req.older_names());
            let settled = away.filter_map(|n| Some(PatchOp::Delete { name: n.clone(), hash: gone(n)? }));
            let settled: Vec<PatchOp> = settled.collect();
            let mut here = EditRequest { deletes: req.deletes.iter().filter(|n| gone(n).is_none()).cloned().collect(), ..req.clone() };
            // What one side gave another name goes by one of them here. Writing it by the other gives it that.
            let named = here.renames.iter().flat_map(|(a, b)| [a, b]).chain(&req.deletes).chain(req.older_names());
            let named: HashSet<&String> = named.collect();
            let mut renames = vec![];
            for h in &set.held {
                let Some((new, _)) = self.new_name(&set, h).await? else { continue };
                let (is, other) = if cur_ns.contains_key(&new) { (&new, &h.name) } else { (&h.name, &new) };
                if cur_ns.contains_key(is) && !cur_ns.contains_key(other) && touched.contains(other) && !named.contains(other) && !touched.contains(is) {
                    renames.push((is.clone(), other.clone()));
                }
            }
            here.renames.extend(renames);
            // Whoever adds what a definition in conflict was written for says nothing of the conflict.
            here.stays.extend(set.held.iter().map(|h| h.name.clone()));
            let mut r = match self.compute_edit_held(&cur_ns, &here).await {
                Ok(r) => r,
                Err(e) => {
                    self.unsent.clear();
                    return Err(e);
                }
            };
            let behind: Vec<&str> = r.todos.iter().map(|t| &*t.name).filter(|n| req.along.contains(*n) && !self.was_left(&cur_ns, n)).collect();
            if !behind.is_empty() {
                self.unsent.clear();
                let text = format!("{} would stay on an older version of what this changes", behind.join(", "));
                return Err(err_with("behind", text, obj(&[("names", json!(behind))]), DiagParts::default()));
            }
            r.ops.extend(settled);
            // Docs: checked now, so a bad link rejects the edit; written beside the namespace after it.
            let docs = if req.skip_docs { Ok(vec![]) } else { req.sources().parsed().map(|f| f.docs) };
            let written = match docs {
                Ok(mut w) => {
                    for d in &mut w {
                        if let DocTarget::Def { name } | DocTarget::Member { name, .. } = &mut d.target
                            && let Some(here) = r.impls.get(name)
                        {
                            name.clone_from(here);
                        }
                    }
                    w.extend(req.guides.iter().zip(req.above_guides()).map(|((name, text), above)| shadow_lang::surface::SourceDoc {
                        target: DocTarget::Guide { name: name.clone() },
                        text: text.clone(),
                        pos: Pos::new(above + 1, 1),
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
                    let source = req.sources().parsed()?;
                    for d in &source.decls {
                        let name = r.impls.get(d.name()).map_or(d.name(), String::as_str);
                        b.visibility.insert(name.to_string(), source.public.iter().any(|p| p == d.name()));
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
            let at = |n: &str| decl_span(&req, n, &r.impls);
            r.warnings.extend(stale_warnings(&saved.stale, &at, &req.lints.clone().unwrap_or_default()));
            // Writing a conflicted name as it is here settles it on this version, unless the edit is
            // about something else: a file saved for another definition in it says nothing of this one.
            let written = |o: &&PatchOp| !matches!(o, PatchOp::Open { .. } | PatchOp::Close { .. } | PatchOp::Propagate { .. });
            let moved: HashSet<&str> = r.ops.iter().filter(written).flat_map(PatchOp::names).collect();
            let follows = |n: &String| r.ops.iter().any(|o| matches!(o, PatchOp::Propagate { name, .. } if name == n));
            let as_here = |n: &&String| !moved.contains(n.as_str()) && r.ns.contains_key(*n) && (r.ns.get(*n) == cur_ns.get(*n) || follows(n));
            let lists = |n: &String| r.ops.iter().any(|o| matches!(o, PatchOp::Open { ty, by } | PatchOp::Close { ty, by } if ty == n || by == n));
            let alone = r.ops.is_empty() && saved.changed.is_empty();
            let decides = |n: &String| req.settles.iter().any(|(name, _)| name == n);
            let (settled, held): (Vec<String>, Vec<String>) =
                touched.iter().filter(|n| set.held.iter().any(|h| h.name == **n)).filter(as_here).cloned().partition(|n| alone || lists(n) || decides(n));
            r.unchanged.retain(|n| !settled.contains(n));
            r.ops.extend(settled.into_iter().map(|name| PatchOp::Replace { from: r.ns[&name].clone(), to: r.ns[&name].clone(), name }));
            let (settled, left): (Vec<_>, Vec<_>) = set.held.iter().cloned().partition(|h| r.ops.iter().any(|o| o.names().contains(&h.name.as_str())));
            if let Err(e) = self.check_settled(&r.ns, &settled, &left).await {
                self.unsent.clear();
                return Err(e);
            }
            let used = self.deprecated_uses(&r.ns, &doc_base, &built, &r.ops).await;
            let at = |n: &str| decl_span(&req, n, &r.impls);
            r.warnings.extend(deprecated_warnings(&used, &at, &req.lints.clone().unwrap_or_default()));
            let ns_hash = self.put_ns(&r.ns);
            if ns_hash == cur.ns && r.ops.is_empty() {
                self.flush().await?;
                self.write_index(&ns_hash, &r.ns)?;
                let (docs, doc_map) = self.write_docs(branch, &r.ns, &built, &r.ops).await?;
                return Ok(EditResult {
                    noop: docs.is_empty(),
                    patch: None,
                    base: cur.ns.clone(),
                    result: ns_hash,
                    ops: vec![],
                    unchanged: r.unchanged,
                    both: vec![],
                    goes_on: vec![],
                    renamed: NewNames::default(),
                    held,
                    todos: r.todos,
                    holes: r.holes,
                    rebased_from: None,
                    warnings: r.warnings,
                    docs,
                    doc_map,
                });
            }
            let time = (self.clock)();
            let intent = if req.intent.trim().is_empty() { self.what(&r.ops, &set.held, &req.settles) } else { req.intent.clone() };
            // What the author wrote, as a change in the branch's set (callers are left out: they
            // are derived again wherever the change is applied).
            let set = match self.record_change(set, &cur_ns, &r, &req.author, &intent, &time).await {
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
                intent,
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
                let (docs, doc_map) = self.write_docs(branch, &r.ns, &built, &r.ops).await?;
                return Ok(EditResult {
                    noop: false,
                    patch: Some(ph),
                    base: cur.ns,
                    result: ns_hash,
                    ops: r.ops,
                    unchanged: r.unchanged,
                    both: vec![],
                    goes_on: vec![],
                    renamed: NewNames::default(),
                    held,
                    todos: r.todos,
                    holes: r.holes,
                    rebased_from,
                    warnings: r.warnings,
                    docs,
                    doc_map,
                });
            }
            // Lost the race: retry against the new head, guarded by our base.
            if req.base.is_none() {
                req.base = Some(cur.ns.clone());
            }
        }
        Err(err("contention", format!("branch '{branch}' is too contended; try again")))
    }

    /// The names of these that are the same opaque type in both namespaces, with other
    /// definitions let inside.
    async fn other_friends(&mut self, a: &NsMap, b: &NsMap, names: &[String]) -> CbResult<Vec<String>> {
        if a.friends() == b.friends() {
            return Ok(vec![]);
        }
        let same: Vec<(&String, &String)> = names.iter().filter_map(|n| Some((n, a.get(n).filter(|h| b.get(n) == Some(h))?))).collect();
        self.load_shallow(same.iter().map(|(_, h)| h)).await?;
        let differ = |h: &str| matches!(&*self.def(h), Def::Type(t) if t.opaque.is_some() && a.friends_of(t) != b.friends_of(t));
        Ok(same.into_iter().filter(|(_, h)| differ(h)).map(|(n, _)| n.clone()).collect())
    }

    /// Names this edit added or changed that use a deprecated name, with the callout's text.
    async fn deprecated_uses(
        &mut self,
        ns: &NsMap,
        base: &crate::docs::DocMap,
        built: &crate::docs::BuiltDocs,
        ops: &[PatchOp],
    ) -> Vec<(String, String, String)> {
        let naming = self.naming(ns);
        let mut out = vec![];
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        for op in ops {
            let (PatchOp::Add { name, .. } | PatchOp::Replace { name, .. }) = op else { continue };
            let Some(h) = ns.get(name) else { continue };
            let mut used: Vec<&str> = self.refers(&naming, name, h).into_iter().flat_map(|(_, names)| names.into_iter().flatten()).collect();
            used.sort();
            used.dedup();
            for u in used {
                if u == name {
                    continue;
                }
                let says = match seen.get(u) {
                    Some(s) => s.clone(),
                    None => {
                        let s = self.deprecation_of(ns, base, built, u).await;
                        seen.insert(u.to_string(), s.clone());
                        s
                    }
                };
                if let Some(says) = says {
                    out.push((name.clone(), u.to_string(), says));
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
    /// Returns whose docs changed, and what the branch's docs are now.
    async fn write_docs(&mut self, branch: &str, ns: &NsMap, built: &crate::docs::BuiltDocs, ops: &[PatchOp]) -> CbResult<(Vec<String>, String)> {
        let mut changed = vec![];
        let now = self
            .update_docs(branch, &mut |cb, base| {
                let (m, saved) = cb.next_doc_map(ns, base, built, ops)?;
                changed = saved.changed;
                Ok(m)
            })
            .await?;
        Ok((changed, now.hash()))
    }
}

/// Why nothing was deleted: `users` still use some of these, each with what it uses.
fn still_used(users: &[(String, String)], deletes: &[String], why: Option<String>) -> Box<ShadowError> {
    const SHOWN: usize = 12;
    const IN_A_COMMAND: usize = 8;
    let used: IndexSet<&String> = users.iter().map(|(_, name)| name).collect();
    let by: IndexSet<&String> = users.iter().map(|(user, _)| user).collect();
    let says = match used.len() {
        1 => format!("`{}` is", used[0]),
        2..=3 => format!("{} are", used.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")),
        n => format!("{n} of these are"),
    };
    let all: Vec<String> = users.iter().map(|(user, name)| format!("{user} uses `{name}`")).collect();
    let mut notes: Vec<String> = all.iter().take(SHOWN).cloned().collect();
    notes.extend((all.len() > SHOWN).then(|| format!("and {} more", counted(all.len() - SHOWN, "use"))));
    notes.extend(why);
    let (these, them) = if by.len() == 1 { (format!("`{}`", by[0]), "it") } else { ("these".into(), "them") };
    let with: Vec<&str> = deletes.iter().chain(by).map(String::as_str).collect();
    // A name with anything else in it could mean something to a shell.
    let plain = with.iter().all(|n| n.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_')));
    let how = if plain && with.len() <= IN_A_COMMAND { format!(": `shadow delete {}`", with.join(" ")) } else { String::new() };
    let help = format!("change {these} first, or delete {them} at the same time{how}");
    let parts = DiagParts::default().notes(notes).help(vec![Help::msg(help)]);
    err_with("dangling", format!("{says} still used, so nothing was deleted"), obj(&[("dependents", json!(all))]), parts)
}

/// `stale_docs` warnings for definitions that changed while their docs did not.
fn stale_warnings(stale: &[String], at: &dyn Fn(&str) -> Option<Span>, lints: &LintConfig) -> Vec<Value> {
    if stale.is_empty() {
        return vec![];
    }
    let findings: Vec<(String, Finding)> = stale
        .iter()
        .map(|n| {
            let span = at(n);
            let f = Finding::make("stale_docs", format!("`{n}` changed, but its doc did not"), span, "saved without a `///` doc")
                .with_help(Help::msg(format!("check `shadow doc {n}` still describes it, then save its `///` block again; an empty `///` removes the doc")));
            (n.clone(), f)
        })
        .collect();
    apply_levels(&findings, lints, &mut HashSet::new()).warnings
}

/// `deprecated` warnings: (definition, deprecated name it uses, what the callout says).
fn deprecated_warnings(used: &[(String, String, String)], at: &dyn Fn(&str) -> Option<Span>, lints: &LintConfig) -> Vec<Value> {
    let findings: Vec<(String, Finding)> = used
        .iter()
        .map(|(n, d, says)| {
            let span = at(n);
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
fn check_imports(cb: &Codebase, ns: &NsMap, decls: &[Decl], uses: &UseLines) -> CbResult<()> {
    let declared: HashMap<&str, usize> = decls.iter().map(|d| (d.name(), uses.file(d.pos()))).collect();
    let exists = |full: &str| -> bool {
        let under = format!("{full}.");
        ns.contains_key(full) || declared.contains_key(full) || ns.keys().any(|k| k.starts_with(&under)) || declared.keys().any(|k| k.starts_with(&under))
    };
    let span_of = |i: &Import, text: &str| Span::new(i.pos, shadow_core::error::Pos::new(i.pos.line, i.pos.col + shadow_lang::resolve::jlen(text)));
    for i in &uses.all {
        if !exists(&i.full) {
            // A library's name that its release does not export reads as private, not as a typo.
            let private = lib_alias_of(ns, &i.full, cb).filter(|a| a != &i.full).and_then(|a| match &*cb.def(&ns[&a]) {
                Def::Lib(l) => Some(l.name.clone()),
                _ => None,
            });
            let cands: Vec<String> = ns.keys().cloned().chain(declared.keys().map(|d| d.to_string())).collect();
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
            } else if let Some(add) = shadow_lang::resolve::from_library(&i.full, cands.iter()) {
                parts = parts.help(vec![add]);
            }
            return Err(Box::new(ShadowError::new("resolve", msg, Some(i.pos), Map::new(), parts)));
        }
        let taken = if let Some(prev) = uses.at(i.pos).iter().take_while(|p| p.pos != i.pos).find(|p| p.short == i.short && p.full != i.full) {
            Some(format!("an earlier `use` line already imports `{}` as `{}`", prev.full, prev.short))
        } else if let Some(file) = declared.get(i.short.as_str()) {
            Some(format!("{} defines `{}`", if *file == uses.file(i.pos) { "this file" } else { "another file of this edit" }, i.short))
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

/// Where a declaration's name is in the source, for pointing at it. `impls`: what the source
/// calls impls that have another name.
fn decl_span(req: &EditRequest, name: &str, impls: &HashMap<String, String>) -> Option<Span> {
    let (decls, _) = req.sources().declared().ok()?;
    let d = decls.iter().find(|d| impls.get(d.name()).map_or(d.name(), String::as_str) == name)?;
    let p = d.pos();
    Some(Span::new(p, shadow_core::error::Pos::new(p.line, p.col + 2)))
}
