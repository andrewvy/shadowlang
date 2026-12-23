//! What people write who know other languages gets words about that, and most of it a fix that
//! `shadow fix` can apply.

use shadow_lang::diagnostics::{apply_edits, to_diag};
use shadow_lang::parse_program;

/// What somebody wrote, words of the answer, and what it reads after the fix, "" without one.
type Habit = (&'static str, &'static str, &'static str);

/// In a function that gives this.
const VALUES: &[Habit] = &[
    // Functions without a name.
    ("map(xs, x => x + 1)", "starts with `fn`", "map(xs, fn(x) => x + 1)"),
    ("map(xs, x -> x + 1)", "starts with `fn`", "map(xs, fn(x) => x + 1)"),
    ("map(xs, (x) => x + 1)", "starts with `fn`", "map(xs, fn(x) => x + 1)"),
    ("fold(xs, 0, (a, b) => a + b)", "starts with `fn`", "fold(xs, 0, fn(a, b) => a + b)"),
    ("map(xs, (x: Int) => x + 1)", "starts with `fn`", "map(xs, fn(x: Int) => x + 1)"),
    ("run(() => 1)", "starts with `fn`", "run(fn() => 1)"),
    ("map(ps, ({ a, b }) => a)", "a parameter is one name", ""),
    ("map(xs, |x| x + 1)", "starts with `fn`", "map(xs, fn(x) => x + 1)"),
    ("fold(xs, 0, |a, b| a + b)", "starts with `fn`", "fold(xs, 0, fn(a, b) => a + b)"),
    ("run(|| 1)", "starts with `fn`", "run(fn() => 1)"),
    ("map(xs, lambda x: x + 1)", "starts with `fn`", "map(xs, fn(x) => x + 1)"),
    ("run(lambda: 1)", "starts with `fn`", "run(fn() => 1)"),
    ("map(xs, \\x -> x + 1)", "starts with `fn`", ""),
    ("map(xs, fn x => x + 1)", "stand in parentheses", "map(xs, fn(x) => x + 1)"),
    ("map(xs, fn(x) { x + 1 })", "`=>` before its body", "map(xs, fn(x) => { x + 1 })"),
    ("map(xs, fn(x): Int => x + 1)", "doesn't say what type it gives", "map(xs, fn(x) => x + 1)"),
    ("map(xs, fn(x: Int): Int { x + 1 })", "doesn't say what type it gives", "map(xs, fn(x: Int) => { x + 1 })"),
    ("fn f(y: Int): Int { y } f(x)", "stands at the top of a file", ""),
    ("map(xs, _ + 1)", "`_` is not a value", ""),
    ("map(xs) { x + 1 }", "stands in its parentheses", ""),
    // Names.
    ("y := x; y", "bound with `let`", "let y = x; y"),
    ("let y := x; y", "bound with `=`", "let y = x; y"),
    ("let y: Int; y", "gets its value where it is bound", ""),
    ("let y; y", "gets its value where it is bound", ""),
    ("let y = 1, z = 2; y", "binds one name", "let y = 1; let z = 2; y"),
    ("let y, z = 1; y", "binds one name", ""),
    ("let [y, z] = xs; y", "not taken apart by `let`", ""),
    ("let (y, z) = p; y", "no tuples", "let { first: y, second: z } = p; y"),
    ("let (y, z, w) = p; y", "no tuples", ""),
    ("const y = 1; y", "use `let x = ...;`", ""),
    ("task.done = true; task", "`Task { ..task, done: true }`", ""),
    ("task->title", "read with `.`", "task.title"),
    // Choices.
    ("x > 1 ? 1 : 2", "no `? :`", "if x > 1 { 1 } else { 2 }"),
    ("f(c ? 1 : 2, 3)", "no `? :`", "f(if c { 1 } else { 2 }, 3)"),
    ("c ? 1 : d ? 2 : 3", "no `? :`", ""),
    ("<p>{ok ? <b>yes</b> : <b>no</b>}</p>", "no `? :`", ""),
    ("<p>{ok && <b>yes</b>}</p>", "markup is none", ""),
    ("if x > 1 then 1 else 2", "are blocks", "if x > 1 { 1 } else { 2 }"),
    ("if x > 1: 1 else: 2", "are blocks", "if x > 1 { 1 } else { 2 }"),
    ("if (x > 1) 1 else 2", "are blocks", "if (x > 1) { 1 } else { 2 }"),
    ("if x > 1 { 1 } else 2", "are blocks", "if x > 1 { 1 } else { 2 }"),
    ("if (x > 1) return 1; 2", "are blocks", ""),
    ("match x with | 1 => 1", "stand in braces", ""),
    ("do { x }", "no word before it", "{ x }"),
    // Options.
    ("x ?? 0", "`??` is not an operator", "Option.withDefault(x, 0)"),
    ("f(a.b ?? 0, 1)", "`??` is not an operator", "f(Option.withDefault(a.b, 0), 1)"),
    ("x ?: 0", "`?:` is not an operator", "Option.withDefault(x, 0)"),
    ("x! + 1", "takes the value out of an `Option`", ""),
    // Records.
    ("{ title: \"a\" }", "with the name of its type", ""),
    ("f({ title: \"a\", done: true })", "with the name of its type", ""),
    ("f({ title, done })", "with the name of its type", ""),
    ("f({ \"title\": \"a\" })", "with the name of its type", ""),
    ("{ \"a\" => 1 }", "with the name of its type", ""),
    ("{ ...task, done: true }", "with the name of its type", ""),
    ("{ ..task, done: true }", "with the name of its type", ""),
    ("task { done: true }", "not the name of a type", ""),
    ("task with { done: true }", "`Task { ..task, done: true }`", ""),
    ("Task { task | done: true }", "`Task { ..task, done: true }`", ""),
    ("{ task | done = true }", "`Task { ..task, done: true }`", ""),
    ("Task { title = \"a\", done = true }", "`name: value`", "Task { title: \"a\", done: true }"),
    ("Task { \"title\": \"a\" }", "`name: value`", "Task { title: \"a\" }"),
    ("Task(title: \"a\")", "with braces", "Task { title: \"a\" }"),
    ("Task { title: \"a\"; }", "found `;`", "Task { title: \"a\", }"),
    ("Map { \"a\": 1 }", "`Map` is not a record", ""),
    ("new Task(1)", "no `new`", ""),
    ("<p style={{ color: \"red\" }}>a</p>", "`style` takes a text", ""),
    // Calls.
    ("f(a: 1)", "arguments have no names", ""),
    ("f(1, b = 2)", "arguments have no names", ""),
    ("f(...xs)", "a fixed number of arguments", ""),
    ("print x; 1", "stand in parentheses", "print(x); 1"),
    ("assert x == 1", "no `assert`", "x == 1"),
    ("handle f() { get() => 1 }", "needs a `with`", ""),
    // Slips.
    ("greet greet(x)", "stands here twice", "greet(x)"),
    ("lte y = 1; y", "did you mean `let`?", "let y = 1; y"),
    ("mtach x { 1 => 2, _ => 3 }", "did you mean `match`?", "match x { 1 => 2, _ => 3 }"),
    ("retrun x + 1", "drop `return`", "x + 1"),
    // Lists and tuples.
    ("xs[0]", "with `[ ]`", "List.get(xs, 0)"),
    ("m[\"a\"]", "with `[ ]`", "Map.get(m, \"a\")"),
    ("xs[1:]", "with `[ ]`", ""),
    ("[..xs, 1]", "a list has no `..`", "xs ++ [1]"),
    ("[...xs, 1]", "a list has no `..`", "xs ++ [1]"),
    ("[1, ...xs, 2, 3, ...ys]", "a list has no `..`", "[1] ++ xs ++ [2, 3] ++ ys"),
    ("[x for x in xs]", "there are no loops", ""),
    ("(1, 2)", "no tuples", "Pair.of(1, 2)"),
    ("(1, 2, 3)", "no tuples", ""),
    ("[0..n]", "no `..` between numbers", "[List.range(0, n)]"),
    ("map(1..10, f)", "no `..` between numbers", "map(List.range(1, 10), f)"),
    ("map(a..b, f)", "`List.range(a, b)`", "map(a.b, f)"),
    ("map(0..size(xs), f)", "no `..` between numbers", ""),
    ("List..map(xs, f)", "one `.` between them", "List.map(xs, f)"),
    // Numbers and texts.
    ("2.5", "is a `Dec`", "Dec.of(25, 1)"),
    ("x * 0.05", "is a `Dec`", "x * Dec.of(5, 2)"),
    (".5", "is a `Dec`", "Dec.of(5, 1)"),
    ("0xff", "digits 0 to 9", "255"),
    ("0b101", "digits 0 to 9", "5"),
    ("0o17", "digits 0 to 9", "15"),
    ("f(10n)", "digits 0 to 9", "f(10)"),
    ("1e3", "digits 0 to 9", "1000"),
    ("f\"n {x}\"", "no letter before it", ""),
    ("`n ${x}`", "double quotes", "\"n ${x}\""),
    ("“n”", "double quotes", "\"n\""),
    ("\"a\" \"b\"", "joined with `++`", "\"a\" ++ \"b\""),
    // Operators.
    ("x <> 1", "use `!=`", "x != 1"),
    ("x ** 2", "`Int.pow(x, 2)`", ""),
    ("x << 2", "no operators on bits", ""),
    ("x & y", "`&` is not an operator", "x && y"),
    ("x | y", "`|` is not an operator", ""),
    ("x ^ y", "`^` is not an operator", ""),
    ("f(&x)", "no references", "f(x)"),
    ("x mod 2", "use `%`", "x % 2"),
    ("x div 2", "use `/`", "x / 2"),
    ("x is 1", "use `==`", "x == 1"),
    ("x is not 1", "use `!=`", "x != 1"),
    ("x is Some", "`match` tells its constructors apart", ""),
    ("x in xs", "`List.contains(xs, x)`", ""),
    ("x as Text", "`Int.toText(n)`", ""),
    ("x++; x", "`let x2 = x + 1;`", ""),
    ("x--; x", "`let x2 = x - 1;`", ""),
    ("xs |> length == 3", "`==` comes before `|>`", "(xs |> length) == 3"),
    ("xs |> map(f) |> length + 1", "`+` comes before `|>`", "(xs |> map(f) |> length) + 1"),
    ("/* why */ x", "a comment starts with `//`", ""),
    ("<p>{/* why */}</p>", "`<!-- .. -->`", ""),
];

/// Arms of `match x { .. }`.
const ARMS: &[Habit] = &[
    ("case Some(n) => n, None => 0", "no `case`", "Some(n) => n, None => 0"),
    ("Some n => n, None => 0", "in parentheses", "Some(n) => n, None => 0"),
    ("Rect w h => w, None => 0", "in parentheses", "Rect(w, h) => w, None => 0"),
    ("Some(n) if n > 1 => n, _ => 0", "no condition", ""),
    ("1 | 2 => 1, _ => 0", "one pattern", ""),
    ("1: 1, _ => 0", "written with `=>`", "1 => 1, _ => 0"),
    ("Some(n) => n; None => 0", "found `;`", "Some(n) => n, None => 0"),
    ("Task { done } => done", "a pattern has no fields", ""),
    ("{ done } => done", "a constructor, a literal or a name", ""),
    ("[] => 0, _ => 1", "`List.first(xs)`", ""),
    ("[x, ..rest] => x", "`List.first(xs)`", ""),
    ("(a, b) => a", "a constructor, a literal or a name", ""),
];

/// Types of a parameter.
const TYPES: &[Habit] = &[
    ("Int?", "`Option<..>`", "Option<Int>"),
    ("List<Int>?", "`Option<..>`", "Option<List<Int>>"),
    ("?Int", "`Option<..>`", "Option<Int>"),
    ("Int | null", "`Option<..>`", "Option<Int>"),
    ("Int | Text", "a value has one type", ""),
    ("[Int]", "`List<..>`", "List<Int>"),
    ("Int[]", "`List<..>`", "List<Int>"),
    ("(Int) => Int", "starts with `fn`", "fn(Int) -> Int"),
    ("(x: Int, y: Int) => Int", "starts with `fn`", "fn(Int, Int) -> Int"),
    ("Int -> Int", "starts with `fn`", "fn(Int) -> Int"),
    ("(Int, Text)", "no tuples", "Pair<Int, Text>"),
    ("[Int, Text]", "no tuples", "Pair<Int, Text>"),
    ("(Int, Text, Bool)", "no tuples", ""),
    ("(Int)", "no parentheses", "Int"),
    ("()", "is `Unit`", "Unit"),
    ("{ a: Int }", "has a name", ""),
    ("\"red\"", "a value is not a type", ""),
    ("...Int", "a fixed number of arguments", ""),
];

/// Whole files.
const FILES: &[Habit] = &[
    ("fn a(): Int = 1", "is a block", "fn a(): Int { 1 }"),
    ("fn a(): Int => 1\n\nfn b(): Int { 2 }", "is a block", "fn a(): Int { 1 }\n\nfn b(): Int { 2 }"),
    ("fn a() => 1", "says what type it gives", ""),
    ("test a = 1 == 1", "is a block", "test a { 1 == 1 }"),
    ("test \"it adds up\" { true }", "a name like a function's", "test itAddsUp { true }"),
    ("fn a(x: Int = 1): Int { x }", "no default value", ""),
    ("fn a(x = 1): Int { x }", "no default value", ""),
    ("fn a(x?: Int): Int { 1 }", "`Option<..>`", "fn a(x: Option<Int>): Int { 1 }"),
    ("fn a(...xs: List<Int>): Int { 1 }", "a fixed number of arguments", ""),
    ("fn a(mut x: Int): Int { x }", "immutable", "fn a(x: Int): Int { x }"),
    ("fn a(Int x, Text y): Int { x }", "its name first", "fn a(x: Int, Text y): Int { x }"),
    ("fn a<a>(x: a): Text where a: Show { \"\" }", "beside its name", ""),
    ("fn a(): Int throws Text { 1 }", "no exceptions", ""),
    ("fn a(): Int with {Db} { 1 }", "follow a `/`", "fn a(): Int / {Db} { 1 }"),
    ("fn a(): Int uses Db { 1 }", "follow a `/`", "fn a(): Int / {Db} { 1 }"),
    ("fn a(): Int !{Db} { 1 }", "follow a `/`", "fn a(): Int / {Db} { 1 }"),
    ("fn a(): Int { 1 };", "no `;` stands after a definition", "fn a(): Int { 1 }"),
    ("type P = { a: Int };\ntype Q = A | B;", "no `;` stands after a definition", "type P = { a: Int }\ntype Q = A | B;"),
    ("type P = { a: Int; b: Int }", "found `;`", "type P = { a: Int, b: Int }"),
    ("type P = { a: Int, b?: Int }", "`Option<..>`", "type P = { a: Int, b: Option<Int> }"),
    ("type P = { a: Int = 1 }", "stands before the field", "type P = { #[default(1)] a: Int }"),
    (
        "type P = { a: Text, #[was(\"c\")] b: Option<List<Int>> @Personal = Some([1, 2]), d: Int }",
        "stands before the field",
        "type P = { a: Text, #[was(\"c\")] #[default(Some([1, 2]))] b: Option<List<Int>> @Personal, d: Int }",
    ),
    ("type P = { a: Int = }", "`#[default(0)] rank: Int`", ""),
    ("type A { Red, Blue }", "separated by `|`", "type A = Red | Blue"),
    ("type A = { Red, Blue, }", "separated by `|`", "type A = Red | Blue"),
    ("type A = \"red\" | \"blue\"", "are names", ""),
    ("type A = Red { x: Int } | Blue", "has no names", ""),
    ("type A = Red(x: Int, y: Text) | Blue", "has no names", "type A = Red(Int, Text) | Blue"),
    ("tpye A = Red | Blue", "did you mean `type`?", "type A = Red | Blue"),
    ("type A = List<Int>", "no second name", ""),
    ("type A = std.Dec", "no second name", ""),
    ("type A = fn(Int) -> Int", "no second name", ""),
    ("type alias A = Int", "no second name", ""),
    ("table notes: { text: Text }", "`Table<Key, Row>`", ""),
    ("table notes { text: Text }", "`Table<Key, Row>`", ""),
    ("table notes = Table<Text, Note>", "follows `:`", "table notes: Table<Text, Note>"),
    ("effect Mail { send(to: Text): Int }", "no `fn` before it", "effect Mail { fn send(to: Text): Int }"),
    ("effect Mail { fn send(to: Text): Int { 1 } }", "no body here", ""),
    ("trait Named<a> { name(x: a): Text }", "no `fn` before it", "trait Named<a> { fn name(x: a): Text }"),
    ("impl Show for Price { fn show(p: Price): Text { \"\" } }", "in `< >`", "impl Show<Price> { fn show(p: Price): Text { \"\" } }"),
    ("impl Price { fn total(p: Price): Int { 1 } }", "no methods", ""),
    ("-- why\nfn a(): Int { 1 }", "a comment starts with `//`", "// why\nfn a(): Int { 1 }"),
    ("# why\nfn a(): Int { 1 }", "a comment starts with `//`", "// why\nfn a(): Int { 1 }"),
    ("export fn a(): Int { 1 }", "`pub fn ...`", ""),
    ("private fn a(): Int { 1 }", "leave it out", ""),
    ("module A { fn a(): Int { 1 } }", "no modules around definitions", ""),
    ("const a = 1", "a function with no parameters", ""),
    ("#[derive(Debug, Clone)] type P = { a: Int }", "no `derive`", "type P = { a: Int }"),
    ("@app.get(\"/\")\nfn a(): Int { 1 }", "listed in a router", ""),
];

fn check(wrong: &mut Vec<String>, before: &str, after: &str, (written, words, fixed): Habit) {
    let source = format!("{before}{written}{after}");
    let said = match parse_program(&source) {
        Ok(_) => return wrong.push(format!("{written}\n    is no mistake")),
        Err(e) => to_diag(&e.to_json()),
    };
    let text = said.to_string().replace("\\\"", "\"");
    let slip = ["stands here twice", "one `.` between them", "is not a keyword"].iter().any(|x| text.contains(x));
    if !text.contains(words) || said["id"] != if slip { "S0100" } else { "S0102" } {
        wrong.push(format!("{written}\n    says {text}\n    without {words}"));
    }
    let fix = said["help"].as_array().into_iter().flatten().find_map(|h| h["edits"].as_array());
    let place = |p: &serde_json::Value| (p["line"].as_i64(), p["col"].as_i64());
    let mut places: Vec<_> = fix.into_iter().flatten().map(|e| (place(&e["span"]["start"]), place(&e["span"]["end"]))).collect();
    places.sort();
    if places.windows(2).any(|w| w[0].1.max(w[0].0) > w[1].0 || w[0].0 == w[1].0) {
        wrong.push(format!("{written}\n    has edits in each other's way: {places:?}"));
    }
    let got = fix.map_or(String::new(), |edits| apply_edits(&source, edits));
    // With the fix, the parser comes further.
    if let Some(Err(e)) = fix.map(|_| parse_program(&got)).filter(|_| !got.is_empty()) {
        let at = |e: &serde_json::Value| place(&e["pos"]);
        if at(&to_diag(&e.to_json())) <= at(&said) {
            wrong.push(format!("{written}\n    is no better as {got}\n    {e}"));
        }
    }
    let want = if fixed.is_empty() { String::new() } else { format!("{before}{fixed}{after}") };
    if got != want {
        wrong.push(format!("{written}\n    becomes {got}\n    and not {want}"));
    }
}

#[test]
fn what_other_languages_have_is_explained() {
    let mut wrong = vec![];
    VALUES.iter().for_each(|h| check(&mut wrong, "fn f(): Int { ", " }", *h));
    ARMS.iter().for_each(|h| check(&mut wrong, "fn f(): Int { match x { ", " } }", *h));
    TYPES.iter().for_each(|h| check(&mut wrong, "fn f(x: ", "): Int { 1 }", *h));
    FILES.iter().for_each(|h| check(&mut wrong, "", "", *h));
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
}
