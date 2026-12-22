//! Human-readable output, word for word as it has always printed.

use regex::Regex;
use serde_json::Value;
use shadow_codebase::{ChangeList, EditResult, Held, Move, PatchOp};
use shadow_core::short_hash;
use shadow_deploy::Trust;
use shadow_deploy::records::Evidence;
pub use shadow_deploy::review::{format_review, library_line};
use shadow_deploy::sshsig::parse_public_key;
use shadow_lang::lint::{From, GROUPS, LINTS, LintConfig, level_of};
use std::sync::LazyLock;

/// `s.padEnd(n)` counted in UTF-16 units, as JavaScript does.
pub fn pad(s: &str, n: usize) -> String {
    let len = s.encode_utf16().count();
    if len >= n { s.to_string() } else { format!("{s}{}", " ".repeat(n - len)) }
}

pub fn format_edit(r: &EditResult) -> String {
    if r.noop {
        let what = if r.unchanged.is_empty() { "nothing to do".to_string() } else { format!("{} hashed to the same definition(s)", r.unchanged.join(", ")) };
        return format!("no change: {what}. Nothing to redeploy.");
    }
    if r.patch.is_none() {
        return format!("docs saved: {}. No code changed, so there is nothing to promote.", r.docs.join(", "));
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
    if !r.docs.is_empty() {
        lines.push(format!("  docs: {}", r.docs.join(", ")));
    }
    lines.join("\n")
}

/// Conflicts a branch holds, one line per name.
pub fn format_held(held: &[Held]) -> String {
    let mut lines = vec![format!(
        "{} name{} held as a conflict (edit to resolve; nothing that reaches one can be promoted):",
        held.len(),
        if held.len() == 1 { "" } else { "s" }
    )];
    for h in held {
        let cands: Vec<String> = h
            .candidates
            .iter()
            .map(|c| format!("{} {}", short_hash(&c.change), c.hash.as_deref().map(short_hash).unwrap_or_else(|| "(removed)".into())))
            .collect();
        lines.push(format!("  ! {}  {}", h.name, cands.join(" | ")));
    }
    lines.join("\n")
}

/// `shadow changes`: newest first, what each one moved, then the conflicts held.
pub fn format_changes(l: &ChangeList) -> String {
    if l.changes.is_empty() {
        return "(no changes)".into();
    }
    let mut lines = vec![];
    for c in &l.changes {
        let moves: Vec<String> = c
            .moves
            .iter()
            .map(|m| match m {
                Move::Add { name, .. } => format!("+ {name}"),
                Move::Move { name, .. } => format!("~ {name}"),
                Move::Rename { from, to, .. } => format!("{from} → {to}"),
                Move::Delete { name, .. } => format!("- {name}"),
            })
            .collect();
        let deps = match c.deps.len() {
            0 => String::new(),
            1 => "  (1 dependency)".into(),
            n => format!("  ({n} dependencies)"),
        };
        let before = if c.legacy { "  [before change sets]" } else { "" };
        lines.push(format!("{}  {}  {}  {}{deps}{before}", short_hash(&c.id), c.time, c.author, c.intent));
        if !moves.is_empty() {
            lines.push(format!("    {}", moves.join("  ")));
        }
    }
    if l.more {
        lines.push(format!("(more: --limit {})", l.changes.len() * 2));
    }
    if !l.held.is_empty() {
        lines.push(format_held(&l.held));
    }
    lines.join("\n")
}

pub struct Unblock {
    pub blocker: String,
    pub who: &'static str,
    pub steps: Vec<String>,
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
pub fn unblock_steps(e: &Evidence) -> Vec<Unblock> {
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

pub fn format_evidence(e: &Evidence) -> String {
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
    for r in e.responds.iter().flatten() {
        lines.push(format!("  {} answers {} through {}", r.route, r.handler, r.impls.join(", ")));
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

pub fn describe_trust(t: &Trust) -> String {
    let mut lines = vec![
        format!("trust root {}{}", t.root, if t.dev { "  (DEVELOPMENT: software human keys, no presence check)" } else { "" }),
        format!(
            "  {} entr{}; threshold {} human(s); {}",
            t.seq + 1,
            if t.seq != 0 { "ies" } else { "y" },
            t.policy.threshold,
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
            "    {env}: approve {}, {} human(s){}{}, rollback by {}",
            r.approve,
            r.min,
            r.irreversible_min.filter(|n| *n != 0).map(|n| format!(", {n} for irreversible effects")).unwrap_or_default(),
            if r.not_initiator == Some(true) { ", not the initiator" } else { "" },
            r.rollback
        ));
    }
    for (b, r) in &t.branches {
        lines.push(format!(
            "  branch {b}: {} human(s) approve {}{}",
            r.min,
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
