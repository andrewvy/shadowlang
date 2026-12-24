//! What two sides changed in one definition, in one definition.

use shadow_lang::both::{Part, both, either, whole};
use shadow_lang::lexer::{T, Tok, lex};
use shadow_lang::surface::DocTarget;
use shadow_lang::{parse_file, parse_program};
use std::ops::Range;

/// What code says, however it is laid out.
fn said(code: &str) -> Vec<(T, String, u64)> {
    let mut toks: Vec<_> = lex(code).unwrap_or_else(|e| panic!("{e:?}\n{code}")).into_iter().map(|t| (t.t, t.v, t.num)).collect();
    // A `,` after the last one says nothing.
    let closes = |t: &(T, String, u64)| t.0 == T::Sym && matches!(t.1.as_str(), ")" | "]" | "}");
    let idle: Vec<usize> = (1..toks.len()).filter(|i| toks[i - 1].0 == T::Sym && toks[i - 1].1 == "," && closes(&toks[*i])).map(|i| i - 1).collect();
    for i in idle.into_iter().rev() {
        toks.remove(i);
    }
    toks
}

/// Holds that both changes give `gives`, whichever side comes first.
fn fit(base: &str, one: &str, other: &str, gives: &str) {
    for (one, other) in [(one, other), (other, one)] {
        let got = both(base, one, other).unwrap_or_else(|| panic!("they don't fit:\n{one}\n{other}"));
        assert_eq!(said(&got), said(gives), "\n{got}\n");
    }
}

/// Holds that somebody has to decide.
fn clash(base: &str, one: &str, other: &str) {
    for (one, other) in [(one, other), (other, one)] {
        assert_eq!(both(base, one, other), None);
    }
}

/// What the definition is with what each changed, line by line. Where both changed the same spot,
/// `-` is before what was there, `<` before what the one has and `>` before what the other does.
fn shown(base: &str, one: &str, other: &str) -> String {
    let marked = |mark: &str, lines: &str| lines.split_inclusive('\n').map(|l| format!("{mark}{l}")).collect::<String>();
    let line = |part: &Part| match part {
        Part::Same(lines) => marked(" ", lines),
        Part::Either { was, ways } => marked("-", was) + &marked("<", &ways[0]) + &marked(">", &ways[1]),
    };
    either(base, one, other).expect("three versions of one").iter().map(line).collect()
}

/// As [`fit`], for the bodies of a function.
fn bodies(base: &str, one: &str, other: &str, gives: &str) {
    let f = |body: &str| format!("fn f(x: Int): Int {{ {body} }}");
    fit(&f(base), &f(one), &f(other), &f(gives));
}

fn bodies_clash(base: &str, one: &str, other: &str) {
    let f = |body: &str| format!("fn f(x: Int): Int {{ {body} }}");
    clash(&f(base), &f(one), &f(other));
}

#[test]
fn a_side_that_changed_nothing_leaves_it_to_the_other() {
    let (a, b) = ("fn f(x: Int): Int { x + 1 }", "fn f(y: Int): Int { let z = y; z }");
    for (one, other, gives) in [(a, a, a), (b, a, b), (a, b, b), (b, b, b)] {
        fit(a, one, other, gives);
    }
}

#[test]
fn each_adds_a_route() {
    let router = |routes: &str| format!("fn router(): Router {{\n  Router.routes([\n    Route.get(\"/\", home),\n{routes}  ])\n}}");
    let (health, about) = ("    Route.get(\"/health\", health),\n", "    Route.get(\"/about\", about),\n");
    fit(&router(""), &router(health), &router(about), &router(&format!("{about}{health}")));
    // The same one is there once.
    fit(&router(""), &router(&format!("{health}{about}")), &router(health), &router(&format!("{health}{about}")));
    // One path can't go to two places, wherever they stand.
    clash(&router(""), &router(health), &router("    Route.get(\"/health\", about),\n"));
    let first = "fn router(): Router { Router.routes([Route.get(\"/health\", about), Route.get(\"/\", home)]) }";
    clash(&router(""), &router(health), first);
}

#[test]
fn three_go_together_in_any_order() {
    let router = |routes: &[&str]| {
        let routes: String = routes.iter().map(|r| format!(", Route.get(\"/{r}\", {r})")).collect();
        format!("fn router(): Router {{ Router.routes([Route.get(\"/\", home){routes}]) }}")
    };
    let kinds = |names: &[&str]| format!("type Kind = | Other{}", names.iter().map(|n| format!(" | {}", n.to_uppercase())).collect::<String>());
    // Each side's stay in the order it gave them.
    for (sides, all) in
        [([&["books"][..], &["about"], &["cart"]], &["about", "books", "cart"][..]), ([&["d", "a"], &["c"], &["e", "b"]], &["c", "d", "a", "e", "b"])]
    {
        for code in [&router as &dyn Fn(&[&str]) -> String, &kinds] {
            for [i, j, k] in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
                let two = both(&code(&[]), &code(sides[i]), &code(sides[j])).unwrap();
                let three = both(&code(&[]), &two, &code(sides[k])).unwrap();
                assert_eq!(said(&three), said(&code(all)), "\n{three}\n");
            }
        }
    }
}

#[test]
fn each_changes_another_part_of_a_function() {
    let ago = |a: &str, b: &str, c: &str| {
        format!(
            "fn ago(m: Int): Text {{\n  if m < 60 {{\n    Int.toText(m) ++ {a}\n  }} else if m < 1440 {{\n    Int.toText(m / 60) ++ {b}\n  }} else {{\n    {c}\n  }}\n}}"
        )
    };
    let (min, hours, day) = ("\" minutes ago\"", "\" hours ago\"", "\"yesterday\"");
    fit(&ago(min, hours, day), &ago("\" min\"", "\" h\"", day), &ago(min, hours, "\"a day ago\""), &ago("\" min\"", "\" h\"", "\"a day ago\""));
    clash(&ago(min, hours, day), &ago("\" min\"", hours, day), &ago("\" m\"", hours, day));
    // One adds a branch, the other changes one that was there.
    let more = "fn ago(m: Int): Text { if m < 1 { \"now\" } else if m < 60 { Int.toText(m) ++ \" minutes ago\" } else if m < 1440 { Int.toText(m / 60) ++ \" hours ago\" } else { \"yesterday\" } }";
    fit(&ago(min, hours, day), more, &ago(min, hours, "\"long ago\""), &more.replace("yesterday", "long ago"));
    // Or what it asks.
    fit(&ago(min, hours, day), more, &ago(min, hours, day).replace("1440", "2880"), &more.replace("1440", "2880"));
    clash(&ago(min, hours, day), more, &more.replace("m < 1 ", "m < 2 "));
}

#[test]
fn what_stands_side_by_side_is_added_side_by_side() {
    // Fields, variants, effects, methods, arms, attributes.
    fit("type A = { a: Int }", "type A = { a: Int, b: Text }", "type A = { a: Int, c: Bool }", "type A = { a: Int, b: Text, c: Bool }");
    fit("type A = B | C(Int)", "type A = | B | C(Int) | D", "type A = | B | C(Int) | E(Text)", "type A = | B | C(Int) | D | E(Text)");
    fit(
        "opaque type A = { a: Int } for x, y",
        "opaque type A = { a: Int, b: Int } for x, y",
        "opaque type A = { a: Int } for x, y, z",
        "opaque type A = { a: Int, b: Int } for x, y, z",
    );
    fit("opaque type A = | B | C for x", "opaque type A = | B | C | D for x", "opaque type A = | B | C | E for x", "opaque type A = | B | C | D | E for x");
    fit(
        "trait T<a> { fn m(x: a): Int }",
        "trait T<a> { fn m(x: a): Int fn n(x: a): Int }",
        "trait T<a> { fn m(x: a): Int fn o(x: a): Text }",
        "trait T<a> { fn m(x: a): Int fn n(x: a): Int fn o(x: a): Text }",
    );
    fit(
        "impl T<A> { fn m(x: A): Int { 1 } fn n(x: A): Int { 2 } }",
        "impl T<A> { fn m(x: A): Int { x.a } fn n(x: A): Int { 2 } }",
        "impl T<A> { fn m(x: A): Int { 1 } fn n(x: A): Int { 3 } }",
        "impl T<A> { fn m(x: A): Int { x.a } fn n(x: A): Int { 3 } }",
    );
    fit(
        "table t: Table<Int, A>",
        "#[index(.a)]\ntable t: Table<Int, A>",
        "#[unique(.b)]\ntable t: Table<Int, A>",
        "#[index(.a)]\n#[unique(.b)]\ntable t: Table<Int, A>",
    );
    bodies(
        "match x { 0 => 1, _ => 2 }",
        "match x { 0 => 1, 1 => 3, _ => 2 }",
        "match x { 0 => 1, 2 => 4, _ => 2 }",
        "match x { 0 => 1, 1 => 3, 2 => 4, _ => 2 }",
    );
    bodies(
        "match x { A(n) => n, _ => 2 }",
        "match x { A(n) => n, k.B => 3, _ => 2 }",
        "match x { A(n) => n, C(m) => m, _ => 2 }",
        "match x { A(n) => n, C(m) => m, k.B => 3, _ => 2 }",
    );
    bodies(
        "handle g() with E { a(k) => k(1) }",
        "handle g() with E { a(k) => k(1), b(k) => k(2) }",
        "handle g() with E { a(k) => k(1), c(n, k) => k(n) }",
        "handle g() with E { a(k) => k(1), b(k) => k(2), c(n, k) => k(n) }",
    );
    bodies("P { a: x }.a", "P { a: x, b: 1 }.a", "P { a: x, c: 2 }.a", "P { a: x, b: 1, c: 2 }.a");
    bodies("g([1, 2])", "g([1, 2, 3])", "g([0, 1, 2])", "g([0, 1, 2, 3])");
    fit(
        "type A = { #[was(\"x\")] a: Int, b: Int }",
        "type A = { #[was(\"x\"), default(1)] a: Int, b: Int }",
        "type A = { #[was(\"x\"), was(\"y\")] a: Option<Int>, b: Int }",
        "type A = { #[was(\"x\"), default(1), was(\"y\")] a: Option<Int>, b: Int }",
    );
}

#[test]
fn whose_order_matters_is_no_guess() {
    // What runs first, which arm answers, what a list says, which step comes next.
    bodies_clash("let a = 1; a", "let a = 1; allowed(x)?; a", "let a = 1; Table.put(t, x, a); a");
    bodies_clash("match x { 0 => 1, _ => 2 }", "match x { 0 => 1, 1 => 3, _ => 2 }", "match x { 0 => 1, n => n, _ => 2 }");
    bodies_clash("match x { A => 1, _ => 2 }", "match x { A => 1, B(C) => 3, _ => 2 }", "match x { A => 1, B(n) => n, _ => 2 }");
    bodies_clash("g([1, 2])", "g([1, 2, 3])", "g([1, 2, 4])");
    bodies_clash("x |> a()", "x |> a() |> b()", "x |> a() |> c()");
    bodies_clash("a(x) && b(x)", "a(x) && b(x) && c(x)", "a(x) && b(x) && d(x)");
    bodies_clash("\"a\" ++ b", "\"a\" ++ b ++ c", "\"a\" ++ b ++ d");
}

#[test]
fn a_value_of_several_parts() {
    // What a test holds, mostly.
    bodies("a(1) == 1 && b(2)", "a(1) == 3 && b(2)", "a(1) == 1 && b(2) && c(4)", "a(1) == 3 && b(2) && c(4)");
    bodies("a(1) && b(2)", "a(1) && b(5)", "a(1) && b(2) && c(4)", "a(1) && b(5) && c(4)");
    bodies("let a = x > 1 && x < 3; 1", "let a = x > 2 && x < 3; 1", "let a = x > 1 && x < 4; 1", "let a = x > 2 && x < 4; 1");
    bodies("a && b || c && d", "a && e || c && d", "a && b || c && d && f", "a && e || c && d && f");
    bodies("if a || b { 1 } else { 2 }", "if a || c { 1 } else { 2 }", "if a || b { 3 } else { 2 }", "if a || c { 3 } else { 2 }");
    bodies("if a || b { 1 } else { 2 }", "if a || c { 1 } else { 2 }", "if e || b { 1 } else { 2 }", "if e || c { 1 } else { 2 }");
    bodies("x |> a() |> b()", "x |> c() |> b()", "x |> a() |> b() |> d()", "x |> c() |> b() |> d()");
    bodies("g(fn(y) => y ++ \"a\" ++ z)", "g(fn(y) => y ++ \"b\" ++ z)", "g(fn(y) => y ++ \"a\" ++ z ++ y)", "g(fn(y) => y ++ \"b\" ++ z ++ y)");
    bodies("P { a: x ++ y }", "P { a: x ++ z }", "P { a: w ++ y }", "P { a: w ++ z }");
    // The last one stays the last, however much else is new.
    bodies(
        "let old = f(x); a(x) == 1 && b(x) == 2",
        "let new = f(x); let more = f(new); a(new) == 1 && c(x) && d(x) && e(more) && f(more) && b(x) == 2",
        "let old = f(x); a(x) == 1 && b(x) == 2 && g(x)",
        "let new = f(x); let more = f(new); a(new) == 1 && c(x) && d(x) && e(more) && f(more) && b(x) == 2 && g(x)",
    );
    // One part is said once.
    bodies_clash("a && b", "c && a && b", "a && b && c");
    bodies_clash("a && b", "a && c", "a && d");
    bodies_clash("a && b", "a", "a && b && c || d");
    // `+` and `-` go from left to right.
    bodies_clash("x ++ a + b", "x ++ c + b", "x ++ a + d");
}

#[test]
fn one_name_can_only_be_added_once() {
    clash("type A = { a: Int }", "type A = { a: Int, b: Text }", "type A = { a: Int, b: Bool }");
    clash("type A = | B", "type A = | B | C(Int)", "type A = | C(Text) | B");
    clash("trait T<a> { fn m(x: a): Int }", "trait T<a> { fn m(x: a): Int fn n(x: a): Int }", "trait T<a> { fn n(x: a): Text fn m(x: a): Int }");
    bodies_clash("match x { 0 => 1, _ => 2 }", "match x { 0 => 1, 1 => 3, _ => 2 }", "match x { 1 => 4, 0 => 1, _ => 2 }");
    bodies_clash("g(x)", "let y = 1; g(x)", "let y = 2; g(x)");
    // At different places too: the second would hide the first.
    bodies_clash("h(x); g(x)", "let y = 1; h(x); g(x)", "h(x); let y = 2; g(x)");
    // And where one of them had another name before.
    bodies_clash("let y = h(x, 1); g(y)", "let z = h(x, 1); g(z)", "let z = 5; let y = h(x, 1); g(y)");
}

#[test]
fn a_function_that_did_nothing_gets_the_effects_of_both() {
    let f = |eff: &str, body: &str| format!("fn f(x: Int): Int{eff} {{ {body} }}");
    fit(
        &f("", "let y = x; y"),
        &f(" / {Log}", "Log.info(\"f\"); let y = x; y"),
        &f(" / {Db}", "let y = x; let n = Table.count(t); y"),
        &f(" / {Db, Log}", "Log.info(\"f\"); let y = x; let n = Table.count(t); y"),
    );
    fit(&f(" / {Db}", "a(x)"), &f("", "x"), &f(" / {Db, Log}", "a(x)"), &f(" / {Log}", "x"));
    fit(&f(" / {Db}", "x"), &f("", "x"), &f(" / {Db}", "x + 1"), &f("", "x + 1"));
    // In a trait nothing stands behind them.
    let t = |eff: &str| format!("trait T<a> {{ fn m(x: a): Int{eff} fn n(x: a): Int }}");
    fit(&t(""), &t(" / {Db}"), &t(" / {Log}"), &t(" / {Db, Log}"));
    // Behind a function's type they are that type's.
    let g = |eff: &str, body: &str| format!("fn g(): fn() -> Int{eff} {{ {body} }}");
    clash(&g("", "h"), &g(" / {Db}", "h"), &g(" / {Log}", "h"));
}

#[test]
fn statements() {
    bodies("let a = 1; let b = 2; a + b", "let a = 5; let b = 2; a + b", "let a = 1; let b = 6; a + b", "let a = 5; let b = 6; a + b");
    bodies("let a = 1; b(); a", "let a = 1; Log.info(\"a\"); b(); a", "let a = 1; b(); c(); a", "let a = 1; Log.info(\"a\"); b(); c(); a");
    bodies("let a = 1; b(); a", "let a = 1; a", "let a = 2; b(); a", "let a = 2; a");
    // Both added the first, and one another behind it.
    bodies("a(); x", "a(); b(); x", "a(); b(); c(); x", "a(); b(); c(); x");
    // The words of a statement and what stands in it.
    bodies(
        "let a = if x < 1 { 1 } else { 2 }; a",
        "let a = if x < 9 { 1 } else { 2 }; a",
        "let a = if x < 1 { 1 } else { 3 }; a",
        "let a = if x < 9 { 1 } else { 3 }; a",
    );
    bodies_clash("let a = 1; a", "let a = 2; a", "let a = 3; a");
    bodies_clash("let a = x + 1; a", "let a = x + 2; a", "let a = 3 + 1; a");
    // What one took out, or put something else in place of, the other can't change.
    bodies_clash("a(x); x", "x", "a(x + 1); x");
    bodies_clash("a(b(x)); x", "c(\"new\"); x", "a(b(x + 1)); x");
}

#[test]
fn a_block_gives_what_one_of_them_says() {
    bodies("a(x);", "a(x); x", "b(x); a(x);", "b(x); a(x); x");
    bodies("a(x);", "a(x)", "a(x + 1);", "a(x + 1)");
    bodies("a(x); x", "a(x);", "a(x + 1); x", "a(x + 1);");
    bodies("a(x); x", "a(x); x; 1", "b(x); a(x); x", "b(x); a(x); x; 1");
    bodies("a(x);", "a(x); x", "b(x); a(x); x", "b(x); a(x); x");
    bodies_clash("a(x);", "a(x); 1", "a(x); 2");
    bodies_clash("a(x);", "a(x); x", "a(x); b(x);");
    bodies_clash("a(x); x", "a(x);", "a(x); x; 1");
    // What one gives now isn't last any more.
    bodies_clash("a(x); x", "a(x)", "a(x); b(x); x");
}

#[test]
fn a_place_counts_between_brackets() {
    bodies("g(1, 2)", "g(3, 2)", "g(1, 4)", "g(3, 4)");
    bodies("g(1, h(x))", "g(5, 1, h(x))", "g(1, h(x, 2))", "g(5, 1, h(x, 2))");
    bodies_clash("g(1, 2)", "g(1, 2, 3)", "g(1, 2, 4)");
    bodies_clash("g(1)", "g(2)", "g(3)");
    // Another function is called now, with other things.
    bodies_clash("g(x, h(1))", "k(x, h(1))", "g(x, h(2))");
    let f = |params: &str| format!("fn f({params}): Int {{ 1 }}");
    fit(&f("a: Int, b: Map<Text, Int>"), &f("a: Text, b: Map<Text, Int>"), &f("a: Int, b: Map<Int, Int>"), &f("a: Text, b: Map<Int, Int>"));
    clash(&f("a: Int"), &f("a: Int, b: Int"), &f("a: Int, c: Int"));
}

#[test]
fn elements() {
    let page = |main: &str| format!("fn page(name: Text): Html {{ {main} }}");
    let fits = |base: &str, one: &str, other: &str, gives: &str| fit(&page(base), &page(one), &page(other), &page(gives));
    let clashes = |base: &str, one: &str, other: &str| clash(&page(base), &page(one), &page(other));
    fits(
        "<main><h1>Hi</h1></main>",
        "<main><h1>Hi</h1><p>One</p></main>",
        "<main><h1>Hi</h1><p>Two</p></main>",
        "<main><h1>Hi</h1><p>One</p><p>Two</p></main>",
    );
    // What came together stays together.
    fits(
        "<main><h1>Hi</h1></main>",
        "<main><h1>Hi</h1><h2>B</h2><p>b</p></main>",
        "<main><h1>Hi</h1><h2>A</h2>{a(name)}</main>",
        "<main><h1>Hi</h1><h2>A</h2>{a(name)}<h2>B</h2><p>b</p></main>",
    );
    fits("<p class=\"a\">Hi</p>", "<p class=\"b\">Hi</p>", "<p class=\"a\">Hello</p>", "<p class=\"b\">Hello</p>");
    fits("<p>Hi</p>", "<p class=\"b\">Hi</p>", "<p id=\"x\">Hi {name}</p>", "<p class=\"b\" id=\"x\">Hi {name}</p>");
    fits("<div><b>{name}</b></div>", "<section><b>{name}</b></section>", "<div><b>{up(name)}</b></div>", "<section><b>{up(name)}</b></section>");
    fits("<><br/><p>a</p></>", "<><br/><p>b</p></>", "<><img src=\"/x\"/><br/><p>a</p></>", "<><img src=\"/x\"/><br/><p>b</p></>");
    // The spaces in a text stay what they are.
    fits("<p>Hi <b>you</b> there</p>", "<p>Hi <b>all</b> there</p>", "<p>Hi <i>now</i> <b>you</b> there</p>", "<p>Hi <i>now</i> <b>all</b> there</p>");
    fits(
        "<p>Hi <b>you</b></p>",
        "<p>Hi\n  <b>you</b>\n  <i>a</i>\n</p>".replace("Hi\n  ", "Hi ").as_str(),
        "<p id=\"x\">Hi <b>you</b></p>",
        "<p id=\"x\">Hi <b>you</b><i>a</i></p>",
    );
    clashes("<p>Hi</p>", "<p>Hello</p>", "<p>Hey</p>");
    clashes("<p><b>a</b></p>", "<p>One <b>a</b></p>", "<p>Two <b>a</b></p>");
    clashes("<p>Hi</p>", "<p>Hi <b>you</b></p>", "<p>Hi <i>there</i></p>");
    clashes("<p>Hi</p>", "<p class=\"a\">Hi</p>", "<p class=\"b\">Hi</p>");
    clashes("<p>a<b>b</b></p>", "<p>a</p>", "<p>a<b>c</b></p>");
    // Texts that one side has together may not come to stand together.
    clashes("<p><b>a</b><i>b</i></p>", "<p>One <b>a</b><i>b</i></p>", "<p>Two <i>b</i></p>");
}

#[test]
fn a_text_is_one_thing() {
    bodies("g(\"a ${x} b\", 1)", "g(\"a ${x + 1} b\", 1)", "g(\"a ${x} b\", 2)", "g(\"a ${x + 1} b\", 2)");
    bodies_clash("g(\"a ${x} b\")", "g(\"a ${x + 1} b\")", "g(\"a ${x} c\")");
    let raw = |text: &str, n: i32| format!("fn f(): Text {{\n  g(\n    \"\"\"\n    {text}\n      <in>\n    \"\"\",\n    {n},\n  )\n}}");
    fit(&raw("one", 1), &raw("two", 1), &raw("one", 2), &raw("two", 2));
}

#[test]
fn it_is_about_one_definition() {
    clash("fn f(): Int { 1 }", "fn g(): Int { 1 }", "fn f(): Int { 2 }");
    clash("fn f(): Int { 1 }", "type f = { a: Int }", "fn f(): Int { 1 }");
    clash("fn f(): Int { 1 } fn g(): Int { 1 }", "fn f(): Int { 2 } fn g(): Int { 1 }", "fn f(): Int { 1 } fn g(): Int { 2 }");
    clash("fn f(): Int { 1 }", "fn f(): Int { ", "fn f(): Int { 2 }");
    clash("", "", "");
}

/// Without the first line, and the indent of the code around it.
fn lines(text: &str) -> String {
    let text = text.strip_prefix('\n').unwrap_or(text);
    let indent = text.lines().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| format!("{}\n", &l[indent..])).collect()
}

#[test]
fn only_the_spot_that_both_changed_is_there_both_ways() {
    let ago = |day: &str, days: &str, hours: &str| {
        lines(&format!(
            "
            fn ago(m: Int): Text {{
              if m < 1440 {{
                Int.toText(m / 60) ++ {hours}
              }} else if m < 2880 {{
                {day}
              }} else {{
                Int.toText(m / 1440) ++ {days}
              }}
            }}"
        ))
    };
    let base = ago("\"yesterday\"", "\" days ago\"", "\" hours ago\"");
    let main = ago("\"a day ago\"", "\" days ago\"", "\" hours ago\"");
    let short = ago("\"1 d ago\"", "\" d ago\"", "\" h ago\"");
    assert_eq!(
        shown(&base, &main, &short),
        lines(
            "
             fn ago(m: Int): Text {
               if m < 1440 {
                 Int.toText(m / 60) ++ \" h ago\"
               } else if m < 2880 {
            -    \"yesterday\"
            <    \"a day ago\"
            >    \"1 d ago\"
               } else {
                 Int.toText(m / 1440) ++ \" d ago\"
               }
             }"
        )
    );
}

#[test]
fn everything_stands_as_on_its_side() {
    // On lines of their own.
    let router = |routes: &[&str]| {
        let routes: String = routes.iter().map(|r| format!("    Route.get(\"/{r}\", {r}),\n")).collect();
        format!("fn router(): Router {{\n  Router.routes([\n{routes}  ])\n}}\n")
    };
    assert_eq!(both(&router(&["a"]), &router(&["a", "c"]), &router(&["a", "b"])).unwrap() + "\n", router(&["a", "b", "c"]));
    // Those that one side had to break, too.
    let short = "fn router(): Router {\n  Router.routes([Route.get(\"/a\", a)])\n}";
    let added = "fn router(): Router {\n  Router.routes([Route.get(\"/a\", a), Route.get(\"/c\", c)])\n}";
    assert_eq!(both(short, added, &router(&["a", "b"])).unwrap() + "\n", router(&["a", "b", "c"]));
    assert_eq!(both(short, added, added).unwrap(), added);
    // As far in as what is around it.
    let each = |calls: &str| lines(&format!("\nfn f(x: Int): Int {{\n  h(fn(y) => {{\n{calls}    y\n  }})\n}}"));
    let further = |calls: &str| lines(&format!("\nfn f(x: Int): Int {{\n  h(\n    fn(y) => {{\n{calls}      y\n    }},\n    x,\n  )\n}}"));
    assert_eq!(
        both(&each("    a(y);\n"), &further("      a(y);\n"), &each("    a(y);\n    b(\n      y,\n    );\n")).unwrap() + "\n",
        further("      a(y);\n      b(\n        y,\n      );\n")
    );
}

/// That a file has its fields, methods and clauses in another order than they are printed in is no
/// change of it, and so they stay as they are there.
#[test]
fn the_order_of_a_file_is_no_change() {
    let printed = |open: &str| lines(&format!("\ntype Shop = {{\n  name: Text,\n  open: {open},\n  street: Text\n}}"));
    let written = |open: &str| lines(&format!("\ntype Shop = {{\n  street: Text,\n  open: {open},\n  name: Text,\n}}"));
    assert_eq!(both(&printed("Bool"), &printed("Int"), &written("Bool")).unwrap() + "\n", written("Int"));
    assert_eq!(
        shown(&printed("Bool"), &printed("Int"), &written("Text")),
        " type Shop = {\n   street: Text,\n-  open: Bool,\n<  open: Int,\n>  open: Text,\n   name: Text,\n }\n"
    );
    // What the other side added stands behind what it follows there, and what both did is there once.
    let more = printed("Bool").replace("  open", "  note: Text,\n  open").replace("  street", "  owner: Text,\n  street");
    let mine = written("Bool").replace("  name", "  owner: Text,\n  name");
    assert_eq!(
        both(&printed("Bool"), &more, &mine).unwrap() + "\n",
        "type Shop = {\n  street: Text,\n  open: Bool,\n  owner: Text,\n  name: Text,\n  note: Text,\n}\n"
    );
    // The same for what an impl holds and in the middle of a function.
    let gives = |base: String, one: String, other: String, gives: &str| assert_eq!(said(&both(&base, &one, &other).unwrap()), said(gives));
    let printed = |cry: &str| format!("impl Loud<Shop> {{ fn cry(x: Shop): Text {{ {cry} }} fn shout(x: Shop): Text {{ x.name }} }}");
    let written = |shout: &str| format!("impl Loud<Shop> {{ fn shout(x: Shop): Text {{ {shout} }} fn cry(x: Shop): Text {{ x.street }} }}");
    gives(
        printed("x.street"),
        printed("x.name"),
        written("x.name ++ \"!\""),
        "impl Loud<Shop> { fn shout(x: Shop): Text { x.name ++ \"!\" } fn cry(x: Shop): Text { x.name } }",
    );
    let handled =
        |check: i32, send: i32| format!("fn f(x: Int): Int {{ handle work(x) with Mail {{ check(y) => resume({check}), send(y) => resume({send}) }} }}");
    let written =
        |send: i32, check: i32| format!("fn f(x: Int): Int {{ handle work(x) with Mail {{ send(y) => resume({send}), check(y) => resume({check}) }} }}");
    gives(handled(1, 2), handled(1, 3), written(2, 4), &written(3, 4));
    let made = |fields: &str| format!("fn f(x: Int): Int {{ let s = Shop {{ {fields} }}; s.size }}");
    gives(made("a: 1, b: 2, c: 3"), made("a: 1, b: 5, c: 3"), made("c: 4, b: 2, a: 1"), &made("c: 4, b: 5, a: 1"));
}

#[test]
fn several_versions_are_whole_but_for_what_all_begin_and_end_with() {
    let same = |lines: &str| Part::Same(lines.into());
    let ways = |ways: &[&str]| ways.iter().map(|way| way.to_string()).collect::<Vec<_>>();
    let spot = |was: &str, them: &[&str]| Part::Either { was: was.into(), ways: ways(them) };
    let three = ways(&["a\nb\nc\nz\n", "a\nb\nz\n", "a\nd\nz"]);
    assert_eq!(whole(Some("a\nb\ny\nz"), &three), [same("a\n"), spot("b\ny\n", &["b\nc\n", "b\n", "d\n"]), same("z\n")]);
    // Nobody knows what it was, or it is gone in one of them.
    assert_eq!(whole(None, &three[..2]), [same("a\nb\n"), spot("", &["c\n", ""]), same("z\n")]);
    assert_eq!(whole(Some("a"), &ways(&["b", ""])), [spot("a\n", &["b\n", ""])]);
    assert_eq!(whole(Some("a"), &ways(&["b", "b"])), [same("b\n")]);
    assert_eq!(whole(None, &[]), []);
}

/// Numbers that look random, the same in every run.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Some of a definition's tokens, by their numbers, and the words that take their place.
type Change = (Range<usize>, Vec<Tok>);

/// Something that a person might do to a definition, at one of its words.
fn some_change(toks: &[Tok], i: usize, named: usize, random: &mut Random) -> Option<Change> {
    let new = |code: String| -> Vec<Tok> { lex(&code).unwrap().into_iter().filter(|t| t.t != T::Eof).collect() };
    let sign = |i: usize, signs: &[&str]| toks[i].t == T::Sym && signs.contains(&toks[i].v.as_str());
    match toks[i].t {
        // Another word, but for the name of the definition.
        T::Int | T::Text => Some((i..i + 1, new(format!("\"new{named}\"")))),
        T::Ident if i > 1 && !sign(i - 1, &["."]) => Some((i..i + 1, new(format!("new{named}")))),
        // One more, or one less.
        T::Sym if sign(i, &["{", ";"]) && random.below(3) > 0 => Some((i + 1..i + 1, new(format!("let new{named} = {named};")))),
        T::Sym if sign(i, &["|>", "&&", "||", "++"]) => Some((i..i, new(format!("{} new{named}", toks[i].v)))),
        T::Sym if sign(i, &["(", "[", "{", ","]) => {
            let one = [format!("new{named},"), format!("new{named}: Int,"), format!("New{named} => {named},")];
            Some((i + 1..i + 1, new(one[random.below(one.len())].clone())))
        }
        T::Sym if sign(i, &[";"]) => {
            let mut open = 0;
            let from = (0..i).rev().find(|j| {
                open += i32::from(sign(*j, &["}", ")", "]"])) - i32::from(sign(*j, &["{", "(", "[", "#["]));
                open < 0 || (open == 0 && sign(*j, &[";"]))
            })?;
            Some((from + 1..i + 1, vec![]))
        }
        _ => None,
    }
}

/// The code with these changes, which are apart from each other and in their order.
fn changed(toks: &[Tok], changes: &[&Change]) -> String {
    let word = |t: &Tok| match t.t {
        T::Text => format!("{:?}", t.v),
        T::Int => t.num.to_string(),
        _ => t.v.clone(),
    };
    // Everything stands where it stood.
    let old = |i: usize| match (i.checked_sub(1).map(|before| toks[before].end), toks[i].pos) {
        (None, _) => word(&toks[i]),
        (Some(end), at) if end.line == at.line => " ".repeat((at.col - end.col) as usize) + &word(&toks[i]),
        (Some(_), at) => format!("\n{:1$}", "", at.col as usize - 1) + &word(&toks[i]),
    };
    let (mut code, mut next) = (String::new(), 0);
    for (at, new) in changes {
        code.extend((next..at.start).map(old));
        code.extend(new.iter().map(|t| format!(" {}", word(t))));
        code += if at.is_empty() { " " } else { "" };
        next = at.end;
    }
    code.extend((next..toks.len()).map(old));
    code
}

/// The words of definitions of the standard library.
pub fn definitions() -> Vec<Vec<Tok>> {
    let std = concat!(env!("CARGO_MANIFEST_DIR"), "/../shadow-libs/std");
    let mut definitions: Vec<Vec<Tok>> = vec![];
    for file in ["01-basics.shd", "02-list.shd", "04-map.shd", "07-dec.shd", "11-crypto.shd"] {
        let text = std::fs::read_to_string(format!("{std}/{file}")).unwrap();
        let toks = lex(&text).unwrap();
        for (what, at) in &parse_file(&text).unwrap().places {
            let inside = |t: &&Tok| at.start <= t.pos && t.end <= at.end.unwrap() && t.t != T::Eof;
            let plain = |t: &Tok| matches!(t.t, T::Ident | T::Sym | T::Int | T::Text) && !t.is_ident("pub");
            let code: Vec<Tok> = toks.iter().filter(inside).filter(|t| !t.is_ident("pub")).cloned().collect();
            if matches!(what, DocTarget::Def { .. }) && code.iter().all(plain) {
                definitions.push(code);
            }
        }
    }
    definitions
}

/// Whether these are three versions of one definition. With another trait an impl is another one.
fn of_one(versions: [&str; 3]) -> bool {
    let name = |code: &str| parse_program(code).ok().map(|all| all[0].name().to_string());
    let [base, one, other] = versions.map(name);
    base.is_some() && one == base && other == base
}

/// A definition of the standard library, and what two people made of it.
pub fn three(definitions: &[Vec<Tok>], random: &mut Random) -> Option<[String; 3]> {
    let toks = &definitions[random.below(definitions.len())];
    let (a, b) = (some_change(toks, random.below(toks.len()), 1, random)?, some_change(toks, random.below(toks.len()), 2, random)?);
    let all = [&[][..], &[&a], &[&b]].map(|changes| changed(toks, changes));
    of_one(all.each_ref().map(String::as_str)).then_some(all)
}

/// Whatever two sides change: together they are both changes and nothing else, or somebody has
/// to decide, and then it is there as the one has it and as the other does.
#[test]
fn nothing_is_lost_and_nothing_made_up() {
    let definitions = definitions();
    let mut random = Random(0x5bd1_e995_9d1c_a3f7);
    let (mut fit, mut clash) = (0, 0);
    while fit + clash < 400 {
        let toks = &definitions[random.below(definitions.len())];
        let mut some = |named| some_change(toks, random.below(toks.len()), named, &mut random);
        let (Some(a), Some(b)) = (some(1), some(2)) else { continue };
        // Of two additions at one place, the one that says 1 stands before the one that says 2.
        let apart = if a.0.end <= b.0.start && (a.0 != b.0 || a.0.is_empty()) {
            [&a, &b]
        } else if b.0.end <= a.0.start {
            [&b, &a]
        } else {
            continue;
        };
        let [base, one, other, all] = [&[][..], &[&a], &[&b], &apart].map(|changes| changed(toks, changes));
        if !of_one([&base, &one, &other]) {
            continue;
        }
        let turned = both(&base, &other, &one);
        let parts = either(&base, &one, &other).unwrap();
        let taken = |way: usize| said(&parts.iter().map(|p| p.taken(way)).collect::<String>());
        match both(&base, &one, &other) {
            Some(code) => {
                assert_eq!(parts, [Part::Same(format!("{code}\n"))]);
                assert_eq!(turned.as_deref().map(said), Some(said(&code)), "\nbase:  {base}\none:   {one}\nother: {other}\n");
                assert_eq!(said(&code), said(&all), "\nbase:  {base}\none:   {one}\nother: {other}\ngot:   {code}\n");
                fit += 1;
            }
            None => {
                assert_eq!(turned, None);
                assert_eq!([taken(0), taken(1)], [said(&one), said(&other)], "\nbase:  {base}\none:   {one}\nother: {other}\n");
                clash += 1;
            }
        }
    }
    assert!(fit > 5 * clash, "{fit} fit, {clash} don't");
}

/// However somebody decides on the spots that both sides changed, one by one, also to have one as
/// it was: the result is code. With all from one side it has whatever that side changed.
#[test]
fn every_way_to_decide_gives_a_definition() {
    let long: Vec<Vec<Tok>> = definitions().into_iter().filter(|toks| toks.len() > 100).collect();
    let mut random = Random(0x1d87_2b41_c6a4_a793);
    let (mut definition, mut spots) = (0, 0);
    while definition < 50 {
        let toks = &long[random.below(long.len())];
        let base = changed(toks, &[]);
        // Both do something at the same words, as long as each still has a definition.
        let mut sides = [vec![], vec![]];
        for named in (0..4).flat_map(|named| [named; 4]) {
            let i = random.below(toks.len());
            let more = [0, 1].map(|side| {
                let mut all: Vec<Change> = sides[side].clone();
                all.push(some_change(toks, i, 2 * named + side, &mut random)?);
                all.sort_by_key(|(at, _)| (at.start, at.end));
                let apart = all.windows(2).all(|w| w[0].0.end <= w[1].0.start && w[0].0 != w[1].0);
                let code = changed(toks, &all.iter().collect::<Vec<_>>());
                (apart && of_one([&base, &code, &code])).then_some(all)
            });
            if let [Some(a), Some(b)] = more {
                sides = [a, b];
            }
        }
        let [one, other] = sides.map(|changes| changed(toks, &changes.iter().collect::<Vec<_>>()));
        let versions = format!("\nbase:  {base}\none:   {one}\nother: {other}\n");
        let parts = either(&base, &one, &other).unwrap_or_else(|| panic!("{versions}"));
        let both_ways = parts.iter().filter(|p| matches!(p, Part::Either { .. })).count();
        for mut ways in 0..3_usize.pow(both_ways as u32) {
            let code: String = parts
                .iter()
                .map(|part| match part {
                    Part::Same(lines) => lines,
                    Part::Either { was, ways: two } => [was, &two[0], &two[1]][(ways % 3, ways /= 3).0],
                })
                .map(String::as_str)
                .collect();
            assert!(of_one([&base, &code, &code]), "{versions}got:   {code}\n");
        }
        for (way, side) in [&one, &other].iter().enumerate() {
            let code: String = parts.iter().map(|part| part.taken(way)).collect();
            let new = |code: &str| (0..8).filter(|n| code.contains(&format!("new{n}"))).collect::<Vec<_>>();
            assert!(new(side).iter().all(|n| new(&code).contains(n)), "{versions}got {way}: {code}\n");
        }
        definition += 1;
        spots += both_ways;
    }
    assert!(spots > 2 * definition, "{spots} spots in {definition}");
}
