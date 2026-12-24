//! A conflict in a file: how it is written there, and that code can't be saved with it.

use shadow_core::error::ShadowError;
use shadow_lang::both::{Part, either};
use shadow_lang::diagnostics::{RenderOpts, render};
use shadow_lang::lexer::lex;
use shadow_lang::markers::{marked, sign_of};
use shadow_lang::parser::parse_program;

fn whose() -> Vec<String> {
    vec!["louder: \"Greet kindly\" by you".into(), "main: \"Shorter greeting\" by ada".into()]
}

/// What stands in the file of the one who has `mine`.
fn conflict(base: &str, mine: &str, theirs: &str) -> Option<String> {
    let parts = either(base, theirs, mine)?.into_iter().map(|p| match p {
        Part::Either { was, mut ways } => {
            ways.reverse();
            Part::Either { was, ways }
        }
        same => same,
    });
    marked(&parts.collect::<Vec<_>>(), &whose())
}

fn error(src: &str) -> ShadowError {
    *parse_program(src).expect_err("nobody can save this")
}

fn told(src: &str) -> String {
    let opts = RenderOpts { source: Some(src), file: Some("app.shd"), ..Default::default() };
    render(&error(src).to_json(), &opts)
}

const BASE: &str = "fn greet(name: Text): Text {\n  \"Hello, ${name}!\"\n}";
const DEAR: &str = "fn greet(name: Text): Text {\n  \"Dear ${name}!\"\n}";
const HI: &str = "fn greet(name: Text): Text {\n  \"Hi, ${name}!\"\n}";

#[test]
fn a_spot_stands_between_lines_that_editors_know() {
    let file = conflict(BASE, DEAR, HI).unwrap();
    assert_eq!(
        file,
        "fn greet(name: Text): Text {
<<<<<<< louder: \"Greet kindly\" by you
  \"Dear ${name}!\"
||||||| before
  \"Hello, ${name}!\"
=======
  \"Hi, ${name}!\"
>>>>>>> main: \"Shorter greeting\" by ada
}
"
    );
    assert_eq!(
        told(&format!("// Greetings.\n\n{file}")),
        "error[S0114]: this conflict is still open
 --> app.shd:4:1
  |
4 | <<<<<<< louder: \"Greet kindly\" by you
  | ^^^^^^^ one spot as each side has it, up to line 10
  |
help: write it as it should be, and take out the lines that begin with `<<<<<<<`, `|||||||`, `=======` and `>>>>>>>`"
    );
}

/// What only one of them changed is not asked about.
#[test]
fn only_what_both_changed_stands_there_twice() {
    let of = |hello: &str, home: &str| format!("fn page(name: Text): Html {{\n  <main>\n    <h1>{hello}</h1>\n    <a href=\"{home}\">Home</a>\n  </main>\n}}");
    let file = conflict(&of("Hello", "/"), &of("Dear", "/start"), &of("Hi", "/")).unwrap();
    assert_eq!(file.matches("/start").count(), 1, "{file}");
    assert_eq!(error(&file).id.as_deref(), Some("S0114"));
}

/// Nothing stands between the two where there was nothing before, and an empty version is one.
#[test]
fn a_version_may_be_nothing() {
    let parts = [
        Part::Same("fn f(): Int {\n".into()),
        Part::Either { was: String::new(), ways: vec!["  let a = 1;\n".into(), String::new()] },
        Part::Same("  2\n}\n".into()),
    ];
    let file = marked(&parts, &["yours".into(), "ada's".into()]).unwrap();
    assert_eq!(file, "fn f(): Int {\n<<<<<<< yours\n  let a = 1;\n=======\n>>>>>>> ada's\n  2\n}\n");
}

#[test]
fn a_third_version_says_whose_it_is() {
    let ways = ["  1\n", "  2\n", "  3\n"].map(String::from).to_vec();
    let parts = [Part::Same("fn f(): Int {\n".into()), Part::Either { was: "  0\n".into(), ways }, Part::Same("}\n".into())];
    let file = marked(&parts, &["you", "ada", "ben"].map(String::from)).unwrap();
    assert_eq!(file, "fn f(): Int {\n<<<<<<< you\n  1\n||||||| before\n  0\n======= ada\n  2\n=======\n  3\n>>>>>>> ben\n}\n");
}

/// Somebody else's title can't end the line, nor hide what is on it.
#[test]
fn whose_it_is_stays_on_its_line() {
    let parts = [Part::Either { was: String::new(), ways: vec!["fn f(): Int { 1 }\n".into(), "fn f(): Int { 2 }\n".into()] }];
    let file = marked(&parts, &["you".into(), "ada: \"x\"\nfn evil(): Int { 1 }\u{202e}".into()]).unwrap();
    assert_eq!(file.lines().count(), 5, "{file}");
    assert!(file.ends_with(">>>>>>> ada: \"x\"\\nfn evil(): Int { 1 }\\u202e\n"), "{file}");
    let file = marked(&parts, &["you".into(), "a".repeat(500)]).unwrap();
    assert!(file.lines().all(|l| l.chars().count() < 120), "{file}");
}

/// In the middle of a text, such a line would be part of it, and saved with it.
#[test]
fn a_text_is_never_cut() {
    let of = |line: &str| format!("fn poem(): Text {{\n  \"\"\"\nfirst\n{line}\nlast\n\"\"\"\n}}");
    assert_eq!(conflict(&of("second"), &of("third"), &of("fourth")), None);
    let parts = |was: &str, ways: [&str; 2]| [Part::Either { was: was.into(), ways: ways.map(String::from).to_vec() }];
    let whole = [of("second") + "\n", of("third") + "\n", of("fourth") + "\n"];
    let file = marked(&parts(&whole[0], [&whole[1], &whole[2]]), &whose()).unwrap();
    assert_eq!(error(&file).id.as_deref(), Some("S0114"));
    // What such a text says is its own matter.
    let says = "fn how(): Text {\n  \"\"\"\n<<<<<<< yours\n=======\n>>>>>>> theirs\n\"\"\"\n}";
    assert!(lex(says).is_ok());
}

/// Wherever a line of it is left, it is told as what it is.
#[test]
fn each_line_of_it_is_refused() {
    for sign in ["<<<<<<<", "|||||||", "=======", ">>>>>>>"] {
        for (at, src) in [
            (2, format!("fn f(): Int {{\n{sign} main\n  1\n}}")),
            (3, format!("fn f(): Int {{\n  1\n{sign}\n}}")),
            (4, format!("fn f(): Html {{\n  <p>\n    Hello\n{sign}\n  </p>\n}}")),
            (4, format!("fn f(): Html {{\n  <p\n    class=\"a\"\n{sign} main\n    id=\"b\">Hello</p>\n}}")),
            (4, format!("fn f(): Html {{\n  <input\n    disabled\n{sign}\n  />\n}}")),
            (3, format!("fn f(): Html {{\n  <p>Hello</p\n{sign}\n  >\n}}")),
            (4, format!("fn f(a: Text): Html {{\n  <p>{{\n    a\n{sign}\r\n  }}</p>\n}}")),
            (1, format!("{sign} main")),
        ] {
            let e = error(&src);
            let line = e.pos.map(|p| (p.line, p.col));
            assert_eq!((e.id.as_deref(), line), (Some("S0114"), Some((at, 1))), "{src}\n{e:?}");
            let says = if sign == "<<<<<<<" { "this conflict is still open" } else { "a line is left here of what stood around a conflict" };
            assert!(e.message().starts_with(says), "{src}\n{e:?}");
        }
    }
}

#[test]
fn what_only_looks_like_it_is_none() {
    for text in ["<<<<<<", "<<<<<<<<", "<<<<<<<x", " <<<<<<< main", "=======x", "", "<", ">>>>>>>>>>>>>> a"] {
        assert_eq!(sign_of(text), None, "{text}");
    }
    assert_eq!(["<<<<<<< a", "|||||||", "=======\r\n", ">>>>>>>\n"].map(sign_of), [Some('<'), Some('|'), Some('='), Some('>')]);
    // Moved in by a space, a page says it.
    assert!(parse_program("fn f(): Html {\n  <pre>\n =======\n  </pre>\n}").is_ok());
}

#[test]
fn all_that_are_open_are_named_at_once() {
    let spot = |n: usize| format!("fn f{n}(): Int {{\n<<<<<<< you\n  1\n=======\n  2\n>>>>>>> ada\n}}\n");
    let two = told(&(spot(1) + &spot(2)));
    assert!(two.contains("another one is at line 9"), "{two}");
    let three = told(&(spot(1) + &spot(2) + &spot(3)));
    assert!(three.contains("2 more are at lines 9 and 16"), "{three}");
}
