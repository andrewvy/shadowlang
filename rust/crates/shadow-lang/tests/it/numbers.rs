//! A number in the source is an Int to its last digit, and one that an Int can't hold is an error.

use serde_json::{Value, json};
use shadow_lang::parse_program;

/// What `path` points at in the body of a function that is `code`.
fn at(path: &str, code: &str) -> Value {
    let decls = parse_program(&format!("fn f(x: Int): Int {{ {code} }}")).unwrap_or_else(|e| panic!("{code}: {}", e.message()));
    let body = serde_json::to_value(decls).unwrap()[0]["body"]["result"].take();
    body.pointer(path).unwrap_or_else(|| panic!("no {path} in {body}")).clone()
}

#[test]
fn a_number_keeps_every_digit() {
    for n in [0, 9_007_199_254_740_992, 9_007_199_254_740_993, 1_152_921_504_606_846_976, i64::MAX, i64::MIN] {
        assert_eq!(at("/v", &n.to_string()), json!(n));
        assert_eq!(at("/cases/0/pat/v", &format!("match x {{ {n} => 1, _ => 2 }}")), json!(n));
    }
    assert_eq!(at("/v", "9_007_199_254_740_993"), json!(9_007_199_254_740_993_i64));
    // Only the least Int is one literal with its sign, as its digits alone are no Int.
    assert_eq!(at("/k", "-9223372036854775807"), json!("unop"));
}

#[test]
fn a_number_that_does_not_fit_is_refused_where_it_stands() {
    let most = "an Int is at most 9223372036854775807";
    let least = "an Int is at least -9223372036854775808";
    for (code, col, label) in [
        ("9223372036854775808", 21, most),
        ("99999999999999999999999999", 21, most),
        ("x + 9223372036854775808", 25, most),
        ("-9223372036854775809", 22, least),
        ("match x { 9223372036854775808 => 1, _ => 2 }", 31, most),
        ("match x { -9223372036854775809 => 1, _ => 2 }", 32, least),
    ] {
        let e = parse_program(&format!("fn f(x: Int): Int {{ {code} }}")).expect_err(code).to_json();
        assert_eq!((&e["id"], &e["message"]), (&json!("S0112"), &json!("this number does not fit in an Int")), "{code}");
        assert_eq!((&e["pos"], &e["label"]), (&json!({ "line": 1, "col": col }), &json!(label)), "{code}: {e}");
    }
}
