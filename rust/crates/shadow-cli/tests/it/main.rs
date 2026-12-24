//! shadow-cli's integration tests in one binary, so a change links one test program instead of
//! 12. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

#[path = "../../../shadow-codestore/tests/common/mod.rs"]
mod common;
#[path = "../../../shadow-libs/tests/common/examples.rs"]
mod examples;

mod agents;
mod algorithms;
mod any_folder;
mod approve;
mod branches;
mod changes;
mod changes_rehash;
mod clone;
#[cfg(unix)]
mod demo;
mod dev;
mod edit_files;
mod effects;
mod env_like;
mod env_rm;
mod failed_tests;
mod flags;
mod guide;
#[cfg(unix)]
mod guide_played;
#[cfg(target_os = "linux")]
mod hub_server;
mod init;
mod join;
mod kept_here;
mod libs_assets;
mod libs_home;
#[cfg(unix)]
mod libs_script;
mod merging;
mod named_tests;
mod own_impls;
mod ports;
mod pull;
mod rehash;
mod repl;
mod requests;
mod saved;
mod secrets;
mod serve;
mod server_log;
mod short_lists;
mod sql;
mod standing;
mod std_upgrade;
mod stores;
mod story;
mod surface;
mod switch;
#[cfg(target_os = "linux")]
mod terminal;
mod together;
mod trust_rules;
