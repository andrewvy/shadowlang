//! The live script's passkey ceremony (`live-passkey` forms), run with Node against a stub
//! browser (tests/js/live_passkey.cjs). Skipped where Node is not installed.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn live_script_runs_the_passkey_ceremony() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Ok(out) = Command::new("node").arg(dir.join("tests/js/live_passkey.cjs")).arg(dir.join("data/live.js")).output() else {
        eprintln!("node is not installed: skipping the live script test");
        return;
    };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.trim() == "ok", "{text}");
}

#[test]
fn live_script_refreshes_on_unnamed_and_named_events() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Ok(out) = Command::new("node").arg(dir.join("tests/js/live_events.cjs")).arg(dir.join("data/live.js")).output() else {
        eprintln!("node is not installed: skipping the live script test");
        return;
    };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.trim() == "ok", "{text}");
}
