//! Navigation queries for humans: the questions
//! people ask when they are looking for code, answered exactly from the store.
//!
//!   find by name        notes.add, "add", "nadd"
//!   find by type        : Text -> Option<Note>      (like Hoogle / Unison's find)
//!   find by effect      !Net                         (who can change things elsewhere, and through what)
//!   find by route       GET /links/42                (what handles this request, in which environment)

use crate::collate::locale_cmp;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, Naming, NsMap};
use shadow_core::ast::{Def, ExprKind, Type, TypeDef};
use shadow_core::error::{DiagParts, ShadowError};
use shadow_core::hash::utf16_cmp;
use shadow_core::short_hash;
use shadow_core::text::counted;
use shadow_deploy::env::{Environments, behind};
use shadow_deploy::records::EnvRecord;
use shadow_lang::core::{
    covers, eff_base, eff_head, granted_effects, is_builtin_type, library_table, signal_type, table_eff, tables, typedef_key, walk_expr, written_builtins,
    written_name,
};
use shadow_lang::parser::parse_type;
use shadow_lang::print::{Names, print_sig, print_type};
use shadow_lang::resolve::suggest;
use shadow_lang::surface::SType;
use shadow_runtime::router::{FALLBACK, Routing, route_request};
use std::collections::{BTreeSet, HashMap};

pub type Error = Box<ShadowError>;
pub type Result<T> = std::result::Result<T, Error>;

fn usage(message: impl Into<String>) -> Error {
    Box::new(ShadowError::simple("usage", message))
}

/// A question about a name that nothing has, and what it may stand for.
fn unknown(message: String, meant: &[String]) -> Error {
    let mut detail = Map::new();
    detail.insert("suggestions".into(), json!(meant));
    Box::new(ShadowError::new("usage", message, None, detail, DiagParts::default()))
}

/// What a name that nothing has may stand for: the names it is the beginning of, or else the nearest.
fn meant(text: &str, known: &[String]) -> Vec<String> {
    let starts = |n: &String| n.rsplit('.').next().unwrap_or(n).to_lowercase().starts_with(&text.to_lowercase());
    let begun: Vec<String> = known.iter().filter(|n| starts(n)).take(5).cloned().collect();
    if begun.is_empty() { suggest(text, known) } else { begun }
}

/// A number as JavaScript prints it: whole numbers without a fraction.
pub fn js_number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 { json!(f as i64) } else { json!(f) }
}

/// `s.padEnd(n)`, counting UTF-16 code units as JavaScript does.
pub fn pad_end(s: &str, n: usize) -> String {
    let len = s.encode_utf16().count();
    if len >= n { s.to_string() } else { format!("{s}{}", " ".repeat(n - len)) }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: String,
    /// None for builtins.
    pub hash: Option<String>,
    /// fn, test, type, table, lib or builtin.
    pub kind: String,
    /// Rendered signature, e.g. `fn(Text) -> Option<Note> / {Db}`.
    pub sig: String,
    /// Lower is better.
    pub score: f64,
    /// Why it matched, in words.
    pub why: Option<String>,
}

impl Hit {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), json!(self.name));
        if let Some(h) = &self.hash {
            m.insert("hash".into(), json!(h));
        }
        m.insert("kind".into(), json!(self.kind));
        m.insert("sig".into(), json!(self.sig));
        m.insert("score".into(), js_number(self.score));
        if let Some(w) = &self.why {
            m.insert("why".into(), json!(w));
        }
        Value::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouteHit {
    pub env: String,
    pub route: String,
    pub name: String,
    pub hash: Option<String>,
    /// true: pinned by the last promote and serving now. false: configured, not promoted yet (resolved on the branch).
    pub live: bool,
    /// Definitions reachable from the handler, by name. Not worked out for a route that is only `near`.
    pub reaches: Vec<String>,
    /// A route change configured but not promoted yet: added, removed or changed.
    pub staged: Option<String>,
    /// For a staged change: the definition the route will point at.
    pub staged_name: Option<String>,
    /// It doesn't answer the path asked for, which is only a part of this route's.
    pub near: bool,
}

impl RouteHit {
    /// What answers the path or, when nothing does, the routes it is a part of.
    pub fn nearest(mut hits: Vec<RouteHit>) -> Vec<RouteHit> {
        if hits.iter().any(|h| !h.near) {
            hits.retain(|h| !h.near);
        }
        hits
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("env".into(), json!(self.env));
        m.insert("route".into(), json!(self.route));
        m.insert("name".into(), json!(self.name));
        m.insert("hash".into(), json!(self.hash));
        m.insert("live".into(), json!(self.live));
        m.insert("reaches".into(), json!(self.reaches));
        if let Some(s) = &self.staged {
            m.insert("staged".into(), json!(s));
            if let Some(n) = &self.staged_name {
                m.insert("stagedName".into(), json!(n));
            }
        }
        Value::Object(m)
    }
}

/// How a route stands: live, and any change waiting for the next promote.
pub fn route_status(h: &RouteHit) -> String {
    let live = if h.live { format!("live {}", h.hash.as_deref().map(short_hash).unwrap_or_default()).trim().to_string() } else { "not live".into() };
    match h.staged.as_deref() {
        Some("added") => format!("{live}; staged: goes live at the next promote"),
        Some("removed") => format!("{live}; staged removal: gone at the next promote"),
        Some("changed") => format!("{live}; staged: points at {} after the next promote", h.staged_name.as_deref().unwrap_or("")),
        _ => live,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Query {
    Name(String),
    Type(String),
    Effect(String),
    Route { method: Option<String>, path: String },
}

/// One search box for everything:
///   ": Text -> Option<Note>" or anything with "->"   search by type
///   "!Net"                                            search by effect
///   "GET /links/42" or "/links"                       search by route
///   anything else                                     search by name
pub fn parse_query(q: &str) -> Query {
    let s = q.trim();
    if let Some(t) = s.strip_prefix(':') {
        return Query::Type(t.trim().into());
    }
    if let Some(e) = s.strip_prefix('!') {
        return Query::Effect(e.trim().into());
    }
    // /^(GET|POST|PUT|DELETE|PATCH)\s+(\S+)$/i
    if let Some(i) = s.find(char::is_whitespace) {
        let (m, rest) = (&s[..i], s[i..].trim_start());
        if ["GET", "POST", "PUT", "DELETE", "PATCH"].iter().any(|x| x.eq_ignore_ascii_case(m)) && !rest.is_empty() && !rest.contains(char::is_whitespace) {
            return Query::Route { method: Some(m.to_uppercase()), path: rest.into() };
        }
    }
    if s.starts_with('/') {
        return Query::Route { method: None, path: s.into() };
    }
    if s.contains("->") {
        return Query::Type(s.into());
    }
    Query::Name(s.into())
}

fn kind_of(d: &Def) -> &'static str {
    match d {
        Def::Fn(_) => "fn",
        Def::Test(_) => "test",
        Def::Type(_) => "type",
        Def::Table(_) => "table",
        Def::Lib(_) => "lib",
    }
}

fn has_letter(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

/// The score of a name that only has the letters asked for somewhere, in order.
const LOOSE: f64 = 5.0;
/// What is added to the score of a library's name, and of a built-in one: the project's own come first.
const IN_LIBRARY: f64 = 0.25;
const BUILT_IN: f64 = 0.75;

/// Whether `q` is put together from the beginnings of some of a name's words, in order: `chro`
/// and `crr` find `chat.roomRow`.
fn begins(name: &str, q: &[char]) -> bool {
    // Which first parts of `q` the words so far make, and the ones the word being read goes on with.
    let mut made = vec![false; q.len() + 1];
    made[0] = !q.is_empty();
    let mut going: Vec<usize> = vec![];
    let mut inside = false;
    for c in name.chars() {
        if !inside || c.is_uppercase() || !c.is_alphanumeric() {
            going = (0..q.len()).filter(|&i| made[i]).collect();
        }
        inside = c.is_alphanumeric();
        if inside {
            going = going.into_iter().filter(|&i| i < q.len() && c.to_lowercase().eq([q[i]])).map(|i| i + 1).collect();
            going.iter().for_each(|&i| made[i] = true);
        }
    }
    made[q.len()]
}

/// How well a name matches a search, less being better: 0 it is the name, 1 its last part, 2 the name
/// or its last part starts so, 3 it is somewhere in it. From 4 on by the beginnings of its words or,
/// for several words, with each of them somewhere in it, and from `LOOSE` on by letters.
pub fn by_name(text: &str) -> impl Fn(&str) -> Option<f64> {
    let q = text.to_lowercase();
    let units: Vec<u16> = q.encode_utf16().collect();
    let letters: Vec<char> = q.chars().filter(|c| c.is_alphanumeric()).collect();
    let words: Vec<String> = q.split_whitespace().map(str::to_string).collect();
    move |name: &str| {
        let n = name.to_lowercase();
        let last = n.rsplit('.').next().unwrap_or("");
        if n == q {
            return Some(0.0);
        }
        if last == q {
            return Some(1.0);
        }
        if n.starts_with(&q) || last.starts_with(&q) {
            return Some(2.0);
        }
        if n.contains(&q) {
            return Some(3.0);
        }
        let longer = ((n.encode_utf16().count() as f64 - units.len() as f64) / 100.0).min(0.99);
        if begins(name, &letters) {
            return Some(4.0 + longer);
        }
        if words.len() > 1 && words.iter().all(|w| n.contains(w.as_str())) {
            return Some(4.5 + longer.clamp(0.0, 0.4));
        }
        let mut i = 0;
        for ch in n.chars() {
            let mut buf = [0u16; 2];
            let ch = ch.encode_utf16(&mut buf);
            // q[i] is one code unit: they only match for BMP characters.
            if ch.len() == 1 && i < units.len() && ch[0] == units[i] {
                i += 1;
            }
        }
        if i == units.len() { Some(LOOSE + longer) } else { None }
    }
}

fn by_score(a: &Hit, b: &Hit) -> std::cmp::Ordering {
    a.score.partial_cmp(&b.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| locale_cmp(&a.name, &b.name))
}

/// Who refers to each definition of a namespace directly.
#[derive(Debug, Default)]
pub struct Callers {
    /// A name -> the definitions that call it by that name.
    by_name: HashMap<String, Vec<String>>,
    /// A hash -> the definitions that refer to it, by whatever name.
    by_hash: HashMap<String, Vec<String>>,
}

impl Callers {
    /// Who refers to the version `hash` of `name`: where that is what the name holds, only the
    /// code that calls it by this name, since another may hold the same code.
    pub fn of(&self, ns: &NsMap, name: &str, hash: &str) -> &[String] {
        let found = if ns.get(name).is_some_and(|h| h == hash) { self.by_name.get(name) } else { self.by_hash.get(hash) };
        found.map_or(&[], Vec::as_slice)
    }
}

pub struct Navigator<'a> {
    pub envs: &'a mut Environments,
}

impl<'a> Navigator<'a> {
    pub fn new(envs: &'a mut Environments) -> Navigator<'a> {
        Navigator { envs }
    }

    fn cb(&mut self) -> &mut Codebase {
        &mut self.envs.cb
    }

    pub async fn ns(&mut self, branch: &str) -> Result<(String, NsMap)> {
        let hash = self.cb().ns_hash_of(branch).await?;
        let ns = self.cb().get_ns(&hash).await?;
        self.cb().load_ns(&ns).await?;
        Ok((hash, ns))
    }

    /// What a definition is, in one line: a function's type, a type's fields.
    pub fn sig_of(cb: &Codebase, naming: &Naming, d: &Def, name: &str) -> String {
        let names = naming.of(cb, name);
        match d {
            Def::Type(t) => {
                let word = match &**t {
                    TypeDef { origin: Some(address), .. } => return format!("origin {address}"),
                    TypeDef { asset: Some(file), .. } => return format!("asset {}", file.media),
                    TypeDef { opaque: Some(_), .. } => return "opaque type".into(),
                    TypeDef { effect: true, .. } => "effect",
                    TypeDef { trait_: true, .. } => "trait",
                    _ => "",
                };
                match (word, type_summary(t, &names, name)) {
                    ("", said) if said.is_empty() => "type".into(),
                    (word, said) => format!("{word} {said}").trim().to_string(),
                }
            }
            Def::Test(_) => "test".into(),
            Def::Table(t) => print_type(&Type::Named { h: "Table".into(), args: Some(vec![t.key.clone(), t.row.clone()]) }, &names, None, &[]),
            Def::Lib(l) => format!("library {} {}", l.name, l.version),
            Def::Fn(f) => print_sig(f, &names),
        }
    }

    /// A definition that matches, `score` being how well. Code comes first: a test ranks after code
    /// that matches as well or one step worse. A library's names come after the project's own.
    pub fn hit(cb: &Codebase, naming: &Naming, name: &str, hash: &str, score: f64, why: Option<String>) -> Hit {
        let d = cb.def(hash);
        let score = score + if matches!(*d, Def::Test(_)) { 1.5 } else { 0.0 } + if naming.is_library(name) { IN_LIBRARY } else { 0.0 };
        Hit { name: name.into(), hash: Some(hash.into()), kind: kind_of(&d).into(), sig: Self::sig_of(cb, naming, &d, name), score, why }
    }

    // ---------- callers index ----------

    /// Who refers to each definition of a namespace directly.
    pub async fn callers_index(&mut self, ns_hash: &str) -> Result<Callers> {
        let ns = self.cb().get_ns(ns_hash).await?;
        self.cb().load_ns(&ns).await?;
        let cb = &self.envs.cb;
        let naming = cb.naming(&ns);
        let mut out = Callers::default();
        for (n, h) in &ns {
            if matches!(*cb.def(h), Def::Lib(_)) {
                continue; // a pin is not a caller of the names it mounts
            }
            for (x, names) in cb.refers(&naming, n, h) {
                for by in names.into_iter().flatten() {
                    out.by_name.entry(by.to_string()).or_default().push(n.clone());
                }
                out.by_hash.entry(x).or_default().push(n.clone());
            }
        }
        for l in out.by_name.values_mut().chain(out.by_hash.values_mut()) {
            l.sort_by(|a, b| utf16_cmp(a, b));
            l.dedup();
        }
        Ok(out)
    }

    // ---------- by name ----------

    pub fn find_by_name(cb: &Codebase, ns: &NsMap, text: &str, limit: usize) -> Vec<Hit> {
        let score = by_name(text);
        let mut out = vec![];
        let names = cb.names(ns);
        let naming = cb.naming(ns);
        let mut found: Vec<(&String, &String, f64)> =
            ns.iter().filter_map(|(name, hash)| Some((name, hash, if text.is_empty() { LOOSE } else { score(name)? }))).collect();
        let wanted = |name: &str| (has_letter(name) && !text.is_empty()).then(|| score(name)).flatten().filter(|s| *s <= 2.0);
        let mut built_in: Vec<(&str, String, f64)> = written_builtins()
            .filter_map(|(name, b)| Some((name, wanted(name)?, b)))
            .map(|(name, s, b)| (name, print_type(&b.sig, &names, None, &[]), s))
            .collect();
        // The language and std both have `Pair`, which is one type.
        let has = |name: &str| typedef_key(name).is_some_and(|key| ns.values().any(|h| h == key));
        for (name, d) in &tables().typedefs {
            if let Some(s) = wanted(name).filter(|_| !has(name)) {
                let sig = type_summary(d, &names, name);
                built_in.push((name, if sig.is_empty() { "type".into() } else { sig }, s));
            }
        }
        built_in.extend(tables().builtin_types.iter().filter_map(|name| Some((name.as_str(), "type".into(), wanted(name)?))));
        // The letters somewhere in a name say little: only when nothing matches better.
        if !built_in.is_empty() || found.iter().any(|(_, _, s)| *s < LOOSE) {
            found.retain(|(_, _, s)| *s < LOOSE);
        }
        for (name, hash, s) in found {
            out.push(Self::hit(cb, &naming, name, hash, s, None));
        }
        for (name, sig, s) in built_in {
            out.push(Hit { name: name.into(), hash: None, kind: "builtin".into(), sig, score: s + BUILT_IN, why: None });
        }
        out.sort_by(by_score);
        out.truncate(limit);
        out
    }

    // ---------- by type ----------

    pub fn find_by_type(cb: &Codebase, ns: &NsMap, text: &str, limit: usize) -> Result<Vec<Hit>> {
        let query = parse_type_query(text, ns, cb)?;
        let names = cb.names(ns);
        let naming = cb.naming(ns);
        let mut out = vec![];
        let fits = |sig: &Type| -> Option<(f64, String)> {
            let Type::Fn { eff, .. } = sig else { return None };
            if let Some(qe) = &query.effects
                && !granted_effects(eff).iter().all(|e| covers(qe, e))
            {
                return None;
            }
            match_sig(&query, sig)
        };
        for (name, hash) in ns {
            let d = cb.def(hash);
            let Def::Fn(t) = &*d else { continue };
            if let Some((score, why)) = fits(&t.sig) {
                out.push(Self::hit(cb, &naming, name, hash, score, Some(why)));
            }
        }
        for (name, b) in written_builtins() {
            if !has_letter(name) || name == "neg" {
                continue;
            }
            if let Some((score, why)) = fits(&b.sig) {
                out.push(Hit {
                    name: name.into(),
                    hash: None,
                    kind: "builtin".into(),
                    sig: print_type(&b.sig, &names, None, &[]),
                    score: score + BUILT_IN,
                    why: Some(why),
                });
            }
        }
        out.sort_by(by_score);
        out.truncate(limit);
        Ok(out)
    }

    // ---------- by effect ----------

    /// Who performs an effect: a built-in one, or one that the code or a library declares, by its
    /// name or the last part of it. Each with what it calls for that.
    pub fn find_by_effect(cb: &Codebase, ns: &NsMap, effect: &str) -> Result<Vec<Hit>> {
        let declared = ns.iter().filter(|(_, h)| cb.try_def(h).is_some_and(|d| d.as_type().is_some_and(|t| t.effect)));
        let mut declared: Vec<(&str, &str)> = declared.map(|(n, h)| (n.as_str(), h.as_str())).collect();
        declared.sort_by_key(|(n, _)| (n.split('.').count(), *n));
        let same = |n: &str| n.to_lowercase() == effect.to_lowercase();
        let built_in = tables().effects.iter().map(|(k, _)| k.as_str());
        // What signatures call it (a declared one by its type's hash), and what people do.
        let found = built_in.clone().find(|k| same(k)).map(|k| (k, k)).or_else(|| {
            let whole = declared.iter().find(|(n, _)| same(n));
            whole.or_else(|| declared.iter().find(|(n, _)| n.rsplit('.').next().is_some_and(same))).map(|(n, h)| (*h, *n))
        });
        let Some((eff, called)) = found else {
            let known: Vec<String> = built_in.chain(declared.iter().map(|(n, _)| *n)).map(str::to_string).collect();
            return Err(unknown(format!("unknown effect '{effect}'. Known effects: {}", known.join(", ")), &meant(effect, &known)));
        };
        let naming = cb.naming(ns);
        let mut out = vec![];
        for (name, hash) in ns {
            let d = cb.def(hash);
            let Def::Fn(t) = &*d else { continue };
            let Type::Fn { eff: effs, .. } = &t.sig else { continue };
            // `Net<stripe>` is `Net` narrowed to one origin: it counts.
            let is = |e: &str| eff_base(&eff_head(e)) == eff;
            let has = |es: &[String]| es.iter().any(|e| is(e));
            if !has(effs) {
                continue;
            }
            let mut ops = BTreeSet::new();
            let prefix = format!("{eff}.");
            walk_expr(&t.body, &mut |e| match &e.k {
                ExprKind::Builtin { name, .. }
                    if name.starts_with(&prefix) || shadow_lang::core::builtin(name).is_some_and(|b| matches!(&b.sig, Type::Fn { eff: es, .. } if has(es))) =>
                {
                    ops.insert(written_name(name).to_string());
                }
                ExprKind::Op { eff: e, op } if is(e) => {
                    ops.insert(format!("{called}.{op}"));
                }
                _ => {}
            });
            let mut via: Vec<String> = cb
                .refers(&naming, name, hash)
                .into_iter()
                .filter(|(h, _)| matches!(cb.try_def(h).as_deref(), Some(Def::Fn(t)) if matches!(&t.sig, Type::Fn { eff: e, .. } if has(e))))
                .flat_map(|(h, names)| names.into_iter().map(move |n| n.map_or_else(|| short_hash(&h), str::to_string)))
                .collect();
            via.sort_by(|a, b| utf16_cmp(a, b));
            via.dedup();
            let mut ops: Vec<String> = ops.into_iter().collect();
            ops.sort_by(|a, b| utf16_cmp(a, b));
            let parts: Vec<String> = [
                if ops.is_empty() { String::new() } else { format!("calls {}", ops.join(", ")) },
                if via.is_empty() { String::new() } else { format!("via {}", via.join(", ")) },
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
            let why = if parts.is_empty() { "declares it".to_string() } else { parts.join("; ") };
            out.push(Self::hit(cb, &naming, name, hash, if ops.is_empty() { 1.0 } else { 0.0 }, Some(why)));
        }
        out.sort_by(by_score);
        Ok(out)
    }

    // ---------- by route ----------

    pub async fn find_route(&mut self, method: Option<&str>, path: &str, env: Option<&str>, branch: &str) -> Result<Vec<RouteHit>> {
        let env_names = match env {
            Some(e) => vec![e.to_string()],
            None => self.envs.list().await?,
        };
        let mut out = vec![];
        let (_, branch_ns) = self.ns(branch).await?;
        for env in env_names {
            let Some((rec, _)) = self.envs.get(&env).await? else { continue };
            let env_ns = match &rec.ns {
                Some(h) => self.cb().get_ns(h).await?,
                None => NsMap::new(),
            };
            self.cb().load_ns(&env_ns).await?;
            let answers = |route: &str| -> bool {
                let (m, pattern) = route.split_once(' ').unwrap_or((route, ""));
                if let Some(want) = method
                    && m != want
                {
                    return false;
                }
                if pattern == path {
                    return true;
                }
                match route_request(std::iter::once(route), m, path) {
                    Routing::Route(_) => true,
                    Routing::Fallback => route == FALLBACK,
                    _ => false,
                }
            };
            // Like the server: for a concrete path, the route with the most literal segments wins.
            let literal =
                |route: &str| -> i64 { route.split(' ').nth(1).unwrap_or("").split('/').filter(|p| !p.is_empty() && !p.starts_with(':')).count() as i64 };
            let (mut rows, others): (Vec<RouteRow>, Vec<RouteRow>) = self.route_rows(&rec).await?.into_iter().partition(|r| answers(&r.route));
            if rows.is_empty() {
                rows = others.into_iter().filter(|r| part_of(method, path, &r.route)).collect();
            }
            let mut best: HashMap<String, i64> = HashMap::new();
            for r in &rows {
                let m = r.route.split(' ').next().unwrap_or("").to_string();
                if r.route.split(' ').nth(1) != Some(path) {
                    let b = best.entry(m).or_insert(-1);
                    *b = (*b).max(literal(&r.route));
                }
            }
            for r in rows {
                let m = r.route.split(' ').next().unwrap_or("");
                if answers(&r.route) && r.route.split(' ').nth(1) != Some(path) && literal(&r.route) < *best.get(m).unwrap_or(&-1) {
                    continue;
                }
                let served = r.pinned.clone().or_else(|| branch_ns.get(&r.name).cloned());
                let (shown, hash) = match &r.pinned {
                    Some(p) => {
                        // What promote made for a route calls the handler, which is what it goes by.
                        let made = self.cb().get_def(p).await?;
                        let handler = behind(&self.envs.cb, &made).map_or(p.as_str(), |b| b.handler);
                        (served_name(&self.envs.cb, &env_ns, &r.name, handler), Some(handler.to_string()))
                    }
                    None => (r.name.clone(), served.clone()),
                };
                let near = !answers(&r.route);
                let reaches = match &served {
                    Some(h) if !near => self.reach_names(if r.pinned.is_some() { &env_ns } else { &branch_ns }, &shown, h).await?,
                    _ => vec![],
                };
                let staged_name = if r.staged.as_deref() == Some("changed") { Some(r.name.clone()) } else { None };
                out.push(RouteHit {
                    env: env.clone(),
                    route: r.route,
                    name: shown,
                    hash,
                    live: r.pinned.is_some(),
                    reaches,
                    staged: r.staged,
                    staged_name,
                    near,
                });
            }
        }
        Ok(RouteHit::nearest(out))
    }

    /// Live and configured routes together, each with the change waiting for the next promote.
    async fn route_rows(&mut self, rec: &EnvRecord) -> Result<Vec<RouteRow>> {
        let staged = self.envs.staged_routes(rec).await?;
        let served = match &rec.ns {
            Some(h) => self.cb().get_ns(h).await?,
            None => NsMap::new(),
        };
        let names = self.envs.cb.names(&served);
        let mut routes: Vec<String> = rec.config.routes.keys().chain(rec.entries.keys()).cloned().collect::<BTreeSet<_>>().into_iter().collect();
        routes.sort_by(|a, b| utf16_cmp(a, b));
        Ok(routes
            .into_iter()
            .map(|route| {
                let pinned = rec.entries.get(&route).cloned();
                let name = rec.config.routes.get(&route).cloned().unwrap_or_else(|| {
                    let p = pinned.clone().unwrap_or_default();
                    names.term(&p).unwrap_or_else(|| short_hash(&p).to_string())
                });
                let staged = if staged.added.contains(&route) {
                    Some("added".to_string())
                } else if staged.removed.contains(&route) {
                    Some("removed".to_string())
                } else if staged.changed.contains(&route) {
                    Some("changed".to_string())
                } else {
                    None
                };
                RouteRow { route, name, pinned, staged }
            })
            .collect())
    }

    /// The code `name` runs at `hash`, itself included: the names it is called by, in order.
    pub async fn reach_names(&mut self, ns: &NsMap, name: &str, hash: &str) -> Result<Vec<String>> {
        let all = self.cb().reach(ns, name, hash).await?;
        let mut out: Vec<String> = all.into_iter().filter(|(_, h)| !self.envs.cb.is_type_hash(h)).map(|(n, _)| n).collect();
        out.sort_by(|a, b| utf16_cmp(a, b));
        out.dedup();
        Ok(out)
    }
}

/// Whether `path` is how a route's path starts, or goes on somewhere in it: `/orders` and `/api/or`
/// are parts of `/api/orders/:id`. Its last step may be half typed; one before it may be what stands
/// for a parameter.
fn part_of(method: Option<&str>, path: &str, route: &str) -> bool {
    let Some((m, pattern)) = route.split_once(' ') else { return false };
    if method.is_some_and(|want| want != m) || !pattern.starts_with('/') || path.len() < 2 {
        return false;
    }
    let steps = |p: &str| p.trim_start_matches('/').split('/').map(str::to_lowercase).collect::<Vec<_>>();
    let (asked, has) = (steps(path), steps(pattern));
    let (last, before) = asked.split_last().expect("a split has a part");
    has.windows(asked.len()).any(|w| before.iter().zip(w).all(|(a, h)| a == h || h.starts_with(':')) && w[before.len()].starts_with(last.as_str()))
}

/// The name of the function a route serves at `hash`: the one it was configured with where the
/// version served has that code under it, else the first name that does.
pub fn served_name(cb: &Codebase, ns: &NsMap, configured: &str, hash: &str) -> String {
    if ns.get(configured).is_some_and(|h| h == hash) {
        return configured.to_string();
    }
    cb.names(ns).term(hash).unwrap_or_else(|| configured.to_string())
}

struct RouteRow {
    route: String,
    name: String,
    pinned: Option<String>,
    staged: Option<String>,
}

pub(crate) fn type_summary(d: &TypeDef, names: &dyn Names, name: &str) -> String {
    let params = d.params.as_deref().unwrap_or_default();
    if let Some(t) = &d.signal {
        return print_type(&signal_type(t), names, None, &[]);
    }
    if let Some(r) = &d.record {
        return format!("{{ {} }}", r.iter().map(|(f, t)| format!("{f}: {}", print_type(t, names, Some(name), params))).collect::<Vec<_>>().join(", "));
    }
    d.variants
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|(c, ts)| {
            if ts.is_empty() {
                c.clone()
            } else {
                format!("{c}({})", ts.iter().map(|t| print_type(t, names, Some(name), params)).collect::<Vec<_>>().join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

// ---------- type queries ----------

#[derive(Clone, Debug, PartialEq)]
enum QType {
    /// Int, Text, Bool, Unit, Request, Response or Json.
    Prim(&'static str),
    List(Box<QType>),
    Option(Box<QType>),
    Fn {
        params: Vec<QType>,
        ret: Box<QType>,
    },
    /// A type variable in the query: matches any one type, the same each time.
    Var(String),
    /// One of the types with this name, the codebase's (by hash) or a built-in one. What it is of
    /// counts where the query says it: `Result` is any, `Result<Int, Text>` that one.
    OneOf {
        hs: Vec<String>,
        args: Vec<QType>,
    },
}

struct TypeQuery {
    params: Option<Vec<QType>>,
    ret: QType,
    effects: Option<Vec<String>>,
}

fn is_fn_before(s: &[char], i: usize) -> bool {
    // /\bfn\s*$/ on s[..i]
    let mut j = i;
    while j > 0 && s[j - 1].is_whitespace() {
        j -= 1;
    }
    j >= 2 && s[j - 2] == 'f' && s[j - 1] == 'n' && (j == 2 || !(s[j - 3].is_alphanumeric() || s[j - 3] == '_'))
}

/// Split "A, B -> C / {Db}" at the top-level arrow that is not part of an fn(...) type.
fn split_arrow(s: &str) -> Option<(String, String)> {
    let cs: Vec<char> = s.chars().collect();
    let mut depth = 0i32;
    let mut fn_pending = false;
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '(' || c == '<' || c == '{' {
            if c == '(' && depth == 0 && is_fn_before(&cs, i) {
                fn_pending = true;
            }
            depth += 1;
        } else if (c == ')' || c == '>' || c == '}') && !(c == '>' && i > 0 && cs[i - 1] == '-') {
            depth -= 1;
        } else if c == '-' && cs.get(i + 1) == Some(&'>') && depth == 0 {
            if fn_pending {
                fn_pending = false;
                i += 2;
                continue;
            }
            return Some((cs[..i].iter().collect(), cs[i + 2..].iter().collect()));
        }
        i += 1;
    }
    None
}

fn split_top(s: &str) -> Vec<String> {
    let cs: Vec<char> = s.chars().collect();
    let mut out = vec![];
    let mut depth = 0i32;
    let mut cur = String::new();
    for (i, &c) in cs.iter().enumerate() {
        if c == '(' || c == '<' || c == '{' {
            depth += 1;
        }
        if (c == ')' || c == '>' || c == '}') && !(c == '>' && i > 0 && cs[i - 1] == '-') {
            depth -= 1;
        }
        if c == ',' && depth == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out.into_iter().map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

fn parse_type_query(text: &str, ns: &NsMap, cb: &Codebase) -> Result<TypeQuery> {
    let mut s = text.trim().to_string();
    let mut effects = None;
    // /\/\s*\{([^}]*)\}\s*$/
    let re = regex::Regex::new(r"/\s*\{([^}]*)\}\s*$").expect("regex");
    if let Some(m) = re.captures(&s.clone()) {
        let at = m.get(0).map(|x| x.start()).unwrap_or(0);
        if split_arrow(&s[..at]).is_some() {
            // Effects name a table as it was made; the query, as it is called.
            let libs = shadow_codebase::libs_of(ns, cb);
            let made = |e: &str| {
                let Some(n) = table_eff(e) else { return e.to_string() };
                if let Some(Def::Table(t)) = ns.get(n).map(|h| cb.def(h)).as_deref() {
                    return format!("Db<{}>", t.name);
                }
                // A library's private tables, and all of them.
                match n.split_once('.').and_then(|(alias, rest)| Some(library_table(&libs.get(alias)?.name, rest))) {
                    Some(made) => format!("Db<{made}>"),
                    None => e.to_string(),
                }
            };
            effects = Some(m[1].split(',').map(str::trim).filter(|x| !x.is_empty()).map(made).collect::<Vec<_>>());
            s = s[..at].trim().to_string();
        }
    }
    let type_names: Vec<(String, String)> = ns.iter().filter(|(_, h)| matches!(*cb.def(h), Def::Type(_))).map(|(n, h)| (n.clone(), h.clone())).collect();
    fn conv(st: &SType, type_names: &[(String, String)]) -> Result<QType> {
        match st {
            SType::Fn { params, ret, .. } => {
                Ok(QType::Fn { params: params.iter().map(|p| conv(p, type_names)).collect::<Result<_>>()?, ret: Box::new(conv(ret, type_names)?) })
            }
            SType::Effects { .. } => Err(usage("effects in a type's arguments can't be searched for".to_string())),
            SType::Name { name: n, args, .. } => {
                if n == "List" || n == "Option" {
                    if args.len() != 1 {
                        return Err(usage(format!("{n} takes one type argument")));
                    }
                    let a = Box::new(conv(&args[0], type_names)?);
                    return Ok(if n == "List" { QType::List(a) } else { QType::Option(a) });
                }
                for p in ["Int", "Text", "Bool", "Unit", "Request", "Response", "Json"] {
                    if n == p {
                        return Ok(QType::Prim(p));
                    }
                }
                let lower_first = n.chars().next().is_some_and(|c| c.is_ascii_lowercase());
                if (n.len() == 1 && lower_first) || (lower_first && !type_names.iter().any(|(tn, _)| tn == n)) {
                    return Ok(QType::Var(n.clone()));
                }
                let args = args.iter().map(|a| conv(a, type_names)).collect::<Result<Vec<_>>>()?;
                let exact: Vec<&(String, String)> = type_names.iter().filter(|(tn, _)| tn == n).collect();
                // A type of the language goes by its name, but for `Pair`, which is std's too.
                let built_in = typedef_key(n).map(str::to_string).or_else(|| is_builtin_type(n).then(|| n.clone()));
                if exact.is_empty() && built_in.as_ref() == Some(n) {
                    return Ok(QType::OneOf { hs: vec![n.clone()], args });
                }
                let last = |x: &str| x.rsplit('.').next().unwrap_or("").to_string();
                let loose: Vec<&(String, String)> = if exact.is_empty() { type_names.iter().filter(|(tn, _)| last(tn) == last(n)).collect() } else { exact };
                let mut hs: Vec<String> = loose.iter().map(|(_, h)| h.clone()).collect();
                if hs.is_empty() {
                    hs.extend(built_in);
                }
                if hs.is_empty() {
                    let built_in = tables().builtin_types.iter().chain(tables().typedefs.iter().map(|(tn, _)| tn));
                    let near = meant(n, &built_in.chain(type_names.iter().map(|(tn, _)| tn)).cloned().collect::<Vec<_>>());
                    let hint = if near.is_empty() { String::new() } else { format!("; did you mean {}?", near.join(", ")) };
                    return Err(unknown(format!("unknown type '{n}' in the query{hint}"), &near));
                }
                Ok(QType::OneOf { hs, args })
            }
        }
    }
    let one = |src: &str| -> Result<QType> { conv(&parse_type(src)?, &type_names) };
    let Some((left, right)) = split_arrow(&s) else { return Ok(TypeQuery { params: None, ret: one(&s)?, effects }) };
    let mut left = left.trim().to_string();
    let empty_parens = regex::Regex::new(r"^\(\s*\)$").expect("regex");
    if left.starts_with('(') && left.ends_with(')') && !empty_parens.is_match(&left) && split_arrow(&left[1..left.len() - 1]).is_none() {
        left = left[1..left.len() - 1].to_string();
    }
    let none = regex::Regex::new(r"^\(?\s*\)?$").expect("regex");
    let params = if none.is_match(&left) { vec![] } else { split_top(&left).iter().map(|p| one(p)).collect::<Result<_>>()? };
    Ok(TypeQuery { params: Some(params), ret: one(right.trim())?, effects })
}

fn unify(q: &QType, s: &Type, sub: &mut HashMap<String, String>) -> bool {
    if let Type::Gen { .. } | Type::Param { .. } = s {
        let key = match s {
            Type::Gen { n } => format!("gen:{n}"),
            Type::Param { i } => format!("param:{i}"),
            _ => unreachable!(),
        };
        let v = format!("{q:?}");
        if let Some(have) = sub.get(&key) {
            return *have == v;
        }
        sub.insert(key, v);
        return true;
    }
    match q {
        QType::Var(n) => {
            let key = format!("q:{n}");
            let v = serde_json::to_string(s).unwrap_or_default();
            if let Some(have) = sub.get(&key) {
                return *have == v;
            }
            sub.insert(key, v);
            true
        }
        QType::OneOf { hs, args } => {
            let Type::Named { h, args: of } = s else { return false };
            let of = of.as_deref().unwrap_or_default();
            hs.contains(h) && (args.is_empty() || (args.len() == of.len() && args.iter().zip(of).all(|(q, x)| unify(q, x, sub))))
        }
        QType::List(a) => matches!(s, Type::List { a: sa } if unify(a, sa, sub)),
        QType::Option(a) => matches!(s, Type::Option { a: sa } if unify(a, sa, sub)),
        QType::Fn { params, ret } => match s {
            Type::Fn { params: sp, ret: sr, .. } => sp.len() == params.len() && params.iter().zip(sp).all(|(p, x)| unify(p, x, sub)) && unify(ret, sr, sub),
            _ => false,
        },
        QType::Prim(p) => matches!(
            (p, s),
            (&"Int", Type::Int)
                | (&"Text", Type::Text)
                | (&"Bool", Type::Bool)
                | (&"Unit", Type::Unit)
                | (&"Request", Type::Request)
                | (&"Response", Type::Response)
                | (&"Json", Type::Json)
        ),
    }
}

/// Every way to pick k of n parameters, in order, as positions.
fn injections(k: usize, n: usize) -> Vec<Vec<usize>> {
    fn go(k: usize, n: usize, used: &mut Vec<bool>, acc: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if acc.len() == k {
            out.push(acc.clone());
            return;
        }
        for i in 0..n {
            if used[i] {
                continue;
            }
            used[i] = true;
            acc.push(i);
            go(k, n, used, acc, out);
            acc.pop();
            used[i] = false;
        }
    }
    let mut out = vec![];
    go(k, n, &mut vec![false; n], &mut vec![], &mut out);
    out
}

/// Score how well a signature matches: 0 exact, 1 same parameters in another order, 2+ extra parameters, 3 return type only.
fn match_sig(q: &TypeQuery, sig: &Type) -> Option<(f64, String)> {
    let Type::Fn { params: sp, ret: sr, .. } = sig else { return None };
    let Some(qp) = &q.params else {
        if unify(&q.ret, sr, &mut HashMap::new()) {
            return Some((0.0, "returns it".into()));
        }
        return if sp.iter().any(|p| unify(&q.ret, p, &mut HashMap::new())) { Some((2.0, "takes it".into())) } else { None };
    };
    let (k, n) = (qp.len(), sp.len());
    if k > n || n > 6 {
        return None;
    }
    let mut best: Option<(f64, String)> = None;
    for inj in injections(k, n) {
        let mut sub = HashMap::new();
        if !unify(&q.ret, sr, &mut sub) {
            return None;
        }
        if !qp.iter().enumerate().all(|(i, p)| unify(p, &sp[inj[i]], &mut sub)) {
            continue;
        }
        let in_order = inj.windows(2).all(|w| w[1] > w[0]);
        let score = if n == k { if in_order { 0.0 } else { 1.0 } } else { 2.0 + (n - k) as f64 * 0.5 };
        let why = if n == k {
            if in_order { "exact".to_string() } else { "same parameters, another order".to_string() }
        } else {
            format!("takes {}", counted(n - k, "more parameter"))
        };
        if best.as_ref().is_none_or(|b| score < b.0) {
            best = Some((score, why));
        }
        if score == 0.0 {
            break;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries() {
        assert_eq!(parse_query(": Text -> Int"), Query::Type("Text -> Int".into()));
        assert_eq!(parse_query("!payments"), Query::Effect("payments".into()));
        assert_eq!(parse_query("get /links/42"), Query::Route { method: Some("GET".into()), path: "/links/42".into() });
        assert_eq!(parse_query("/links"), Query::Route { method: None, path: "/links".into() });
        assert_eq!(parse_query("Text, Int -> Bool"), Query::Type("Text, Int -> Bool".into()));
        assert_eq!(parse_query("notes.add"), Query::Name("notes.add".into()));
    }

    #[test]
    fn arrows() {
        assert_eq!(split_arrow("fn(Int) -> Int, Text -> Bool"), Some(("fn(Int) -> Int, Text ".into(), " Bool".into())));
        assert_eq!(split_arrow("Text"), None);
        assert_eq!(split_top("Option<Int>, fn(Int, Text) -> Bool"), vec!["Option<Int>", "fn(Int, Text) -> Bool"]);
        assert_eq!(injections(2, 3).len(), 6);
        assert_eq!(js_number(2.0), json!(2));
        assert_eq!(js_number(4.07), json!(4.07));
    }
}
