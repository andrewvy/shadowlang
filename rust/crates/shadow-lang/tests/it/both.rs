//! What two sides changed in one definition, in one definition.

use shadow_lang::both::both;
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
    let run = |calls: &[&str]| format!("fn f(x: Int): Int {{ {} x }}", calls.iter().map(|c| format!("{c}(x);")).collect::<String>());
    // Each side's stay in the order it gave them.
    for (sides, all) in
        [([&["books"][..], &["about"], &["cart"]], &["about", "books", "cart"][..]), ([&["d", "a"], &["c"], &["e", "b"]], &["c", "d", "a", "e", "b"])]
    {
        for code in [&router as &dyn Fn(&[&str]) -> String, &run] {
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
        &f("", "x"),
        &f(" / {Log}", "Log.info(\"f\"); x"),
        &f(" / {Db}", "let n = Table.count(t); x"),
        &f(" / {Db, Log}", "Log.info(\"f\"); let n = Table.count(t); x"),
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
    bodies("let a = 1; a", "let a = 1; Log.info(\"a\"); a", "let a = 1; let b = 2; a", "let a = 1; Log.info(\"a\"); let b = 2; a");
    bodies("let a = 1; b(); a", "let a = 1; a", "let a = 2; b(); a", "let a = 2; a");
    // The words of a statement and what stands in it.
    bodies(
        "let a = if x < 1 { 1 } else { 2 }; a",
        "let a = if x < 9 { 1 } else { 2 }; a",
        "let a = if x < 1 { 1 } else { 3 }; a",
        "let a = if x < 9 { 1 } else { 3 }; a",
    );
    // The same call by both may be the same thing said twice.
    bodies_clash("a(); x", "a(); Log.info(\"one\"); x", "a(); Log.info(\"two\"); x");
    bodies_clash("let a = 1; a", "let a = 2; a", "let a = 3; a");
    bodies_clash("let a = x > 1 && x < 3; 1", "let a = x > 2 && x < 3; 1", "let a = x > 1 && x < 4; 1");
    // What one took out, or put something else in place of, the other can't change.
    bodies_clash("a(x); x", "x", "a(x + 1); x");
    bodies_clash("a(b(x)); x", "c(\"new\"); x", "a(b(x + 1)); x");
}

#[test]
fn a_block_gives_what_one_of_them_says() {
    bodies("a(x);", "a(x); x", "a(x); b(x);", "a(x); b(x); x");
    bodies("a(x);", "a(x); b(x);", "a(x); x", "a(x); b(x); x");
    bodies("a(x);", "a(x)", "a(x + 1);", "a(x + 1)");
    bodies("a(x); x", "a(x);", "a(x + 1); x", "a(x + 1);");
    bodies("a(x); x", "a(x); x; 1", "b(x); a(x); x", "b(x); a(x); x; 1");
    bodies("a(x);", "a(x); c(x); x", "a(x); b(x); x", "a(x); b(x); c(x); x");
    bodies("a(x);", "a(x); c(x); x", "a(x); y(x);", "a(x); c(x); y(x); x");
    bodies_clash("a(x);", "a(x); 1", "a(x); 2");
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

/// Numbers that look random, the same in every run.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Some of a definition's tokens, by their numbers, and the words that take their place.
type Change = (Range<usize>, Vec<Tok>);

/// Something that a person might do to a definition.
fn some_change(toks: &[Tok], named: usize, random: &mut Random) -> Option<Change> {
    let new = |code: String| -> Vec<Tok> { lex(&code).unwrap().into_iter().filter(|t| t.t != T::Eof).collect() };
    let i = random.below(toks.len());
    let sign = |i: usize, signs: &[&str]| toks[i].t == T::Sym && signs.contains(&toks[i].v.as_str());
    match toks[i].t {
        // Another word, but for the name of the definition.
        T::Int | T::Text => Some((i..i + 1, new(format!("\"new{named}\"")))),
        T::Ident if i > 1 && !sign(i - 1, &["."]) => Some((i..i + 1, new(format!("new{named}")))),
        // One more, or one less.
        T::Sym if sign(i, &["{", ";"]) && random.below(3) > 0 => Some((i + 1..i + 1, new(format!("let new{named} = {named};")))),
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
    let (mut code, mut next, mut end) = (String::new(), 0, toks[0].pos);
    let mut write = |t: &Tok| {
        // `List<Int>` has types in it. With a space, `<` compares.
        if t.is_sym("<") && t.pos == end {
            code.pop();
        }
        end = t.end;
        code += &match t.t {
            T::Text => format!("{:?} ", t.v),
            T::Int => format!("{} ", t.num),
            _ => format!("{} ", t.v),
        }
    };
    for (at, new) in changes {
        toks[next..at.start].iter().chain(new).for_each(&mut write);
        next = at.end;
    }
    toks[next..].iter().for_each(&mut write);
    code
}

/// Whatever two sides change: together they are both changes and nothing else, or somebody has
/// to decide.
#[test]
fn nothing_is_lost_and_nothing_made_up() {
    let std = concat!(env!("CARGO_MANIFEST_DIR"), "/../shadow-libs/std");
    let mut definitions: Vec<Vec<Tok>> = vec![];
    for file in ["01-basics.shd", "02-list.shd", "04-map.shd", "07-dec.shd", "11-crypto.shd"] {
        let toks = lex(&std::fs::read_to_string(format!("{std}/{file}")).unwrap()).unwrap();
        let of = parse_file(&std::fs::read_to_string(format!("{std}/{file}")).unwrap()).unwrap();
        for (what, at) in &of.places {
            let inside = |t: &&Tok| at.start <= t.pos && t.end <= at.end.unwrap() && t.t != T::Eof;
            let plain = |t: &Tok| matches!(t.t, T::Ident | T::Sym | T::Int | T::Text) && !t.is_ident("pub");
            let code: Vec<Tok> = toks.iter().filter(inside).filter(|t| !t.is_ident("pub")).cloned().collect();
            if matches!(what, DocTarget::Def { .. }) && code.iter().all(plain) {
                definitions.push(code);
            }
        }
    }
    let mut random = Random(0x5bd1_e995_9d1c_a3f7);
    let (mut fit, mut clash) = (0, 0);
    while fit + clash < 400 {
        let toks = &definitions[random.below(definitions.len())];
        let (Some(a), Some(b)) = (some_change(toks, 1, &mut random), some_change(toks, 2, &mut random)) else { continue };
        // Of two additions at one place, the one that says 1 stands before the one that says 2.
        let apart = if a.0.end <= b.0.start && (a.0 != b.0 || a.0.is_empty()) {
            [&a, &b]
        } else if b.0.end <= a.0.start {
            [&b, &a]
        } else {
            continue;
        };
        let [base, one, other, all] = [&[][..], &[&a], &[&b], &apart].map(|changes| changed(toks, changes));
        if [&base, &one, &other].iter().any(|code| parse_program(code).is_err()) {
            continue;
        }
        let turned = both(&base, &other, &one);
        match both(&base, &one, &other) {
            Some(code) => {
                assert_eq!(turned.as_deref().map(said), Some(said(&code)), "\nbase:  {base}\none:   {one}\nother: {other}\n");
                assert_eq!(said(&code), said(&all), "\nbase:  {base}\none:   {one}\nother: {other}\ngot:   {code}\n");
                fit += 1;
            }
            None => {
                assert_eq!(turned, None);
                clash += 1;
            }
        }
    }
    assert!(fit > 5 * clash, "{fit} fit, {clash} don't");
}
