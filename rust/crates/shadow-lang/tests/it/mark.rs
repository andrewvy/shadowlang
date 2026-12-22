//! Source in marked pieces (`shadow_lang::mark`): what a page that shows code marks and links.

use shadow_lang::mark::{Mark, is_builtin, marked};

const NAMES: [&str; 6] = ["hub.ui.tab", "hub.ui.Tab", "hub.ui", "total", "Chat", "seen"];

fn known(n: &str) -> Option<Mark> {
    if NAMES.contains(&n) { Some(Mark::Name) } else { is_builtin(n).then_some(Mark::Builtin) }
}

/// Every marked piece as `mark:text`, line by line.
fn marks(src: &str) -> Vec<String> {
    let lines = marked(src, &known);
    let back: Vec<String> = lines.iter().map(|l| l.iter().map(|p| p.t.as_str()).collect()).collect();
    assert_eq!(back.join("\n"), src.trim_end_matches('\n'), "nothing is lost or added");
    let letter = |m: Mark| match m {
        Mark::Keyword => 'k',
        Mark::Text => 's',
        Mark::Name => 'n',
        Mark::Builtin => 'b',
        Mark::Note => 'c',
    };
    lines.iter().flatten().filter_map(|p| p.c.map(|m| format!("{}:{}", letter(m), p.t))).collect()
}

#[test]
fn keywords_texts_and_names_are_marked() {
    let src = "fn f(x: hub.ui.Tab): Text {\n  let y = hub.ui.tab(x);\n  if Text.length(y) > 0 { \"é \\\"q\\\"\" } else { \"\" }\n}";
    assert_eq!(marks(src), ["k:fn", "n:hub.ui.Tab", "b:Text", "k:let", "n:hub.ui.tab", "k:if", "b:Text.length", "s:\"é \\\"q\\\"\"", "k:else", "s:\"\""]);
}

#[test]
fn signal_and_asset_open_a_declaration_only_before_its_name() {
    assert_eq!(marks("signal shop.paid: Int"), ["k:signal", "b:Int"]);
    assert_eq!(marks("asset logo = \"ui/logo.png\""), ["k:asset", "s:\"ui/logo.png\""]);
    assert_eq!(marks("fn f(signal: Int): Int { signal + 1 }"), ["k:fn", "b:Int", "b:Int"]);
}

#[test]
fn a_name_the_source_binds_is_not_the_definition_called_the_same() {
    // A parameter, a `let`, a pattern and a field label called `total`, and a field read.
    assert_eq!(marks("fn f(total: Int): Int { total + 1 }"), ["k:fn", "b:Int", "b:Int"]);
    assert_eq!(marks("fn f(): Int { let total = 1; total }"), ["k:fn", "b:Int", "k:let"]);
    assert_eq!(marks("fn f(o: Option<Int>): Int { match o { Some(total) => total, None => 0 } }"), ["k:fn", "b:Option", "b:Int", "b:Int", "k:match"]);
    assert_eq!(marks("fn f(c: Chat): Int { c.total }"), ["k:fn", "n:Chat", "b:Int"]);
    // What a lambda's parameter is called, not the type it has.
    assert_eq!(
        marks("fn f(xs: List<hub.ui.Tab>): Int { List.map(xs, fn(seen: hub.ui.Tab) => hub.ui.tab(seen)) }"),
        ["k:fn", "b:List", "n:hub.ui.Tab", "b:Int", "b:List.map", "k:fn", "n:hub.ui.Tab", "n:hub.ui.tab"]
    );
    // Called as itself, it is.
    assert_eq!(marks("fn f(): Int { total(1) }"), ["k:fn", "b:Int", "n:total"]);
    // The longest name wins, and what follows it is a field.
    assert_eq!(marks("fn f(): Int { hub.ui.other }"), ["k:fn", "b:Int", "n:hub.ui"]);
}

#[test]
fn markup_and_texts_with_expressions_read_as_the_compiler_reads_them() {
    // A quote between tags opens no text; an expression inside a text is code.
    assert_eq!(marks("fn f(): Html { <p>Don\"t {total(1)}</p> }"), ["k:fn", "b:Html", "n:total"]);
    assert_eq!(marks("fn f(): Text { \"a ${Int.toText(total(1))} b\" }"), ["k:fn", "b:Text", "s:\"a ${", "b:Int.toText", "n:total", "s:} b\""]);
    // Raw text goes over lines, and is marked on each.
    assert_eq!(marks("fn f(): Text { \"\"\"a\n\n  b\"\"\" }"), ["k:fn", "b:Text", "s:\"\"\"a", "s:  b\"\"\""]);
}

#[test]
fn source_that_does_not_lex_comes_back_unmarked() {
    assert_eq!(marks("fn f(): Text { \"open }"), Vec::<String>::new());
    assert!(marked("", &known).is_empty());
}

#[test]
fn a_note_is_what_no_token_reaches() {
    let src = "// é: what it does\nfn f(): Int { // here\n  total(1) /// there\n}\n  // and after";
    assert_eq!(marks(src), ["c:// é: what it does", "k:fn", "b:Int", "c:// here", "n:total", "c:/// there", "c:// and after"]);
    // Two slashes in a text, in markup and in a text over several lines are none.
    assert_eq!(marks("fn f(): Text { \"https://a.test\" }"), ["k:fn", "b:Text", "s:\"https://a.test\""]);
    assert_eq!(marks("fn f(): Html { <p>https://a.test\n  // so</p> }"), ["k:fn", "b:Html"]);
    assert_eq!(marks("fn f(): Text { \"\"\"\n// so\n\"\"\" }"), ["k:fn", "b:Text", "s:\"\"\"", "s:// so", "s:\"\"\""]);
}
