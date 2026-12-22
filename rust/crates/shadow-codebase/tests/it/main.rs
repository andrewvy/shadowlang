//! shadow-codebase's integration tests in one binary, so a change links one test program instead of
//! 7. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod batch;
mod cache;
mod cannot_run;
mod changes;
mod docs;
mod effects;
mod friends;
mod history;
mod impls;
mod language;
mod later;
mod made;
mod names;
mod nesting;
mod packed;
mod partial;
