//! shadow-db's integration tests in one binary, so a change links one test program instead of
//! 4. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod atomic;
mod atomic_jobs;
mod columns;
#[path = "../common/mod.rs"]
mod common;
mod connections;
mod kept;
mod moves;
mod query;
mod races;
mod references;
mod rules;
mod sqlite;
mod values;
