//! A library that shows std's types in its API holds an app to the std that it was built on, and
//! the app's std holds it to that release. `shadow lib upgrade std tally` moves both.

use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// `std`: the version that the toolchain has, if not this one's.
fn command(cwd: &Path, std: Option<&str>, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.current_dir(cwd).env("SHADOW_HOME", cwd.join(".shadow")).env("SHADOW_REGISTRY", cwd.with_file_name("registry")).env("NO_COLOR", "1");
    c.env_remove("SHADOW_STORE").env_remove("SHADOW_STD_SOURCE").args(args);
    if let Some(v) = std {
        c.env("SHADOW_STD_SOURCE", format!("{}/../../corpus/std/{v}", env!("CARGO_MANIFEST_DIR")));
    }
    c
}

/// What it prints, and whether it did it.
fn shadow(cwd: &Path, std: Option<&str>, args: &[&str]) -> (bool, String) {
    let o = command(cwd, std, args).output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn done(cwd: &Path, std: Option<&str>, args: &[&str]) -> String {
    let (ok, said) = shadow(cwd, std, args);
    assert!(ok, "shadow {}: {said}", args.join(" "));
    said
}

/// What a refusal with this code says to do.
fn helps<'a>(said: &'a str, code: &str) -> Vec<&'a str> {
    assert!(said.contains(&format!("error[{code}]")), "{said}");
    said.lines().filter_map(|l| l.strip_prefix("help: ")).collect()
}

fn refused(cwd: &Path, std: Option<&str>, args: &[&str]) -> String {
    let (ok, said) = shadow(cwd, std, args);
    assert!(!ok, "shadow {}: {said}", args.join(" "));
    said
}

#[test]
fn std_and_a_library_that_shows_its_types_are_upgraded_together() {
    let dir = tempfile::tempdir().unwrap();
    let [lib, app, new] = ["lib", "app", "new"].map(|d| dir.path().join(d));
    for d in [&lib, &app, &new, &dir.path().join("registry")] {
        std::fs::create_dir(d).unwrap();
    }
    let old = Some("0.1.0");
    done(&lib, old, &["init", "--no-agents"]);
    for d in [&app, &new] {
        crate::saved::copy(&lib, d);
    }
    std::fs::write(lib.join("a.shd"), "pub fn count(m: std.Map<Text, Int>): Int { std.Map.size(m) }").unwrap();
    done(&lib, old, &["edit", "a.shd"]);
    done(&lib, old, &["lib", "publish", "acme/tally", "1.0.0"]);
    done(&app, old, &["lib", "add", "acme/tally"]);
    std::fs::write(app.join("a.shd"), "fn two(): Int { tally.count(std.Map.fromList([Pair.of(\"a\", 1), Pair.of(\"b\", 2)])) }").unwrap();
    done(&app, old, &["edit", "a.shd"]);

    // This toolchain has a later std, and tally has nothing for it yet.
    let none = "acme/tally has no release yet that fits shadowlang/std 0.7.0; its publisher has to make one";
    assert_eq!(helps(&refused(&app, None, &["lib", "upgrade", "std"]), "S0915"), [none]);
    done(&lib, None, &["lib", "upgrade", "std"]);
    done(&lib, None, &["lib", "publish", "acme/tally", "2.0.0"]);
    let both = "`std` 0.7.0 and `tally` 2.0.0 fit together: `shadow lib upgrade std tally`";
    assert_eq!(helps(&refused(&app, None, &["lib", "upgrade", "std"]), "S0915"), [both]);
    // Whoever still has the earlier toolchain is told to update it, and what it can take.
    let said = refused(&new, old, &["lib", "add", "acme/tally"]);
    assert!(said.contains(": acme/tally 2.0.0 was built on shadowlang/std 0.7.0, which this version of Shadowlang ("), "{said}");
    let update = "a newer version made it: update `shadow`";
    assert_eq!(helps(&said, "S0612"), [update, "`acme/tally` 1.0.0 fits this one: `shadow lib add acme/tally@1.0.0`"]);
    assert_eq!(helps(&refused(&new, old, &["lib", "add", "acme/tally@2.0.0"]), "S0612"), [update]);
    let first = "`acme/tally` 1.0.0 fits what is here: `shadow lib add acme/tally@1.0.0`";
    let then = "`std` 0.7.0 would fit: `shadow lib upgrade std`, then add `acme/tally`";
    assert_eq!(helps(&refused(&new, None, &["lib", "add", "acme/tally"]), "S0915"), [then, first]);
    // An agent is told the same.
    let mcp = |libraries: &str| {
        let call = json!({ "name": "shadow_lib", "arguments": { "action": "upgrade", "name": libraries } });
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": call });
        let mut c = command(&app, None, &["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        writeln!(c.stdin.take().unwrap(), "{request}").unwrap();
        let said: Value = serde_json::from_slice(&c.wait_with_output().unwrap().stdout).unwrap();
        said["result"]["content"][0]["text"].as_str().unwrap().to_string()
    };
    assert_eq!(helps(&mcp("std"), "S0915"), [both]);

    let log = |d: &Path| done(d, None, &["log"]).lines().count();
    let before = log(&app);
    let up = |options: &[&str]| done(&app, None, &[&["lib", "upgrade", "std", "tally"], options].concat());
    let dry = up(&["--dry-run"]);
    assert!(dry.contains("std: shadowlang/std 0.1.0 -> 0.7.0, ") && dry.contains("\ntally: acme/tally 1.0.0 -> 2.0.0, "), "{dry}");
    let dry: Value = serde_json::from_str(&up(&["--dry-run", "--json"])).unwrap();
    let names = |v: &Value| v["libraries"].as_array().unwrap().iter().map(|l| format!("{} {} {}", l["alias"], l["name"], l["to"])).collect::<Vec<_>>();
    assert_eq!(names(&dry), [r#""std" "shadowlang/std" "0.7.0""#, r#""tally" "acme/tally" "2.0.0""#]);
    assert_eq!(log(&app), before);
    let moved = mcp("std, tally");
    assert!(moved.contains("std: shadowlang/std 0.1.0 -> 0.7.0") && moved.contains("\ntally: acme/tally 1.0.0 -> 2.0.0"), "{moved}");
    assert!(done(&app, None, &["log"]).contains("Upgrade shadowlang/std from 0.1.0 to 0.7.0 and acme/tally from 1.0.0 to 2.0.0"));
    assert_eq!(done(&app, None, &["run", "two"]).trim(), "2");
    done(&app, None, &["lib", "verify"]);
    let said = refused(&app, old, &["lib", "upgrade", "std"]);
    assert!(said.contains(": shadowlang/std 0.7.0 is a standard library that this version of Shadowlang ("), "{said}");
    let again: Value = serde_json::from_str(&up(&["--json"])).unwrap();
    assert_eq!((names(&again), &again["edit"]), (names(&dry), &Value::Null));
    assert_eq!(up(&[]), "std is already at 0.7.0\ntally is already at 2.0.0\n");
}
