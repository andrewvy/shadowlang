//! The blessed libraries in libs/: `libs/test.sh` builds each one with this build of `shadow`, runs
//! its tests, publishes it and runs the apps that pin them (libs/example and examples/booking).

use std::path::Path;
use std::process::Command;

#[test]
fn every_library_builds_passes_its_tests_and_publishes() {
    let dir = tempfile::tempdir().unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../libs/test.sh");
    let o = Command::new("bash")
        .arg(script)
        .env("SHADOW", env!("CARGO_BIN_EXE_shadow"))
        .env("TMPDIR", dir.path())
        .env("NO_COLOR", "1")
        .env_remove("SHADOW_HOME")
        .env_remove("SHADOW_STORE")
        .env_remove("SHADOW_STD_SOURCE")
        .output()
        .unwrap();
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "{out}");
    assert!(out.contains("example: ") && out.contains("booking: "), "the apps ran: {out}");
}
