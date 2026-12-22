//! The live script (data/live.js), run with Node against a stub browser (tests/js/*.cjs): the
//! passkey ceremony, parts that follow events, parts and forms that work without a reload, parts
//! an answer names, parts that load again every few seconds, forms that a button puts under its
//! row, and lists that follow the reader.
//! Skipped where Node is not installed.

use std::path::PathBuf;
use std::process::Command;

fn run(test: &str) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Ok(out) = Command::new("node").arg(dir.join("tests/js").join(test)).arg(dir.join("data/live.js")).output() else {
        eprintln!("node is not installed: skipping the live script test");
        return;
    };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.trim() == "ok", "{text}");
}

#[test]
fn live_script_runs_the_passkey_ceremony() {
    run("live_passkey.cjs");
}

#[test]
fn live_script_refreshes_on_unnamed_and_named_events() {
    run("live_events.cjs");
}

#[test]
fn live_script_loads_parts_when_seen_and_saves_without_a_reload() {
    run("live_parts.cjs");
}

#[test]
fn live_script_marks_the_part_being_read() {
    run("live_spy.cjs");
}

#[test]
fn live_script_swaps_the_parts_an_answer_names() {
    run("live_swap.cjs");
}

#[test]
fn live_script_puts_a_form_under_a_row() {
    run("live_put.cjs");
}

#[test]
fn live_script_loads_a_part_every_few_seconds() {
    run("live_every.cjs");
}
