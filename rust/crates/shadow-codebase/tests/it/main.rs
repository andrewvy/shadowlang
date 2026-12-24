//! shadow-codebase's integration tests in one binary, so a change links one test program instead of
//! 7. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

use std::sync::atomic::{AtomicU64, Ordering};

mod attributes;
mod backed_out;
mod batch;
mod both;
mod cache;
mod cannot_run;
mod changes;
mod docs;
mod effect_args;
mod effects;
mod fits;
mod friends;
mod gone;
mod history;
mod impls;
mod labels;
mod language;
mod later;
mod left_behind;
mod made;
mod names;
mod names_twice;
mod nesting;
mod newer;
mod orders;
mod packed;
mod pair;
mod partial;
mod prompt;
mod reaching;
mod reread;
mod rules;
mod settle;
mod several_files;
mod shelf;
mod signals;
mod taken;
mod thrown_away;
mod turned;
mod type_size;
mod unnamed;
mod whole_files;

/// A clock on which every edit is made later than those before it. By the real one, changes made in
/// one millisecond are ordered by their ids.
fn ticking() -> String {
    static EDITS: AtomicU64 = AtomicU64::new(0);
    format!("2026-01-01T00:00:00.{:09}Z", EDITS.fetch_add(1, Ordering::Relaxed))
}
