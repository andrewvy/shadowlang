//! The workbench parts the language server needs that shadow-tools leaves
//! out: name lookup and reference sites for a
//! document, and `checkWorkbench`, a dry run of a save over an overlay store.

use crate::sites::{Site, SiteLookup, Target, decl_sites};
use crate::util::index_of;
use async_trait::async_trait;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::StoredObject;
use shadow_core::ast::Def;
use shadow_lang::lint::LintConfig;
use shadow_lang::surface::Decl;
use shadow_store::{MemoryStore, ObjectStore, StoreInfo};
use shadow_tools::workbench::{Diag, WorkbenchDoc, changed_chunks, pos_diag, split_doc, stale_chunks};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

// ---------- name lookup for a document ----------

/// Names defined in the document win over the namespace, the same way a patch's own definitions do.
pub struct DocLookup<'a> {
    cb: &'a Codebase,
    ns: &'a NsMap,
    doc_terms: HashSet<String>,
    /// Types and traits defined in the document, in order, with their constructors.
    doc_types: Vec<(String, Vec<String>)>,
    /// The document's `use` lines.
    imports: Vec<shadow_lang::surface::Import>,
}

impl<'a> DocLookup<'a> {
    pub fn new(cb: &'a Codebase, ns: &'a NsMap, doc: &WorkbenchDoc) -> DocLookup<'a> {
        let mut doc_terms = HashSet::new();
        let mut doc_types: Vec<(String, Vec<String>)> = vec![];
        for c in &doc.chunks {
            let Some(d) = &c.decl else { continue };
            match d {
                Decl::Type { name, variants, .. } => {
                    let ctors = variants.iter().flatten().map(|(c, _)| c.clone()).collect();
                    // A Map keeps the first position and the last value.
                    match doc_types.iter_mut().find(|(n, _)| n == name) {
                        Some(e) => e.1 = ctors,
                        None => doc_types.push((name.clone(), ctors)),
                    }
                }
                Decl::Trait { name, .. } => match doc_types.iter_mut().find(|(n, _)| n == name) {
                    Some(e) => e.1 = vec![],
                    None => doc_types.push((name.clone(), vec![])),
                },
                _ => {
                    doc_terms.insert(d.name().to_string());
                }
            }
        }
        DocLookup { cb, ns, doc_terms, doc_types, imports: doc.imports.clone() }
    }

    /// The full names a name stands for: itself, then through each `use` line.
    fn full_names(&self, name: &str) -> Vec<String> {
        let mut out = vec![name.to_string()];
        for i in &self.imports {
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

    /// The first of a name's full names the namespace has, if it is a type (or is not).
    fn stored(&self, name: &str, is_type: bool) -> Option<Target> {
        self.full_names(name).into_iter().find_map(|n| {
            let h = self.ns.get(&n)?;
            let typed = self.cb.try_def(h).is_some_and(|d| matches!(*d, Def::Type(_)));
            (typed == is_type).then(|| Target::Stored(n, h.clone()))
        })
    }
}

impl SiteLookup for DocLookup<'_> {
    fn term(&self, name: &str) -> Option<Target> {
        if self.doc_terms.contains(name) {
            return Some(Target::Doc(name.to_string()));
        }
        self.stored(name, false)
    }
    fn type_(&self, name: &str) -> Option<Target> {
        if self.doc_types.iter().any(|(n, _)| n == name) {
            return Some(Target::Doc(name.to_string()));
        }
        self.stored(name, true)
    }
    fn ctor(&self, name: &str) -> Option<Target> {
        for (tn, ctors) in &self.doc_types {
            if ctors.iter().any(|c| name == c || name == format!("{tn}.{c}")) {
                return Some(Target::Doc(tn.clone()));
            }
        }
        let names = self.full_names(name);
        for (tn, h) in self.ns {
            let Some(d) = self.cb.try_def(h) else { continue };
            let Def::Type(t) = &*d else { continue };
            if t.variants.iter().flatten().any(|(c, _)| names.iter().any(|n| n == c || *n == format!("{tn}.{c}"))) {
                return Some(Target::Stored(tn.clone(), h.clone()));
            }
        }
        None
    }
}

/// Sites for every parsed chunk in a document.
pub fn doc_sites(cb: &Codebase, ns: &NsMap, doc: &WorkbenchDoc) -> Vec<Site> {
    let lookup = DocLookup::new(cb, ns, doc);
    doc.chunks.iter().filter_map(|c| c.decl.as_ref().map(|d| decl_sites(d, &lookup, doc.lines.get(c.line).map(String::as_str)))).flatten().collect()
}

// ---------- an overlay store for dry runs ----------

/// Reads fall through to the base store; writes stay in memory. A dry run never touches the real store.
pub struct OverlayStore {
    base: Arc<dyn ObjectStore>,
    mem: MemoryStore,
}

impl OverlayStore {
    pub fn new(base: Arc<dyn ObjectStore>) -> OverlayStore {
        OverlayStore { base, mem: MemoryStore::new() }
    }
}

#[async_trait]
impl ObjectStore for OverlayStore {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        match self.mem.get(key).await? {
            Some(o) => Ok(Some(o)),
            None => self.base.get(key).await,
        }
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        if self.base.get(key).await?.is_some() {
            return Ok(false);
        }
        self.mem.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        let cur = self.get(key).await?;
        if cur.as_ref().map(|o| o.etag.as_str()) != etag {
            return Ok(None);
        }
        let mine = self.mem.get(key).await?.map(|o| o.etag);
        self.mem.put_if_match(key, body, mine.as_deref()).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        let all: BTreeSet<String> = self.base.list(prefix).await?.into_iter().chain(self.mem.list(prefix).await?).collect();
        let mut v: Vec<String> = all.into_iter().collect();
        crate::util::js_sort(&mut v);
        Ok(v)
    }
    async fn describe(&self) -> shadow_store::Result<StoreInfo> {
        self.base.describe().await
    }
    /// Only what this overlay wrote can be deleted; the base store is never touched.
    async fn delete(&self, key: &str) -> shadow_store::Result<bool> {
        self.mem.delete(key).await
    }
}

/// The workspace's lint configuration, read fresh from config.json (`readConfig(root).lints`).
pub fn read_lints(root: &Path) -> Option<LintConfig> {
    let text = std::fs::read_to_string(root.join("config.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    serde_json::from_value(v.get("lints")?.clone()).ok()
}

// ---------- checking without saving ----------

fn diag(line: usize, severity: &str, code: &str, message: String, data: Option<Value>) -> Diag {
    Diag { line, col: None, end_line: None, end_col: None, severity: severity.into(), code: code.into(), message, data }
}

pub struct CheckOptions<'a> {
    pub branch: Option<&'a str>,
    pub opened: Option<&'a HashMap<String, String>>,
    pub lints: Option<LintConfig>,
}

/// Check a workbench without writing anything: parse errors, definitions that
/// moved under you, and a dry run of the patch a save would make (type errors,
/// dependents that would be left on an old version, holes). `dry` should be a
/// Codebase over an OverlayStore so the dry run never touches the real store.
pub async fn check_workbench(dry: &mut Codebase, text: &str, opts: &CheckOptions<'_>) -> crate::server::R<Vec<Diag>> {
    let doc = split_doc(text, opts.branch.unwrap_or("main"));
    let mut diags = vec![];
    for c in &doc.chunks {
        if let Some(e) = &c.error {
            diags.push(pos_diag(&doc, &e.to_json(), c.line));
        }
    }
    let ns = match dry.ns_hash_of(&doc.branch).await {
        Ok(h) => dry.get_ns(&h).await,
        Err(e) => Err(e),
    };
    let ns = match ns {
        Ok(ns) => ns,
        Err(e) => {
            diags.push(diag(0, "error", "branch", e.message(), None));
            return Ok(diags);
        }
    };
    dry.load_ns(&ns).await?;
    for c in &doc.chunks {
        if let Some(m) = &c.marker {
            let _ = dry.preload([&m.hash]).await;
        }
    }
    let planned = changed_chunks(dry, &ns, &doc, opts.opened);
    for s in stale_chunks(dry, &doc.branch, &ns, &doc, &planned).await? {
        let submitted = planned.iter().any(|p| doc.chunks[p.chunk].line == s.line || doc.chunks[p.chunk].marker.as_ref().map(|m| m.line) == Some(s.line));
        let severity = if submitted || s.yours.is_none() { "error" } else { "warning" };
        let tail = if s.yours.is_some() { " Saving your version will be refused until you take theirs or keep yours." } else { "" };
        diags.push(diag(s.line, severity, "moved", format!("{}{tail}", s.message), Some(json!({ "name": s.name, "yours": s.yours, "current": s.current }))));
    }
    let parseable: Vec<_> = planned.iter().filter(|p| doc.chunks[p.chunk].error.is_none()).cloned().collect();
    if parseable.is_empty() || parseable.len() != planned.len() {
        return Ok(diags);
    }
    let first = doc.chunks[parseable[0].chunk].line;
    let (source, renames) = patch_source(&doc, &parseable);
    let req = EditRequest { source: Some(source), renames, author: "dry-run".into(), intent: "check".into(), lints: opts.lints.clone(), ..Default::default() };
    match dry.compute_edit(&ns, &req).await {
        Ok(r) => {
            for w in &r.warnings {
                let mut d = pos_diag(&doc, w, first);
                d.severity = "warning".into();
                diags.push(d);
            }
            for t in &r.todos {
                diags.push(diag(
                    first,
                    "warning",
                    "todo",
                    format!("saving leaves {} on the old version: {}", t.name, t.error),
                    Some(json!({ "name": t.name })),
                ));
            }
            for h in &r.holes {
                let c = doc.chunks.iter().find(|c| c.name.as_deref() == Some(h.def.as_str()));
                let needle = format!("?{}", h.name);
                let hole_line = c.and_then(|c| doc.lines[c.line..c.end].iter().position(|l| l.contains(&needle)));
                let mut d = diag(c.map_or(0, |c| c.line + hole_line.unwrap_or(0)), "info", "hole", format!("hole ?{} needs a {}", h.name, h.ty), None);
                if let (Some(c), Some(hl)) = (c, hole_line) {
                    d.col = index_of(&doc.lines[c.line + hl], &needle);
                }
                diags.push(d);
            }
        }
        Err(e) => {
            let errs: Vec<Value> = match e.detail.get("errors").and_then(Value::as_array) {
                Some(a) => a.clone(),
                None => vec![e.to_json()],
            };
            for x in &errs {
                diags.push(pos_diag(&doc, x, first));
            }
        }
    }
    Ok(diags)
}

/// The patch source for the planned chunks: the document with every other line blanked, so error positions are document positions.
fn patch_source(doc: &WorkbenchDoc, planned: &[shadow_tools::workbench::Planned]) -> (String, Vec<(String, String)>) {
    let mut keep = vec![false; doc.lines.len()];
    for p in planned {
        let c = &doc.chunks[p.chunk];
        for k in keep.iter_mut().take(c.end).skip(c.doc_line) {
            *k = true;
        }
    }
    let source = doc.lines.iter().enumerate().map(|(i, l)| if keep[i] { l.as_str() } else { "" }).collect::<Vec<_>>().join("\n");
    let renames = planned
        .iter()
        .filter_map(|p| {
            let n = doc.chunks[p.chunk].name.as_ref()?;
            let f = p.from.as_ref()?;
            (f != n).then(|| (f.clone(), n.clone()))
        })
        .collect();
    (source, renames)
}
