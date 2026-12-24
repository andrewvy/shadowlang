//! The lint `unused_result`: a statement that throws a `Result` away, and its error with it.

use crate::batch::codebase;
use shadow_codebase::{Codebase, EditRequest};

/// What the edit of `src` warns of: each lint, and the code with what the warning suggests.
async fn warned(cb: &mut Codebase, src: &str) -> Vec<(String, Option<String>)> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let done = cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
    let fixed = |w: &serde_json::Value| {
        let edits: Vec<_> = w["help"].as_array()?.iter().flat_map(|h| h["edits"].as_array().cloned().unwrap_or_default()).collect();
        (!edits.is_empty()).then(|| shadow_lang::diagnostics::apply_edits(src, &edits))
    };
    done.warnings.iter().map(|w| (w["lint"].as_str().unwrap().to_string(), fixed(w))).collect()
}

const SAVE: &str = "effect Store {\n  fn put(k: Text): Unit\n}\n\
    fn save(k: Text): Result<Int, Text> / {Store} { Store.put(k); Ok(1) }\n\
    fn other(k: Text): Result<Int, Int> / {Store} { Store.put(k); Err(2) }\n\
    fn find(k: Text): Option<Int> / {Store} { Store.put(k); None }\n\
    fn read(k: Text): Result<Int, Text> { if k == \"\" { Err(k) } else { Ok(1) } }";

#[tokio::test]
async fn a_result_that_nothing_looks_at_is_reported() {
    let mut cb = codebase().await;
    warned(&mut cb, SAVE).await;
    for (src, meant) in [
        // `?` where what it is in ends with a `Result` of the same error.
        (r#"fn go(): Result<Int, Text> / {Store} { save("a"); Ok(1) }"#, Some(r#"fn go(): Result<Int, Text> / {Store} { save("a")?; Ok(1) }"#)),
        (r#"fn go(): Result<Unit, Text> / {Store} { "a" |> save(); Ok(()) }"#, Some(r#"fn go(): Result<Unit, Text> / {Store} { ("a" |> save())?; Ok(()) }"#)),
        (
            r#"fn go(b: Bool): Result<Unit, Text> / {Store} { if b { save("a") } else { save("b") }; Ok(()) }"#,
            Some(r#"fn go(b: Bool): Result<Unit, Text> / {Store} { (if b { save("a") } else { save("b") })?; Ok(()) }"#),
        ),
        // Of another error, or of none.
        (r#"fn go(): Result<Int, Text> / {Store} { other("a"); Ok(1) }"#, None),
        (r#"fn go(): Unit / {Store} { save("a"); }"#, None),
        (r#"fn go(): Unit / {Store} { save("a"); () }"#, None),
        // What a lambda gives counts for the statements in it.
        (r#"fn go(ks: List<Text>): Result<List<Int>, Text> / {Store} { Ok(List.map(ks, fn(k) => { save(k); 1 })) }"#, None),
        // The types of a call that says nothing of them are known once the rest is read.
        (
            r#"fn run<a>(f: fn() -> a / {Store}): Unit / {Store} { let _ = f(); }
fn go(): Unit / {Store} { (fn() => save("a"))(); }"#,
            None,
        ),
    ] {
        assert_eq!(warned(&mut cb, &src.replace("\\n", "\n")).await, [("unused_result".to_string(), meant.map(String::from))], "{src}");
        if let Some(meant) = meant {
            assert_eq!(warned(&mut cb, meant).await, [], "{meant}");
        }
    }
}

#[tokio::test]
async fn a_result_that_is_looked_at_or_left_on_purpose_is_not() {
    let mut cb = codebase().await;
    warned(&mut cb, SAVE).await;
    for src in [
        r#"fn go(): Unit / {Store} { let _ = save("a"); }"#,
        r#"fn go(): Int / {Store} { match save("a") { Ok(n) => n, Err(_) => 0 } }"#,
        r#"fn go(): Result<Int, Text> / {Store} { save("a") }"#,
        r#"fn go(): Unit / {Store} { find("a"); }"#,
        r#"fn go(): Unit / {Store} { Store.put("a"); }"#,
        // A test sees what went wrong by what it looks at.
        r#"test itSaves { handle { save("a"); true } with Store { put(_) => resume(()) } }"#,
    ] {
        assert_eq!(warned(&mut cb, src).await, [], "{src}");
    }
    // Without effects the statement does nothing at all, which says more.
    let pure = r#"fn go(): Unit { read("a"); }"#;
    assert_eq!(warned(&mut cb, pure).await.iter().map(|w| &w.0[..]).collect::<Vec<_>>(), ["unused_value"]);
}
