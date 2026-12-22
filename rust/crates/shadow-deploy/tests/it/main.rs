//! shadow-deploy's integration tests in one binary, so a change links one test program instead of
//! 4. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod agility;
mod compare;
mod entries;
mod fly;
mod inside;
mod lineage;
mod platform;
mod requests;
mod secrets;
