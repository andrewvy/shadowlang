//! shadow-codestore's integration tests in one binary, so a change links one test program instead of
//! 15. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod approvals;
mod branches;
#[path = "../common/mod.rs"]
mod common;
mod deployview;
#[path = "../door/mod.rs"]
mod door;
mod forgery;
mod generic_compat;
mod hub;
mod hubkey;
mod machines;
mod packs;
mod passkey;
mod releases;
mod requests;
mod router;
mod secrets;
mod servers;
mod settings;
mod support;
mod tenancy;
mod tls;
mod together;
mod trustapproval;
mod versions;
