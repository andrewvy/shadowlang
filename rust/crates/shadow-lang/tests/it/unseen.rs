//! Source holds no character that nobody sees, and one fix writes them out.

use serde_json::{Value, json};
use shadow_lang::diagnostics::{RenderOpts, apply_edits, render, to_diag};
use shadow_lang::parse_program;

/// What is wrong with `src`.
fn wrong(src: &str) -> Value {
    to_diag(&parse_program(src).expect_err(src).to_json())
}

/// `src` with the fix that its error has.
fn fixed(src: &str) -> String {
    let e = wrong(src);
    assert_eq!((&e["id"], &e["message"]), (&json!("S0113"), &json!("a character that nobody sees")), "{src:?}: {e}");
    assert_eq!(e["help"][0]["applicability"], "machine", "{src:?}: {e}");
    apply_edits(src, e["help"][0]["edits"].as_array().unwrap())
}

#[test]
fn it_is_written_out_where_it_is_part_of_a_text_and_left_out_elsewhere() {
    for (src, want) in [
        ("fn f(): Text { \"a\u{202e}b\" }", r#"fn f(): Text { "a\u{202e}b" }"#),
        ("fn f(x: Text): Text { \"\u{200b}${x}\u{ad}${x ++ \"\u{1b}\"}\0\" }", r#"fn f(x: Text): Text { "\u{200b}${x}\u{ad}${x ++ "\u{1b}"}\u{0}" }"#),
        ("fn f(): Text { \"\\\u{200b}\\\\\u{200b}\" }", r#"fn f(): Text { "\u{200b}\\\u{200b}" }"#),
        ("fn f(x: Text): Int { match x { \"\u{7f}\" => 1, _ => 2 } }", r#"fn f(x: Text): Int { match x { "\u{7f}" => 1, _ => 2 } }"#),
        ("fn f(): Html { <p title=\"a\u{200f}\">b\u{2060}{\"\u{85}\"}</p> }", r#"fn f(): Html { <p title="a&#x200f;">b&#x2060;{"\u{85}"}</p> }"#),
        // What HTML can't hold, and what is only the end of a line there.
        ("fn f(): Html { <p title=\"a\0\">b\0 c\rd</p> }", "fn f(): Html { <p title=\"a\">b c\nd</p> }"),
        ("fn f(): Html { <p\u{200b} title=\"a\">b</p> }", "fn f(): Html { <p title=\"a\">b</p> }"),
        ("fn f(): Int { 1 } \u{200b}\u{e0041}// \u{200b}\nfn g()\u{200b}: Int { § }", "fn f(): Int { 1 } // \nfn g(): Int { § }"),
        ("/// Says\u{200b} hi.\u{2028}fn g(): Int { 2 }\nfn f(): Int { 1 } // One\u{2066}.", "/// Says hi. fn g(): Int { 2 }\nfn f(): Int { 1 } // One."),
        ("\u{feff}fn f():\u{200b} Int {\r  1\u{2029}}", "fn f(): Int {\n  1\n}"),
    ] {
        assert_eq!(fixed(src), want);
        assert!(want.contains('§') || parse_program(want).is_ok(), "{want}");
    }
}

#[test]
fn what_belongs_to_a_character_that_is_seen_is_fine() {
    let family = "👩\u{200d}👩\u{200d}👧 ❤\u{fe0f}";
    let src = format!(
        "/// {family}\r\nfn f(): Html {{\r\n\t<p title=\"{family}\">{family} \u{a0}{{\"\u{6cc}\u{200c}\u{62e} {family}\"}}</p>\r\n}}\r\n// 1\u{fe0f}\u{20e3}"
    );
    parse_program(&src).unwrap_or_else(|e| panic!("{}", e.to_json()));
    // A text can hold any of them, written out.
    parse_program(r#"fn f(): Text { "\u{0}\u001b\u{202e}\u{e0041}" }"#).unwrap();
}

#[test]
fn raw_text_can_only_leave_it_out() {
    let raw = "fn f(): Text { \"\"\"a\u{1b}b\"\"\" }";
    let e = wrong(raw);
    assert_eq!((&e["id"], &e["label"], &e["help"][0]["edits"]), (&json!("S0113"), &json!("here is U+001B, a control character"), &Value::Null), "{e}");
    assert_eq!(e["help"][0]["message"], "raw text has no way to write it: leave it out, or write the text as `\"..\"` with `\\u{1b}` in it");
    // The others are written out nevertheless, whichever comes first.
    let before = fixed(&format!("// \u{200b}\n{raw}"));
    assert_eq!(before, format!("// \n{raw}"));
    assert_eq!(wrong(&before)["pos"], json!({ "line": 2, "col": 20 }));
    let after = format!("{raw} // \u{200b}\u{200b}");
    let help = wrong(&after)["help"][1].clone();
    assert_eq!(help["message"], "fix the 2 others like it");
    assert_eq!(apply_edits(&after, help["edits"].as_array().unwrap()), format!("{raw} // "));
}

#[test]
fn what_is_wrong_before_it_comes_first() {
    let id = |src: &str| wrong(src)["id"].clone();
    assert_eq!(id("fn f(): Text { 'a' }\n// \u{200b}"), "S0102");
    assert_eq!(id("fn f(): Text { \"a\u{200b} }"), "S0103");
    assert_eq!(id("fn f(): Int { \u{200b} § }"), "S0113");
    // A `1` that looks like a key has nothing hidden in it, but is no number.
    assert_eq!(id("fn f(): Int { 1\u{fe0f}\u{20e3} }"), "S0101");
    // The lexer never saw what this one is in.
    let e = wrong("fn f(): Html { <p>a\u{200b}");
    assert_eq!((&e["id"], &e["help"][0]["message"]), (&json!("S0113"), &json!("leave it out, or write it as `\\u{200b}` in a text")), "{e}");
}

#[test]
fn the_error_shows_it() {
    let src = "fn admin(role: Text): Bool {\n  role == \"\u{200b}user\u{202e}\" // \u{2066}all\n}";
    let e = wrong(src);
    let shown = render(&e, &RenderOpts { source: Some(src), file: Some("a.shd"), ..Default::default() });
    assert_eq!(
        shown,
        r#"error[S0113]: a character that nobody sees
 --> a.shd:2:12
  |
2 |   role == "\u{200b}user\u{202e}" // \u{2066}all
  |            ^^^^^^^^ here is U+200B
  |
help: write it as `\u{200b}`, and fix the 2 others like it
  |
2 |   role == "\u{200b}user\u{202e}" // all
  |            ~~~~~~~~~~~~~~~~~~~~~~~~~"#
    );
    for (c, label) in [
        ('\u{202e}', "here is U+202E, which turns the text around it"),
        ('\u{200f}', "here is U+200F, which turns the text around it"),
        ('\u{2028}', "here is U+2028, where some editors start a new line"),
        ('\u{9b}', "here is U+009B, a control character"),
        ('\u{feff}', "here is U+FEFF"),
        ('\u{e0041}', "here is U+E0041"),
    ] {
        assert_eq!(wrong(&format!("fn f(): Text {{ \"{c}\" }}"))["label"], label);
    }
    assert_eq!(wrong("\u{feff}fn f(): Int { 1 }")["label"], "here is U+FEFF, which some editors put at the start of a file");
}

#[test]
fn a_mark_after_it_is_where_it_should_be() {
    // An error of its own on a line with one that a raw text of an earlier version still has.
    let src = "a\u{200b}b c";
    let e = json!({ "code": "type", "id": "S0201", "message": "no c", "span": { "start": { "line": 1, "col": 5 }, "end": { "line": 1, "col": 6 } }, "label": "here" });
    let shown = render(&e, &RenderOpts { source: Some(src), file: Some("a.shd"), ..Default::default() });
    assert!(shown.contains("1 | a\\u{200b}b c\n  |            ^ here"), "{shown}");
}
