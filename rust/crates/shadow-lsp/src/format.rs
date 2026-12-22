//! Human-readable text for editor results: `format_edit` and `format_evidence`.
//!
//! Copied verbatim from shadow-cli/src/format.rs (with only the helpers they need),
//! because shadow-cli is a binary crate and cannot be depended on. These should
//! move to a library crate that both the CLI and the language server use.

use regex::Regex;
use serde_json::Value;
use shadow_codebase::{EditResult, PatchOp};
use shadow_core::short_hash;
use shadow_deploy::records::Evidence;
use shadow_deploy::review::library_line;
use std::sync::LazyLock;

pub(crate) fn format_edit(r: &EditResult) -> String {
    if r.noop {
        let what = if r.unchanged.is_empty() { "nothing to do".to_string() } else { format!("{} hashed to the same definition(s)", r.unchanged.join(", ")) };
        return format!("no change: {what}. Nothing to redeploy.");
    }
    let rebased = r.rebased_from.as_deref().map(|h| format!("  (auto-rebased from {})", short_hash(h))).unwrap_or_default();
    let mut lines = vec![format!("patch {}  {} -> {}{rebased}", short_hash(r.patch.as_deref().unwrap_or("")), short_hash(&r.base), short_hash(&r.result))];
    for o in &r.ops {
        lines.push(match o {
            PatchOp::Add { name, hash } => format!("  + {name}  {}", short_hash(hash)),
            PatchOp::Replace { name, from, to } if from == to => format!("  ~ {name}  calls things by other names  (hash unchanged)"),
            PatchOp::Replace { name, from, to } => format!("  ~ {name}  {} -> {}", short_hash(from), short_hash(to)),
            PatchOp::Propagate { name, from, to } => format!("  ↻ {name}  {} -> {}  (dependency changed)", short_hash(from), short_hash(to)),
            PatchOp::Rename { from, to, .. } => format!("  → {from} renamed to {to}  (hash unchanged)"),
            PatchOp::Delete { name, .. } => format!("  - {name}"),
        });
    }
    if !r.unchanged.is_empty() {
        lines.push(format!("  = unchanged: {}", r.unchanged.join(", ")));
    }
    for t in &r.todos {
        lines.push(format!("  ! todo {} still uses the old version: {}", t.name, t.error));
    }
    for h in &r.holes {
        lines.push(format!("  ? hole ?{} in {} has type {}", h.name, h.def, h.ty));
    }
    lines.join("\n")
}

struct Unblock {
    blocker: String,
    who: &'static str,
    steps: Vec<String>,
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}
re!(HOLES, r"hole\(s\) reachable");
re!(FAILING, r"^failing tests: (.*)$");
re!(NEEDS_GRANT, r"^(.+) needs (.+), which (\S+) does not grant$");
re!(NEEDS_HUMAN, r"needs? human approval");
re!(NO_MIGRATION, r"^table (\S+): (?s:.)*no migration leads from them");
re!(ONE_WAY, r"^table \S+: this change is one-way");
re!(DIFFERENT, r"^table \S+: (?s:.)*different definitions are reachable");

/// For each blocker: what unblocks it, and whether that needs a human.
fn unblock_steps(e: &Evidence) -> Vec<Unblock> {
    let env = &e.env;
    e.blocked
        .iter()
        .map(|b| {
            let u = |who, steps: Vec<String>| Unblock { blocker: b.clone(), who, steps };
            if HOLES.is_match(b) {
                let mut seen = indexmap::IndexSet::new();
                for h in &e.holes {
                    seen.insert(format!("?{}", h.name));
                }
                let names = seen.into_iter().collect::<Vec<_>>().join(", ");
                let names = if names.is_empty() { "the holes".to_string() } else { names };
                return u("anyone", vec![format!("replace {names} with code and save the patch; `shadow check {env}` shows what is left")]);
            }
            if let Some(m) = FAILING.captures(b) {
                let s = if m[1].contains(',') { "" } else { "s" };
                return u("anyone", vec![format!("run `shadow test` to see why {} fail{s}, fix the code or the test, then promote again", &m[1])]);
            }
            if let Some(m) = NEEDS_GRANT.captures(b) {
                return u(
                    "human",
                    vec![
                        format!("grant it: `shadow env set {env} --grant <current grants>,{}` (`shadow env show {env}` lists the current grants)", m[2].replace(", ", ",")),
                        format!("remove the {} call from the code behind {}", &m[2], &m[1]),
                    ],
                );
            }
            if NEEDS_HUMAN.is_match(b) {
                return u("human", vec![format!("promote to open a request, then a person approves it with their own key: `shadow requests {env}`, then `shadow approve <request> --env {env}`")]);
            }
            if NO_MIGRATION.is_match(b) {
                return u("anyone", vec!["follow the steps in the message: name the old row type, write the up and down functions, and list them in the table".into(), format!("then `shadow check {env}`")]);
            }
            if ONE_WAY.is_match(b) {
                return u("anyone", vec!["add a `down` migration to the table so the version served now can read new rows".into(), format!("or accept it: `shadow promote {env} --one-way`")]);
            }
            if DIFFERENT.is_match(b) {
                return u("anyone", vec!["the `!` lines from your last `shadow edit` name the functions still on the old row type; fix them so they check, then promote again".into()]);
            }
            u("anyone", vec![format!("`shadow check {env}` shows the full evidence")])
        })
        .collect()
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

pub(crate) fn format_evidence(e: &Evidence) -> String {
    let mut lines = vec![];
    lines.push(format!("{} {}: {} -> {}", e.kind, e.env, e.from.as_deref().map(short_hash).unwrap_or_else(|| "(empty)".into()), short_hash(&e.to)));
    let ran = e.tests.iter().filter(|t| !t.cached).count();
    let pass = e.tests.iter().filter(|t| t.pass).count();
    lines.push(format!("  tests: {pass}/{} pass ({ran} run, {} cached by hash)", e.tests.len(), e.tests.len() - ran));
    for t in e.tests.iter().filter(|t| !t.pass) {
        lines.push(format!("    ✗ {}: {}", t.name, t.error.as_deref().unwrap_or("undefined")));
    }
    for d in &e.effect_delta {
        let delta: Vec<String> = d.added.iter().map(|x| format!("+{x}")).chain(d.removed.iter().map(|x| format!("-{x}"))).collect();
        let tail = if delta.is_empty() { String::new() } else { format!("  ({})", delta.join(" ")) };
        lines.push(format!("  effects {}: {{{}}}{tail}", d.route, d.after.join(", ")));
    }
    if let Some(r) = &e.routes {
        let all: Vec<String> =
            r.added.iter().map(|x| format!("+{x}")).chain(r.changed.iter().map(|x| format!("~{x}"))).chain(r.removed.iter().map(|x| format!("-{x}"))).collect();
        lines.push(format!("  routes: {}", all.join(", ")));
    }
    for t in e.tables.iter().flatten() {
        let shape = |n: Option<String>, h: &str| match n {
            Some(n) if !n.is_empty() => format!("{n} ({})", short_hash(h)),
            _ => short_hash(h),
        };
        let row = s(t, "row").unwrap_or_default();
        let served = s(t, "served").filter(|x| !x.is_empty());
        let change = match &served {
            Some(sv) if *sv != row => format!("rows {} -> {}", shape(s(t, "servedName"), sv), shape(s(t, "rowName"), &row)),
            _ => format!("rows {}", shape(s(t, "rowName"), &row)),
        };
        let older: Vec<String> = t
            .get("shapes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|x| *x != row && Some(*x) != served.as_deref())
            .map(short_hash)
            .collect();
        let older = if older.is_empty() { String::new() } else { format!(", older rows migrate on read ({})", older.join(", ")) };
        let one_way = t.get("oneWay").and_then(Value::as_bool).unwrap_or(false);
        let drops: Vec<&str> = t.get("drops").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        let drops = match drops.join(", ") {
            d if d.is_empty() => d,
            d if one_way => format!(", without {d}"),
            d => format!(", without {d} (kept while {} can {})", e.env, if e.kind == "rollback" { "go forward again" } else { "roll back" }),
        };
        let one_way = if one_way { "  (one-way: the version served now cannot read new rows)" } else { "" };
        lines.push(format!("  table {}: {change}{drops}{older}{one_way}", s(t, "name").unwrap_or_default()));
    }
    for l in e.libraries.iter().flatten() {
        lines.push(format!("  library {}: {}", l.alias, library_line(l)));
    }
    if !e.irreversible.is_empty() {
        lines.push(format!("  irreversible effects reachable: {}", e.irreversible.join(", ")));
    }
    if !e.holes.is_empty() {
        lines.push(format!("  holes reachable: {}", e.holes.iter().map(|h| format!("?{}", h.name)).collect::<Vec<_>>().join(", ")));
    }
    if let Some(g) = &e.grants {
        let added = if g.added.is_empty() { String::new() } else { format!("  (+{})", g.added.join(" +")) };
        let removed = if g.removed.is_empty() { String::new() } else { format!("  (-{})", g.removed.join(" -")) };
        lines.push(format!("  grants: {{{}}}{added}{removed}", g.after.join(", ")));
    }
    if let Some(a) = &e.approval
        && a.needed
    {
        let ni = if a.not_initiator { ", not only the one who asked" } else { "" };
        lines.push(format!("  needs approval by {} person(s){ni}: {}", a.min, a.reasons.join("; ")));
    }
    for a in &e.approvals {
        lines.push(format!("  approved by {} ({})", a.principal, a.key_id));
    }
    if !e.blocked.is_empty() {
        lines.push(format!("  BLOCKED ({}):", e.blocked.len()));
        for u in unblock_steps(e) {
            lines.push(format!("    - {}", u.blocker));
            for (i, st) in u.steps.iter().enumerate() {
                let head = if i == 0 { format!("to unblock{}", if u.who == "human" { " (needs a human)" } else { "" }) } else { "or".into() };
                lines.push(format!("      {head}: {st}"));
            }
        }
    }
    lines.join("\n")
}
