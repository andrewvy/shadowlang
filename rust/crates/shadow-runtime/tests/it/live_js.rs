//! The live script (data/live.js) in Chrome: tests/js/live.cjs visits pages that use each `live-` attribute, and
//! tests/js/live.txt says what every step changes in the page and asks of the server. The script is made from live/;
//! that it is the newest is checked in shadow-libs (tests/it/live_script.rs).
//! Skipped where Node or Chrome is not installed. `CHROME` says where Chrome is.

use std::path::PathBuf;
use std::process::Command;

fn chrome() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CHROME") {
        return Some(path.into());
    }
    let names = ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"];
    std::env::split_paths(&std::env::var_os("PATH")?).flat_map(|dir| names.map(|n| dir.join(n))).find(|p| p.is_file())
}

#[test]
fn live_script_does_what_its_attributes_say() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let must = cfg!(target_os = "linux") && std::env::var_os("CI").is_some();
    let Some(chrome) = chrome() else {
        assert!(!must, "CI has to have Chrome for this test");
        eprintln!("Chrome is not installed: skipping the live script test");
        return;
    };
    let Ok(out) = Command::new("node").arg(dir.join("tests/js/live.cjs")).arg(chrome).arg(dir.join("data/live.js")).output() else {
        assert!(!must, "CI has to have Node for this test");
        eprintln!("Node is not installed: skipping the live script test");
        return;
    };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.trim() == "ok", "{text}");
}
