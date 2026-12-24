//! The README's `bash examples/demo.sh`: the whole loop, played with the binary under test.

use crate::ports::free_ports;
use std::path::Path;
use std::process::Command;

#[test]
fn the_demo_plays_to_its_end() {
    let home = tempfile::tempdir().unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/demo.sh");
    let mut demo = Command::new("bash");
    demo.arg(script).env("SHADOW", env!("CARGO_BIN_EXE_shadow")).env("SHADOW_HOME", home.path().join(".shadow"));
    // It serves the app on one port, and a Hub on the next.
    demo.env("HOME", home.path()).env("PORT", free_ports(2).to_string()).env("NO_COLOR", "1");
    demo.env_remove("SHADOW_STORE").env_remove("SHADOW_STORE_TOKEN");
    let o = demo.output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "{said}");
    let wrong: Vec<&str> = said.lines().filter(|l| l.starts_with("error") || l.starts_with("warning")).collect();
    assert!(wrong.is_empty(), "{wrong:?} in\n{said}");
    for part in ["Hello, Grace!", "✓ Merged #1  Send a welcome message", "created 3", "✓ prod is back on ", "created 4"] {
        assert!(said.contains(part), "no {part:?} in\n{said}");
    }
}
