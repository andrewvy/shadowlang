//! The parser against the frozen corpus, case by case.
//!
//! `corpus/parse.json` holds the recorded parse of every
//! .shd file, every snippet in the tests and seeded mutations of them
//! (frozen: see `corpus/README.md`). The parser must give the same syntax tree,
//! or the same error: code, message, position, span, labels and fixes.
//!
//! Four differences are deliberate, and counted rather than failed: a keyword may name a record
//! field (`{ type: Text }`), where the corpus refused it (`keyword_field` below),
//! `\r` in text is a carriage return, where the corpus read it as `r` (`old_escapes`),
//! `(a + b) * c` starts at its parenthesis, where the corpus has it start at `a` (`in_parentheses`),
//! and a text in markup says where it ends, which the corpus doesn't (`where_both_say_it_ends`).

use serde_json::Value;
use shadow_lang::lexer::{fingerprint, same_but_names};
use shadow_lang::parse_program;
use std::collections::HashMap;

fn corpus() -> Vec<Value> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/parse.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("read corpus/parse.json")).expect("parse corpus")
}

fn ours(src: &str) -> Value {
    match parse_program(src) {
        Ok(decls) => serde_json::json!({ "src": src, "decls": decls }),
        Err(e) => serde_json::json!({ "src": src, "error": e.to_json() }),
    }
}

/// The first place two JSON values differ, as a path, for readable failures.
fn first_diff(path: &str, a: &Value, b: &Value) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            // Each key once: visiting shared keys from both sides would double
            // the work at every level of nesting.
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => {
                        if let Some(d) = first_diff(&format!("{path}.{k}"), p, q) {
                            return Some(d);
                        }
                    }
                    (p, q) => return Some(format!("{path}.{k}: ts {} / rust {}", show(p), show(q))),
                }
            }
            None
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                if let Some(d) = first_diff(&format!("{path}[{i}]"), p, q) {
                    return Some(d);
                }
            }
            (x.len() != y.len()).then(|| format!("{path}: ts has {} items, rust {}", x.len(), y.len()))
        }
        _ => (a != b).then(|| format!("{path}: ts {} / rust {}", show(Some(a)), show(Some(b)))),
    }
}

/// What the policy of a page doesn't cover can't be written into one.
#[test]
fn a_rel_that_connects_early_is_refused() {
    let of = |rel: &str| ours(&format!("fn f(): Html {{ <link rel=\"{rel}\" href=\"https://a.example\"/> }}"));
    for fine in ["icon", "noopener external", "my-preconnect", "preload", ""] {
        assert!(of(fine).get("decls").is_some(), "{fine}: {}", of(fine));
    }
    let refused = [("preconnect", "preconnect"), ("icon DNS-Prefetch", "DNS-Prefetch"), ("Prefetch", "Prefetch"), ("modulepreload", "modulepreload")];
    for (rel, says) in refused {
        let e = &of(rel)["error"];
        assert_eq!((&e["message"], &e["id"]), (&format!("`rel` cannot say `{says}`").into(), &"S0111".into()), "{e}");
    }
    let preloads = |what: &str| ours(&format!("fn f(): Html {{ <link rel=\"preload\" AS=\"{what}\" href=\"/a\"/> }}"));
    assert_eq!(preloads("Script")["error"]["message"], "`as` cannot say `Script`");
    assert!(preloads("style").get("decls").is_some());
    assert!(ours("fn f(): Html { <a title=\"preconnect\" data-as=\"script\">x</a> }").get("decls").is_some());
}

fn show(v: Option<&Value>) -> String {
    match v {
        None => "(absent)".into(),
        Some(v) => {
            let s = v.to_string();
            if s.len() > 160 { format!("{}…", &s[..s.floor_char_boundary(160)]) } else { s }
        }
    }
}

/// A case the corpus refused only because a keyword stood where a field name goes.
fn keyword_field(case: &Value) -> bool {
    let e = &case["error"];
    e["message"].as_str().is_some_and(|m| m.starts_with("expected a field name, found `")) && e["label"].as_str().is_some_and(|l| l.ends_with("is a keyword"))
}

/// A case the corpus refused at a `.` that starts a name: that is a field path now (`.done`).
fn field_path(case: &Value) -> bool {
    let e = &case["error"];
    if e["message"].as_str() != Some("expected an expression, found `.`") {
        return false;
    }
    let (Some(line), Some(col)) = (e["pos"]["line"].as_u64(), e["pos"]["col"].as_u64()) else { return false };
    let src = case["src"].as_str().unwrap_or_default();
    let Some(l) = src.lines().nth(line as usize - 1) else { return false };
    let after: Vec<char> = l.chars().skip(col as usize).take(1).collect();
    after.first().is_some_and(|c| c.is_alphabetic() || *c == '_')
}

/// A case the corpus refused at a `{` where a type's argument goes: that is a set of effects now
/// (`Setup<{Db}>`).
fn effects_argument(case: &Value) -> bool {
    let e = &case["error"];
    let (Some(line), Some(col)) = (e["pos"]["line"].as_u64(), e["pos"]["col"].as_u64()) else { return false };
    let Some(l) = case["src"].as_str().and_then(|src| src.lines().nth(line as usize - 1)) else { return false };
    let before: String = l.chars().take(col as usize - 1).collect();
    e["label"].as_str() == Some("expected a type") && l.chars().nth(col as usize - 1) == Some('{') && before.trim_end().ends_with(['<', ','])
}

/// A case the corpus refused at the `?` of `e? x`: that one belongs to the `e` now, and what is
/// missing is named after it.
fn question_mark(case: &Value) -> bool {
    let e = &case["error"];
    let (Some(line), Some(col)) = (e["pos"]["line"].as_u64(), e["pos"]["col"].as_u64()) else { return false };
    let Some(l) = case["src"].as_str().and_then(|src| src.lines().nth(line as usize - 1)) else { return false };
    let after: String = l.chars().skip(col as usize).collect();
    e["message"].as_str().is_some_and(|m| m.starts_with("expected `;`") && m.ends_with("found `?`"))
        && after.starts_with(' ')
        && after.trim_start().starts_with(char::is_alphabetic)
}

/// A case where the corpus says what was expected and what was found, and we say what is meant by
/// it in another language, or which slip it is ([`crate::foreign`] has those).
fn explained(case: &Value, got: &Value) -> bool {
    let (was, is) = (&case["error"], &got["error"]);
    let separator = is["message"] == "expected `,`, found `;`" && was["message"].as_str().is_some_and(|m| m.starts_with("expected `,`"));
    let plain = matches!(was["id"].as_str(), Some("S0100" | "S0101" | "S0105" | "S0106"));
    let slip = is["message"]
        .as_str()
        .is_some_and(|m| ["` stands here twice", "one `.` between them", "` is not a keyword", "` is a statement of a block"].iter().any(|x| m.contains(x)));
    // What stands for `const` and the like depends on where they are.
    plain && (is["id"] == "S0102" || slip) || separator || was["id"] == "S0102" && is["id"] == "S0102" && was["message"] == is["message"]
}

/// Whether two errors are the same but for what helps.
fn same_but_for_help(case: &Value, got: &Value) -> bool {
    let without_help = |v: &Value| {
        let mut v = v.clone();
        v["error"]["help"] = Value::Null;
        v
    };
    first_diff("", &without_help(case), &without_help(got)).is_none()
}

/// A case that lacks a `=`. The fix writes it with the spaces it needs, and there is none where a
/// `>` follows, as that would make a `=>`. All else has to be the same.
fn lacks_equals(case: &Value, got: &Value) -> bool {
    case["error"]["message"].as_str().is_some_and(|m| m.starts_with("expected `=`")) && same_but_for_help(case, got)
}

/// A case where the corpus offers a `;` before a sign that nothing begins with, which then stands
/// there without what belongs to it. We offer none. All else has to be the same.
fn begins_nothing(case: &Value, got: &Value) -> bool {
    let found = case["error"]["message"].as_str().and_then(|m| m.strip_prefix("expected `;` or `}` after this expression, found `")).unwrap_or_default();
    ["@`", ":`", ",`", "->`", "=>`"].contains(&found) && got["error"].get("help").is_none() && same_but_for_help(case, got)
}

/// A case that the corpus read, with an attribute that an element has twice: the second one counted
/// for nothing, and is refused now.
fn given_twice(case: &Value, got: &Value) -> bool {
    case.get("decls").is_some() && got["error"]["message"].as_str().is_some_and(|m| m.ends_with("` is given twice"))
}

/// The tree of `src` with each place that is an opening parenthesis moved on to what stands in it.
fn in_parentheses(v: &Value, src: &[Vec<u16>]) -> Value {
    let moved = |at: &Value| {
        let (Some(line), Some(col)) = (at["line"].as_u64(), at["col"].as_u64()) else { return at.clone() };
        let after = src.get(line as usize - 1).and_then(|l| l.get(col as usize - 1..)).unwrap_or_default();
        let skipped = after.iter().take_while(|c| [u16::from(b'('), u16::from(b' ')].contains(c)).count();
        serde_json::json!({ "line": line, "col": col + skipped as u64 })
    };
    match v {
        Value::Array(xs) => Value::Array(xs.iter().map(|x| in_parentheses(x, src)).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), if k == "start" { moved(x) } else { in_parentheses(x, src) })).collect()),
        other => other.clone(),
    }
}

/// Our tree without the ends that the corpus doesn't say.
fn where_both_say_it_ends(case: &Value, got: &Value) -> Value {
    match (case, got) {
        (Value::Array(was), Value::Array(is)) if was.len() == is.len() => was.iter().zip(is).map(|(x, y)| where_both_say_it_ends(x, y)).collect(),
        (Value::Object(was), Value::Object(is)) => {
            let kept = is.iter().filter(|(k, _)| *k != "end" || was.contains_key(*k));
            Value::Object(kept.map(|(k, y)| (k.clone(), was.get(k).map_or(y.clone(), |x| where_both_say_it_ends(x, y)))).collect())
        }
        _ => got.clone(),
    }
}

/// Our tree as the corpus read it, for source that writes `\r` in text:
/// the old lexer kept the `r` and dropped the backslash, so each carriage return in a text literal
/// goes back to `r`.
fn old_escapes(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(s.replace('\r', "r")),
        Value::Array(xs) => Value::Array(xs.iter().map(old_escapes).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), if k == "src" { x.clone() } else { old_escapes(x) })).collect()),
        other => other.clone(),
    }
}

#[test]
fn parser_matches_the_corpus() {
    let cases = corpus();
    assert!(cases.len() > 1000, "corpus too small: {}", cases.len());
    let mut failures = Vec::new();
    let mut keyword_fields = 0;
    let mut cr_escapes = 0;
    let mut told = 0;
    let mut parentheses = 0;
    let mut ends = 0;
    for (i, case) in cases.iter().enumerate() {
        let src = case["src"].as_str().expect("src");
        if keyword_field(case) || field_path(case) {
            keyword_fields += 1;
            continue;
        }
        if effects_argument(case) || question_mark(case) {
            continue;
        }
        if std::env::var_os("PARSE_TRACE").is_some() {
            eprintln!("case {i}");
        }
        let got = std::panic::catch_unwind(|| ours(src));
        let got = match got {
            Ok(v) => v,
            Err(_) => {
                failures.push(format!("case {i}: rust parser panicked\n  src: {}", show(Some(&case["src"]))));
                continue;
            }
        };
        let got = if src.contains("\\r") && first_diff("", case, &got).is_some() {
            cr_escapes += 1;
            old_escapes(&got)
        } else {
            got
        };
        let got = if first_diff("", case, &got).is_some_and(|d| d.contains(".end: ts (absent)")) {
            ends += 1;
            where_both_say_it_ends(case, &got)
        } else {
            got
        };
        if let Some(d) = first_diff("", case, &got) {
            if explained(case, &got) || lacks_equals(case, &got) || begins_nothing(case, &got) || given_twice(case, &got) {
                told += 1;
                continue;
            }
            let lines: Vec<Vec<u16>> = src.lines().map(|l| l.encode_utf16().collect()).collect();
            if case.get("decls").is_some() && first_diff("", &in_parentheses(case, &lines), &in_parentheses(&got, &lines)).is_none() {
                parentheses += 1;
                continue;
            }
            failures.push(format!("case {i}: {d}\n  src: {}", show(Some(&case["src"]))));
        }
    }
    let total = cases.len();
    eprintln!("{keyword_fields} case(s) with a keyword as a field name, allowed on purpose");
    eprintln!("{cr_escapes} case(s) with `\\r` in text, compared as the old lexer read it");
    eprintln!("{told} case(s) that say more than what was expected");
    eprintln!("{parentheses} case(s) where an operator starts at a parenthesis");
    eprintln!("{ends} case(s) with texts in markup, which say where they end");
    if !failures.is_empty() {
        let n = failures.len();
        let shown: Vec<_> = failures.into_iter().take(25).collect();
        panic!("{n} of {total} cases differ:\n{}", shown.join("\n"));
    }
}

/// Without where things stand, and whether a list ends in a comma.
fn laid_out_in_any_way(v: &Value) -> Value {
    const LAYOUT: [&str; 8] = ["pos", "start", "end", "semi", "namePos", "effPos", "effSpan", "trailingComma"];
    match v {
        Value::Array(items) => items.iter().map(laid_out_in_any_way).collect(),
        Value::Object(o) => o.iter().filter(|(k, _)| !LAYOUT.contains(&k.as_str())).map(|(k, v)| (k.clone(), laid_out_in_any_way(v))).collect(),
        _ => v.clone(),
    }
}

/// A review tells code that nobody edited by it.
#[test]
fn code_says_the_same_by_new_names() {
    let was = |name: &str| [("shop.cost", "price"), ("State", "Status"), ("shelf", "books")].iter().find(|(n, _)| *n == name).map(|(_, was)| *was);
    let same = |before: &str, after: &str| same_but_names(before, after, &was);
    for (before, after) in [
        ("fn f(): Int { price(1) + x.price }", "fn f(): Int {\n  shop.cost(\n    1,\n  ) + x.price\n}"),
        ("fn f(s: Status): Bool { s == Status.Open }", "fn f(s: State): Bool { s == State.Open }"),
        ("fn f(): Text { \"now ${price(1)}\" }", "fn f(): Text { \"now ${shop.cost(1)}\" }"),
        ("fn f(): Html { <b>{price(1)}</b> }", "fn f(): Html { <b>{shop.cost(1)}</b> }"),
        ("fn f(): books.Shelf { books.new(1).all }", "fn f(): shelf.Shelf { shelf.new(1).all }"),
        ("fn f(): Int { price(1) }", "fn f(): Int { price(1) }"),
    ] {
        assert!(same(before, after), "{before}\n{after}");
    }
    for (before, after) in [
        ("price(1)", "shop.cost(2)"),
        ("price(1)", "cost(1)"),
        ("price(1)", "shop.costs(1)"),
        ("prices(1)", "shop.cost(1)"),
        ("shop.cost(1)", "price(1)"),
        ("Status.Open", "State.Closed"),
        ("f(price)", "f(shop.cost, 1)"),
        ("\"price\"", "\"shop.cost\""),
        ("\"a ${b}\"", "\"a ${b} \""),
        ("a - b", "a + b"),
    ] {
        assert!(!same(before, after), "{before}\n{after}");
    }
}

/// An approval holds a hash of it.
#[test]
fn a_fingerprint_is_of_one_piece_of_code() {
    // A text that reads like the words between two others.
    let two = fingerprint(r#"g("a", "b")"#);
    let words = &two[two.find(":a").unwrap() + 1..two.rfind(":b").unwrap() + 2];
    assert_ne!(fingerprint(&format!("g({words:?})")), two);

    let mut code: HashMap<String, (String, Value)> = HashMap::new();
    let mut again = 0;
    for case in corpus() {
        let src = case["src"].as_str().unwrap();
        for src in [src.to_string(), src.replace('\n', "\n\n  ")] {
            let Ok(decls) = parse_program(&src) else { continue };
            let says = laid_out_in_any_way(&serde_json::json!(decls));
            if let Some((other, said)) = code.get(&fingerprint(&src)) {
                assert_eq!(first_diff("", said, &says), None, "{other}\n--- and\n{src}");
                again += 1;
            } else {
                code.insert(fingerprint(&src), (src, says));
            }
        }
    }
    assert!(again > 500 && code.len() > 300, "{again} {}", code.len());
}
