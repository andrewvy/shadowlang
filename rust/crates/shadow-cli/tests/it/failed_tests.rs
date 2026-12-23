//! A failed test says what was false and which values were in it, wherever the command line shows
//! one.

use std::path::Path;
use std::process::Command;

const APP: &str = r#"type Order = { id: Int, total: Int }
fn order(): Order { Order { id: 1, total: 340 } }
fn home(): Text { "${order().total}" }
test isCheap { order().total < 100 }
test isFirst { order().id == 1 }
"#;

const WHY: &str = "`order().total < 100` is false\n`order().total` is 340\n`order()` is Order { id: 1, total: 340 }";

fn shadow(work: &Path, args: &[&str]) -> (Option<i32>, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output();
    let o = o.unwrap();
    (o.status.code(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn it_says_why_wherever_it_is_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("app.shd"), APP).unwrap();
    assert_eq!(shadow(work, &["init", "--no-std", "--no-agents", "--no-dev"]).0, Some(0));
    assert_eq!(shadow(work, &["edit", "app.shd"]).0, Some(0));

    // A test that failed is told in full from the kept result too.
    for cached in ["", "  (cached)"] {
        let (code, said) = shadow(work, &["test"]);
        assert_eq!((code, said), (Some(1), format!("✗ isCheap: {}\n✓ isFirst{cached}\n", WHY.replace('\n', "\n    "))));
    }
    let results: serde_json::Value = serde_json::from_str(&shadow(work, &["test", "--json"]).1).unwrap();
    assert_eq!(results[0]["error"], WHY);

    assert_eq!(shadow(work, &["env", "create", "live", "--route", "GET /=home"]).0, Some(0));
    let line = format!("\n  ✗ 1 of 2 tests fails\n      isCheap: {}\n", WHY.replace('\n', "\n        "));
    for command in ["check", "promote"] {
        let (code, said) = shadow(work, &[command, "live"]);
        assert!(code == Some(0) && said.contains(&line), "{command}: {code:?} {said}");
    }
    let evidence: serde_json::Value = serde_json::from_str(&shadow(work, &["check", "live", "--json"]).1).unwrap();
    assert_eq!(evidence["tests"][0]["error"], WHY);
}
