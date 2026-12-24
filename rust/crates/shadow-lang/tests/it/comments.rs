//! The comments of a file stay where they are when newer code comes into it.

use crate::both::Random;
use shadow_lang::both::{Part, either, whole};
use shadow_lang::comments::{kept, kept_in, without};
use shadow_lang::lexer::{comments, fingerprint};

const GREET: &str = r#"fn greet(name: Text, loud: Bool): Text {
  // Guests first.

  // They sign the book with any spaces.
  let who = Text.trim(name);   // no spaces

  // A shout has no comma.
  if loud {
    // Like at a concert.
    "HELLO ${who}!"
  } else {
    "Hello, ${who}!" // the usual
  }
  // That's all.
}"#;

#[test]
fn a_text_without_its_comments_gets_them_all_back() {
    let bare = without(GREET);
    assert!(comments(&bare).is_empty() && fingerprint(&bare) == fingerprint(GREET), "{bare}");
    assert_eq!(kept(GREET, &bare), GREET);
    // What reads like a comment and is something else.
    let page = "fn page(): Html {\n  // The page.\n  let css = \"\"\"\n// not one\n  \"\"\";\n  <p>\n    // nor this: https://example.com\n    {\n      // but this\n      css\n    }\n  </p>\n}";
    assert_eq!(
        without(page),
        "fn page(): Html {\n  let css = \"\"\"\n// not one\n  \"\"\";\n  <p>\n    // nor this: https://example.com\n    {\n      css\n    }\n  </p>\n}"
    );
    assert_eq!(kept(page, &without(page)), page);
    assert_eq!(without("// a\nfn f(): Int { 1 } // b"), "fn f(): Int { 1 }");
}

#[test]
fn a_comment_stays_with_what_it_is_about() {
    let now = r#"fn greet(name: Text, loud: Bool): Text {
  let guests = 1;
  let who = Text.trim(Text.normalize(name));
  if loud {
    "HELLO, ${who}!"
  } else {
    "Hello, ${who}!"
  }
}"#;
    let gives = r#"fn greet(name: Text, loud: Bool): Text {
  let guests = 1;
  // Guests first.
  // They sign the book with any spaces.
  let who = Text.trim(Text.normalize(name));   // no spaces
  // A shout has no comma.
  if loud {
    // Like at a concert.
    "HELLO, ${who}!"
  } else {
    "Hello, ${who}!" // the usual
  }
  // That's all.
}"#;
    assert_eq!(kept(GREET, now), gives);
}

#[test]
fn code_may_stand_on_other_lines_now() {
    let file = "fn pick(a: Bool): Int {\n    if a {\n        // Most of them.\n        1 // one\n    } else {\n        2 // two\n    }\n}";
    let now = "fn pick(a: Bool): Int {\n  if a { 1 } else { 3 }\n}";
    let gives = "fn pick(a: Bool): Int {\n  // Most of them.\n  // two\n  if a { 1 } else { 3 } // one\n}";
    assert_eq!(kept(file, now), gives);
    // It never goes to where it would be something else.
    let file = "fn page(name: Text): Html {\n  <p>{\n    // who\n    name // ever\n  }</p>\n}";
    assert_eq!(
        kept(file, "fn page(name: Text): Html {\n  <p>\n    Hello\n    {name}\n    you\n  </p>\n}"),
        "fn page(name: Text): Html {\n  // who\n  // ever\n  <p>\n    Hello\n    {name}\n    you\n  </p>\n}"
    );
}

#[test]
fn newer_code_has_docs_of_its_own() {
    let file = "/// A todo.\ntype Todo = {\n  // Ours.\n  /// What to do.\n  text: Text, // short\n}";
    let now = "/// Something to do.\ntype Todo = {\n  /// Whether it is.\n  done: Bool,\n  /// What.\n  text: Text,\n}";
    let gives = "/// Something to do.\ntype Todo = {\n  /// Whether it is.\n  done: Bool,\n  // Ours.\n  /// What.\n  text: Text, // short\n}";
    assert_eq!(kept(file, now), gives);
}

/// What the file says, and beside it what somebody else says for the same.
fn beside(file: &str, base: &str, other: &str) -> Vec<Part> {
    kept_in(file, either(base, other, &without(file)).unwrap(), 1)
}

#[test]
fn a_spot_to_decide_has_the_comments_of_the_file() {
    let code = |greeting: &str| format!("fn greet(name: Text): Text {{\n  let who = Text.trim(name);\n  {greeting}\n}}");
    let file = "fn greet(name: Text): Text {\n  // Guests sign with spaces.\n  let who = Text.trim(name);\n  // Short is good.\n  \"Hi, ${who}!\" // really\n}";
    let parts = beside(file, &code("\"Hello, ${who}!\""), &code("\"Dear ${who}!\""));
    let ways = vec!["  \"Dear ${who}!\" // really\n".into(), "  \"Hi, ${who}!\" // really\n".into()];
    let above = "fn greet(name: Text): Text {\n  // Guests sign with spaces.\n  let who = Text.trim(name);\n  // Short is good.\n";
    let all = [Part::Same(above.into()), Part::Either { was: "  \"Hello, ${who}!\"\n".into(), ways }, Part::Same("}\n".into())];
    assert_eq!(parts, all);
    assert_eq!(parts.iter().map(|p| p.taken(1)).collect::<String>(), format!("{file}\n"));
}

#[test]
fn every_version_at_a_spot_has_the_comments_on_what_it_says() {
    let code = |a: u32, b: u32| format!("fn sum(): Int {{\n  let a = {a};\n  let b = {b};\n  a + b\n}}");
    let file = "fn sum(): Int {\n  // First.\n  let a = 10;\n  // Then.\n  let b = 20; // more\n  a + b\n}";
    let parts = kept_in(file, whole(Some(&code(1, 2)), &[without(file), code(100, 200)]), 0);
    let ways = [(10, 20), (100, 200)].map(|(a, b)| format!("  let a = {a};\n  // Then.\n  let b = {b}; // more\n"));
    let was = "  let a = 1;\n  let b = 2;\n".into();
    let all = [Part::Same("fn sum(): Int {\n  // First.\n".into()), Part::Either { was, ways: ways.into() }, Part::Same("  a + b\n}\n".into())];
    assert_eq!(parts, all);
}

/// A file may have comments wherever it likes: whatever others change, all are there afterwards,
/// and the code is what it is without them.
#[test]
fn no_comment_is_lost_and_none_becomes_code() {
    let definitions = crate::both::definitions();
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let mut tried = 0;
    while tried < 400 {
        let Some([base, one, other]) = crate::both::three(&definitions, &mut random) else { continue };
        tried += 1;
        // Comments above some of its lines, and behind others.
        let mut file = String::new();
        for (i, line) in one.lines().enumerate() {
            if i > 0 && random.below(3) == 0 {
                file += &format!("{:1$}// above {i}\n", "", random.below(6));
            }
            file += line;
            if random.below(4) == 0 && i + 1 < one.lines().count() {
                file += &format!(" // behind {i}");
            }
            file += "\n";
        }
        let file = file.trim_end();
        assert_eq!(kept(file, &without(file)), file);
        let of = |text: &str| {
            let mut all: Vec<String> = text.lines().filter_map(|l| Some(l[l.find("// ")?..].to_string())).collect();
            all.sort();
            all
        };
        for now in [&base, &other] {
            let with = kept(file, now);
            assert_eq!(fingerprint(&with), fingerprint(now), "\nfile: {file}\nnow:  {now}\ngot:  {with}\n");
            assert_eq!(of(&with), of(file), "\nfile: {file}\nnow:  {now}\ngot:  {with}\n");
        }
        let Some(parts) = either(&base, &other, &without(file)) else { continue };
        let with = kept_in(file, parts.clone(), 1);
        let says = |parts: &[Part], way: usize| parts.iter().map(|p| p.taken(way)).collect::<String>();
        assert_eq!(of(&says(&with, 1)), of(file), "\nfile: {file}\ngot:  {with:#?}\n");
        for way in 0..2 {
            assert_eq!(fingerprint(&says(&with, way)), fingerprint(&says(&parts, way)), "\nfile: {file}\ngot:  {with:#?}\n");
        }
    }
}
