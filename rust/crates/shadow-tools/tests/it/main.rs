//! shadow-tools's integration tests in one binary, so a change links one test program instead of
//! 2. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod appdocs;
mod branches;
mod builtins;
mod docsite;
mod joined;
mod marked;
mod news;
mod saved;
mod together;
mod whole;
