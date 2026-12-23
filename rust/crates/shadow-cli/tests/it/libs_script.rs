//! The blessed libraries: `libs/test.sh` downloads the releases that libs/published names from the
//! Hub's public registry, checks and tests each with this build of `shadow`, and runs the apps that
//! pin them (libs/example and examples/booking). Offline, run this with SHADOW_LIBS_REGISTRY= (empty):
//! everything is skipped.

use std::path::Path;
use std::process::Command;

#[test]
fn every_published_library_installs_and_passes_its_tests() {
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
    if std::env::var("SHADOW_LIBS_REGISTRY").is_ok_and(|v| v.is_empty()) {
        eprintln!("SHADOW_LIBS_REGISTRY is empty: the libraries and the apps were skipped");
    } else {
        assert!(out.contains("example: ") && out.contains("booking: "), "the script got to the apps: {out}");
    }
}
