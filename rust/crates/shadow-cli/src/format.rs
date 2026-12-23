//! What commands say to people.

use crate::hublink::count;
use indexmap::IndexMap;
use shadow_codebase::changes::authored_moves;
use shadow_codebase::docs::README;
use shadow_codebase::{CbResult, Change, ChangeList, Codebase, DocMap, EditResult, Held, Move, PatchOp};
use shadow_core::ast::plain_name;
use shadow_core::hash::split_hash;
use shadow_core::short_hash;
use shadow_deploy::Trust;
use shadow_deploy::look::{Look, cut, pad, table, width, widths, wrap};
use shadow_deploy::requests::title_of;
pub use shadow_deploy::review::format_review;
use shadow_deploy::sshsig::parse_public_key;
use shadow_deploy::util::people;
use shadow_lang::lint::{From, GROUPS, LINTS, LintConfig, level_of};
use std::collections::{HashMap, HashSet};

/// One of a list of definitions.
pub struct Row {
    pub name: String,
    /// None for what the language has itself.
    pub hash: Option<String>,
    /// What it is: a function's type, a type's fields.
    pub is: String,
    /// What else there is to say of it.
    pub note: String,
}

/// Definitions in columns: what each is called, its hash where there is room for it, and what it
/// is. At a terminal that is as much of it as fits in a line; `whole` goes on in the next one.
pub fn listing(look: &Look, rows: &[Row], whole: bool) -> String {
    const WIDEST: usize = 32;
    const HASH: usize = 11;
    const NARROW: usize = 80;
    let columns = look.columns.unwrap_or(usize::MAX);
    let names = rows.iter().map(|r| width(&r.name)).max().unwrap_or(0).min(WIDEST);
    let at = if columns < NARROW { names + 2 } else { names + HASH + 4 };
    let line = |r: &Row| {
        let hash = r.hash.as_deref().map_or("built in".into(), short_hash);
        let hash = if columns < NARROW { String::new() } else { format!("{}  ", look.dim(&pad(&hash, HASH))) };
        let start = format!("{}  {hash}", pad(&r.name, names));
        if !whole && look.columns.is_some() {
            return format!("{start}{}", cut(&r.is, columns.saturating_sub(width(&start)).max(HASH)));
        }
        let mut lines = look.flow(at, &[(Look::usual, &r.is)]);
        lines[0] = format!("{start}{}", lines[0].trim_start());
        let last = lines.last_mut().expect("a definition is something");
        let note = format!("({})", r.note);
        match r.note.is_empty() {
            true => {}
            false if width(last) + 2 + width(&note) <= columns => *last += &format!("  {}", look.dim(&note)),
            false => lines.push(format!("{}{}", " ".repeat(at), look.dim(&note))),
        }
        lines.join("\n")
    };
    rows.iter().map(|r| line(r).trim_end().to_string()).collect::<Vec<_>>().join("\n")
}

/// Many definitions by what is before the last dot of their names. Each is a kind, a name and what
/// it is.
pub fn names_only(look: &Look, rows: &[(&str, &str, &str)]) -> String {
    /// More names than these are cut at the end of a line, at a terminal.
    const MANY: usize = 600;
    const WIDEST: usize = 24;
    let mut spaces: IndexMap<&str, Vec<String>> = IndexMap::from([("", vec![])]);
    let of = |kind: &str| rows.iter().filter(|r| r.0 == kind).count();
    let (tests, libs) = (of("test"), of("lib"));
    for (_, name, _) in rows.iter().filter(|r| !matches!(r.0, "test" | "lib")) {
        let (space, last) = name.rsplit_once('.').unwrap_or(("", name));
        spaces.entry(space).or_default().push(last.into());
    }
    for (_, name, is) in rows.iter().filter(|r| r.0 == "lib") {
        spaces.insert(name, vec![is.to_string()]);
    }
    spaces.retain(|_, names| !names.is_empty());
    let label = spaces.keys().map(|s| width(s)).max().unwrap_or(0).min(WIDEST);
    let at = if label == 0 { 0 } else { label + 2 };
    let mut lines = vec![];
    for (space, names) in &spaces {
        let start = if at == 0 { String::new() } else { format!("{}  ", pad(space, label)) };
        if look.columns.is_some() && rows.len() > MANY {
            lines.push(format!("{}{}", start, look.names(names, width(&start))));
            continue;
        }
        let all = names.join(", ");
        for (i, line) in look.columns.map_or(vec![all.clone()], |c| wrap(&all, c.saturating_sub(at).max(20))).into_iter().enumerate() {
            lines.push(if i == 0 { format!("{start}{line}") } else { format!("{}{line}", " ".repeat(at)) });
        }
    }
    let and = if tests == 0 { String::new() } else { format!(" and {}", count(tests, "test")) };
    let more = look.dim("`shadow ls <text>` or `shadow ls --long` says what they are");
    format!("{}\n\n{}{and}. {more}", lines.join("\n"), count(rows.len() - tests - libs, "definition"))
}

/// What an edit did to a branch: the version that it has now, the names that changed, and what is
/// left to do. `what` was to go there: a file, a branch.
pub async fn format_edit(cb: &mut Codebase, look: &Look, branch: &str, what: &str, r: &EditResult) -> CbResult<String> {
    let todo = |what: String| format!("  {} {what}", look.yellow("!"));
    let meanwhile = if r.rebased_from.is_some() { look.dim(", on top of what changed there meanwhile") } else { String::new() };
    let mut lines = vec![match (r.noop, &r.patch) {
        (true, _) => format!("{branch} has all of {what} already"),
        (_, None) => look.done("Saved the docs. The code is the same, so there is nothing to promote"),
        _ => look.done(&format!("{branch} is now {}{meanwhile}", look.bold_version(&r.result))),
    }];
    lines.extend(brought(cb, look, &r.ops, &r.docs, &r.doc_map).await?);
    for t in &r.todos {
        let why = t.error.strip_prefix(&format!("{}: ", t.name)).unwrap_or(&t.error);
        lines.push(todo(format!("{} still uses the old version: {why}", t.name)));
    }
    for h in &r.holes {
        lines.push(format!("  {} hole ?{} in {} has type {}", look.yellow("?"), h.name, h.def, h.ty));
    }
    Ok(lines.join("\n"))
}

/// What came to a branch, a line for each sign: names, what uses them and only follows, and what
/// their docs, pages and guides say otherwise. `docs`: which of those (`EditResult::docs`), as the
/// doc map `map` has them now.
pub async fn brought(cb: &mut Codebase, look: &Look, ops: &[PatchOp], docs: &[String], map: &str) -> CbResult<Vec<String>> {
    let wrote = authored_moves(ops);
    let wrote: Vec<&Move> = wrote.iter().collect();
    let libs = libraries(cb, &wrote).await?;
    let mut lines = moved(look, &wrote, &libs);
    let wrote: HashSet<&str> = wrote.iter().flat_map(|m| m.names()).collect();
    let follow = ops.iter().filter_map(|op| match op {
        PatchOp::Propagate { name, .. } if !wrote.contains(name.as_str()) && !under(&libs, name) => Some(name.clone()),
        _ => None,
    });
    let follow: Vec<String> = follow.collect();
    if !follow.is_empty() {
        lines.push(look.dim(&format!("    used by {}", look.names(&follow, 12))));
    }
    // One that is new or gone says so once.
    let whole = |name: &str| ops.iter().any(|op| matches!(op, PatchOp::Add { name: n, .. } | PatchOp::Delete { name: n, .. } if n == name));
    let map = if docs.is_empty() || map.is_empty() { DocMap::default() } else { cb.get_doc_map(map).await? };
    let mut by_sign: IndexMap<(char, &str), Vec<String>> = IndexMap::new();
    for what in docs {
        let (sign, of, name) = match what.split_once(' ') {
            Some(("pub" | "private", name)) if whole(name) => continue,
            Some(("pub", name)) => ('+', "pub ", name),
            Some(("private", name)) => ('-', "pub ", name),
            Some(("doc", page)) => (if map.pages.contains_key(page) { '~' } else { '-' }, "docs of ", page),
            Some(("guide", name)) => (if map.guides.contains_key(name) { '~' } else { '-' }, "", what.as_str()),
            Some(_) => ('~', "", what.as_str()),
            None if what == README => (if map.readme.is_some() { '~' } else { '-' }, "", what.as_str()),
            // What is new or reads differently says so for its docs too.
            None if wrote.contains(what.as_str()) => continue,
            None => (if map.names.contains_key(what) { '~' } else { '-' }, "docs of ", what.as_str()),
        };
        by_sign.entry((sign, of)).or_default().push(name.into());
    }
    lines.extend(by_sign.iter().map(|((sign, of), names)| format!("  {}", look.signed(*sign, &format!("{of}{}", look.names(names, 4 + width(of)))))));
    Ok(lines)
}

/// Rows in columns, a line for each. At a terminal column `at` has only the room that the others
/// leave it.
pub fn fitted(look: &Look, mut rows: Vec<Vec<String>>, at: usize) -> Vec<String> {
    const NARROWEST: usize = 20;
    if let Some(columns) = look.columns {
        let others = |(i, w): (usize, usize)| if i == at || w == 0 { 0 } else { w + 2 };
        let room = columns.saturating_sub(widths(&rows).into_iter().enumerate().map(others).sum()).max(NARROWEST);
        rows.iter_mut().for_each(|r| r[at] = cut(&r[at], room));
    }
    table(&rows).lines().map(str::to_string).collect()
}

/// The libraries that these add, move or remove, by alias, and how many of its names each changes.
async fn libraries(cb: &mut Codebase, moves: &[&Move]) -> CbResult<HashMap<String, usize>> {
    let names = || moves.iter().flat_map(|m| m.names());
    let spaces: HashSet<&str> = names().filter_map(|n| Some(n.split_once('.')?.0)).collect();
    let mut libs = HashMap::new();
    for m in moves {
        if let Move::Add { name, hash } | Move::Move { name, to: hash, .. } | Move::Delete { name, hash } = m
            && spaces.contains(name.as_str())
            && cb.is_library(hash).await?
        {
            libs.insert(name.clone(), names().filter(|n| n.split_once('.').is_some_and(|(alias, _)| alias == name)).count());
        }
    }
    Ok(libs)
}

/// Whether a name is one that these libraries bring.
fn under(libs: &HashMap<String, usize>, name: &str) -> bool {
    name.split_once('.').is_some_and(|(alias, _)| libs.contains_key(alias))
}

/// The names that these move, in a line for each sign: `+ Note, notes.add`. What a library brings
/// is counted beside its alias.
fn moved(look: &Look, moves: &[&Move], libs: &HashMap<String, usize>) -> Vec<String> {
    let shown = |n: &str| match libs.get(n) {
        Some(names) => format!("{n} ({})", count(*names, "name")),
        None => n.to_string(),
    };
    let mut by_sign: IndexMap<char, Vec<String>> = ['~', '+', '-'].into_iter().map(|sign| (sign, vec![])).collect();
    let mut lists = vec![];
    for m in moves {
        let (sign, what) = match m {
            Move::Add { name, .. } if !under(libs, name) => ('+', shown(name)),
            Move::Move { name, .. } if !under(libs, name) => ('~', shown(name)),
            Move::Delete { name, .. } if !under(libs, name) => ('-', shown(name)),
            Move::Rename { from, to, .. } => ('~', format!("{from} → {to}")),
            Move::Open { ty, by } => {
                lists.push(('+', format!("{by} may look inside {}", plain_name(ty))));
                continue;
            }
            Move::Close { ty, by } => {
                lists.push(('-', format!("{by} may no longer look inside {}", plain_name(ty))));
                continue;
            }
            _ => continue,
        };
        by_sign[&sign].push(what);
    }
    let some = by_sign.iter().filter(|(_, names)| !names.is_empty()).map(|(sign, names)| (*sign, look.names(names, 4)));
    some.chain(lists).map(|(sign, what)| format!("  {}", look.signed(sign, &what))).collect()
}

/// The conflicts that a branch holds: what each side did to each name.
pub async fn format_held(cb: &mut Codebase, look: &Look, held: &[Held]) -> CbResult<String> {
    let one = held.len() == 1;
    let (n, these) = (count(held.len(), "conflict"), if one { "it" } else { "these" });
    let mut lines = vec![format!("{} {n}: both sides changed {these}", look.yellow("!"))];
    let wide = held.iter().map(|h| width(&h.name)).max().unwrap_or(0);
    for h in held {
        let mut sides = vec![];
        for c in &h.candidates {
            let gone = if c.hash.is_none() { "deleted in " } else { "" };
            sides.push(match cb.get_changes(std::slice::from_ref(&c.change)).await?.pop() {
                Some(by) => format!("{gone}\"{}\" by {}", title_of(&by.intent), look.who(&by.author)),
                None => format!("{gone}{}", id_of(&c.change)),
            });
        }
        lines.push(format!("    {}  {}", pad(&h.name, wide), sides.join(" or ")));
        lines.extend(cb.held_library(h).await?.map(|what| format!("    {}  {what}", pad("", wide))));
    }
    lines.push(look.dim(match one {
        true => "  Save it as it should be to settle it. Until then nothing that uses it can be promoted.",
        false => "  Save them as they should be to settle them. Until then nothing that uses them can be promoted.",
    }));
    Ok(lines.join("\n"))
}

/// The first digits of a change's id, by which `shadow pick` and `shadow back-out` take it.
fn id_of(change: &str) -> &str {
    let hex = split_hash(change).map_or(change, |(_, hex)| hex);
    hex.get(..8).unwrap_or(hex)
}

/// `shadow changes`: newest first, what each one moved, then the conflicts held.
pub async fn format_changes(cb: &mut Codebase, look: &Look, l: &ChangeList) -> CbResult<String> {
    if l.changes.is_empty() {
        return Ok(format!("{} has no changes yet", l.branch));
    }
    let row = |c: &Change| vec![look.yellow(id_of(&c.id)), title_of(&c.intent).into(), look.dim(&look.who(&c.author)), look.dim(&look.ago(&c.time))];
    let mut lines = vec![];
    for (c, row) in l.changes.iter().zip(fitted(look, l.changes.iter().map(row).collect(), 1)) {
        lines.push(row);
        let told: Vec<&Move> = c.told().collect();
        lines.extend(moved(look, &told, &libraries(cb, &told).await?));
    }
    if l.more {
        lines.push(look.dim(&format!("older ones: --limit {}", l.changes.len() * 2)));
    }
    if !l.held.is_empty() {
        lines.push(String::new());
        lines.push(format_held(cb, look, &l.held).await?);
    }
    Ok(lines.join("\n"))
}

pub fn describe_trust(t: &Trust) -> String {
    let mut lines = vec![
        format!("trust root {}{}", t.root, if t.dev { "  (DEVELOPMENT: software human keys, no presence check)" } else { "" }),
        format!(
            "  {} entr{}; threshold {}; {}",
            t.seq + 1,
            if t.seq != 0 { "ies" } else { "y" },
            people(t.policy.threshold),
            if t.policy.require_uv { "PIN or biometric required" } else { "touch required" }
        ),
    ];
    lines.push("  keys:".into());
    for k in t.keys.values() {
        let how = if let Some(c) = &k.webauthn {
            // Passkeys made with the original algorithms read as they always did; the rest name theirs.
            if shadow_deploy::webauthn::algs::is_post_quantum(&k.alg()) || !shadow_deploy::webauthn::algs::passkey_supported(c.alg) {
                format!("passkey \"{}\" {}", k.label.as_deref().unwrap_or(""), k.alg())
            } else {
                format!("passkey \"{}\"", k.label.as_deref().unwrap_or(""))
            }
        } else if k.pq.is_some() {
            k.alg()
        } else if let Some(sh) = &k.ssh {
            parse_public_key(sh).map(|p| p.key_type).unwrap_or_else(|_| "?".into())
        } else {
            "?".into()
        };
        lines.push(format!(
            "    {} {} {how}{}{}{}  {}",
            pad(&k.principal, 20),
            pad(&k.kind, 5),
            if k.presence == "none" { " (software)" } else { "" },
            k.scopes.as_ref().map(|s| format!("  scopes {}", s.join(","))).unwrap_or_default(),
            k.expires.as_ref().map(|x| format!("  until {x}")).unwrap_or_default(),
            k.key_id
        ));
    }
    if let Some(a) = &t.policy.algorithms {
        lines.push(format!("  algorithms: {}", describe_algorithms(a)));
    }
    if !t.revoked.is_empty() {
        let r: Vec<String> = t.revoked.iter().map(|(id, (k, why))| format!("{} {id} ({why})", k.principal)).collect();
        lines.push(format!("  revoked: {}", r.join("; ")));
    }
    lines.push(format!("  hub: {}", t.hub_key.as_deref().unwrap_or("none named (clients pin the key their store reports)")));
    lines.push(if t.envs.is_empty() { "  strict environments: none".into() } else { "  strict environments:".into() });
    for (env, r) in &t.envs {
        lines.push(format!(
            "    {env}: approve {}, {}{}{}, rollback by {}",
            r.asks(),
            people(r.min),
            r.irreversible_min.filter(|n| *n != 0).map(|n| format!(", {n} for irreversible effects")).unwrap_or_default(),
            if r.not_initiator == Some(true) { ", not the initiator" } else { "" },
            r.rollback
        ));
    }
    for (b, r) in &t.branches {
        lines.push(format!(
            "  branch {b}: {} approve{} {}{}",
            people(r.min),
            if r.min == 1 { "s" } else { "" },
            if r.when == "always" { "every change" } else { "an agent's changes" },
            if r.not_initiator == Some(true) { ", not the initiator alone" } else { "" }
        ));
    }
    lines.join("\n")
}

/// `shadow lint list`.
pub fn lint_table(cfg: &LintConfig) -> String {
    let rows = LINTS.iter().map(|(n, g, summary)| {
        let (lv, from) = level_of(n, None, cfg);
        let lv = format!("{}{}", lv.as_str(), if from == From::Default { "" } else { "*" });
        format!("  {} {} {} {summary}", pad(n, 20), pad(g, 12), pad(&lv, 6))
    });
    let groups = GROUPS.iter().map(|(g, lv, doc)| {
        let l = cfg.levels.as_ref().and_then(|m| m.get(*g)).copied().unwrap_or(*lv);
        format!("  {} {} {doc}", pad(g, 12), pad(l.as_str(), 6))
    });
    let allows: Vec<String> =
        cfg.allow.iter().flatten().map(|a| format!("  {} in {}{}", a.lint, a.def, a.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default())).collect();
    let mut out = vec![format!("{} {} level", pad("lint", 22), pad("group", 12))];
    out.extend(rows);
    out.push(String::new());
    out.push("groups:".into());
    out.extend(groups);
    if !allows.is_empty() {
        out.push(String::new());
        out.push("allowed for one definition:".into());
        out.extend(allows);
    }
    out.push(String::new());
    out.push("* set in this workspace. Change a level with `shadow lint set <lint|group> allow|warn|deny`; `shadow explain <lint>` says more.".into());
    out.join("\n")
}

/// One line for a trust policy's algorithm rules.
pub fn describe_algorithms(a: &shadow_deploy::trust::AlgPolicy) -> String {
    let mut parts = vec![];
    for (who, l) in [("people", &a.human), ("agents", &a.agent), ("hub", &a.hub)] {
        if let Some(l) = l {
            parts.push(format!("{who} {}", l.join(" or ")));
        }
    }
    if !a.retired.is_empty() {
        parts.push(format!("retired {}", a.retired.join(", ")));
    }
    if !a.distrusted.is_empty() {
        parts.push(format!("distrusted {}", a.distrusted.join(", ")));
    }
    if a.require_post_quantum {
        parts.push("post-quantum required".into());
    }
    if parts.is_empty() { "any".into() } else { parts.join("; ") }
}
