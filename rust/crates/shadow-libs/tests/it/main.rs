//! shadow-libs's integration tests in one binary, so a change links one test program instead of
//! 12. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod by_hand;
mod columns;
#[path = "../common/mod.rs"]
mod common;
mod compile_bench;
mod constants;
mod cost_of_arguments;
mod costs;
mod crypto_builtins;
mod deep_values;
mod guesses;
mod imports;
mod interpolation_and_pipes;
mod jets;
mod json;
mod limits;
mod live_script;
mod manage;
mod merges;
mod names;
mod passkeys;
mod passkeys_differential;
mod publishers;
mod std_cache;
mod std_crypto;
mod unicode_text;
mod whole_table;
mod whose_impl;
mod why;
