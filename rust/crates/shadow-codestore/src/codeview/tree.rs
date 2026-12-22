//! `GET /v1/code/tree`: a project's names a part at a time, the way its pages walk them. `names`
//! sends every one, which a page about a large project can't take in.
//!
//! A name's module is what stands before its last dot. A trait's impls are all in the trait's, but
//! nobody looks for one by its name: they are a kind of their own, which is no part of a module's
//! count. A pinned library's names are in its own modules (`std.List`), which only a question about
//! one of them lists.
//!
//! - Nothing asked: how many names there are of each kind, the modules, the guides and the README,
//!   and the names. All of them (`all`) when there is room, else those in no module. Impls, tests
//!   and libraries are only counted.
//! - `of=<module>`: its names, the modules below it and its page.
//! - `kind=<kind>`: every name of that kind.
//! - `near=<name>`: the names it stands among, its module's or its kind's, and as `inside` what is
//!   below the name itself.
//!
//! An answer about a part has `beside`, the modules of the whole project with how many names each
//! has. For a part of a pinned library those are the library's, and `lib` is its alias.
//!
//! `room` is how many names to send (200 when left out), `from` the first of them, and `brief=0`
//! leaves out all but their names and kinds. `total` counts the names that were asked for. A
//! function's `sig` is the head of its source, `(n: Int): Text`, a type's what it holds, on one line
//! (`{ name: Text, price: Int }`), and `module` is what a name is in. A module that has no doc comes
//! with the first `names` in it.

use super::{R, add_brief, add_readme, err, guides_of};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, DocMap, Naming, NsMap};
use shadow_core::ast::Def;
use shadow_deploy::env::Environments;
use shadow_tools::docview;
use shadow_tools::nav::by_name;
use std::collections::{BTreeMap, HashMap, HashSet};

const ROOM: usize = 200;
const MOST: usize = 1_000;
/// Modules listed at most. Where there are more, those deep down count for the one they are in.
const MODULES: usize = 300;
/// How many names stand for what a module without a doc is about.
const FIRST: usize = 12;
/// The kinds, in the order pages show them.
const KINDS: [&str; 6] = ["type", "table", "fn", "impl", "test", "lib"];

struct Name<'a> {
    name: &'a str,
    kind: &'static str,
    /// Empty for a name in no module.
    module: &'a str,
    /// A pinned library's, not the project's own. (The library itself is the project's.)
    pinned: bool,
}

impl<'a> Name<'a> {
    /// The alias of the library it is in.
    fn lib(&self) -> Option<&'a str> {
        self.name.split('.').next().filter(|_| self.pinned)
    }
}

/// Which names are asked for.
#[derive(Clone, Copy)]
enum Which<'a> {
    All,
    /// The project's own names in no module, but for impls, tests and libraries.
    Loose,
    Kind(&'a str),
    Module(&'a str),
}

impl Which<'_> {
    fn has(self, n: &Name) -> bool {
        let code = !n.pinned && !matches!(n.kind, "impl" | "test" | "lib");
        match self {
            Which::All => code,
            Which::Loose => code && n.module.is_empty(),
            Which::Kind(k) => !n.pinned && n.kind == k,
            Which::Module(m) => n.module == m,
        }
    }
}

/// How much of a list to send, and whether with signatures and the start of their docs.
#[derive(Clone, Copy)]
struct Cut {
    from: usize,
    room: usize,
    brief: bool,
}

pub(super) async fn tree(envs: &mut Environments, ns: &NsMap, map: &DocMap, q: &HashMap<String, String>, exports: Option<&[String]>) -> R<Value> {
    let ask = |k: &str| q.get(k).map(String::as_str).filter(|s| !s.is_empty());
    let number = |k: &str, or: usize| ask(k).map_or(Ok(or), |s| s.parse().map_err(|_| err("usage", format!("{k} needs a number"))));
    let mut cut = Cut { from: number("from", 0)?, room: number("room", ROOM)?.clamp(1, MOST), brief: ask("brief") != Some("0") };
    let names = read(envs, ns, exports);

    if let Some(name) = ask("near") {
        let Some(it) = names.iter().find(|n| n.name == name) else { return Err(err("missing", format!("no definition named '{name}'"))) };
        let which = match (it.module, it.kind) {
            ("", k @ ("test" | "lib")) => Which::Kind(k),
            ("", _) => Which::Loose,
            (m, _) => Which::Module(m),
        };
        // As many before it as after it, as far as there are.
        let among: Vec<&str> = names.iter().filter(|n| which.has(n)).map(|n| n.name).collect();
        let at = among.partition_point(|n| *n < name);
        cut.from = at.saturating_sub(cut.room / 2).min(among.len().saturating_sub(cut.room));
        let mut v = list(envs, ns, map, &names, which, cut).await;
        beside(&mut v, &names, it.lib());
        let below = Which::Module(name);
        if names.iter().any(|n| below.has(n)) {
            v["inside"] = list(envs, ns, map, &names, below, Cut { from: 0, room: ROOM, brief: true }).await;
        }
        return Ok(v);
    }
    if let Some(m) = ask("of") {
        let below = modules(envs, ns, map, &names, m).await;
        let mut v = list(envs, ns, map, &names, Which::Module(m), cut).await;
        if v["total"] == 0 && below.is_empty() {
            return Err(err("missing", format!("no names in '{m}'")));
        }
        v["modules"] = json!(below);
        let start = format!("{m}.");
        beside(&mut v, &names, names.iter().find(|n| n.name.starts_with(&start)).and_then(Name::lib));
        if let Ok(Some(h)) = envs.cb.find_page(ns, map, m).await
            && let Ok(o) = envs.cb.get_doc(&h).await
        {
            let values = envs.doc_results(&docview::shown_hashes(&o)).await;
            let shown_ns = envs.cb.docs_ns_of(ns, map);
            v["page"] = docview::show_part_with(&envs.cb, &shown_ns, m, &o.part, &values).flat();
        }
        return Ok(v);
    }
    if let Some(k) = ask("kind") {
        if !KINDS.contains(&k) {
            return Err(err("usage", format!("kind needs one of {}", KINDS.join(", "))));
        }
        let mut v = list(envs, ns, map, &names, Which::Kind(k), cut).await;
        beside(&mut v, &names, None);
        return Ok(v);
    }
    let all = names.iter().filter(|n| Which::All.has(n)).count() <= cut.room;
    let mut v = list(envs, ns, map, &names, if all { Which::All } else { Which::Loose }, cut).await;
    v["all"] = json!(all);
    v["kinds"] = KINDS
        .iter()
        .map(|k| (k, names.iter().filter(|n| Which::Kind(k).has(n)).count()))
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| json!({ "kind": k, "n": n }))
        .collect();
    v["modules"] = json!(modules(envs, ns, map, &names, "").await);
    v["guides"] = json!(guides_of(envs, ns, map).await);
    add_readme(envs, ns, map, None, &mut v).await;
    Ok(v)
}

/// The names with what each is, by name. `exports`: of a library's release, only what it offers.
fn read<'a>(envs: &Environments, ns: &'a NsMap, exports: Option<&[String]>) -> Vec<Name<'a>> {
    let naming = envs.cb.naming(ns);
    let offered: Option<HashSet<&String>> = exports.map(|e| e.iter().collect());
    let mut out: Vec<Name> = ns
        .iter()
        .filter(|(name, _)| offered.as_ref().is_none_or(|e| e.contains(name)))
        .filter_map(|(name, hash)| {
            let def = envs.cb.try_def(hash)?;
            let above = name.rsplit_once('.').map_or("", |(m, _)| m);
            let (kind, module) = match &*def {
                Def::Type(_) => ("type", above),
                Def::Table(_) => ("table", above),
                Def::Test(_) => ("test", above),
                Def::Lib(_) => ("lib", above),
                Def::Fn(t) => match &t.impl_ {
                    // `Respond.shop.Refusal` is in `Respond`.
                    Some(i) => {
                        ("impl", if name.strip_prefix(i.trait_.as_str()).is_some_and(|rest| rest.starts_with('.')) { &name[..i.trait_.len()] } else { above })
                    }
                    None => ("fn", above),
                },
            };
            Some(Name { name, kind, module, pinned: kind != "lib" && naming.is_library(name) })
        })
        .collect();
    out.sort_by_key(|n| n.name);
    out
}

/// A part of the names that `which` has.
async fn list(envs: &mut Environments, ns: &NsMap, map: &DocMap, names: &[Name<'_>], which: Which<'_>, cut: Cut) -> Value {
    let all: Vec<&Name> = names.iter().filter(|n| which.has(n)).collect();
    let some: Vec<&Name> = all.iter().skip(cut.from).take(cut.room).copied().collect();
    let mut v = json!({ "total": all.len(), "from": cut.from });
    match which {
        Which::Module(m) => v["of"] = json!(m),
        Which::Kind(k) => v["kind"] = json!(k),
        Which::All | Which::Loose => {}
    }
    let mut rows = vec![];
    if cut.brief {
        if some.iter().any(|n| n.pinned) {
            let _ = docview::use_toolchain_docs(&mut envs.cb).await;
        }
        let docs = envs.cb.docs_of(ns, map, some.iter().map(|n| n.name.to_string()).collect()).await;
        envs.cb.preload_docs(docs).await;
        let naming = envs.cb.naming(ns);
        for (row, n) in envs.cb.ls_of(ns, some.iter().map(|n| n.name)).into_iter().zip(&some) {
            let mut r = serde_json::to_value(&row).unwrap_or_default();
            r["kind"] = json!(n.kind);
            if let Some(sig) = sig(&envs.cb, &naming, n.name, &row.hash) {
                r["sig"] = json!(sig);
            }
            if !n.module.is_empty() {
                r["module"] = json!(n.module);
            }
            add_brief(envs, ns, map, &row.name, &mut r).await;
            rows.push(r);
        }
    } else {
        rows.extend(some.iter().map(|n| json!({ "name": n.name, "kind": n.kind })));
    }
    v["names"] = json!(rows);
    v
}

/// What a list says beside a name: the head of a function's source, `(n: Int): Text`, what a type
/// holds, what an impl is of. None for anything else, and for a definition that is not loaded.
pub(super) fn sig(cb: &Codebase, naming: &Naming, name: &str, hash: &str) -> Option<String> {
    match &*cb.try_def(hash)? {
        Def::Fn(t) if t.impl_.is_some() => Some(cb.print(naming, name, hash, &[])?.lines().next()?.trim_end_matches([' ', '{']).to_string()),
        Def::Fn(_) => cb.head(naming, name, hash).map(|head| head.trim_start_matches("fn ").strip_prefix(name).unwrap_or(&head).to_string()),
        Def::Type(_) => holds(&cb.print(naming, name, hash, &[])?),
        _ => None,
    }
}

/// What a type holds, from its source: `{ name: Text, price: Int }`, `Sent(Draft) | Beat`. None for
/// an opaque one, which is its module's own business, and for a trait or an effect.
fn holds(source: &str) -> Option<String> {
    const LONGEST: usize = 200;
    if !source.starts_with("type ") && !source.starts_with("origin ") {
        return None;
    }
    let (_, body) = source.split_once('=')?;
    let line = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.strip_prefix("| ").unwrap_or(&line);
    Some(match line.char_indices().nth(LONGEST) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    })
}

/// The modules of the project, or of a library, for an answer about a part of it.
fn beside(v: &mut Value, names: &[Name<'_>], lib: Option<&str>) {
    let all: Vec<&str> = names.iter().filter(|n| n.kind != "impl" && n.lib() == lib && !n.module.is_empty()).map(|n| n.module).collect();
    v["beside"] = rolled_up(&all, 0, MODULES).into_iter().map(|(m, n)| json!({ "name": m, "n": n })).collect();
    if let Some(l) = lib {
        v["lib"] = json!(l);
    }
}

/// The modules below one ("" for all of the project's), with how many names each has and what it is
/// for.
async fn modules(envs: &mut Environments, ns: &NsMap, map: &DocMap, names: &[Name<'_>], under: &str) -> Vec<Value> {
    let start = if under.is_empty() { 0 } else { under.len() + 1 };
    let below: Vec<&str> = names
        .iter()
        .filter(|n| {
            n.kind != "impl"
                && !n.module.is_empty()
                && if start == 0 { !n.pinned } else { n.module.len() > start && n.module.starts_with(under) && n.module.as_bytes()[start - 1] == b'.' }
        })
        .map(|n| n.module)
        .collect();
    let mut docs = vec![];
    let counted = rolled_up(&below, start, MODULES);
    for (m, _) in &counted {
        if let Ok(Some(h)) = envs.cb.find_page(ns, map, m).await {
            docs.push(h);
        }
    }
    envs.cb.preload_docs(docs).await;
    let mut out = vec![];
    for (m, n) in counted {
        let mut v = json!({ "name": m, "n": n });
        describe(envs, ns, map, names, m, &mut v).await;
        out.push(v);
    }
    out
}

/// What a module is for: how its page starts, or the doc of what is named like it, or else the first
/// names in it.
async fn describe(envs: &mut Environments, ns: &NsMap, map: &DocMap, names: &[Name<'_>], module: &str, v: &mut Value) {
    let page = match envs.cb.find_page(ns, map, module).await {
        Ok(Some(h)) => envs.cb.get_doc(&h).await.ok(),
        _ => None,
    };
    match page.map(|o| docview::show_part(&envs.cb, ns, module, &o.part).summary()).filter(|s| !s.is_empty()) {
        Some(s) => v["summary"] = json!(s),
        None if ns.contains_key(module) => {
            add_brief(envs, ns, map, module, v).await;
        }
        None => {}
    }
    if v.get("summary").is_none() {
        v["names"] = json!(first_in(names, module));
    }
}

/// The modules that a search by name finds, best first: by their whole name, its last part, or how
/// either starts. Each with how many names are in it and below it. One that is a name too, a library
/// or a type with functions named after it, is found as that.
pub(super) async fn modules_by_name(envs: &mut Environments, ns: &NsMap, map: &DocMap, exports: Option<&[String]>, text: &str) -> Vec<Value> {
    const MOST: usize = 5;
    let score = by_name(text.trim());
    let names = read(envs, ns, exports);
    let mut counted: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
    for n in names.iter().filter(|n| n.kind != "impl") {
        let mut m = n.module;
        while !m.is_empty() {
            counted.entry(m).or_insert((0, n.pinned)).0 += 1;
            m = m.rsplit_once('.').map_or("", |(above, _)| above);
        }
    }
    let mut found: Vec<(f64, &str, usize)> = counted
        .into_iter()
        .filter(|(m, _)| !text.trim().is_empty() && !ns.contains_key(*m))
        .filter_map(|(m, (n, pinned))| Some((score(m).filter(|s| *s <= 2.0)? + if pinned { 0.25 } else { 0.0 }, m, n)))
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    found.truncate(MOST);
    let mut out = vec![];
    for (score, m, n) in found {
        let mut v = json!({ "name": m, "kind": "module", "n": n, "score": score });
        describe(envs, ns, map, &names, m, &mut v).await;
        out.push(v);
    }
    out
}

/// The first names in a module, without what they have in common. It may have none itself, only
/// ones further down.
fn first_in<'a>(names: &[Name<'a>], module: &str) -> Vec<&'a str> {
    let short = |n: &Name<'a>| n.name.strip_prefix(module).and_then(|rest| rest.strip_prefix('.')).filter(|_| n.kind != "impl");
    let own: Vec<&str> = names.iter().filter(|n| n.module == module).filter_map(short).take(FIRST).collect();
    if own.is_empty() { names.iter().filter_map(short).take(FIRST).collect() } else { own }
}

/// Each module with how many of `names` (their modules) it has. When that is more than `most`, the
/// deepest count for the one they are in, level by level. `start` is where a module's own part begins.
fn rolled_up<'a>(names: &[&'a str], start: usize, most: usize) -> Vec<(&'a str, usize)> {
    let deep = |m: &str| m[start..].split('.').count();
    let mut depth = names.iter().map(|m| deep(m)).max().unwrap_or(1);
    loop {
        let mut out: BTreeMap<&str, usize> = BTreeMap::new();
        for m in names {
            let end = m[start..].match_indices('.').nth(depth - 1).map_or(m.len(), |(i, _)| start + i);
            *out.entry(&m[..end]).or_default() += 1;
        }
        if out.len() <= most || depth == 1 {
            return out.into_iter().take(most).collect();
        }
        depth -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::rolled_up;

    #[test]
    fn modules_deep_down_count_for_the_one_they_are_in_when_there_are_too_many() {
        let names = ["shop", "shop.cart", "shop.cart", "shop.cart.price", "shop.pay.card", "ui"];
        assert_eq!(rolled_up(&names, 0, 9), [("shop", 1), ("shop.cart", 2), ("shop.cart.price", 1), ("shop.pay.card", 1), ("ui", 1)]);
        assert_eq!(rolled_up(&names, 0, 4), [("shop", 1), ("shop.cart", 3), ("shop.pay", 1), ("ui", 1)]);
        assert_eq!(rolled_up(&names, 0, 3), [("shop", 5), ("ui", 1)]);
        // One level is the least, cut where even that is too much.
        assert_eq!(rolled_up(&names, 0, 1), [("shop", 5)]);
        // Below `shop`, whose own part is `shop.`.
        assert_eq!(rolled_up(&names[1..5], 5, 2), [("shop.cart", 3), ("shop.pay", 1)]);
        assert!(rolled_up(&[], 0, 3).is_empty());
    }
}
