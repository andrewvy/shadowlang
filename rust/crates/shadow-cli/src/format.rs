//! Human-readable output, word for word as it has always printed.

use shadow_codebase::{CbResult, ChangeList, Codebase, EditResult, Held, Move};
use shadow_core::ast::plain_name;
use shadow_core::short_hash;
use shadow_deploy::Trust;
pub use shadow_deploy::review::{format_evidence, format_review};
use shadow_deploy::sshsig::parse_public_key;
use shadow_deploy::util::people;
use shadow_lang::lint::{From, GROUPS, LINTS, LintConfig, level_of};

/// `s.padEnd(n)` counted in UTF-16 units, as JavaScript does.
pub fn pad(s: &str, n: usize) -> String {
    let len = s.encode_utf16().count();
    if len >= n { s.to_string() } else { format!("{s}{}", " ".repeat(n - len)) }
}

/// Rows in columns, each as wide as its widest cell. A column that is empty in every row is left out.
pub fn table(rows: &[Vec<String>]) -> String {
    let wide = |i: usize| rows.iter().filter_map(|r| r.get(i)).map(|c| c.encode_utf16().count()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..rows.iter().map(Vec::len).max().unwrap_or(0)).map(wide).collect();
    let line = |r: &Vec<String>| {
        let cells: Vec<String> = r.iter().zip(&widths).filter(|(_, w)| **w > 0).map(|(c, w)| pad(c, *w)).collect();
        cells.join("  ").trim_end().to_string()
    };
    rows.iter().map(line).collect::<Vec<_>>().join("\n")
}

pub fn format_edit(r: &EditResult) -> String {
    if r.noop {
        let what = if r.unchanged.is_empty() { "nothing to do".to_string() } else { format!("{} hashed to the same definition(s)", r.unchanged.join(", ")) };
        return format!("no change: {what}. Nothing to redeploy.");
    }
    if r.patch.is_none() {
        return format!("docs saved: {}. No code changed, so there is nothing to promote.", some_of(&r.docs));
    }
    let rebased = r.rebased_from.as_deref().map(|h| format!("  (auto-rebased from {})", short_hash(h))).unwrap_or_default();
    let mut lines = vec![format!("patch {}  {} -> {}{rebased}", short_hash(r.patch.as_deref().unwrap_or("")), short_hash(&r.base), short_hash(&r.result))];
    lines.extend(r.ops.iter().map(|o| format!("  {}", o.line())));
    if !r.unchanged.is_empty() {
        lines.push(format!("  = unchanged: {}", r.unchanged.join(", ")));
    }
    if !r.held.is_empty() {
        lines.push(format!("  ! still held as a conflict: {} (saved alone, it settles on the version here)", r.held.join(", ")));
    }
    for t in &r.todos {
        lines.push(format!("  ! todo {} still uses the old version: {}", t.name, t.error));
    }
    for h in &r.holes {
        lines.push(format!("  ? hole ?{} in {} has type {}", h.name, h.def, h.ty));
    }
    if !r.docs.is_empty() {
        lines.push(format!("  docs: {}", some_of(&r.docs)));
    }
    lines.join("\n")
}

/// The first names of a long list, and how many more there are.
fn some_of(names: &[String]) -> String {
    const SHOWN: usize = 8;
    match names.len() {
        n if n > SHOWN + 1 => format!("{} and {} more", names[..SHOWN].join(", "), n - SHOWN),
        _ => names.join(", "),
    }
}

/// Conflicts a branch holds, one line per name.
pub async fn format_held(cb: &mut Codebase, held: &[Held]) -> CbResult<String> {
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
        lines.extend(cb.held_library(h).await?.map(|what| format!("    {what}")));
    }
    Ok(lines.join("\n"))
}

/// `shadow changes`: newest first, what each one moved, then the conflicts held.
pub async fn format_changes(cb: &mut Codebase, l: &ChangeList) -> CbResult<String> {
    if l.changes.is_empty() {
        return Ok("(no changes)".into());
    }
    let mut lines = vec![];
    for c in &l.changes {
        let moves: Vec<String> = c
            .told()
            .map(|m| match m {
                Move::Add { name, .. } => format!("+ {name}"),
                Move::Move { name, .. } => format!("~ {name}"),
                Move::Rename { from, to, .. } => format!("{from} → {to}"),
                Move::Delete { name, .. } => format!("- {name}"),
                Move::Open { ty, by } => format!("+ {by} may look inside {}", plain_name(ty)),
                Move::Close { ty, by } => format!("- {by} may no longer look inside {}", plain_name(ty)),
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
        lines.push(format_held(cb, &l.held).await?);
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
