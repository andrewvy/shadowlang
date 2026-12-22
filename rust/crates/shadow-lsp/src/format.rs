//! Human-readable text for editor results.
//!
//! Copied verbatim from shadow-cli/src/format.rs, because shadow-cli is a binary crate and
//! cannot be depended on. It should move to a library crate that both the CLI and the language
//! server use.

use shadow_codebase::{EditResult, PatchOp};
use shadow_core::short_hash;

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
