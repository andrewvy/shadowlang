//! shadow-store's integration tests in one binary, so a change links one test program instead of
//! 5. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod bucket;
mod cache;
#[path = "../common/fakehub.rs"]
mod fakehub;
mod hubpacks;
mod line;
mod lists;
mod packed;
mod packhost;
#[path = "../../../shadow-codestore/tests/common/s3.rs"]
mod s3;
mod unanswered;
