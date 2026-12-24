//! What people write who know other languages gets words about that, and most of it a fix that
//! `shadow fix` can apply.

use shadow_lang::diagnostics::{apply_edits, to_diag};
use shadow_lang::{parse_file, parse_program};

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
    ("let Pair { first } = p; first", "without its type", "let { first } = p; first"),
    ("let std.Pair { first } = p; first", "without its type", "let { first } = p; first"),
    ("const y = 1; y", "use `let x = ...;`", ""),
    ("task.done = true; task", "`Task { ..task, done: true }`", ""),
    ("task->title", "read with `.`", "task.title"),
    // Choices.
    ("x > 1 ? 1 : 2", "no `? :`", "if x > 1 { 1 } else { 2 }"),
    ("f(c ? 1 : 2, 3)", "no `? :`", "f(if c { 1 } else { 2 }, 3)"),
    ("c ? 1 : d ? 2 : 3", "no `? :`", ""),
    ("<p>{ok ? <b>yes</b> : <b>no</b>}</p>", "no `? :`", ""),
    ("<p>{ok && <b>yes</b>}</p>", "markup is none", "<p>{if ok { <b>yes</b> } else { <></> }}</p>"),
    ("if x > 1 then 1 else 2", "are blocks", "if x > 1 { 1 } else { 2 }"),
    ("if x > 1: 1 else: 2", "are blocks", "if x > 1 { 1 } else { 2 }"),
    ("if (x > 1) 1 else 2", "are blocks", "if (x > 1) { 1 } else { 2 }"),
    ("if x > 1 { 1 } else 2", "are blocks", "if x > 1 { 1 } else { 2 }"),
    ("x > 1 { 1 } else { 2 }", "write `if` before the condition", "if x > 1 { 1 } else { 2 }"),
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
    ("new Task(1)", "`Task { field: value }`", ""),
    ("new Date()", "the time now is `Clock.now()`", ""),
    ("new Set([1, 2])", "`Set.fromList([a, b])`", ""),
    ("new Error(\"no\")", "write `Err(..)`", ""),
    ("Task { \"a\", true }", "with the names from its type", ""),
    // A division that is a comment.
    ("let y = x // 2;\n y", "to divide, write `/`", "let y = x / 2;\n y"),
    ("f(x // 2)\n", "to divide, write `/`", "f(x / 2)\n"),
    ("[\n x // 2,\n x,\n]", "to divide, write `/`", "[\n x / 2,\n x,\n]"),
    ("if x // 2 > 3 {\n 1 } else { 2 }", "to divide, write `/`", "if x / 2 > 3 {\n 1 } else { 2 }"),
    ("match x // f(y) {\n 0 => 1, _ => 2 }", "to divide, write `/`", "match x / f(y) {\n 0 => 1, _ => 2 }"),
    ("<p style={{ color: \"red\" }}>a</p>", "`style` takes a text", ""),
    // Calls.
    ("f(a: 1)", "arguments have no names", ""),
    ("f(1, b = 2)", "arguments have no names", ""),
    ("f(...xs)", "a fixed number of arguments", ""),
    ("println!(\"a\")", "no macros", "Log.info(\"a\")"),
    ("format!(\"{} of {}\", x, y)", "no macros", ""),
    ("vec![1, 2]", "no macros", "[1, 2]"),
    ("vec![0; n]", "no macros", ""),
    ("sort(xs) using byName", "inside the call", "sort(xs, using byName)"),
    ("size() using shop.byName", "inside the call", "size(using shop.byName)"),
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
    ("let a = 1; a + 1, 2", "no tuples", "let a = 1; Pair.of(a + 1, 2)"),
    ("if x { 1, 2 } else { y }", "no tuples", "if x { Pair.of(1, 2) } else { y }"),
    ("1, 2, 3", "no tuples", ""),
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
    ("f\"n {x} of {total(xs)}\"", "no letter before it", "\"n ${x} of ${total(xs)}\""),
    ("f\"{{{x}}}\"", "no letter before it", "\"{${x}}\""),
    ("f\"n {x:.2f}\"", "no letter before it", ""),
    ("s\"n $x\"", "no letter before it", "\"n ${x}\""),
    ("$\"n {x}\"", "nothing before it", "\"n ${x}\""),
    ("$x + 1", "a name has no `$` before it", "x + 1"),
    (r#"r"\d+""#, "a backslash is a backslash", r#""""\d+""""#),
    (r##"r#"a "b" \w"#"##, "a backslash is a backslash", r#""""a "b" \w""""#),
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

/// What stands in quotes, with its code: S0108 is for texts, S0110 for markup.
const TEXTS: &[(&str, Habit)] = &[
    // Escapes that there are not. All of a kind are put right at once.
    ("S0108", (r#""^\d+\s*\"x\"\w$""#, r"write `\\d` for a backslash and `d`", r#""^\\d+\\s*\"x\"\\w$""#)),
    ("S0108", (r#""\v 😀 \d é \p{L}""#, r"write `\\v` for a backslash and `v`", r#""\\v 😀 \\d é \\p{L}""#)),
    ("S0108", (r#""C:\dir""#, r"write `\\d` for a backslash and `d`", r#""C:\\dir""#)),
    ("S0108", (r#""\é\\""#, r"write `\\é` for a backslash and `é`", r#""\\é\\""#)),
    ("S0108", (r#""\1 \(a|b\)""#, r"write `\\1` for a backslash and `1`", r#""\\1 \\(a|b\\)""#)),
    ("S0108", (r#""\x1b[31mred\x1B[0m""#, r"by its number as `\u{1B}`", r#""\u{1B}[31mred\u{1B}[0m""#)),
    ("S0108", (r#""\033[1m\e[0m\0""#, r"by its number as `\u{1B}`", r#""\u{1B}[1m\u{1B}[0m\u{0}""#)),
    ("S0108", (r#""\x4""#, r"write `\\x` for a backslash and `x`", r#""\\x4""#)),
    ("S0108", (r#""\(user.name) has \(f(n) + 1)""#, "a value goes into a text as `${user.name}`", r#""${user.name} has ${f(n) + 1}""#)),
    ("S0108", (r#""\{\"a\": 1\}""#, "a brace needs no backslash", r#""{\"a\": 1}""#)),
    ("S0108", (r#""${x}\d ${f("a")} \w""#, r"write `\\d` for a backslash and `d`", r#""${x}\\d ${f("a")} \w""#)),
    // An attribute's quoted text is taken as it stands.
    ("S0110", (r#"<a href="/users/${id}">x</a>"#, "put the text in braces, as in `href={\"..${id}..\"}`", r#"<a href={"/users/${id}"}>x</a>"#)),
    ("S0110", (r#"<a href="${url}">x</a>"#, "write it without the quotes: `href={url}`", "<a href={url}>x</a>")),
    ("S0110", (r#"<p title='😀 "${a}" ${b}'>x</p>"#, "put the text in braces", r#"<p title={"😀 \"${a}\" ${b}"}>x</p>"#)),
    ("S0110", (r#"<a href="/?a=1&amp;b=${b}">x</a>"#, "put the text in braces", r#"<a href={"/?a=1&b=${b}"}>x</a>"#)),
    ("S0110", (r#"<p title="C:\${dir}">x</p>"#, "put the text in braces", r#"<p title={"C:\\${dir}"}>x</p>"#)),
    ("S0110", (r#"<p title="${pad("${n}", 3)}">x</p>"#, "put the text in braces", "")),
    ("S0110", ("<p class=\"a\n  b-${n}\">x</p>", "put the text in braces", "")),
    ("S0110", ("<input maxlength=3 />", "or `maxlength={3}` for a value", "<input maxlength=\"3\" />")),
    ("S0110", ("{ let n = 3; <input maxlength=n /> }", "or `maxlength={n}` for a value", "{ let n = 3; <input maxlength={n} /> }")),
    ("S0110", ("<button on:click=Add>+</button>", "write `on:click={Add}`", "<button on:click={Add}>+</button>")),
    // Names that attributes have in other places.
    ("S0110", (r#"<p className="a">x</p>"#, "HTML has no attribute `className`", r#"<p class="a">x</p>"#)),
    ("S0110", (r#"<label htmlFor="a">x</label>"#, "write `for`", r#"<label for="a">x</label>"#)),
    ("S0110", (r#"<input defaultValue={x} />"#, "write `value`", r#"<input value={x} />"#)),
    ("S0110", (r#"<path strokeWidth="2" />"#, "write `stroke-width`", r#"<path stroke-width="2" />"#)),
    ("S0110", (r#"<p ariaLabel="a">x</p>"#, "write `aria-label`", r#"<p aria-label="a">x</p>"#)),
    ("S0110", (r#"<p dataUserId="a">x</p>"#, "write `data-user-id`", r#"<p data-user-id="a">x</p>"#)),
    ("S0111", ("<p dangerouslySetInnerHTML={x} />", "there is no raw HTML in a page", "")),
    ("S0111", (r#"<meta httpEquiv="refresh" />"#, "http-equiv can redirect the page", "")),
    // An attribute that an element has twice: one of them would count for nothing.
    ("S0110", (r#"<p class="a" class="b">x</p>"#, "one `class` holds them all, as in `class=\"a b\"`", "")),
    ("S0110", (r#"<p id="a" title={x} ID={y}>x</p>"#, "remove one of the two", "")),
    ("S0110", ("<input required required />", "remove one of the two", "")),
    ("S0110", ("<button on:click={A} on:click={B}>x</button>", "one message can say all that the event does", "")),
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
    (".Red => 1, _ => 0", "has no `.` in front", "Red => 1, _ => 0"),
    ("null => 0, Some(n) => n", "without a value is `None`", "None => 0, Some(n) => n"),
    ("Some(nil) => 0, _ => 1", "without a value is `None`", "Some(None) => 0, _ => 1"),
    ("Red => 1, else => 0", "for everything else is `_`", "Red => 1, _ => 0"),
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
    ("List<{ a: Int }>", "has a name", ""),
    ("Result<Int, { a?: Int, b: Text }>", "has a name", ""),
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
    ("fn a(): Int {Db} { 1 }", "follow a `/`", "fn a(): Int / {Db} { 1 }"),
    ("fn a(): Unit {Db, Log} { () }", "follow a `/`", "fn a(): Unit / {Db, Log} { () }"),
    ("fn a(): Int { 1 };", "no `;` stands after a definition", "fn a(): Int { 1 }"),
    ("type P = { a: Int };\ntype Q = A | B;", "no `;` stands after a definition", "type P = { a: Int }\ntype Q = A | B;"),
    ("type P = { a: Int; b: Int }", "found `;`", "type P = { a: Int, b: Int }"),
    ("type P = { a: Int, b?: Int }", "`Option<..>`", "type P = { a: Int, b: Option<Int> }"),
    ("type P = { a: Int = 1 }", "stands before the field", "type P = { #[default(1)] a: Int }"),
    ("type P = { a: Int default 1, b: Text }", "stands before the field", "type P = { #[default(1)] a: Int, b: Text }"),
    (
        "type P = { a: Text, #[was(\"c\")] b: Option<List<Int>> @Personal = Some([1, 2]), d: Int }",
        "stands before the field",
        "type P = { a: Text, #[was(\"c\")] #[default(Some([1, 2]))] b: Option<List<Int>> @Personal, d: Int }",
    ),
    ("type P = { a: Int = }", "`#[default(0)] rank: Int`", ""),
    ("type P[a] = { a: a }", "type parameters stand in `< >`", "type P<a> = { a: a }"),
    ("type P(a) = { a: a }", "type parameters stand in `< >`", "type P<a> = { a: a }"),
    ("type P a b = { a: a, b: b }", "type parameters stand in `< >`", "type P<a, b> = { a: a, b: b }"),
    ("fn a[b](x: b): b { x }", "type parameters stand in `< >`", "fn a<b>(x: b): b { x }"),
    ("type P(a: Int, b: Text)", "the fields of a type stand in braces", "type P = { a: Int, b: Text }"),
    ("type P(Int)", "a type has a constructor for what it holds", "type P = P(Int)"),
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

/// Type parameters, which are written small.
const PARAMETERS: &[Habit] = &[
    ("fn a<T>(x: T): Option<T> { Some(x) }\nfn b<T>(x: T): T { x }", "`t`, here and where", "fn a<t>(x: t): Option<t> { Some(x) }\nfn b<T>(x: T): T { x }"),
    ("fn a<K: Eq, V>(m: Map<K, V>): fn(K) -> V { get(m) }", "`k`, here and where", "fn a<k: Eq, V>(m: Map<k, V>): fn(k) -> V { get(m) }"),
    ("fn a<k: Eq, V>(m: Map<k, V>): fn(k) -> V { get(m) }", "`v`, here and where", "fn a<k: Eq, v>(m: Map<k, v>): fn(k) -> v { get(m) }"),
    ("fn a<E>(f: fn() -> Int / {E}): Int / {E} { f() }", "`e`, here and where", "fn a<e>(f: fn() -> Int / {e}): Int / {e} { f() }"),
    (
        "type Tree<Item> = | Leaf | Node(Item, Tree<Item>)\ntype Item = { n: Int }",
        "`item`",
        "type Tree<item> = | Leaf | Node(item, Tree<item>)\ntype Item = { n: Int }",
    ),
    ("trait Loud<T> { fn loud(x: T): Text\nfn quiet(x: T): Text }", "`t`", "trait Loud<t> { fn loud(x: t): Text\nfn quiet(x: t): Text }"),
    ("impl<T> Loud<Box<T>> { fn loud(x: Box<T>): Text { T.loud(x) } }", "`t`", "impl<t> Loud<Box<t>> { fn loud(x: Box<t>): Text { T.loud(x) } }"),
    ("fn a<T>(): Int { 1 }", "write `t`\"", "fn a<t>(): Int { 1 }"),
    // A value can be called that too.
    ("trait Loud<_x> { fn loud(_x: Int): Text }", "a value that isn't used", "trait Loud<x> { fn loud(_x: Int): Text }"),
];

fn check(wrong: &mut Vec<String>, before: &str, after: &str, habit: Habit) {
    check_as(wrong, "S0102", before, after, habit)
}

fn check_as(wrong: &mut Vec<String>, id: &str, before: &str, after: &str, (written, words, fixed): Habit) {
    let source = format!("{before}{written}{after}");
    let said = match parse_program(&source) {
        Ok(_) => return wrong.push(format!("{written}\n    is no mistake")),
        Err(e) => to_diag(&e.to_json()),
    };
    let text = said.to_string().replace(r"\\", r"\").replace("\\\"", "\"");
    let slip = ["stands here twice", "one `.` between them", "is not a keyword"].iter().any(|x| text.contains(x));
    if !text.contains(words) || said["id"] != if slip { "S0100" } else { id } {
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
fn a_word_of_other_languages_is_a_name_once_something_has_it() {
    for src in [
        "fn f(class: Text): Html { <p class={class}>hi</p> }",
        "fn f(for: Int): Int { for + 1 }",
        "fn f(xs: List<Int>): List<Int> { map(xs, fn(while) => while + 1) }",
        "fn f(x: Option<Int>): Int { match x { Some(var) => var, None => 0 } }",
        "fn f(p: P): Text { let { type: enum, class } = p; class ++ enum }",
        "fn f(): Int { let const = 1; const }",
        "fn f(struct: Text): P { P { struct } }",
        "fn f(): Int { handle { g() } with Count(return = 0) { next() => resume(return, return + 1) } }",
        "fn f(): Int { handle { g() } with Put { put(def) => { log(def); resume(def) } } }",
    ] {
        parse_program(src).unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
    }
    // Where nothing has it, it still is what other languages have.
    for (src, word) in [
        ("fn f(label: Text): Html { <p class={class}>hi</p> }", "class"),
        ("fn f(class: Text): Text { class } fn g(): Text { class }", "class"),
        ("fn f(for: Int): Int { while }", "while"),
        ("fn f(p: P): Text { let { type: class } = p; enum }", "enum"),
        ("fn f(null: Int): Int { match null { null => 1 } }", "null"),
    ] {
        let said = to_diag(&parse_program(src).unwrap_err().to_json());
        assert_eq!((&said["id"], &said["message"]), (&"S0102".into(), &format!("`{word}` is not Shadowlang").into()), "{src}");
    }
    let said = parse_program("fn f(p: P): Int { let { type } = p; 1 }").unwrap_err();
    assert!(said.help[0].message.contains("`type: x` takes the field `type`"), "{}", said.to_json());
}

/// The value before the `,` is only the condition.
#[test]
fn a_comma_in_an_if_makes_no_tuple() {
    for body in ["g(fn() => if n < 0, n { 1 } else { 2 })", "(if n < 0, n { 1 } else { 2 })"] {
        let said = parse_program(&format!("fn f(n: Int): Int {{ {body} }}")).unwrap_err();
        assert_eq!((said.id.as_deref(), said.text.as_str()), (Some("S0100"), "expected `{` to start a block, found `,`"), "{body}");
    }
}

#[test]
fn an_event_is_written_the_way_a_live_view_listens_to_it() {
    let help = |src: &str| {
        let said = parse_program(src).unwrap_err();
        assert_eq!(said.id.as_deref(), Some("S0111"), "{src}");
        let help = said.help.first().map(|h| h.message.clone()).unwrap_or_default();
        let fixed = said.help.first().and_then(|h| h.edits.as_ref()).map(|e| apply_edits(src, serde_json::to_value(e).unwrap().as_array().unwrap()));
        (help, fixed)
    };
    let (says, fixed) = help("fn f(): Html { <button onClick={Add}>+</button> }");
    assert!(says.contains("the message to send, as in `on:click={Add}`"), "{says}");
    assert_eq!(fixed.as_deref(), Some("fn f(): Html { <button on:click={Add}>+</button> }"));
    let (says, fixed) = help("fn f(): Html { <form onSubmit={Saved}></form> }");
    assert!(says.contains("`Saved(NoteForm)`") && fixed.is_some_and(|f| f.contains("<form on:submit={Saved}>")), "{says}");
    // What is in the text is a script, and not a message.
    let (says, fixed) = help("fn f(): Html { <input oninput=\"go()\"> }");
    assert!(says.contains("as in `on:input={Typed}`") && fixed.is_none(), "{says}");
    assert_eq!(help("fn f(): Html { <img onerror=\"go()\"> }"), (String::new(), None));
}

#[test]
fn a_comment_is_a_division_only_if_it_reads_as_one() {
    // Where the parser misses something.
    for comment in ["the old value", "rows; see below", "TODO: two;", "a, b", "x.", "isn't it;", "2", ""] {
        let said = parse_program(&format!("fn f(n: Int): Int {{ let half = n // {comment}\n half }}")).unwrap_err();
        assert!(said.message().starts_with("expected `;` after the `let` binding, found `half`"), "{comment}\n{}", said.to_json());
    }
    // Where nothing is missing.
    let divided = |body: &str| {
        let file = parse_file(&format!("fn one(): Int {{ 1 }}\nfn f(n: Int, count: Int): Int {{\n  {body}\n}}")).unwrap();
        file.divided.iter().map(|(name, at)| format!("{name} {}", at.col)).collect::<Vec<_>>().join(", ")
    };
    for (body, at) in [
        ("n // 2", "f 5"),
        ("(n + 1) // 2 + 1", "f 11"),
        ("total(n) // count", "f 12"),
        ("n // List.length(rows(n))  // half of them", ""),
        ("n // Int.max(count, 1)", "f 5"),
        ("let a = n; // 2\n  a", ""),
        ("n // the second", ""),
        ("n // half", ""),
        ("n // Int.max", ""),
        ("n // 2 of them", ""),
        ("n // 2, 3 or 4", ""),
        ("[1, // 2\n  n // 3\n  ]", "f 5"),
        ("if n > 1 { None } else { None } // 2", ""),
        ("None // 2", ""),
    ] {
        assert_eq!(divided(body), at, "{body}");
    }
    // A line of nothing but slashes is read once.
    let long = "n // ".repeat(100_000);
    assert_eq!(divided(&long), "f 5");
}

#[test]
fn a_character_that_code_cannot_have_is_shown_whole() {
    let said = to_diag(&parse_program("fn f(): Int { \u{1f600} }").unwrap_err().to_json());
    assert_eq!((&said["message"], &said["span"]["end"]["col"]), (&"unexpected character `\u{1f600}`".into(), &17.into()), "{said}");
    let src = "fn f(): Int {\u{a0}1 }";
    let said = to_diag(&parse_program(src).unwrap_err().to_json());
    assert_eq!((&said["id"], &said["message"]), (&"S0101".into(), &"code can't have this space, which is U+00A0".into()));
    assert_eq!(apply_edits(src, said["help"][0]["edits"].as_array().unwrap()), "fn f(): Int { 1 }");
}

#[test]
fn what_other_languages_have_is_explained() {
    let mut wrong = vec![];
    VALUES.iter().for_each(|h| check(&mut wrong, "fn f(): Int { ", " }", *h));
    TEXTS.iter().for_each(|(id, h)| check_as(&mut wrong, id, "fn f(): Int { ", " }", *h));
    ARMS.iter().for_each(|h| check(&mut wrong, "fn f(): Int { match x { ", " } }", *h));
    TYPES.iter().for_each(|h| check(&mut wrong, "fn f(x: ", "): Int { 1 }", *h));
    FILES.iter().for_each(|h| check(&mut wrong, "", "", *h));
    PARAMETERS.iter().for_each(|h| check_as(&mut wrong, "S0105", "", "", *h));
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
}
