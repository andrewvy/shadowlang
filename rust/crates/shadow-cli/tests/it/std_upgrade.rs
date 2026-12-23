//! A codebase pinned to std 0.1.0 (which the live Hub and existing stores pin, and whose source
//! this toolchain no longer ships) still verifies, and `shadow lib upgrade std` moves it to the shipped std.

use std::path::Path;
use std::process::Command;

fn shadow(cwd: &Path, std_version: Option<&str>, args: &[&str]) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.current_dir(cwd).env("SHADOW_HOME", cwd.join(".shadow")).env("NO_COLOR", "1").env_remove("SHADOW_STORE").env_remove("SHADOW_STD_SOURCE");
    if let Some(v) = std_version {
        c.env("SHADOW_STD_SOURCE", format!("{}/../../corpus/std/{v}", env!("CARGO_MANIFEST_DIR")));
    }
    let o = c.args(args).output().unwrap();
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "shadow {}: {out}", args.join(" "));
    out
}

#[test]
fn a_codebase_on_std_0_1_0_verifies_and_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    shadow(w, Some("0.1.0"), &["init"]);
    std::fs::write(w.join("a.shd"), "fn top(): List<Int> { std.List.sortBy([3, 1, 2], fn(n: Int) => n) }\n").unwrap();
    shadow(w, None, &["edit", "a.shd"]);
    // This toolchain ships 0.6.0, and still checks the 0.1.0 pin byte for byte.
    assert!(shadow(w, None, &["lib", "show", "std"]).contains("shadowlang/std 0.1.0"));
    let up = shadow(w, None, &["lib", "upgrade", "std"]);
    assert!(up.contains("\n    used by top\n") || up.ends_with("\n    used by top\n"), "{up}");
    assert!(shadow(w, None, &["lib", "show", "std"]).contains("shadowlang/std 0.6.0"));
    assert_eq!(shadow(w, None, &["run", "top"]).trim(), "[1, 2, 3]");
    // The new names are there after the upgrade.
    std::fs::write(w.join("b.shd"), "fn price(): Text { std.Dec.fixed(std.Dec.of(25, 1), 2) ++ \" \" ++ std.Url.encode(\"a b\") }\n").unwrap();
    shadow(w, None, &["edit", "b.shd"]);
    assert_eq!(shadow(w, None, &["run", "price"]).trim(), "2.50 a%20b");
}
