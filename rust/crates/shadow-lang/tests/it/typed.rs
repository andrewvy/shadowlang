//! Code as somebody types it at a prompt: statements or definitions, whole or not yet.

use shadow_lang::surface::SStmt;
use shadow_lang::{Typed, goes_on, parse_typed};

fn statements(src: &str) -> Vec<SStmt> {
    match parse_typed(src) {
        Ok(Typed::Statements(s)) => s,
        Ok(Typed::File(_)) => panic!("definitions: {src}"),
        Err(e) => panic!("{src}: {}", e.to_json()),
    }
}

#[test]
fn an_expression_or_a_let_needs_no_block() {
    assert!(matches!(&statements("1 + 2")[..], [SStmt::Expr { .. }]));
    assert!(matches!(&statements("let x = 1")[..], [SStmt::Let { name, .. }] if name == "x"));
    assert!(matches!(&statements("let x = 1; x + 1")[..], [SStmt::Let { .. }, SStmt::Expr { .. }]));
    assert!(matches!(&statements("fn(n: Int) => n")[..], [SStmt::Expr { .. }]), "a function without a name is a value");
}

#[test]
fn what_a_file_holds_is_read_as_in_a_file() {
    for src in ["fn f(): Int { 1 }", "/// Docs.\nfn f(): Int { 1 }", "type A = { n: Int }", "test t { true }", "use std.List", "pub fn f(): Int { 1 }"] {
        assert!(matches!(parse_typed(src), Ok(Typed::File(_))), "{src}");
    }
}

#[test]
fn code_goes_on_only_if_more_could_make_it_right() {
    let on = |src: &str| goes_on(src, &parse_typed(src).err().unwrap_or_else(|| panic!("{src} is whole")));
    for src in ["f(1,", "1 +", "let x =", "fn f(): Int {", "\"\"\"a", "match x {", "[1, 2", "<p>a", "let x = <p>a", "<p class="] {
        assert!(on(src), "{src}");
    }
    for src in ["f(1))", "\"a", "1 + ]", "fn f() }"] {
        assert!(!on(src), "{src}");
    }
}
