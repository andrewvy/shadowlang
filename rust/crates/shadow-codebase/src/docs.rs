//! Docs beside the code.
//!
//! A `///` block becomes a doc object stored by its own hash (`docs/<hash>`), and
//! a branch's doc map ties names to doc objects. The map has its own pointer,
//! `refs/docs/<branch>`, beside the branch's namespace pointer, so a definition's
//! hash never changes when its doc does, and fixing a typo is not a code change:
//! no patch, no promote, no approval.
//!
//! Each map entry records the definition hash its doc was written for. When the
//! code changes and the doc doesn't (the definition was saved without a `///`
//! block), the doc is stale until it is written again. A dependency change that
//! only gives a definition a new hash (propagation) carries the doc along.
//!
//! Links are resolved on save: to a definition by hash, or to a built-in, an
//! effect, an error code or a lint by name. A link to a definition keeps the name
//! it was written with too, so it is found again after the target is edited.

use crate::offer::remembered;
use crate::{CbResult, Codebase, Naming, NsMap, PatchOp, err, err_with, obj, store_err};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_core::ast::Def;
use shadow_core::error::{DiagParts, Help, Pos, ShadowError, Span};
use shadow_core::{hash_of, short_hash};
use shadow_lang::parser::can_define;
use shadow_lang::surface::{DocTarget, SourceDoc};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// What a named link points at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum LinkTo {
    /// A definition in the codebase (or a library export).
    Def {
        h: String,
    },
    /// A field, variant or operation of a type, trait or effect.
    Member {
        h: String,
        member: String,
    },
    /// A built-in function, such as `List.length`.
    Builtin {
        name: String,
    },
    /// A built-in type, such as `Response`.
    Type {
        name: String,
    },
    Effect {
        name: String,
    },
    /// An error code, such as `S0314`.
    Error {
        code: String,
    },
    Lint {
        name: String,
    },
    /// A guide of the same branch (or the README): `[Getting started](getting-started.md)`.
    Guide {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocLink {
    /// The name as written when the doc was saved.
    pub name: String,
    pub to: LinkTo,
}

/// Doc text with its links: the stored form of one `///` block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocPart {
    /// CommonMark with each link as `[](shadow:i)` or `[label](shadow:i)`.
    pub md: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<DocLink>,
    /// The Shadowlang code blocks, checked on save.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<Example>,
}

/// A code example in a doc, checked against the branch when the doc was saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Example {
    /// Which Shadowlang code block of the doc it is in (counting from 0).
    pub block: usize,
    /// The code (a block can hold several examples, one per line).
    pub code: String,
    /// "test": an assertion, run by `shadow test` (a stored test, by hash).
    /// "show": an expression whose value is shown under it (a stored function, by hash).
    /// "check": code that needs effects; typechecked only.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub def: Option<String>,
}

/// The name examples are checked under. Never added to a branch.
const EXAMPLE: &str = "_shadowDocExample";

/// Docs as written in one edit, built and checked: definitions' and pages' docs (None removes one).
#[derive(Debug, Clone, Default)]
pub struct BuiltDocs {
    pub defs: IndexMap<String, Option<DocObj>>,
    pub pages: IndexMap<String, Option<DocObj>>,
    pub guides: IndexMap<String, Option<DocObj>>,
    /// Each name this edit declares: whether it is written `pub`.
    pub visibility: IndexMap<String, bool>,
}

/// A stored doc: a definition's (or a namespace page's) text and its members' texts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocObj {
    pub v: u32,
    #[serde(flatten)]
    pub part: DocPart,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub members: IndexMap<String, DocPart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocEntry {
    pub doc: String,
    /// The definition hash the doc was written for.
    #[serde(rename = "for", default, skip_serializing_if = "Option::is_none")]
    pub for_: Option<String>,
}

/// A branch's docs: definitions by name, and namespace pages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocMap {
    pub v: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, DocEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pages: BTreeMap<String, String>,
    /// Guides by name (`docs/intro.md` is `intro`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guides: BTreeMap<String, String>,
    /// The README: the branch's front page (`README.md`), a doc like a guide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
    /// The library this branch is published as (`shadowlang/ui`), when it is one. Its docs may
    /// then write its own names as its users do, under the library's alias (`ui.page`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lib: Option<String>,
    /// The names written `pub`: what the branch exports when it is published as a library.
    /// Kept here, beside the code like its docs, so making a name public never changes a hash.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub public: BTreeSet<String>,
}

impl DocMap {
    /// The hash it is stored under; empty for a branch that has no docs.
    pub fn hash(&self) -> String {
        if *self == (DocMap { v: 1, ..Default::default() }) { String::new() } else { hash_of(&serde_json::to_value(self).expect("doc map json")) }
    }
}

/// The guide name that is the README.
pub const README: &str = "README";

/// Can a guide have this name? It is a file's: `docs/getting-started.md` is `getting-started`.
pub fn is_guide(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// What a branch's docs say with `DocMap::lib`, among the names of what changed in them.
pub const LIBRARY: &str = "library name";

/// The alias a library is pinned under by default: the part of its name after the owner, in
/// camel case (`acme/rate-limit` is `rateLimit`).
pub fn lib_alias(name: &str) -> String {
    let last = name.rsplit('/').next().unwrap_or(name);
    let mut out = String::new();
    let mut up = false;
    for c in last.chars() {
        if c == '-' {
            up = true;
        } else if up && (c.is_ascii_lowercase() || c.is_ascii_digit()) {
            out.push(c.to_ascii_uppercase());
            up = false;
        } else {
            if up {
                out.push('-');
            }
            up = false;
            out.push(c);
        }
    }
    out
}

/// What docs are checked against besides the namespace: the alias the branch's own names have
/// in its docs (`ui` for shadowlang/ui).
#[derive(Debug, Clone, Default)]
pub struct DocCtx {
    pub alias: Option<String>,
}

impl DocMap {
    /// Every doc object the map names: definitions', pages, guides and the README.
    pub fn docs(&self) -> impl Iterator<Item = &String> {
        self.names.values().map(|e| &e.doc).chain(self.pages.values()).chain(self.front())
    }

    /// The docs of a front page: the guides and the README.
    pub fn front(&self) -> impl Iterator<Item = &String> {
        self.guides.values().chain(&self.readme)
    }

    /// Whether a guide link's target is here: a guide, or `README` when there is one.
    pub fn has_guide(&self, name: &str) -> bool {
        if name == README { self.readme.is_some() } else { self.guides.contains_key(name) }
    }

    /// The guides in reading order: as the README first links them, then the rest by name.
    pub fn guide_order(&self, readme: Option<&DocObj>) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        if let Some(r) = readme {
            for l in &r.part.links {
                if let LinkTo::Guide { name } = &l.to
                    && self.guides.contains_key(name)
                    && !out.contains(name)
                {
                    out.push(name.clone());
                }
            }
        }
        out.extend(self.guides.keys().filter(|g| !out.contains(g)).cloned().collect::<Vec<_>>());
        out
    }
}

/// The namespace docs are checked against: the branch's names, and for a library, each of its
/// own names again under its alias (`ui.page` for `page`), unless that name is taken.
/// The aliased names come first, so a doc shows a link by the name its readers write.
/// `skip` leaves a name out of the aliases (pinned libraries, trait impls).
pub fn docs_ns(ns: &NsMap, alias: Option<&str>, skip: &dyn Fn(&str, &str) -> bool) -> NsMap {
    let Some(a) = alias.filter(|a| !a.is_empty() && !ns.contains_key(*a)) else { return ns.clone() };
    let mut out = NsMap::new();
    let mut written = ns.written().clone();
    for (n, h) in ns {
        let under = format!("{a}.{n}");
        if skip(n, h) || ns.contains_key(&under) {
            continue;
        }
        if let Some(w) = ns.written().get(n) {
            written.insert(under.clone(), w.clone());
        }
        out.insert(under, h.clone());
    }
    for (n, h) in ns {
        out.entry(n.clone()).or_insert_with(|| h.clone());
    }
    out.set_written(written);
    out.friends = ns.friends().clone();
    out.alias = Some(a.to_string());
    out
}

impl Codebase {
    /// Names a library's docs don't write under its alias: what it pins (`css.px` stays
    /// `css.px`), and trait impls, which have no name to write and must stay one impl.
    fn skip_in_docs_ns(&self, ns: &NsMap, n: &str, h: &str) -> bool {
        self.in_library(ns, n) || self.try_def(h).is_some_and(|d| matches!(&*d, Def::Fn(t) if t.impl_.is_some()))
    }

    /// Is this name a pinned library's (its alias, or a name under it)?
    fn in_library(&self, ns: &NsMap, name: &str) -> bool {
        let head = name.split('.').next().unwrap_or(name);
        ns.get(head).is_some_and(|h| self.is_lib_hash(h))
    }

    /// The namespace a branch's docs are read against: for a library (its doc map names it),
    /// its own names under its alias too, shown first.
    pub fn docs_ns_of(&self, ns: &NsMap, map: &DocMap) -> NsMap {
        match map.lib.as_deref() {
            Some(l) => docs_ns(ns, Some(&lib_alias(l)), &|n, h| self.skip_in_docs_ns(ns, n, h)),
            None => ns.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsPtr {
    pub v: u32,
    pub map: String,
    pub seq: u64,
    /// By other branches: what both said when this one was made from it, or when they were last
    /// merged. A merge brings what one of them says otherwise since (`offer`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub since: BTreeMap<String, Agreed>,
}

/// The docs that two branches had in common.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreed {
    pub map: String,
    /// The other branch's `seq` by then: of two moments of one branch, which was first.
    pub seq: u64,
}

pub const DOCS_REF: &str = "refs/docs/";

/// What saving docs changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DocsSaved {
    /// Names (and `doc` pages) whose doc was written, changed or removed.
    pub changed: Vec<String>,
    /// Definitions that changed while their doc did not.
    pub stale: Vec<String>,
}

/// A doc as read: the map entry and the object.
#[derive(Debug, Clone)]
pub struct FoundDoc {
    pub name: String,
    pub hash: String,
    pub obj: DocObj,
    /// The doc was written for another version of the definition.
    pub stale: bool,
}

fn is_error_code(s: &str) -> bool {
    s.len() == 5 && s.starts_with('S') && s[1..].chars().all(|c| c.is_ascii_digit())
}

fn members_of(d: &Def) -> Vec<String> {
    match d {
        Def::Type(t) => t.record.iter().flatten().map(|(n, _)| n.clone()).chain(t.variants.iter().flatten().map(|(n, _)| n.clone())).collect(),
        // A function's parameters: `[twice.n]`.
        Def::Fn(t) => match &t.body.k {
            shadow_core::ast::ExprKind::Lam { params, .. } => params.iter().map(|p| p.n.clone()).collect(),
            _ => vec![],
        },
        _ => vec![],
    }
}

/// Where in the source a byte offset of a doc's text is.
fn pos_in(doc: &SourceDoc, at: usize) -> Pos {
    let before = &doc.text[..at.min(doc.text.len())];
    let line = before.matches('\n').count() as u32;
    let col = before.rsplit('\n').next().map(|l| l.encode_utf16().count() as u32).unwrap_or(0);
    // A `///` line's text starts after the slashes and a space; a guide's at its file's start.
    let skip = if matches!(doc.target, DocTarget::Guide { .. }) { 0 } else { 4 };
    Pos::new(doc.pos.line + line, doc.pos.col + skip + col)
}

/// A content-addressed object's JSON, if it hashes to its key.
fn checked(body: &str, h: &str, what: &str) -> CbResult<Value> {
    let v: Value = serde_json::from_str(body).map_err(|_| err("integrity", format!("{what} {} is not JSON", short_hash(h))))?;
    if !shadow_core::hash::hashes_to(h, &v) {
        return Err(err("integrity", format!("{what} {} in the store does not hash to its key; refusing to load it", short_hash(h))));
    }
    ShadowError::check_form(&v, 1, format!("{what} {}", short_hash(h)))?;
    Ok(v)
}

impl Codebase {
    // ---------- storage ----------

    pub async fn docs_ptr(&self, branch: &str) -> CbResult<Option<(DocsPtr, String)>> {
        let o = self.store.get(&format!("{DOCS_REF}{branch}")).await.map_err(store_err)?;
        match o {
            None => Ok(None),
            Some(o) => {
                let unreadable = |e: serde_json::Error| err("integrity", format!("docs for '{branch}' are unreadable: {e}"));
                let v: Value = serde_json::from_str(&o.body).map_err(unreadable)?;
                ShadowError::check_form(&v, 1, format!("the list of docs for '{branch}'"))?;
                Ok(Some((serde_json::from_value(v).map_err(unreadable)?, o.etag)))
            }
        }
    }

    pub async fn get_doc_map(&mut self, h: &str) -> CbResult<DocMap> {
        let body = self.get_content(&format!("docmaps/{h}"), h, "doc map").await?;
        let mut map: DocMap = serde_json::from_value(body).map_err(|e| err("integrity", format!("doc map {} is unreadable: {e}", short_hash(h))))?;
        // Anyone who may write to the store can make one. No save gives a page or a guide another name.
        map.pages.retain(|name, _| can_define(name));
        map.guides.retain(|name, _| is_guide(name));
        Ok(map)
    }

    /// A branch's doc map (empty when it has no docs yet).
    pub async fn doc_map(&mut self, branch: &str) -> CbResult<DocMap> {
        match self.docs_ptr(branch).await? {
            Some((p, _)) => self.get_doc_map(&p.map).await,
            None => Ok(DocMap { v: 1, ..Default::default() }),
        }
    }

    pub async fn get_doc(&mut self, h: &str) -> CbResult<DocObj> {
        let body = self.get_content(&format!("docs/{h}"), h, "doc").await?;
        serde_json::from_value(body).map_err(|e| err("integrity", format!("doc {} is unreadable: {e}", short_hash(h))))
    }

    /// Read these docs together, so that [`Codebase::get_doc`] finds them in memory: a page of a
    /// library shows one for each name. One that can't be read is left for `get_doc` to report.
    pub async fn preload_docs(&mut self, hashes: Vec<String>) {
        let missing: BTreeSet<String> = hashes.into_iter().map(|h| format!("docs/{h}")).filter(|k| self.known_doc(k).is_none()).collect();
        let keys: Vec<String> = missing.into_iter().collect();
        for (key, body) in keys.iter().zip(self.store.get_bodies(&keys).await) {
            if let Ok(Some(body)) = body
                && let Ok(v) = checked(&body, &key["docs/".len()..], "doc")
            {
                self.doc_cache.insert(key.clone(), v);
            }
        }
    }

    /// The docs of these names of a branch (a pinned library's included), for
    /// [`Codebase::preload_docs`]; names without one are left out.
    pub async fn docs_of(&mut self, ns: &NsMap, map: &DocMap, names: Vec<String>) -> Vec<String> {
        let mut out = vec![];
        for n in names {
            if let Ok(Some(e)) = self.doc_entry(ns, map, &n).await {
                out.push(e.doc);
            }
        }
        out
    }

    /// A doc object or doc map that is in memory.
    fn known_doc(&self, key: &str) -> Option<&Value> {
        self.doc_cache.get(key).or_else(|| self.on_shelf(|s| s.docs.get(key)))
    }

    async fn get_content(&mut self, key: &str, h: &str, what: &str) -> CbResult<Value> {
        if let Some(v) = self.known_doc(key) {
            return Ok(v.clone());
        }
        let o = self.store.get(key).await.map_err(store_err)?;
        let Some(o) = o else { return Err(err("missing", format!("{what} {} is not in the store", short_hash(h)))) };
        let v = checked(&o.body, h, what)?;
        self.doc_cache.insert(key.to_string(), v.clone());
        Ok(v)
    }

    fn put_content(&mut self, prefix: &str, v: Value) -> String {
        let h = hash_of(&v);
        let key = format!("{prefix}{h}");
        if !self.doc_cache.contains_key(&key) {
            self.put_object(key.clone(), serde_json::to_string(&v).expect("doc json"));
            self.doc_cache.insert(key, v);
        }
        h
    }

    pub fn put_doc(&mut self, d: &DocObj) -> String {
        self.put_content("docs/", serde_json::to_value(d).expect("doc json"))
    }

    pub fn put_doc_map(&mut self, m: &DocMap) -> String {
        self.put_content("docmaps/", serde_json::to_value(m).expect("doc map json"))
    }

    /// The doc for a name on a branch, if it has one. A pinned library's names
    /// (`std.List.take`) find their docs in the library release's doc map.
    pub async fn find_doc(&mut self, ns: &NsMap, map: &DocMap, name: &str) -> CbResult<Option<FoundDoc>> {
        let Some(e) = self.doc_entry(ns, map, name).await? else { return Ok(None) };
        let obj = self.get_doc(&e.doc).await?;
        let stale = matches!((&e.for_, ns.get(name)), (Some(f), Some(h)) if f != h);
        Ok(Some(FoundDoc { name: name.into(), hash: e.doc, obj, stale }))
    }

    /// The `doc Name` page for a name, a pinned library's (`std.List`) included.
    pub async fn find_page(&mut self, ns: &NsMap, map: &DocMap, name: &str) -> CbResult<Option<String>> {
        if let Some(h) = map.pages.get(name) {
            return Ok(Some(h.clone()));
        }
        let Some((alias, rest)) = name.split_once('.') else { return Ok(None) };
        let Some(h) = ns.get(alias).cloned() else { return Ok(None) };
        let release = match &*self.get_def(&h).await? {
            Def::Lib(l) => l.release.clone(),
            _ => return Ok(None),
        };
        Ok(self.lib_doc_map(&release).await?.and_then(|m| m.pages.get(rest).cloned()))
    }

    /// A guide by name; `std.intro` is a pinned library's.
    pub async fn find_guide(&mut self, ns: &NsMap, map: &DocMap, name: &str) -> CbResult<Option<String>> {
        if let Some(h) = map.guides.get(name) {
            return Ok(Some(h.clone()));
        }
        let Some((alias, rest)) = name.split_once('.') else { return Ok(None) };
        let Some(h) = ns.get(alias).cloned() else { return Ok(None) };
        let release = match &*self.get_def(&h).await? {
            Def::Lib(l) => l.release.clone(),
            _ => return Ok(None),
        };
        Ok(self.lib_doc_map(&release).await?.and_then(|m| m.guides.get(rest).cloned()))
    }

    /// A pinned library's doc map, by its alias (`ui`).
    pub async fn lib_map_of(&mut self, ns: &NsMap, alias: &str) -> CbResult<Option<Arc<DocMap>>> {
        let Some(h) = ns.get(alias).cloned() else { return Ok(None) };
        let release = match &*self.get_def(&h).await? {
            Def::Lib(l) => l.release.clone(),
            _ => return Ok(None),
        };
        self.lib_doc_map(&release).await
    }

    /// A name's entry in the branch's doc map, or in the pinned library's it comes from.
    async fn doc_entry(&mut self, ns: &NsMap, map: &DocMap, name: &str) -> CbResult<Option<DocEntry>> {
        if let Some(e) = map.names.get(name) {
            return Ok(Some(e.clone()));
        }
        let Some((alias, rest)) = name.split_once('.') else { return Ok(None) };
        let Some(h) = ns.get(alias) else { return Ok(None) };
        let h = h.clone();
        let release = match &*self.get_def(&h).await? {
            Def::Lib(l) => l.release.clone(),
            _ => return Ok(None),
        };
        Ok(self.lib_doc_map(&release).await?.and_then(|m| m.names.get(rest).cloned()))
    }

    /// A library release's doc map: the one this process has for it (the toolchain's std),
    /// else the one its release record names.
    pub async fn lib_doc_map(&mut self, release: &str) -> CbResult<Option<Arc<DocMap>>> {
        if let Some(m) = self.on_shelf(|s| s.lib_docs.get(release)) {
            return Ok(Some(m.clone()));
        }
        if let Some(m) = self.lib_docs.get(release) {
            return Ok(m.clone());
        }
        let m = match self.store.get(&format!("releases/{release}")).await.map_err(store_err)? {
            Some(o) => {
                let v: Value = serde_json::from_str(&o.body).unwrap_or(Value::Null);
                match v["release"]["docs"].as_str() {
                    Some(d) if shadow_core::hash::hashes_to(release, &v["release"]) => Some(Arc::new(self.get_doc_map(d).await?)),
                    _ => None,
                }
            }
            None => None,
        };
        self.lib_docs.insert(release.to_string(), m.clone());
        Ok(m)
    }

    /// Every object a doc map needs, as (key, JSON): the map itself, its docs, and the
    /// definitions behind its examples.
    pub async fn doc_objects(&mut self, map: &str) -> CbResult<(Vec<(String, Value)>, Vec<String>)> {
        let m = self.get_doc_map(map).await?;
        let key = format!("docmaps/{map}");
        let mut out = vec![(key.clone(), self.get_content(&key, map, "doc map").await?)];
        let mut defs = vec![];
        let hashes: BTreeSet<String> = m.docs().cloned().collect();
        self.preload_docs(hashes.iter().cloned().collect()).await;
        for h in hashes {
            let o = self.get_doc(&h).await?;
            for p in std::iter::once(&o.part).chain(o.members.values()) {
                defs.extend(p.examples.iter().filter_map(|e| e.def.clone()));
            }
            out.push((format!("docs/{h}"), serde_json::to_value(&o).expect("doc json")));
        }
        Ok((out, defs))
    }

    /// Move a branch's doc pointer to `map`, if it is still at `prev` (by etag). Returns whether it moved.
    async fn move_docs(&mut self, branch: &str, map: &DocMap, prev: Option<(&DocsPtr, &str)>) -> CbResult<bool> {
        let h = self.put_doc_map(map);
        self.flush().await?;
        let since = prev.map(|p| p.0.since.clone()).unwrap_or_default();
        let next = DocsPtr { v: 1, map: h, seq: prev.map_or(0, |p| p.0.seq + 1), since };
        let moved = self
            .store
            .put_if_match(&format!("{DOCS_REF}{branch}"), &serde_json::to_string(&next).expect("ptr json"), prev.map(|p| p.1))
            .await
            .map_err(store_err)?;
        Ok(moved.is_some())
    }

    /// Apply a change to a branch's doc map, retrying on a concurrent change.
    pub async fn update_docs(&mut self, branch: &str, f: &mut (dyn FnMut(&mut Codebase, &DocMap) -> CbResult<DocMap> + Send)) -> CbResult<DocMap> {
        for _ in 0..20 {
            let cur = self.docs_ptr(branch).await?;
            let base = match &cur {
                Some((p, _)) => self.get_doc_map(&p.map).await?,
                None => DocMap { v: 1, ..Default::default() },
            };
            let next = f(self, &base)?;
            if next == base {
                return Ok(base);
            }
            if self.move_docs(branch, &next, cur.as_ref().map(|(p, e)| (p, e.as_str()))).await? {
                return Ok(next);
            }
        }
        Err(err("contention", format!("the docs of branch '{branch}' are too contended; try again")))
    }

    /// Give a new branch the docs of the one it was forked from.
    pub async fn fork_docs(&mut self, from: &str, to: &str) -> CbResult<()> {
        let p = match self.docs_ptr(from).await? {
            Some((p, _)) => p,
            // Both know from here on that there were none.
            None => {
                let map = self.put_doc_map(&DocMap { v: 1, ..Default::default() });
                self.flush().await?;
                DocsPtr { v: 1, map, seq: 0, since: BTreeMap::new() }
            }
        };
        let since = remembered(&p.since, from, Agreed { map: p.map.clone(), seq: p.seq });
        let next = DocsPtr { v: 1, map: p.map, seq: 0, since };
        self.store.put_if_match(&format!("{DOCS_REF}{to}"), &serde_json::to_string(&next).expect("ptr json"), None).await.map_err(store_err)?;
        Ok(())
    }

    // ---------- links ----------

    /// What a name in a doc links to, looked up as written, then beside `owner` (`[drop]` in
    /// `List.take`'s doc is `List.drop`), then among the built-ins, effects, error codes and lints.
    pub fn resolve_link(&self, ns: &NsMap, owner: &str, name: &str) -> Option<LinkTo> {
        let tries = self.link_tries(ns, owner, name);
        for t in &tries {
            if let Some(h) = ns.get(t) {
                return Some(LinkTo::Def { h: h.clone() });
            }
            if let Some(i) = t.rfind('.') {
                let (parent, member) = (&t[..i], &t[i + 1..]);
                if let Some(h) = ns.get(parent)
                    && let Some(d) = self.try_def(h)
                    && members_of(&d).iter().any(|m| m == member)
                {
                    return Some(LinkTo::Member { h: h.clone(), member: member.into() });
                }
            }
        }
        let b = shadow_lang::core::tables();
        if b.effects.iter().any(|(n, _)| n == name) {
            return Some(LinkTo::Effect { name: name.into() });
        }
        if b.builtins.iter().any(|(n, _)| n == name) {
            return Some(LinkTo::Builtin { name: name.into() });
        }
        if b.builtin_types.iter().any(|n| n == name) || b.typedefs.iter().any(|(n, _)| n == name) {
            return Some(LinkTo::Type { name: name.into() });
        }
        let ix = shadow_lang::diagnostics::index();
        if is_error_code(name) && ix.errors.iter().any(|(c, _)| c == name) {
            return Some(LinkTo::Error { code: name.into() });
        }
        if ix.lints.iter().any(|(n, _)| n == name) {
            return Some(LinkTo::Lint { name: name.into() });
        }
        None
    }

    /// The names a link is looked up as, in order (see [`Codebase::resolve_link`]).
    fn link_tries(&self, ns: &NsMap, owner: &str, name: &str) -> Vec<String> {
        let mut tries = vec![name.to_string()];
        let mut prefix = owner;
        while let Some(i) = prefix.rfind('.') {
            prefix = &prefix[..i];
            tries.push(format!("{prefix}.{name}"));
        }
        // A type's own members: `[Circle]` in `Shape`'s doc.
        tries.push(format!("{owner}.{name}"));
        // A library's export without its alias: `[List.take]` for `std.List.take`.
        if let Some(q) = self.lib_qualified(ns, name) {
            tries.push(q);
        }
        tries
    }

    /// `name` under a pinned library's alias, when exactly that name is there (`std.List.take`).
    pub fn lib_qualified(&self, ns: &NsMap, name: &str) -> Option<String> {
        ns.iter().filter(|(_, h)| self.try_def(h).is_some_and(|d| matches!(*d, Def::Lib(_)))).map(|(a, _)| format!("{a}.{name}")).find(|q| ns.contains_key(q))
    }

    /// The name a link in `owner`'s doc shows today, None when its target is gone. Several names
    /// can hold the code it was written for, so it is the name it was written with where that
    /// still holds it, or was changed since; a definition that was renamed is found by its hash.
    /// A pinned library's docs only ever mean a library's code, whatever this branch has under
    /// the same names.
    pub fn link_name(&self, ns: &NsMap, rev: &HashMap<&str, &str>, owner: &str, l: &DocLink) -> Option<String> {
        let (h, member) = match &l.to {
            LinkTo::Def { h } => (h, None),
            LinkTo::Member { h, member } => (h, Some(member.as_str())),
            LinkTo::Builtin { name } | LinkTo::Type { name } | LinkTo::Effect { name } | LinkTo::Lint { name } => return Some(name.clone()),
            LinkTo::Error { code } => return Some(code.clone()),
            LinkTo::Guide { name } => return Some(format!("{}{name}", shadow_docs::GUIDE)),
        };
        let mut tries = self.link_tries(ns, owner, &l.name);
        let alias = self.in_library(ns, owner).then(|| owner.split('.').next().unwrap_or(owner));
        if let Some(a) = alias {
            // Its docs write its own names under the alias it suggests (`text.x` in acme/text).
            if let Some(Def::Lib(lib)) = ns.get(a).and_then(|h| self.try_def(h)).as_deref()
                && let Some(own) = lib.name.rsplit('/').next().and_then(|suggested| l.name.strip_prefix(suggested)?.strip_prefix('.'))
            {
                tries.insert(0, format!("{a}.{own}"));
            }
            tries.retain(|t| self.in_library(ns, t));
        }
        let defs = || {
            tries.iter().filter_map(|t| match member {
                Some(m) => t.strip_suffix(m)?.strip_suffix('.'),
                None => Some(t.as_str()),
            })
        };
        let changed = || defs().find(|n| ns.contains_key(*n));
        let found = defs().find(|n| ns.get(*n) == Some(h)).or_else(|| match alias {
            Some(a) => {
                let named = |of: &dyn Fn(&str) -> bool| ns.iter().find(|(n, x)| *x == h && of(n)).map(|(n, _)| n.as_str());
                let own = |n: &str| n.strip_prefix(a).is_some_and(|r| r.starts_with('.'));
                named(&own).or_else(|| named(&|n| self.in_library(ns, n))).or_else(changed)
            }
            None => changed().or_else(|| rev.get(h.as_str()).copied()),
        })?;
        let n = ns.shown(found);
        Some(member.map_or_else(|| n.to_string(), |m| format!("{n}.{m}")))
    }

    /// Build the stored form of one `///` block, checking every link and example.
    async fn doc_part(&mut self, ns: &NsMap, owner: &str, doc: &SourceDoc, text: &str) -> CbResult<DocPart> {
        // A link to a member (`[twice.n]`) reads the definition it belongs to.
        let mut parents: Vec<String> = vec![];
        for w in shadow_docs::scan(text) {
            for t in self.link_tries(ns, owner, &w.name) {
                if let Some(h) = t.rfind('.').and_then(|i| ns.get(&t[..i])) {
                    parents.push(h.clone());
                }
            }
        }
        self.load_shallow(parents).await?;
        let mut part = self.doc_links(ns, owner, doc, text)?;
        let blocks: Vec<shadow_docs::CodeBlock> = shadow_docs::code_blocks(text).into_iter().filter(|c| c.is_shadow()).collect();
        for (i, b) in blocks.iter().enumerate() {
            if b.code.trim().is_empty() {
                continue;
            }
            let found = self.examples_in(ns, &b.code).await.map_err(|e| {
                err_with(
                    "check",
                    format!("an example in the doc for `{owner}` does not check: {}", e.message()),
                    obj(&[("def", json!(owner)), ("example", json!(b.code)), ("error", e.to_json())]),
                    DiagParts::default()
                        .id("S1003")
                        .span(Span::new(doc.pos, doc.pos))
                        .label("in this doc")
                        .help(vec![Help::msg("fix the example, or give its code block a language other than Shadowlang (```text) to show it unchecked")]),
                )
            })?;
            part.examples.extend(found.into_iter().map(|(code, kind, def)| Example { block: i, code, kind, def }));
        }
        Ok(part)
    }

    /// Check one code block's examples: the whole block as one, or each line on its own when the
    /// block is several expressions. Each is (code, kind, stored definition).
    async fn examples_in(&mut self, ns: &NsMap, code: &str) -> CbResult<Vec<(String, String, Option<String>)>> {
        let parses = |c: &str| shadow_lang::parse_program(&format!("test {EXAMPLE} {{\n{c}\n}}")).is_ok();
        let mut groups: Vec<String> = vec![];
        if parses(code) {
            groups.push(code.to_string());
        } else {
            let mut cur = String::new();
            for line in code.lines() {
                if line.trim().is_empty() && cur.is_empty() {
                    continue;
                }
                if !cur.is_empty() {
                    cur.push('\n');
                }
                cur.push_str(line);
                if parses(&cur) {
                    groups.push(std::mem::take(&mut cur));
                }
            }
            if !cur.trim().is_empty() {
                // Report the parse error of what is left.
                shadow_lang::parse_program(&format!("test {EXAMPLE} {{\n{cur}\n}}"))?;
            }
        }
        let mut out = vec![];
        for g in groups {
            let (kind, def) = self.example(ns, &g).await?;
            out.push((g, kind, def));
        }
        Ok(out)
    }

    async fn check_example(&mut self, ns: &NsMap, src: String) -> CbResult<crate::Edited> {
        let quiet = shadow_lang::lint::LintConfig {
            levels: Some(shadow_lang::lint::GROUPS.iter().map(|g| (g.0.to_string(), shadow_lang::lint::Level::Allow)).collect()),
            allow: None,
        };
        let req = crate::EditRequest { source: Some(src), author: "docs".into(), intent: "doc example".into(), lints: Some(quiet), ..Default::default() };
        self.compute_edit(ns, &req).await
    }

    /// One example: an assertion becomes a stored test; an expression a stored function whose
    /// value is shown (its type found with a hole); one that needs effects is only checked.
    async fn example(&mut self, ns: &NsMap, code: &str) -> CbResult<(String, Option<String>)> {
        let decls = shadow_lang::parse_program(&format!("test {EXAMPLE} {{\n{code}\n}}"))?;
        let assertion = match decls.first() {
            Some(shadow_lang::surface::Decl::Test { body, .. }) => is_assertion(body),
            _ => false,
        };
        if assertion {
            let r = self.check_example(ns, format!("test {EXAMPLE} {{\n{code}\n}}")).await?;
            return Ok(("test".into(), r.ns.get(EXAMPLE).cloned()));
        }
        let probe = self.check_example(ns, format!("test {EXAMPLE} {{\n  let shadowDocValue = {{\n{code}\n}};\n  shadowDocValue == ?shown\n}}")).await;
        let ty = match probe {
            Ok(r) => r.holes.iter().find(|h| h.name == "shown").map(|h| h.ty.clone()),
            // No equality for the value (a function, say): it still has to check.
            Err(_) => {
                self.check_example(ns, format!("test {EXAMPLE} {{\n  let shadowDocValue = {{\n{code}\n}};\n  true\n}}")).await?;
                None
            }
        };
        let Some(ty) = ty else { return Ok(("check".into(), None)) };
        match self.check_example(ns, format!("fn {EXAMPLE}(): {ty} {{\n{code}\n}}")).await {
            Ok(r) => Ok(("show".into(), r.ns.get(EXAMPLE).cloned())),
            // It performs effects (or its type has no written form): checked, not run.
            Err(_) => Ok(("check".into(), None)),
        }
    }

    /// The links of one `///` block, checked.
    fn doc_links(&self, ns: &NsMap, owner: &str, doc: &SourceDoc, text: &str) -> CbResult<DocPart> {
        let written = shadow_docs::scan(text);
        let mut links = vec![];
        for w in &written {
            // A guide may be linked before it is saved (a README and its guides link each other):
            // `shadow doc --check` and `shadow lib publish` find links to guides that never came.
            if let Some(g) = w.name.strip_prefix(shadow_docs::GUIDE) {
                links.push(DocLink { name: w.name.clone(), to: LinkTo::Guide { name: g.to_string() } });
                continue;
            }
            let Some(to) = self.resolve_link(ns, owner, &w.name) else {
                let mut known: Vec<String> = ns.keys().cloned().collect();
                let b = shadow_lang::core::tables();
                known.extend(b.builtins.iter().map(|(n, _)| n.clone()));
                known.extend(b.effects.iter().map(|(n, _)| n.clone()));
                known.extend(b.builtin_types.iter().cloned());
                let close = shadow_lang::resolve::suggest(&w.name, &known);
                let start = pos_in(doc, w.range.start);
                let end = pos_in(doc, w.range.end);
                let mut help = vec![];
                if !close.is_empty() {
                    help.push(Help::msg(format!("did you mean {}?", close.iter().map(|c| format!("`[{c}]`")).collect::<Vec<_>>().join(" or "))));
                }
                help.push(Help::msg(format!("to show it without a link, write `` `[{}]` ``", w.name)));
                return Err(err_with(
                    "check",
                    format!("the doc for `{owner}` links to `{}`, which does not exist", w.name),
                    obj(&[("def", json!(owner)), ("name", json!(w.name)), ("suggestions", json!(close))]),
                    DiagParts::default()
                        .id("S1002")
                        .span(Span::new(start, end))
                        .label("no definition, built-in, effect or error code has this name")
                        .help(help),
                ));
            };
            links.push(DocLink { name: w.name.clone(), to });
        }
        Ok(DocPart { md: shadow_docs::encode(text, &written), links, examples: vec![] })
    }

    /// Build and check the docs written in an edit, against the namespace after it.
    pub async fn build_docs(&mut self, ns: &NsMap, written: &[SourceDoc], ctx: &DocCtx) -> CbResult<BuiltDocs> {
        // A library's docs write its names as its users do: `ui.page` for `page`.
        let aliased;
        let ns = if ctx.alias.is_some() {
            // Which names are impls or pinned libraries is read from their definitions (always
            // loaded when the index describes the namespace).
            if !self.covers(ns) {
                for h in ns.values() {
                    if self.try_def(h).is_none() {
                        self.get_def(h).await?;
                    }
                }
            }
            aliased = docs_ns(ns, ctx.alias.as_deref(), &|n, h| self.skip_in_docs_ns(ns, n, h));
            &aliased
        } else {
            ns
        };

        // Each definition's own doc, and its members' docs by member name.
        type Docs<'a> = (Option<&'a SourceDoc>, Vec<(&'a str, &'a SourceDoc)>);
        let mut by_def: IndexMap<String, Docs> = IndexMap::new();
        let mut pages: Vec<&SourceDoc> = vec![];
        for d in written {
            match &d.target {
                DocTarget::Def { name } => by_def.entry(name.clone()).or_default().0 = Some(d),
                DocTarget::Member { name, member } => by_def.entry(name.clone()).or_default().1.push((member.as_str(), d)),
                DocTarget::Page { .. } | DocTarget::Guide { .. } => pages.push(d),
            }
        }
        let mut out = BuiltDocs::default();
        for (name, (main, members)) in &by_def {
            let mut obj = DocObj { v: 1, ..Default::default() };
            if let Some(d) = main {
                let t = d.text.trim().to_string();
                obj.part = self.doc_part(ns, name, d, &t).await?;
            }
            for (member, d) in members {
                let t = d.text.trim().to_string();
                if !t.is_empty() {
                    let owner = format!("{name}.{member}");
                    let p = self.doc_part(ns, &owner, d, &t).await?;
                    obj.members.insert(member.to_string(), p);
                }
            }
            let empty = obj.part.md.is_empty() && obj.members.is_empty();
            out.defs.insert(name.clone(), (!empty).then_some(obj));
        }
        for d in pages {
            let (name, guide) = match &d.target {
                DocTarget::Page { name } => (name, false),
                DocTarget::Guide { name } => (name, true),
                _ => continue,
            };
            let t = d.text.trim().to_string();
            let obj = if t.is_empty() { None } else { Some(DocObj { v: 1, part: self.doc_part(ns, name, d, &t).await?, members: IndexMap::new() }) };
            if guide {
                out.guides.insert(name.clone(), obj);
            } else {
                out.pages.insert(name.clone(), obj);
            }
        }
        Ok(out)
    }

    /// The doc map after an edit: written docs replace old ones, renames and deletes carry
    /// over, and a definition that only got a new hash from a dependency keeps a fresh doc.
    pub fn next_doc_map(&mut self, ns: &NsMap, base: &DocMap, built: &BuiltDocs, ops: &[PatchOp]) -> CbResult<(DocMap, DocsSaved)> {
        let mut m = base.clone();
        m.v = 1;
        let mut saved = DocsSaved::default();
        for op in ops {
            match op {
                PatchOp::Rename { from, to, .. } => {
                    if let Some(e) = m.names.remove(from) {
                        m.names.insert(to.clone(), e);
                    }
                    if m.public.remove(from) {
                        m.public.insert(to.clone());
                    }
                }
                PatchOp::Delete { name, .. } => {
                    if m.names.remove(name).is_some() {
                        saved.changed.push(name.clone());
                    }
                    m.public.remove(name);
                }
                PatchOp::Propagate { name, from, to } => {
                    if let Some(e) = m.names.get_mut(name)
                        && e.for_.as_deref() == Some(from.as_str())
                    {
                        e.for_ = Some(to.clone());
                    }
                }
                PatchOp::Add { .. } | PatchOp::Replace { .. } | PatchOp::Open { .. } | PatchOp::Close { .. } => {}
            }
        }
        // A name this edit adds shows as added already; only a change to an existing name's
        // visibility is worth a line of its own.
        let added: HashSet<&str> = ops.iter().filter_map(|o| if let PatchOp::Add { name, .. } = o { Some(name.as_str()) } else { None }).collect();
        let rewritten: HashSet<&str> = ops.iter().filter_map(|o| if let PatchOp::Replace { name, .. } = o { Some(name.as_str()) } else { None }).collect();
        for (name, public) in &built.visibility {
            let changed = if *public { m.public.insert(name.clone()) } else { m.public.remove(name) };
            if changed && !added.contains(name.as_str()) {
                saved.changed.push(format!("{} {name}", if *public { "pub" } else { "private" }));
            }
        }
        for (name, obj) in &built.defs {
            match obj {
                // An empty `///` removes the doc.
                None => {
                    if m.names.remove(name).is_some() {
                        saved.changed.push(name.clone());
                    }
                }
                Some(o) => {
                    let entry = DocEntry { doc: self.put_doc(o), for_: ns.get(name).cloned() };
                    // The same words beside code that this edit changes are no change of theirs.
                    let as_it_was = m.names.get(name).is_some_and(|e| e.doc == entry.doc && (e.for_ == entry.for_ || rewritten.contains(name.as_str())));
                    if !as_it_was {
                        saved.changed.push(name.clone());
                    }
                    m.names.insert(name.clone(), entry);
                }
            }
        }
        for (name, obj) in &built.pages {
            match obj {
                None => {
                    if m.pages.remove(name).is_some() {
                        saved.changed.push(format!("doc {name}"));
                    }
                }
                Some(o) => {
                    let h = self.put_doc(o);
                    if m.pages.get(name) != Some(&h) {
                        saved.changed.push(format!("doc {name}"));
                    }
                    m.pages.insert(name.clone(), h);
                }
            }
        }
        for (_, obj) in built.guides.iter().filter(|(n, _)| n.as_str() == README) {
            let h = obj.as_ref().map(|o| self.put_doc(o));
            if m.readme != h {
                saved.changed.push(README.into());
            }
            m.readme = h;
        }
        for (name, obj) in built.guides.iter().filter(|(n, _)| n.as_str() != README) {
            match obj {
                None => {
                    if m.guides.remove(name).is_some() {
                        saved.changed.push(format!("guide {name}"));
                    }
                }
                Some(o) => {
                    let h = self.put_doc(o);
                    if m.guides.get(name) != Some(&h) {
                        saved.changed.push(format!("guide {name}"));
                    }
                    m.guides.insert(name.clone(), h);
                }
            }
        }
        // Edited definitions whose doc was not written again.
        for op in ops {
            if let PatchOp::Replace { name, .. } = op
                && !built.defs.contains_key(name)
                && let Some(e) = m.names.get(name)
                && e.for_.as_ref() != ns.get(name)
            {
                saved.stale.push(name.clone());
            }
        }
        m.names.retain(|n, _| ns.contains_key(n));
        Ok((m, saved))
    }

    /// The `///` text for a definition, as source lines (with today's link names), and its
    /// members' texts. Empty when it has no doc.
    pub async fn doc_source(&mut self, ns: &NsMap, map: &DocMap, name: &str) -> CbResult<Option<(String, IndexMap<String, String>)>> {
        let Some(f) = self.find_doc(ns, map, name).await? else { return Ok(None) };
        Ok(Some(self.texts(ns, &reverse(ns), name, &f.obj)))
    }

    /// The text of the page or guide `name` that is stored as `hash`, as its source says it.
    pub async fn page_source(&mut self, ns: &NsMap, name: &str, hash: &str) -> CbResult<String> {
        let doc = self.get_doc(hash).await?;
        Ok(self.part_source(ns, &reverse(ns), name, &doc.part))
    }

    /// A version of the code for [`Codebase::documented`], with its docs where there are any to
    /// show.
    pub fn with_its_docs<'a>(&self, ns: &'a NsMap, docs: Option<&'a DocMap>) -> Documented<'a> {
        Documented { naming: self.naming(ns), docs: docs.map(|m| (m, reverse(ns))) }
    }

    /// [`Codebase::source`] as [`Codebase::view_with_docs`] has it, for someone who reviews many names
    /// of one version and has loaded its code (`load_ns`) and their docs (`preload_docs`). A doc
    /// that isn't there is said to be missing, and those of members that aren't there show too.
    pub fn documented(&self, v: &Documented, name: &str) -> String {
        let text = self.source(&v.naming, name);
        let Some((map, rev)) = v.docs.as_ref().filter(|_| !text.is_empty()) else { return text };
        let text = with_visibility(text, map.public.contains(name));
        let Some(e) = map.names.get(name) else { return text };
        let Some(doc) = self.known_doc(&format!("docs/{}", e.doc)).and_then(|d| DocObj::deserialize(d).ok()) else {
            return shadow_docs::with_docs(&text, &format!("(the doc {} can't be read)", short_hash(&e.doc)), &IndexMap::new());
        };
        let (doc, members) = self.texts(v.naming.ns, rev, name, &doc);
        shadow_docs::with_all_docs(&text, &doc, &members)
    }

    /// What a doc says of a definition, and of its members.
    fn texts(&self, ns: &NsMap, rev: &HashMap<&str, &str>, name: &str, doc: &DocObj) -> (String, IndexMap<String, String>) {
        let members = doc.members.iter().map(|(k, p)| (k.clone(), self.part_source(ns, rev, &format!("{name}.{k}"), p))).collect();
        (self.part_source(ns, rev, name, &doc.part), members)
    }

    fn part_source(&self, ns: &NsMap, rev: &HashMap<&str, &str>, owner: &str, p: &DocPart) -> String {
        shadow_docs::decode(&p.md, &|i| p.links.get(i).map(|l| self.link_name(ns, rev, owner, l).unwrap_or_else(|| l.name.clone())).unwrap_or_default())
    }

    /// A definition's printed source with its docs above it and above its members.
    pub async fn view_with_docs(&mut self, ns: &NsMap, map: &DocMap, name_or_hash: &str) -> CbResult<String> {
        let text = self.view(ns, name_or_hash).await?;
        let (name, _) = self.lookup(ns, name_or_hash).await?;
        let text = with_visibility(text, map.public.contains(&name));
        let Some((doc, members)) = self.doc_source(ns, map, &name).await? else { return Ok(text) };
        Ok(shadow_docs::with_docs(&text, &doc, &members))
    }
}

/// One version of the code, to print names of it as their source says them.
pub struct Documented<'a> {
    pub naming: Naming<'a>,
    /// Its docs, and the first name of each hash.
    docs: Option<(&'a DocMap, HashMap<&'a str, &'a str>)>,
}

/// A printed definition as its source says it: `pub ` in front when the name is exported, below
/// the attributes of a table. Every view that can be edited and saved again prints it, or saving
/// would make it private.
pub fn with_visibility(text: String, public: bool) -> String {
    if !public {
        return text;
    }
    let at = if text.starts_with("#[") { text.find("\ntable ").map_or(0, |i| i + 1) } else { 0 };
    format!("{}pub {}", &text[..at], &text[at..])
}

/// Hash to first name, for showing links with today's names.
pub fn reverse(ns: &NsMap) -> HashMap<&str, &str> {
    let mut rev = HashMap::new();
    for (n, h) in ns {
        rev.entry(h.as_str()).or_insert(n.as_str());
    }
    rev
}

/// Whether an example's last expression is a check (`==`, `!=`, or such checks joined by `&&`).
fn is_assertion(body: &shadow_lang::surface::SExpr) -> bool {
    use shadow_lang::surface::SExprKind;
    let e = match &body.kind {
        SExprKind::Block { result: Some(r), .. } => r,
        SExprKind::Block { result: None, .. } => return false,
        _ => body,
    };
    fn check(e: &shadow_lang::surface::SExpr) -> bool {
        match &e.kind {
            SExprKind::Binop { op, l, r } if op == "&&" => check(l) && check(r),
            SExprKind::Binop { op, .. } => op == "==" || op == "!=",
            SExprKind::Block { result: Some(r), stmts } if stmts.is_empty() => check(r),
            _ => false,
        }
    }
    check(e)
}
