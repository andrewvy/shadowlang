//! A failed test says what was false and which values were in it, and code that stops with an error
//! says where it was, wherever the command line shows one.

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
    let told = format!("✗ isCheap\n  {}\n\n1 of 2 tests fails\n", WHY.replace('\n', "\n    "));
    for _ in 0..2 {
        assert_eq!(shadow(work, &["test"]), (Some(1), told.clone()));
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

const SPLIT: &str = r#"/// What each person pays.
fn share(bill: Int, people: Int): Int {
  bill / people
}

fn split(bills: List<Int>, people: Int): List<Int> {
  List.map(bills, fn(b) => share(b, people))
}

fn power(n: Int): Int { Int.pow(2, n) }

test nobody { split([10, 20], 0) == [] }
"#;

const STOPPED: &str = r#"error[S0704]: division by zero
 --> share:2:3
  |
2 |   bill / people
  |   ^^^^^^^^^^^^^
  |
  = note: called from `split`, line 2: `share(b, people)`

For more information about this error, try `shadow explain S0704`.
"#;

#[test]
fn code_that_stops_says_on_which_line_it_was() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("split.shd"), SPLIT).unwrap();
    assert_eq!(shadow(work, &["init", "--no-agents", "--no-dev", "--no-app"]).0, Some(0));
    assert_eq!(shadow(work, &["edit", "split.shd"]).0, Some(0));
    assert_eq!(shadow(work, &["run", "split", "[90]", "0"]), (Some(1), STOPPED.into()));

    let e: serde_json::Value = serde_json::from_str(&shadow(work, &["run", "split", "[90]", "0", "--json"]).1).unwrap();
    let place = |def: &str, col: u32, code: &str| serde_json::json!({ "def": def, "line": 2, "col": col, "code": code });
    assert_eq!(e["error"]["trace"], serde_json::json!([place("share", 3, "bill / people"), place("split", 28, "share(b, people)")]));
    assert_eq!((&e["error"]["def"], &e["error"]["span"]["start"]), (&"share".into(), &serde_json::json!({ "line": 2, "col": 3 })));

    // The line is one of the reader's own, also when a library's code is what failed there.
    let (code, said) = shadow(work, &["run", "power", "64"]);
    let line = " --> power:2:3\n  |\n2 |   std.Int.pow(2, n)\n  |   ^^^^^^^^^^^^^^^^^ fails in `std.Int.pow`, line ";
    assert!(code == Some(1) && said.contains(line), "{said}");

    let told = "✗ nobody\n  division by zero\n    in `share`, line 2: `bill / people`\n    called from `split`, line 2: `share(b, people)`\n    called from `nobody`, line 2: `split([10, 20], 0)`\n";
    let (code, said) = shadow(work, &["test"]);
    assert!(code == Some(1) && said.starts_with(told), "{said}");

    assert_eq!(shadow(work, &["env", "create", "live", "--route", "GET /power/:n=power"]).0, Some(0));
    assert_eq!(shadow(work, &["promote", "live"]).0, Some(0));
    assert_eq!(shadow(work, &["call", "live", "split", "[90]", "0", "--grant", "none"]), (Some(1), STOPPED.into()));
}
