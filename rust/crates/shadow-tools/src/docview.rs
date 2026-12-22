//! What `shadow doc`, the editor hover, the MCP tool `shadow_doc` and the Hub show
//! for a name: its signature and facts the compiler knows, its doc, its members'
//! docs, and for a namespace, the names under it with their summaries.
//!
//! One [`DocView`] feeds every renderer, so the terminal, Markdown and JSON forms
//! always say the same thing.

use serde::Serialize;
use serde_json::{Value, json};
use shadow_codebase::docs::{LinkTo, reverse};
use shadow_codebase::{Codebase, DocMap, DocPart, NsMap};
use shadow_core::ast::{Def, Type};
use shadow_core::error::ShadowError;
use shadow_core::short_hash;
use shadow_docs::{Block, Resolved};
use shadow_lang::core::{builtin_typedef, effect_info, is_eff_param, tables, written_builtin, written_builtins};
use shadow_lang::print::{print_def, print_type};

pub type Result<T> = std::result::Result<T, Box<ShadowError>>;

/// A link as a reader sees it today.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShownLink {
    pub name: String,
    /// "def", "member", "builtin", "type", "effect", "error", "lint" or "missing".
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

/// A doc, parsed, with its links resolved against a branch.
#[derive(Debug, Clone, PartialEq)]
pub struct ShownDoc {
    pub blocks: Vec<Block>,
    pub links: Vec<ShownLink>,
}

impl ShownDoc {
    fn resolved(&self, url: &dyn Fn(&ShownLink) -> Option<String>) -> impl Fn(usize) -> Resolved + '_ {
        let urls: Vec<Option<String>> = self.links.iter().map(url).collect();
        move |i| match self.links.get(i) {
            Some(l) => Resolved { name: l.name.clone(), url: urls[i].clone(), kind: l.kind.clone() },
            None => Resolved::default(),
        }
    }
    pub fn summary(&self) -> String {
        shadow_docs::summary(&self.blocks, &self.resolved(&|_| None))
    }
    /// A pinned library's doc as the app sees it: its guides are `<alias>.<guide>`, and its
    /// README `<alias>.README` (read with `shadow doc <alias>`).
    pub fn under_alias(mut self, alias: &str) -> Self {
        for l in self.links.iter_mut().filter(|l| l.kind == "guide") {
            l.name = format!("{alias}.{}", l.name);
        }
        self
    }
    /// The first level-one heading's text (a guide's title).
    pub fn title(&self) -> Option<String> {
        let h = shadow_docs::tree::title_block(&self.blocks)?.clone();
        let t = shadow_docs::plain(&[h], &self.resolved(&|_| None)).trim().to_string();
        (!t.is_empty()).then_some(t)
    }
    /// Says `> Deprecated: ...`.
    pub fn deprecated(&self) -> bool {
        shadow_docs::tree::is_deprecated(&self.blocks)
    }
    pub fn plain(&self) -> String {
        shadow_docs::plain(&self.blocks, &self.resolved(&|_| None))
    }
    pub fn markdown(&self, url: &dyn Fn(&ShownLink) -> Option<String>) -> String {
        shadow_docs::markdown(&self.blocks, &self.resolved(url))
    }
    pub fn html(&self, url: &dyn Fn(&ShownLink) -> Option<String>) -> String {
        shadow_docs::html(&self.blocks, &self.resolved(url))
    }
    pub fn terminal(&self, color: bool) -> String {
        shadow_docs::terminal(&self.blocks, &self.resolved(&|_| None), color)
    }
    pub fn json(&self, url: &dyn Fn(&ShownLink) -> Option<String>) -> Value {
        shadow_docs::to_json(&self.blocks, &self.resolved(url))
    }
    /// Flat blocks of styled spans, for pages that decode plain records (the Hub's).
    pub fn flat(&self) -> Value {
        shadow_docs::render::flat(&self.blocks, &self.resolved(&|_| None))
    }
}

/// A name under a namespace page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    pub name: String,
    pub kind: String,
    pub sig: String,
    pub summary: String,
}

/// A guide in a list: its name, title (its first heading) and first paragraph.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GuideItem {
    pub name: String,
    pub title: String,
    pub summary: String,
}

/// A branch's (or a library release's) guides, in reading order: as the README first links
/// them, then the rest by name. `prefix` goes before each name (`ui.` for a library's).
pub async fn guides_in(cb: &mut Codebase, ns: &NsMap, map: &DocMap, prefix: &str) -> Vec<GuideItem> {
    cb.preload_docs(map.front().cloned().collect()).await;
    let readme = match &map.readme {
        Some(h) => cb.get_doc(h).await.ok(),
        None => None,
    };
    let mut out = vec![];
    for g in map.guide_order(readme.as_ref()) {
        let Some(h) = map.guides.get(&g) else { continue };
        let Ok(o) = cb.get_doc(h).await else { continue };
        let name = format!("{prefix}{g}");
        let shown = show_part(cb, ns, &name, &o.part);
        out.push(GuideItem { title: shown.title().unwrap_or(g), summary: shown.summary(), name });
    }
    out
}

/// A README's summary: its first paragraph as one line of plain text, at most 280 characters.
pub fn readme_summary(readme: &ShownDoc) -> String {
    let s = readme.summary();
    if s.chars().count() <= 280 {
        return s;
    }
    let cut: String = s.chars().take(279).collect();
    format!("{}…", cut.trim_end())
}

#[derive(Debug, Clone)]
pub struct DocView {
    pub name: String,
    /// "fn", "type", "test", "table", "lib", "builtin", "builtin type", "builtin trait", "effect", "error", "lint" or "namespace".
    pub kind: String,
    pub hash: Option<String>,
    /// The signature, one line.
    pub sig: Option<String>,
    /// Effects the definition may perform, with whether each can be undone.
    pub effects: Vec<(String, bool)>,
    pub doc: Option<ShownDoc>,
    /// The doc was written for another version of the code.
    pub stale: bool,
    pub members: Vec<(String, ShownDoc)>,
    /// For a namespace: its page doc and the names under it.
    pub page: Option<ShownDoc>,
    pub items: Vec<Item>,
    /// A README (the workspace's, or a library's for its alias) and its guides in reading order.
    pub readme: Option<ShownDoc>,
    pub guides: Vec<GuideItem>,
}

fn kind_of(d: &Def) -> &'static str {
    match d {
        Def::Fn(_) => "fn",
        Def::Type(t) if t.effect => "effect",
        Def::Type(t) if t.trait_ => "trait",
        Def::Type(_) => "type",
        Def::Test(_) => "test",
        Def::Table(_) => "table",
        Def::Lib(_) => "lib",
    }
}

fn shown_link(cb: &Codebase, ns: &NsMap, rev: &std::collections::HashMap<&str, &str>, owner: &str, l: &shadow_codebase::DocLink) -> ShownLink {
    if let LinkTo::Guide { name } = &l.to {
        return ShownLink { name: name.clone(), kind: "guide".into(), hash: None };
    }
    let (kind, hash) = match &l.to {
        LinkTo::Def { h } => ("def", Some(h.clone())),
        LinkTo::Member { h, .. } => ("member", Some(h.clone())),
        LinkTo::Builtin { .. } => ("builtin", None),
        LinkTo::Type { .. } => ("type", None),
        LinkTo::Effect { .. } => ("effect", None),
        LinkTo::Error { .. } => ("error", None),
        LinkTo::Lint { .. } => ("lint", None),
        LinkTo::Guide { .. } => ("guide", None),
    };
    match cb.link_name(ns, rev, owner, l) {
        // Found by its old name after an edit: point at today's hash.
        Some(n) => {
            let hash = hash.map(|h| if kind == "def" { ns.get(&n).cloned().unwrap_or(h) } else { h });
            ShownLink { name: n, kind: kind.into(), hash }
        }
        // A definition gone from the branch: shown by the name it had, as missing.
        None => ShownLink { name: l.name.clone(), kind: "missing".into(), hash: None },
    }
}

/// Show a stored doc part of `owner` (a definition, page or guide) against a branch: links get
/// today's names.
pub fn show_part(cb: &Codebase, ns: &NsMap, owner: &str, part: &DocPart) -> ShownDoc {
    let rev = reverse(ns);
    let links = part.links.iter().map(|l| shown_link(cb, ns, &rev, owner, l)).collect();
    ShownDoc { blocks: shadow_docs::parse(&part.md), links }
}

/// Results of a part's examples, by code block: values for `show` examples, and a mark for checks.
pub type Results = std::collections::HashMap<String, std::result::Result<String, String>>;

/// The stored functions of every `show` example in a doc.
pub fn shown_hashes(obj: &shadow_codebase::DocObj) -> Vec<String> {
    std::iter::once(&obj.part).chain(obj.members.values()).flat_map(|p| p.examples.iter()).filter(|e| e.kind == "show").filter_map(|e| e.def.clone()).collect()
}

/// Show a stored part with its examples' values under their code blocks.
pub fn show_part_with(cb: &Codebase, ns: &NsMap, owner: &str, part: &DocPart, results: &Results) -> ShownDoc {
    let mut shown = show_part(cb, ns, owner, part);
    let mut per: std::collections::HashMap<usize, Vec<String>> = std::collections::HashMap::new();
    let several: std::collections::HashMap<usize, usize> = part.examples.iter().fold(Default::default(), |mut m, e| {
        *m.entry(e.block).or_default() += 1;
        m
    });
    for e in &part.examples {
        let Some(r) = e.def.as_ref().and_then(|h| results.get(h)) else { continue };
        let text = match r {
            Ok(v) => v.clone(),
            Err(m) => format!("error: {m}"),
        };
        // Several examples in one block: say which line each value is for.
        let line = if several.get(&e.block).copied().unwrap_or(0) > 1 { format!("{}  ⇒ {text}", e.code.trim()) } else { text };
        per.entry(e.block).or_default().push(line);
    }
    let joined = per.into_iter().map(|(k, v)| (k, v.join("\n"))).collect();
    shadow_docs::attach_results(&mut shown.blocks, &joined);
    shown
}

/// Show doc text that was never saved (a built-in's), resolving its links now.
pub fn show_text(cb: &Codebase, ns: &NsMap, owner: &str, md: &str) -> ShownDoc {
    let rev = reverse(ns);
    let written = shadow_docs::scan(md);
    let links = written
        .iter()
        .map(|w| match cb.resolve_link(ns, owner, &w.name) {
            Some(to) => shown_link(cb, ns, &rev, owner, &shadow_codebase::DocLink { name: w.name.clone(), to }),
            None => ShownLink { name: w.name.clone(), kind: "missing".into(), hash: None },
        })
        .collect();
    ShownDoc { blocks: shadow_docs::parse(&shadow_docs::encode(md, &written)), links }
}

fn builtin_sig(cb: &Codebase, ns: &NsMap, name: &str) -> Option<(String, Vec<(String, bool)>)> {
    let b = written_builtin(name)?;
    let names = cb.names(ns);
    let eff = match &b.sig {
        Type::Fn { eff, .. } => effects_in(eff),
        _ => vec![],
    };
    Some((format!("{name} : {}", print_type(&b.sig, &names, None, &[])), eff))
}

/// A type or trait that is built in: what it is, and its source.
fn builtin_type_sig(cb: &Codebase, ns: &NsMap, name: &str) -> Option<(&'static str, String)> {
    if tables().builtin_types.iter().any(|n| n == name) {
        return Some(("builtin type", format!("type {name}")));
    }
    let d = builtin_typedef(name)?;
    let kind = match (d.trait_, d.effect) {
        (true, _) => "builtin trait",
        (_, true) => "effect",
        _ => "builtin type",
    };
    Some((kind, print_def(name, &Def::Type(d.clone()), "", &cb.names(ns))))
}

fn effects_of(d: &Def) -> Vec<(String, bool)> {
    let Def::Fn(f) = d else { return vec![] };
    match &f.sig {
        Type::Fn { eff, .. } => effects_in(eff),
        _ => vec![],
    }
}

/// The effects of a function type that go by a name, and whether each can be undone: not those of
/// a function it is given.
fn effects_in(eff: &[String]) -> Vec<(String, bool)> {
    eff.iter().filter(|e| !is_eff_param(e)).filter_map(|e| Some((e.clone(), effect_info(e)?.reversible))).collect()
}

/// The items under a namespace prefix: the branch's names, then built-ins.
async fn items_under(cb: &mut Codebase, ns: &NsMap, map: &DocMap, prefix: &str) -> Result<Vec<Item>> {
    let p = format!("{prefix}.");
    let mut items = vec![];
    let names: Vec<(String, String)> = ns.iter().filter(|(n, _)| n.starts_with(&p)).map(|(n, h)| (n.clone(), h.clone())).collect();
    cb.preload(names.iter().map(|(_, h)| h)).await?;
    let docs = cb.docs_of(ns, map, names.iter().map(|(n, _)| n.clone()).collect()).await;
    cb.preload_docs(docs).await;
    for (n, h) in names {
        let d = cb.def(&h);
        let sig = cb.signature(ns, &n).await.unwrap_or_default();
        let sig = sig.split_once(" : ").map(|x| x.1.to_string()).unwrap_or(sig);
        let summary = match cb.find_doc(ns, map, &n).await? {
            Some(f) => show_part(cb, ns, &n, &f.obj.part).summary(),
            None => String::new(),
        };
        items.push(Item { name: n, kind: kind_of(&d).into(), sig, summary });
    }
    for (n, _) in written_builtins() {
        if n.starts_with(&p) && !ns.contains_key(n) {
            let sig = builtin_sig(cb, ns, n).map(|s| s.0.split_once(" : ").map(|x| x.1.to_string()).unwrap_or(s.0)).unwrap_or_default();
            let summary = builtin_doc(n).map(|md| show_text(cb, ns, n, md).summary()).unwrap_or_default();
            items.push(Item { name: n.into(), kind: "builtin".into(), sig, summary });
        }
    }
    Ok(items)
}

/// Prose for a built-in function or type, when it has some.
pub fn builtin_doc(name: &str) -> Option<&'static str> {
    shadow_lang::core::builtin_doc(name)
}

/// The values of the examples in `name`'s doc and page (computed once, then cached by hash).
async fn view_results(envs: &mut shadow_deploy::env::Environments, ns: &NsMap, map: &DocMap, name: &str) -> Results {
    let mut hs = vec![];
    if envs.cb.load_ns(ns).await.is_err() {
        return Results::new();
    }
    if name.is_empty() || name == shadow_codebase::docs::README {
        if let Some(h) = &map.readme
            && let Ok(o) = envs.cb.get_doc(h).await
        {
            hs.extend(shown_hashes(&o));
        }
    } else if let Ok(Some(m)) = envs.cb.lib_map_of(ns, name).await
        && let Some(h) = &m.readme
        && let Ok(o) = envs.cb.get_doc(h).await
    {
        hs.extend(shown_hashes(&o));
    }
    let q = envs.cb.lib_qualified(ns, name);
    for n in std::iter::once(name.to_string()).chain(q) {
        if let Ok(Some(f)) = envs.cb.find_doc(ns, map, &n).await {
            hs.extend(shown_hashes(&f.obj));
        }
        if let Ok(Some(h)) = envs.cb.find_page(ns, map, &n).await
            && let Ok(o) = envs.cb.get_doc(&h).await
        {
            hs.extend(shown_hashes(&o));
        }
        if let Ok(Some(h)) = envs.cb.find_guide(ns, map, &n).await
            && let Ok(o) = envs.cb.get_doc(&h).await
        {
            hs.extend(shown_hashes(&o));
        }
    }
    envs.doc_results(&hs).await
}

pub use shadow_libs::use_toolchain_docs;

/// Everything there is to show for `name` on a branch.
pub async fn doc_view(envs: &mut shadow_deploy::env::Environments, ns: &NsMap, map: &DocMap, name: &str) -> Result<DocView> {
    shadow_libs::use_toolchain_docs(&mut envs.cb).await?;
    let results = view_results(envs, ns, map, name).await;
    let cb = &mut envs.cb;
    cb.load_ns(ns).await?;
    // A library's own docs show its names as its users write them (`ui.page`).
    let aliased;
    let ns = if map.lib.is_some() {
        aliased = cb.docs_ns_of(ns, map);
        &aliased
    } else {
        ns
    };
    // `List.take` for `std.List.take`, when the branch has no name of its own like it.
    let qualified;
    let name = if !ns.contains_key(name)
        && !map.pages.contains_key(name)
        && let Some(q) = cb.lib_qualified(ns, name)
    {
        qualified = q;
        qualified.as_str()
    } else {
        name
    };
    let mut v = DocView {
        name: name.to_string(),
        kind: String::new(),
        hash: None,
        sig: None,
        effects: vec![],
        doc: None,
        stale: false,
        members: vec![],
        page: None,
        items: vec![],
        readme: None,
        guides: vec![],
    };
    // The front page: the README and the guides.
    if name.is_empty() || name == shadow_codebase::docs::README {
        v.kind = "readme".into();
        v.name = shadow_codebase::docs::README.into();
        if let Some(h) = map.readme.clone() {
            let o = cb.get_doc(&h).await?;
            let shown = show_part_with(cb, ns, shadow_codebase::docs::README, &o.part, &results);
            v.sig = shown.title();
            v.readme = Some(shown);
        }
        v.guides = guides_in(cb, ns, map, "").await;
        if v.readme.is_none() && v.guides.is_empty() {
            return Err(Box::new(ShadowError::simple("missing", "this branch has no README yet: write one and save it with `shadow edit README.md`")));
        }
        return Ok(v);
    }
    let page = match cb.find_page(ns, map, name).await? {
        Some(h) => Some(cb.get_doc(&h).await?),
        None => None,
    };
    if let Some(p) = &page {
        v.page = Some(show_part_with(cb, ns, name, &p.part, &results));
    }
    let has_items = ns.keys().any(|n| n.starts_with(&format!("{name}."))) || tables().builtins.iter().any(|(n, _)| n.starts_with(&format!("{name}.")));
    if ns.contains_key(name) || (shadow_core::hash::has_hash_prefix(name) || name.starts_with('#')) && cb.lookup(ns, name).await.is_ok() {
        let (n, h) = cb.lookup(ns, name).await?;
        cb.preload([h.as_str()]).await?;
        let d = cb.def(&h);
        v.name = n.clone();
        v.kind = kind_of(&d).into();
        v.sig = Some(cb.signature(ns, &n).await?);
        v.effects = effects_of(&d);
        if let Def::Lib(_) = &*d
            && let Some(m) = cb.lib_map_of(ns, &n).await?
        {
            if let Some(rh) = &m.readme {
                let o = cb.get_doc(rh).await?;
                v.readme = Some(show_part_with(cb, ns, &n, &o.part, &results).under_alias(&n));
            }
            v.guides = guides_in(cb, ns, &m, &format!("{n}.")).await;
        }
        v.hash = Some(h);
        if let Some(f) = cb.find_doc(ns, map, &n).await? {
            v.stale = f.stale;
            if !f.obj.part.md.is_empty() {
                v.doc = Some(show_part_with(cb, ns, &n, &f.obj.part, &results));
            }
            v.members = f.obj.members.iter().map(|(m, p)| (m.clone(), show_part_with(cb, ns, &format!("{n}.{m}"), p, &results))).collect();
        }
    } else if let Some((sig, eff)) = builtin_sig(cb, ns, name) {
        v.kind = "builtin".into();
        v.sig = Some(sig);
        v.effects = eff;
        v.doc = builtin_doc(name).map(|md| show_text(cb, ns, name, md));
    } else if let Some(info) = effect_info(name).filter(|_| tables().effects.iter().any(|(n, _)| n == name)) {
        v.kind = "effect".into();
        v.sig = Some(format!("effect {name}{}", if info.reversible { "" } else { " (irreversible)" }));
        v.doc = Some(show_text(cb, ns, name, &info.doc));
    } else if let Some((kind, sig)) = builtin_type_sig(cb, ns, name) {
        v.kind = kind.into();
        v.sig = Some(sig);
        v.doc = builtin_doc(name).map(|md| show_text(cb, ns, name, md));
    } else if let Some(text) = shadow_lang::diagnostics::explain(name) {
        let lint = shadow_lang::diagnostics::index().lints.iter().any(|(n, _)| n == name);
        v.kind = if lint { "lint" } else { "error" }.into();
        let (title, body) = text.split_once("\n\n").unwrap_or((&text, ""));
        v.sig = Some(title.to_string());
        v.doc = Some(show_text(cb, ns, name, body));
    } else if page.is_none()
        && !has_items
        && let Some(h) = cb.find_guide(ns, map, name).await?
    {
        let g = cb.get_doc(&h).await?;
        let mut shown = show_part_with(cb, ns, name, &g.part, &results);
        // A pinned library's guide (`ui.getting-started`): its links to guides are the library's.
        if !map.guides.contains_key(name)
            && let Some((alias, _)) = name.split_once('.')
        {
            shown = shown.under_alias(alias);
        }
        v.kind = "guide".into();
        v.sig = Some(shown.title().unwrap_or_else(|| name.to_string()));
        v.doc = Some(shown);
        return Ok(v);
    } else if page.is_none() && !has_items {
        let mut known: Vec<String> = ns.keys().cloned().collect();
        known.extend(written_builtins().map(|(n, _)| n.to_string()));
        known.extend(map.pages.keys().cloned());
        known.extend(map.guides.keys().cloned());
        let close = shadow_lang::resolve::suggest(name, &known);
        let hint = if close.is_empty() { String::new() } else { format!(" Did you mean {}?", close.join(" or ")) };
        return Err(Box::new(ShadowError::simple("missing", format!("nothing named {name} has docs or a definition here.{hint}"))));
    }
    if page.is_some() || has_items {
        if v.kind.is_empty() {
            v.kind = "namespace".into();
        }
        v.items = items_under(cb, ns, map, name).await?;
    }
    Ok(v)
}

impl DocView {
    /// For a terminal: signature, facts, doc, members, then the names under it.
    pub fn terminal(&self, color: bool) -> String {
        if self.kind == "guide" {
            return self.doc.as_ref().map(|d| d.terminal(color)).unwrap_or_default();
        }
        let bold = |s: &str| if color { format!("\x1b[1m{s}\x1b[0m") } else { s.to_string() };
        let dim = |s: &str| if color { format!("\x1b[2m{s}\x1b[0m") } else { s.to_string() };
        let guides = |out: &mut Vec<String>| {
            if !self.guides.is_empty() {
                out.push(String::new());
                out.push(bold("Guides"));
                for g in &self.guides {
                    out.push(format!("  {}  {}", g.title, dim(&format!("shadow doc {}", g.name))));
                }
            }
        };
        if self.kind == "readme" {
            let mut out = vec![];
            if let Some(r) = &self.readme {
                out.push(r.terminal(color));
            }
            guides(&mut out);
            return out.join("\n").trim_start().to_string();
        }
        let mut out = vec![];
        out.push(bold(self.sig.as_deref().unwrap_or(&self.name)));
        let mut facts = vec![self.kind.clone()];
        for (e, rev) in &self.effects {
            facts.push(if *rev { e.clone() } else { format!("{e} ⚠ irreversible") });
        }
        if let Some(h) = &self.hash {
            facts.push(format!("#{}", short_hash(h).trim_start_matches('#')));
        }
        if self.stale {
            facts.push("⚠ doc written for another version".into());
        }
        out.push(dim(&facts.join(" · ")));
        if let Some(r) = &self.readme {
            out.push(String::new());
            out.push(r.terminal(color));
        }
        guides(&mut out);
        if let Some(p) = &self.page {
            out.push(String::new());
            out.push(p.terminal(color));
        }
        match &self.doc {
            Some(d) => {
                out.push(String::new());
                out.push(d.terminal(color));
            }
            None if self.page.is_none() && self.items.is_empty() && self.readme.is_none() => {
                out.push(String::new());
                out.push(dim("(no doc yet)"));
            }
            None => {}
        }
        if self.kind == "fn" && !self.members.is_empty() {
            out.push(String::new());
            out.push(dim("Parameters"));
        }
        for (m, d) in &self.members {
            out.push(String::new());
            out.push(bold(m));
            for line in d.terminal(color).lines() {
                out.push(format!("  {line}"));
            }
        }
        if !self.items.is_empty() {
            out.push(String::new());
            let w = self.items.iter().map(|i| i.name.chars().count()).max().unwrap_or(0).min(32);
            for i in &self.items {
                let s = if i.summary.is_empty() { dim(&i.sig) } else { i.summary.clone() };
                out.push(format!("  {:w$}  {s}", i.name));
            }
        }
        out.join("\n")
    }

    /// The name to ask the language's guide for, where it explains a type, trait or effect that is
    /// built in.
    pub fn in_guide(&self) -> Option<&str> {
        let built_in = self.hash.is_none() && ["builtin type", "builtin trait", "effect"].contains(&self.kind.as_str());
        (built_in && crate::guide::says(&self.name)).then_some(&self.name)
    }

    /// Markdown, for editor hovers, `page.md` and agents. `url` gives links a target.
    /// Says `> Deprecated: ...`.
    pub fn deprecated(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.deprecated())
    }

    /// A whole page as Markdown: its name as the title, then [`DocView::markdown`]. A guide
    /// brings its own title.
    pub fn page_markdown(&self, url: &dyn Fn(&ShownLink) -> Option<String>) -> String {
        if self.kind == "guide" || self.kind == "readme" {
            return format!("{}\n", self.markdown(url).trim_end());
        }
        format!("# {}\n\n{}\n", self.name, self.markdown(url))
    }

    pub fn markdown(&self, url: &dyn Fn(&ShownLink) -> Option<String>) -> String {
        if self.kind == "guide" {
            return self.doc.as_ref().map(|d| d.markdown(url)).unwrap_or_default();
        }
        let guides = |out: &mut Vec<String>| {
            if !self.guides.is_empty() {
                let rows: Vec<String> = self
                    .guides
                    .iter()
                    .map(|g| format!("- {} (`{}`){}", g.title, g.name, if g.summary.is_empty() { String::new() } else { format!(": {}", g.summary) }))
                    .collect();
                out.push(format!("Guides:\n\n{}", rows.join("\n")));
            }
        };
        if self.kind == "readme" {
            let mut out = vec![];
            if let Some(r) = &self.readme {
                out.push(r.markdown(url));
            }
            guides(&mut out);
            return out.join("\n\n");
        }
        let mut out = vec![];
        if let Some(s) = &self.sig {
            out.push(format!("```shadow\n{s}\n```"));
        }
        let mut facts = vec![];
        for (e, rev) in &self.effects {
            facts.push(if *rev { format!("`{e}`") } else { format!("`{e}` ⚠ irreversible") });
        }
        if self.stale {
            facts.push("⚠ doc written for another version".into());
        }
        if !facts.is_empty() {
            out.push(facts.join(" · "));
        }
        if let Some(r) = &self.readme {
            out.push(r.markdown(url));
        }
        guides(&mut out);
        if let Some(p) = &self.page {
            out.push(p.markdown(url));
        }
        if let Some(d) = &self.doc {
            out.push(d.markdown(url));
        }
        if self.kind == "fn" && !self.members.is_empty() {
            let rows: Vec<String> = self.members.iter().map(|(m, d)| format!("- `{m}`: {}", d.markdown(url).replace('\n', "\n  "))).collect();
            out.push(format!("**Parameters**\n\n{}", rows.join("\n")));
        } else {
            for (m, d) in &self.members {
                out.push(format!("**{m}**: {}", d.markdown(url)));
            }
        }
        if !self.items.is_empty() {
            let rows: Vec<String> =
                self.items.iter().map(|i| format!("- `{}`{}", i.name, if i.summary.is_empty() { String::new() } else { format!(": {}", i.summary) })).collect();
            out.push(rows.join("\n"));
        }
        out.join("\n\n")
    }

    pub fn json(&self, url: &dyn Fn(&ShownLink) -> Option<String>) -> Value {
        json!({
            "name": self.name,
            "kind": self.kind,
            "hash": self.hash,
            "sig": self.sig,
            "effects": self.effects.iter().map(|(e, r)| json!({ "name": e, "reversible": r })).collect::<Vec<_>>(),
            "stale": self.stale,
            "deprecated": self.deprecated(),
            "doc": self.doc.as_ref().map(|d| d.json(url)),
            "summary": self.doc.as_ref().map(|d| d.summary()),
            "markdown": self.doc.as_ref().map(|d| d.markdown(url)),
            "members": self.members.iter().map(|(m, d)| json!({ "name": m, "doc": d.json(url), "markdown": d.markdown(url) })).collect::<Vec<_>>(),
            "page": self.page.as_ref().map(|d| d.json(url)),
            "items": self.items,
            "readme": self.readme.as_ref().map(|d| d.json(url)),
            "readmeMarkdown": self.readme.as_ref().map(|d| d.markdown(url)),
            "guides": self.guides,
        })
    }
}

/// A problem with the docs on a branch.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocProblem {
    pub name: String,
    /// "stale" or "dangling".
    pub kind: String,
    pub message: String,
}

/// Stale docs and links whose target is gone, for `shadow doc --check`.
pub async fn check_docs(cb: &mut Codebase, ns: &NsMap, map: &DocMap) -> Result<Vec<DocProblem>> {
    let mut out = vec![];
    cb.preload_docs(map.docs().cloned().collect()).await;
    // Each doc as it is listed, and what its links are looked up beside.
    let targets: Vec<(String, String, String)> = map
        .names
        .iter()
        .map(|(n, e)| (n.clone(), n.clone(), e.doc.clone()))
        .chain(map.pages.iter().map(|(n, h)| (format!("doc {n}"), n.clone(), h.clone())))
        .chain(map.guides.iter().map(|(n, h)| (format!("guide {n}"), n.clone(), h.clone())))
        .chain(map.readme.iter().map(|h| ("README".to_string(), "README".to_string(), h.clone())))
        .collect();
    for (name, owner, h) in targets {
        let obj = cb.get_doc(&h).await?;
        if let Some(e) = map.names.get(&name)
            && e.for_.as_ref() != ns.get(&name)
        {
            out.push(DocProblem { name: name.clone(), kind: "stale".into(), message: format!("{name} changed after its doc was written") });
        }
        let members = obj.members.iter().map(|(m, p)| (format!("{owner}.{m}"), p));
        for (owner, part) in std::iter::once((owner.clone(), &obj.part)).chain(members) {
            for l in show_part(cb, ns, &owner, part).links {
                if l.kind == "missing" {
                    out.push(DocProblem { name: name.clone(), kind: "dangling".into(), message: format!("{name} links to {}, which is gone", l.name) });
                }
                if l.kind == "guide" && !map.has_guide(&l.name) {
                    out.push(DocProblem {
                        name: name.clone(),
                        kind: "dangling".into(),
                        message: format!("{name} links to the guide {}.md, which hasn't been saved (`shadow edit docs/{}.md`)", l.name, l.name),
                    });
                }
            }
        }
    }
    Ok(out)
}
