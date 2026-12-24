//! What a merge leaves to people, and what becomes of what they say.

use crate::both::{APP, SHOP, ago, edit, fresh, held, names, price, rename, two, view};
use crate::orders::Rng;
use shadow_codebase::{Answer, Codebase, Conflict, EditRequest, EditResult, NsMap, Say};
use shadow_core::error::ShadowError;
use shadow_lang::both::Part;

async fn heads(cb: &mut Codebase, branch: &str) -> Vec<String> {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    cb.branch_heads(&ptr).await.unwrap()
}

/// What there is to decide before main can have what `feature` has.
async fn asked(cb: &mut Codebase) -> Vec<Conflict> {
    let heads = heads(cb, "feature").await;
    cb.conflicts("main", &heads).await.unwrap()
}

/// The text of a conflict, with `-` before what was there and the number of its side before what
/// each has.
fn shown(c: &Conflict) -> String {
    let marked = |mark: &str, lines: &str| lines.lines().map(|l| format!("{mark} {l}\n")).collect::<String>();
    let part = |p: &Part| match p {
        Part::Same(lines) => marked(" ", lines),
        Part::Either { was, ways } => marked("-", was) + &ways.iter().enumerate().map(|(i, way)| marked(&i.to_string(), way)).collect::<String>(),
    };
    c.parts.iter().map(part).collect()
}

/// Which side is main's, and which took it away.
fn sides(c: &Conflict) -> Vec<&str> {
    c.sides
        .iter()
        .map(|s| match (s.target, s.gone) {
            (true, false) => "main",
            (true, true) => "main, gone",
            (false, false) => "feature",
            (false, true) => "feature, gone",
        })
        .collect()
}

fn answer(c: &Conflict, says: Vec<Say>) -> Answer {
    Answer { name: c.name.clone(), seen: c.seen.clone(), says }
}

fn text(t: &str) -> Say {
    Say::Text(t.into())
}

/// Settle what is asked with this for each, and check that nothing is asked any more, that the
/// branch is what its changes give, and that main gets just that.
async fn settled(cb: &mut Codebase, says: Vec<Vec<Say>>) -> EditResult {
    let asks = asked(cb).await;
    assert_eq!(asks.len(), says.len(), "{asks:#?}");
    let answers: Vec<Answer> = asks.iter().zip(says).map(|(c, says)| answer(c, says)).collect();
    let mine = heads(cb, "feature").await;
    let r = cb.settle_conflicts(["feature", "main"], &mine, &answers, "human:ada").await.unwrap_or_else(|e| panic!("{e}\n{answers:#?}"));
    is_settled(cb, &r).await;
    r
}

async fn is_settled(cb: &mut Codebase, r: &EditResult) {
    assert_eq!(asked(cb).await, []);
    assert_eq!((held(cb, "feature").await, &r.held), (vec![], &vec![]));
    let ns = names(cb, "feature").await;
    let mine = heads(cb, "feature").await;
    assert_eq!(cb.materialize(&mine).await.unwrap(), ns, "from nothing");
    let p = cb.preview("main", &mine).await.unwrap();
    assert_eq!((p.held.len(), &p.todos, &p.ns), (0, &r.todos, &ns));
    let r = cb.merge("feature", "main", "human:morgan").await.unwrap();
    assert_eq!(r.both, [], "all of it was settled on the branch");
    assert_eq!(names(cb, "main").await, ns);
}

/// What it says to answers that it doesn't take. The branch stays as it was.
async fn refused(cb: &mut Codebase, answers: &[Answer]) -> Box<ShadowError> {
    let mine = heads(cb, "feature").await;
    let before = (names(cb, "feature").await, cb.store.list("").await.unwrap());
    let e = cb.settle_conflicts(["feature", "main"], &mine, answers, "human:ada").await.unwrap_err();
    assert_eq!((names(cb, "feature").await, cb.store.list("").await.unwrap()), before);
    e
}

async fn intents(cb: &mut Codebase, branch: &str, n: usize) -> Vec<(String, String)> {
    cb.changes(branch, n).await.unwrap().changes.into_iter().map(|c| (c.author, c.intent)).collect()
}

const LIMIT: &str = "fn limit(): Int { 10 }\nfn both(a: Int): Int {\n  let one = a + 1;\n  let two = a + 2;\n  one * two\n}\n";

/// Each side changes `limit` and another line of `both`.
async fn limits() -> Codebase {
    let one = "fn limit(): Int { 20 }\nfn both(a: Int): Int {\n  let one = a + 10;\n  let two = a + 2;\n  one * two\n}\n";
    let other = "fn limit(): Int { 30 }\nfn both(a: Int): Int {\n  let one = a + 1;\n  let two = a + 20;\n  one * two\n}\n";
    two(LIMIT, one, other).await
}

#[tokio::test]
async fn only_the_spot_that_both_changed_is_asked_about() {
    let mut cb = limits().await;
    let asks = asked(&mut cb).await;
    let [c] = &asks[..] else { panic!("{asks:#?}") };
    assert_eq!(shown(c), "  fn limit(): Int {\n-   10\n0   30\n1   20\n  }\n");
    assert_eq!((c.name.as_str(), sides(c), c.library, &c.together), ("limit", vec!["main", "feature"], false, &None));
    let of = |i: usize| cb.get_changes(&c.sides[i].changes);
    assert_eq!([of(0).await.unwrap(), of(1).await.unwrap()].map(|cs| cs.into_iter().map(|c| c.intent).collect::<Vec<_>>()), [["by main"], ["by feature"]]);

    let r = settled(&mut cb, vec![vec![Say::Side(1)]]).await;
    assert_eq!(view(&mut cb, "main", "limit").await, "fn limit(): Int {\n  20\n}");
    let code = view(&mut cb, "main", "both").await;
    assert!(code.contains("a + 10") && code.contains("a + 20"), "{code}");
    // It says what it did as whoever merges by hand would.
    assert_eq!(r.both.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["both"]);
    let says = |who: &str, what: &str| (format!("human:{who}"), what.to_string());
    let last = intents(&mut cb, "feature", 4).await;
    assert_eq!(last[..2], [says("ada", "Resolve the conflict in limit"), says("ada", "Keep both changes to both")]);
    let log = cb.log("feature", 1).await.unwrap();
    assert_eq!((log[0].patch.author.as_str(), log[0].patch.intent.as_str()), ("human:ada", "Merge main: by main"));
}

#[tokio::test]
async fn each_spot_has_an_answer_of_its_own() {
    let mut cb = two(APP, &ago("min", "1 d ago"), &ago("m", "a day ago")).await;
    let asks = asked(&mut cb).await;
    let spots = "      Int.toText(minutes) ++ \" minutes ago\"\n0     Int.toText(minutes) ++ \" m ago\"\n1     Int.toText(minutes) ++ \" min ago\"\n";
    assert!(shown(&asks[0]).contains(&spots.replacen("    ", "-   ", 1)), "{}", shown(&asks[0]));
    assert_eq!(asks[0].open(), 2);
    settled(&mut cb, vec![vec![Say::Side(1), text("    \"the day before\"\r\n")]]).await;
    assert_eq!(view(&mut cb, "main", "ago").await + "\n", ago("min", "the day before"));
}

#[tokio::test]
async fn code_that_calls_each_other_is_asked_about_one_by_one() {
    // `even` and `odd` call each other, and `step`, where the two sides change different spots.
    let app = |a: i32, b: i32, even: i32, odd: i32| {
        let step = format!("fn step(n: Int): Int {{\n  let a = n - {a};\n  let b = {b};\n  a - b\n}}\n");
        let even = format!("fn even(n: Int): Bool {{\n  if n <= {even} {{ true }} else {{ odd(step(n)) }}\n}}\n");
        step + &even + &format!("fn odd(n: Int): Bool {{\n  if n <= {odd} {{ false }} else {{ even(step(n)) }}\n}}\n")
    };
    // Both change one of them, or each changes both.
    for (ours, theirs, says, is) in [
        (app(2, 0, 5, 0), app(1, 3, 7, 0), vec![vec![Say::Side(0)]], app(2, 3, 7, 0)),
        (app(2, 0, 5, 6), app(1, 3, 7, 8), vec![vec![Say::Side(0)], vec![Say::Side(1)]], app(2, 3, 7, 6)),
    ] {
        let mut cb = two(&app(1, 0, 0, 0), &ours, &theirs).await;
        assert_eq!(asked(&mut cb).await.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["even", "odd"][..says.len()]);
        settled(&mut cb, says).await;
        let mut now = String::new();
        for name in ["step", "even", "odd"] {
            now += &(view(&mut cb, "main", name).await + "\n");
        }
        assert_eq!(now, is);
    }
}

#[tokio::test]
async fn what_somebody_writes_has_to_check() {
    let both = |day: &str, limit: i32| format!("fn day(): Text {{\n  \"{day}\"\n}}\nfn limit(): Int {{\n  {limit}\n}}\n");
    let mut cb = two(&both("someday", 10), &both("now", 20), &both("today", 30)).await;
    let asks = asked(&mut cb).await;
    assert_eq!(asks.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["day", "limit"]);
    let [day, limit] = &asks[..] else { panic!() };
    for (is, says, line, quote) in [
        ("  \"ten\"", "`limit`, line 2: ", Some(2), Some("\"ten\"")),
        ("  1 +", "`limit`, line 3: ", Some(3), Some("}")),
        ("  other", "`limit`, line 2: ", Some(2), Some("other")),
        ("  1\n}\nfn more(): Int {\n  2", "`limit`: this has to define `limit` and nothing else", None, None),
    ] {
        let e = refused(&mut cb, &[answer(day, vec![Say::Side(0)]), answer(limit, vec![text(is)])]).await;
        assert!(e.code == "check" && e.text.starts_with(says), "{e}");
        let wrong = &e.detail["wrong"][0];
        assert_eq!((wrong["line"].as_u64(), wrong["quote"].as_str()), (line, quote), "{e:?}");
    }
    let e = refused(&mut cb, &[answer(day, vec![text("  1")]), answer(limit, vec![text("  \"\"")])]).await;
    assert!(e.text.ends_with("(and 1 more)"), "{e}");
    assert_eq!(e.detail["wrong"].as_array().unwrap().iter().map(|w| w["name"].as_str().unwrap()).collect::<Vec<_>>(), ["day", "limit"]);
}

#[tokio::test]
async fn an_answer_is_to_what_somebody_looked_at() {
    let mut cb = limits().await;
    let c = asked(&mut cb).await.remove(0);
    let says = [answer(&c, vec![Say::Side(0)])];
    for (says, why) in [
        (vec![], "`limit` is in conflict too"),
        (vec![answer(&c, vec![])], "`limit` has 1 spot to decide on, and this says what 0 are to be"),
        (vec![answer(&c, vec![Say::Side(2)])], "`limit` has 2 sides, and none is number 2"),
        (vec![answer(&c, vec![Say::Together])], "what the sides did to `limit` doesn't go together"),
        (
            vec![says[0].clone(), Answer { name: "both".into(), ..says[0].clone() }],
            "`both` is not in conflict as before, because somebody changed it meanwhile",
        ),
    ] {
        assert_eq!(refused(&mut cb, &says).await.message(), why);
    }
    // main changes it once more, or something else: the first is another question.
    edit(&mut cb, "main", "fn other(): Int { 1 }").await;
    assert_eq!(asked(&mut cb).await[0].seen, c.seen);
    edit(&mut cb, "main", "fn limit(): Int { 40 }").await;
    let e = refused(&mut cb, &says).await;
    assert_eq!((e.code.as_str(), e.message().as_str()), ("stale", "`limit` is not in conflict as before, because somebody changed it meanwhile"));
    // The branch has something that nobody looked at.
    let mine = heads(&mut cb, "feature").await;
    edit(&mut cb, "feature", "fn new(): Int { 1 }").await;
    let e = cb.settle_conflicts(["feature", "main"], &mine, &says, "human:ada").await.unwrap_err();
    assert_eq!((e.code.as_str(), e.message().as_str()), ("stale", "'feature' has other changes by now"));
    let c = asked(&mut cb).await.remove(0);
    settled(&mut cb, vec![vec![Say::Side(0)]]).await;
    assert_eq!(view(&mut cb, "main", "limit").await, "fn limit(): Int {\n  40\n}");
    assert_eq!(refused(&mut cb, &[answer(&c, vec![Say::Side(0)])]).await.message(), "nothing is in conflict between 'feature' and 'main'");
}

#[tokio::test]
async fn one_side_took_it_away() {
    // Whoever did it first.
    for first in ["main", "feature"] {
        for deletes in ["main", "feature"] {
            for keeps in [true, false] {
                let mut cb = two(&format!("{SHOP}fn left(): Int {{ 1 }}"), "fn a(): Int { 1 }", "fn b(): Int { 2 }").await;
                for who in [first, if first == "main" { "feature" } else { "main" }] {
                    if who == deletes {
                        edit(&mut cb, who, "fn total(n: Int): Int { n + 1 }").await;
                        let gone =
                            EditRequest { deletes: vec!["price".into()], author: format!("human:{who}"), intent: "No price".into(), ..Default::default() };
                        cb.edit(who, &gone).await.unwrap();
                    } else {
                        edit(&mut cb, who, &price("price", 7, 3)).await;
                    }
                }
                let asks = asked(&mut cb).await;
                let [c] = &asks[..] else { panic!("{asks:#?}") };
                let (gone, stays) = if deletes == "main" { (0, 1) } else { (1, 0) };
                assert_eq!(sides(c), if deletes == "main" { ["main, gone", "feature"] } else { ["main", "feature, gone"] });
                let was = SHOP[..SHOP.find("fn total").unwrap()].lines().map(|l| format!("- {l}\n")).collect::<String>();
                let is = price("price", 7, 3).lines().map(|l| format!("{stays} {l}\n")).collect::<String>();
                assert_eq!(shown(c), was + &is);
                assert_eq!(cb.get_changes(&c.sides[gone].changes).await.unwrap()[0].intent, "No price");
                settled(&mut cb, vec![vec![Say::Side(if keeps { stays } else { gone })]]).await;
                let ns = names(&mut cb, "main").await;
                assert_eq!(ns.contains_key("price"), keeps, "{first} {deletes}");
                if keeps {
                    assert_eq!(view(&mut cb, "main", "price").await, price("price", 7, 3));
                }
            }
        }
    }
}

/// Code goes by the impl again that somebody kept, on the branch that had taken it away as well.
#[tokio::test]
async fn code_goes_by_an_impl_that_comes_back() {
    let shows = |is: &str| format!("impl Show<Key> {{\n  fn show(k: Key): Text {{\n    \"{is}\"\n  }}\n}}\n");
    let base = format!("type Key = {{ name: Text, pin: Int }}\n{}fn line(k: Key): Text {{ Show.show(k) }}", shows("a key"));
    for deletes in ["main", "feature"] {
        let mut cb = two(&base, "fn a(): Int { 1 }", "fn b(): Int { 2 }").await;
        let changes = if deletes == "main" { "feature" } else { "main" };
        edit(&mut cb, changes, &shows("the key")).await;
        let line = names(&mut cb, changes).await["line"].clone();
        let gone = EditRequest { deletes: vec!["Show.Key".into()], author: format!("human:{deletes}"), intent: "No impl".into(), ..Default::default() };
        cb.edit(deletes, &gone).await.unwrap();
        assert_ne!(names(&mut cb, deletes).await["line"], line, "it goes by what the type is made of");
        settled(&mut cb, vec![vec![Say::Side(usize::from(changes == "feature"))]]).await;
        assert_eq!(names(&mut cb, "main").await["line"], line, "{deletes}");
    }
}

#[tokio::test]
async fn what_is_still_used_stays() {
    // main doesn't need `price` any more, and the branch has more that does.
    let mut cb = two(SHOP, &(price("price", 7, 3) + "\nfn twice(n: Int): Int { price(n) * 2 }"), "fn total(n: Int): Int { n + 1 }").await;
    cb.edit("main", &EditRequest { deletes: vec!["price".into()], author: "human:main".into(), intent: "No price".into(), ..Default::default() })
        .await
        .unwrap();
    let c = asked(&mut cb).await.remove(0);
    let e = refused(&mut cb, &[answer(&c, vec![Say::Side(0)])]).await;
    assert_eq!(e.message(), "`price`: it can't go, because `twice` still uses it");
    let r = settled(&mut cb, vec![vec![Say::Side(1)]]).await;
    assert!(r.todos.is_empty(), "{:?}", r.todos);
}

#[tokio::test]
async fn both_gave_something_new_one_name() {
    let mut cb = two(APP, "fn greet(n: Text): Text {\n  \"Hi \" ++ n\n}", "fn greet(name: Text): Text {\n  \"Hello \" ++ name\n}").await;
    let asks = asked(&mut cb).await;
    let is = "0 fn greet(name: Text): Text {\n0   \"Hello \" ++ name\n0 }\n1 fn greet(n: Text): Text {\n1   \"Hi \" ++ n\n1 }\n";
    assert_eq!(asks.iter().map(shown).collect::<Vec<_>>(), [is]);
    let greet = "fn greet(name: Text): Text { \"Hey \" ++ name }";
    for (is, says) in [
        ("fn hello(): Int { 1 }".into(), "`greet`: this has to define `greet` and nothing else"),
        (format!("\n/// Greets.\n{greet}"), "`greet`, line 2: only code can be written here: docs, `pub` and `use` lines stay as they are"),
        (format!("pub {greet}"), "`greet`: only code can be written here: docs, `pub` and `use` lines stay as they are"),
        (format!("use std.List\n{greet}"), "`greet`: only code can be written here: docs, `pub` and `use` lines stay as they are"),
    ] {
        assert_eq!(refused(&mut cb, &[answer(&asks[0], vec![text(&is)])]).await.message(), says);
    }
    settled(&mut cb, vec![vec![text(&format!("{greet}\n\n"))]]).await;
    assert_eq!(view(&mut cb, "main", "greet").await, "fn greet(name: Text): Text {\n  \"Hey \" ++ name\n}");
}

#[tokio::test]
async fn it_has_the_new_name_that_one_side_gave_it() {
    for renames in ["main", "feature"] {
        let mut cb = two(SHOP, &price("price", 7, 3), &price("price", 5, 9)).await;
        let other = if renames == "main" { "feature" } else { "main" };
        rename(&mut cb, renames, "price", "cost").await;
        edit(&mut cb, renames, &price("cost", 6, 3)).await;
        edit(&mut cb, other, &price("price", 8, 3)).await;
        let asks = asked(&mut cb).await;
        let [c] = &asks[..] else { panic!("{asks:#?}") };
        assert_eq!((c.name.as_str(), &c.was[..], c.open()), ("cost", &["price".to_string()][..], 1), "{asks:#?}");
        let (main, feature) = if renames == "main" { (6, 8) } else { (8, 6) };
        assert!(shown(c).contains(&format!("-   let each = 5;\n0   let each = {main};\n1   let each = {feature};\n")), "{}", shown(c));
        let r = settled(&mut cb, vec![vec![Say::Side(1)]]).await;
        assert!(r.todos.is_empty(), "{:?}", r.todos);
        let ns = names(&mut cb, "main").await;
        assert!(ns.contains_key("cost") && !ns.contains_key("price"), "{ns:?}");
        assert!(view(&mut cb, "main", "cost").await.contains(&format!("let each = {feature};")));
        assert!(view(&mut cb, "main", "total").await.contains("cost(n) + 1"));
    }
}

#[tokio::test]
async fn who_writes_it_by_its_new_name_takes_the_older_one_away() {
    for (renames, is_first) in [("main", true), ("main", false), ("feature", true), ("feature", false)] {
        let mut cb = two(SHOP, &price("price", 7, 3), &price("price", 5, 9)).await;
        let other = if renames == "main" { "feature" } else { "main" };
        if !is_first {
            edit(&mut cb, other, &price("price", 8, 3)).await;
        }
        rename(&mut cb, renames, "price", "cost").await;
        edit(&mut cb, renames, &price("cost", 6, 3)).await;
        if is_first {
            edit(&mut cb, other, &price("price", 8, 3)).await;
        }
        cb.merge("feature", "main", "human:morgan").await.unwrap();
        assert_eq!(held(&mut cb, "main").await, ["price"]);
        let settles = vec![("cost".to_string(), vec!["price".to_string()])];
        let edit = EditRequest { source: Some(price("cost", 14, 3)), settles, author: "human:morgan".into(), ..Default::default() };
        let r = cb.edit("main", &edit).await.unwrap();
        assert!(r.todos.is_empty() && held(&mut cb, "main").await.is_empty(), "{:?}", r.todos);
        assert!(!names(&mut cb, "main").await.contains_key("price"));
        // What nobody wrote again uses it by its new name.
        assert!(view(&mut cb, "main", "total").await.contains("cost(n) + 1"), "{renames} renames it, first: {is_first}");
        assert_eq!(intents(&mut cb, "main", 1).await, [("human:morgan".to_string(), "Resolve the conflict in cost".to_string())]);
        cb.merge("main", "feature", "human:morgan").await.unwrap();
        assert_eq!(names(&mut cb, "feature").await, names(&mut cb, "main").await, "{renames} renames it, first: {is_first}");
    }
}

/// The same of a type, with a type, a table and a function that use it.
#[tokio::test]
async fn what_uses_a_type_uses_it_by_its_new_name() {
    let part = |name: &str, n: &str| format!("type {name} = {{ x: Int, n: {n} }}");
    let users =
        "type Line = { of: List<Part> }\ntable parts: Table<Int, Part>\nfn pick(p: Part): Int { p.x }\nfn all(l: Line): List<Int> { List.map(l.of, pick) }\n";
    for (renames, is_first) in [("main", true), ("main", false), ("feature", true), ("feature", false)] {
        let mut cb = two(&format!("{}\n{users}", part("Part", "Int")), "fn one(): Int { 1 }", "fn two(): Int { 2 }").await;
        let other = if renames == "main" { "feature" } else { "main" };
        if !is_first {
            edit(&mut cb, other, &part("Part", "Text")).await;
        }
        rename(&mut cb, renames, "Part", "Item").await;
        edit(&mut cb, renames, &part("Item", "Bool")).await;
        if is_first {
            edit(&mut cb, other, &part("Part", "Text")).await;
        }
        cb.merge("feature", "main", "human:morgan").await.unwrap();
        assert_eq!(held(&mut cb, "main").await, ["Part"]);
        let settles = vec![("Item".to_string(), vec!["Part".to_string()])];
        let edit = EditRequest { source: Some(part("Item", "List<Int>")), settles, author: "human:morgan".into(), ..Default::default() };
        let r = cb.edit("main", &edit).await.unwrap();
        let case = format!("{renames} renames it, first: {is_first}");
        assert!(r.todos.is_empty() && held(&mut cb, "main").await.is_empty(), "{case}: {:?}", r.todos);
        for (name, says) in [("Line", "List<Item>"), ("parts", "Table<Int, Item>"), ("pick", "p: Item"), ("all", "List.map(l.of, pick)")] {
            let code = view(&mut cb, "main", name).await;
            assert!(code.contains(says), "{case}: {code}");
        }
        cb.merge("main", "feature", "human:morgan").await.unwrap();
        assert_eq!(names(&mut cb, "feature").await, names(&mut cb, "main").await, "{case}");
        let heads = heads(&mut cb, "main").await;
        assert_eq!(cb.materialize(&heads).await.unwrap(), names(&mut cb, "main").await, "{case}: from nothing");
    }
}

#[tokio::test]
async fn what_goes_together_but_does_not_check_is_asked_whole() {
    // One side takes a value out that the other starts to use.
    let base = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2\n}\n";
    let one = "fn f(a: Int): Int {\n  let x = a + 1;\n  x * 2\n}\n";
    let other = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2 + y\n}\n";
    let mut cb = two(base, one, other).await;
    let asks = asked(&mut cb).await;
    let marked = |mark: &str, code: &str| code.lines().map(|l| format!("{mark} {l}\n")).collect::<String>();
    assert_eq!(asks.iter().map(shown).collect::<Vec<_>>(), [marked("-", base) + &marked("0", other) + &marked("1", one)]);
    let together = asks[0].together.as_ref().unwrap();
    assert_eq!(together.text, "fn f(a: Int): Int {\n  let x = a + 1;\n  x * 2 + y\n}");
    let wrong = together.wrong.as_ref().unwrap();
    assert!(wrong.line == Some(3) && wrong.message.contains('y') && wrong.quote.as_deref() == Some("x * 2 + y"), "{wrong:?}");
    let e = refused(&mut cb, &[answer(&asks[0], vec![Say::Together])]).await;
    assert!(e.message().starts_with("`f`, line 3: "), "{e}");
    settled(&mut cb, vec![vec![text("fn f(a: Int): Int {\n  let x = a + 1;\n  x * 2 + a + 2\n}")]]).await;
}

#[tokio::test]
async fn what_waits_for_another_answer_can_be_kept_together() {
    // Both change `price`, in one spot, and main gives it a parameter there. In `total` they
    // change different lines, and that only checks with main's `price`.
    let base = "fn price(n: Int): Int { n * 5 }\nfn total(n: Int): Int {\n  let p = price(n);\n  let shipping = 3;\n  p + shipping\n}\n";
    let feature = "fn price(n: Int): Int { n * 6 }\nfn total(n: Int): Int {\n  let p = price(n);\n  let shipping = 4;\n  p + shipping\n}\n";
    let main = "fn price(n: Int, each: Int): Int { n * each }\nfn total(n: Int): Int {\n  let p = price(n, 7);\n  let shipping = 3;\n  p + shipping\n}\n";
    let mut cb = two(base, feature, main).await;
    let asks = asked(&mut cb).await;
    assert_eq!(asks.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["price", "total"], "{asks:#?}");
    assert_eq!(asks[1].together.as_ref().unwrap().text, "fn total(n: Int): Int {\n  let p = price(n, 7);\n  let shipping = 4;\n  p + shipping\n}");
    let says = asks[0].parts.iter().filter(|p| matches!(p, Part::Either { .. })).map(|_| Say::Side(0)).collect();
    settled(&mut cb, vec![says, vec![Say::Together]]).await;
    assert_eq!(view(&mut cb, "main", "total").await, asks[1].together.as_ref().unwrap().text);
}

#[tokio::test]
async fn a_branch_that_holds_a_conflict_brings_it_along() {
    // The conflict is between `feature` and another branch, and main has a third version.
    let mut cb = limits().await;
    cb.fork("feature", "other").await.unwrap();
    edit(&mut cb, "other", "fn limit(): Int { 50 }").await;
    edit(&mut cb, "feature", "fn limit(): Int { 60 }").await;
    cb.merge("other", "feature", "human:feature").await.unwrap();
    assert_eq!(held(&mut cb, "feature").await, ["limit"]);
    let asks = asked(&mut cb).await;
    let [c] = &asks[..] else { panic!("{asks:#?}") };
    assert_eq!((sides(c), c.open()), (vec!["main", "feature", "feature"], 1), "{c:#?}");
    let ways = |n: usize, v: i32| format!("{n} fn limit(): Int {{\n{n}   {v}\n{n} }}\n");
    assert_eq!(shown(c), "- fn limit(): Int {\n-   10\n- }\n".to_string() + &ways(0, 30) + &ways(1, 50) + &ways(2, 60));
    settled(&mut cb, vec![vec![Say::Side(1)]]).await;
    assert_eq!(view(&mut cb, "main", "limit").await, "fn limit(): Int {\n  50\n}");
}

#[tokio::test]
async fn a_branch_that_has_all_of_main_already() {
    // Somebody merged main, and left what was in conflict.
    let mut cb = limits().await;
    cb.merge("main", "feature", "human:feature").await.unwrap();
    assert_eq!(held(&mut cb, "feature").await, ["limit"]);
    let r = settled(&mut cb, vec![vec![Say::Side(1)]]).await;
    assert_eq!(r.both, []);
    let log = cb.log("feature", 1).await.unwrap();
    assert_eq!(log[0].patch.intent, "Resolve the conflict in limit");
    assert_eq!(view(&mut cb, "main", "limit").await, "fn limit(): Int {\n  20\n}");
}

#[tokio::test]
async fn who_no_longer_fits_what_was_decided_is_told() {
    let base = "fn price(n: Int): Int { n * 5 }\n";
    let feature = "fn price(n: Int): Int { n * 6 }\nfn total(n: Int): Int { price(n) + 1 }\n";
    let mut cb = two(base, feature, "fn price(n: Int): Text { Int.toText(n * 5) }\n").await;
    let says = asked(&mut cb).await[0].parts.iter().filter(|p| matches!(p, Part::Either { .. })).map(|_| Say::Side(0)).collect();
    let r = settled(&mut cb, vec![says]).await;
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["total"]);
}

/// What docs a branch has of these, as its code is written with them.
async fn docs(cb: &mut Codebase, branch: &str, names_: &[&str]) -> Vec<String> {
    let ns = names(cb, branch).await;
    let map = cb.doc_map(branch).await.unwrap();
    let mut out = vec![];
    for n in names_ {
        out.push(cb.view_with_docs(&ns, &map, n).await.unwrap().lines().next().unwrap().to_string());
    }
    out
}

#[tokio::test]
async fn docs_come_along_and_the_branch_keeps_its_own() {
    let code = |a: &str, b: &str, limit: i32| format!("/// {a}\nfn a(): Int {{ 1 }}\n/// {b}\nfn b(): Int {{ 2 }}\nfn limit(): Int {{ {limit} }}\n");
    let mut cb = two(&code("One.", "Two.", 10), &code("First.", "Two.", 20), &code("The first.", "The second.", 30)).await;
    let r = settled(&mut cb, vec![vec![Say::Side(0)]]).await;
    assert_eq!(r.docs, ["b"]);
    for branch in ["feature", "main"] {
        assert_eq!(docs(&mut cb, branch, &["a", "b"]).await, ["/// First.", "/// The second."], "{branch}");
    }
}

#[tokio::test]
async fn attributes_of_a_type_are_a_question_of_their_own() {
    let form = "type form.Label = { text: Text }\nimpl FieldAttribute<form.Label> {}\nfn form.label(text: Text): form.Label { form.Label { text: text } }\n";
    let types = |label: &str, more: &str| format!("type Book = {{\n  #[form.label(\"{label}\")] title: Text{more}\n}}\n");
    let mut cb = two(&(form.to_string() + &types("Title", "")), &types("Name", ",\n  year: Int"), &types("What", "")).await;
    let asks = asked(&mut cb).await;
    let [c] = &asks[..] else { panic!("{asks:#?}") };
    assert_eq!((c.name.as_str(), c.open()), ("Attributes.Book", 1));
    settled(&mut cb, vec![vec![Say::Side(1)]]).await;
    let ns = names(&mut cb, "main").await;
    let naming = cb.naming(&ns);
    assert_eq!(cb.written(&naming, "Book", &ns["Book"], &[]).unwrap() + "\n", types("Name", ",\n  year: Int"));
}

/// Whatever two people do to the same few functions, somebody can say what each is to be, and then
/// the branch is that and can be merged.
#[tokio::test]
async fn every_conflict_can_be_settled() {
    let (mut asked_about, mut alone, mut gone, mut new_names) = (0, 0, 0, 0);
    for seed in 1..=40 {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d ^ (seed * 6151));
        let mut cb = fresh().await;
        let f = |i: usize| format!("fn f{i}(x: Int): Int {{\n  let a = x;\n  let b = x;\n  let c = x;\n  a + b + c\n}}\n");
        edit(&mut cb, "main", &(0..4).map(f).collect::<String>()).await;
        cb.fork("main", "feature").await.unwrap();
        let mut did = vec![];
        for step in 1..=10 {
            let who = ["main", "feature"][rng.below(2)];
            let ns = names(&mut cb, who).await;
            let there: Vec<String> = ns.keys().filter(|n| n.starts_with('f')).cloned().collect();
            if there.is_empty() {
                continue;
            }
            let name = there[rng.below(there.len())].clone();
            let mut req = EditRequest { author: format!("human:{who}"), ..Default::default() };
            match rng.below(8) {
                0 => req.deletes = vec![name.clone()],
                1 => req.renames = vec![(name.clone(), format!("{name}v{step}"))],
                2 => req.source = Some(format!("fn n{}(): Int {{ {step} }}", rng.below(2))),
                _ => {
                    let line = ["a", "b", "c"][rng.below(3)];
                    let code = view(&mut cb, who, &name).await;
                    let lines = code.lines().map(|l| if l.starts_with(&format!("  let {line} = ")) { format!("  let {line} = x + {step};") } else { l.into() });
                    req.source = Some(lines.collect::<Vec<_>>().join("\n"));
                }
            }
            req.intent = format!("{who}: {:?} {:?} {:?}", req.source, req.renames, req.deletes);
            did.push(req.intent.clone());
            cb.edit(who, &req).await.unwrap_or_else(|e| panic!("{did:#?}\n{e}"));
        }
        let mine = heads(&mut cb, "feature").await;
        if cb.incoming("main", &mine).await.unwrap().is_empty() {
            continue;
        }
        let asks = asked(&mut cb).await;
        assert!(asks.iter().all(|c| c.open() > 0 && c.sides.len() == 2), "{did:#?}\n{asks:#?}");
        asked_about += asks.len();
        gone += asks.iter().filter(|c| c.sides.iter().any(|s| s.gone)).count();
        new_names += asks.iter().filter(|c| !c.was.is_empty()).count();
        alone += asks.iter().filter(|c| c.parts.len() == 1).count();
        let mut says: Vec<Vec<Say>> = vec![];
        let mut is: Vec<(String, String)> = vec![];
        for c in &asks {
            let side = rng.below(2);
            let ways = c.parts.iter().filter(|p| matches!(p, Part::Either { .. })).map(|_| Say::Side(side));
            says.push(ways.collect());
            is.push((c.name.clone(), c.parts.iter().map(|p| p.taken(side)).collect::<String>().trim_end().to_string()));
        }
        if asks.is_empty() {
            continue;
        }
        settled(&mut cb, says).await;
        let ns: NsMap = names(&mut cb, "main").await;
        for (name, code) in is {
            if code.is_empty() {
                assert!(!ns.contains_key(&name), "{did:#?}\n{name}");
            } else {
                assert_eq!(view(&mut cb, "main", &name).await, code, "{did:#?}");
            }
        }
    }
    eprintln!("{asked_about} asked about, {alone} whole, {gone} gone, {new_names} with a new name");
    assert!(asked_about > 20 && alone > 5 && gone > 5 && new_names > 2, "{asked_about} {alone} {gone} {new_names}");
}

// ---------- what a branch has two versions of itself ----------

/// What there is to decide on `main` once it has the changes of `feature`, as files say it that
/// have these definitions below these `use` lines. Nothing is written for that.
async fn within(cb: &mut Codebase, uses: &[(&str, &str)]) -> Vec<Conflict> {
    cb.merge("feature", "main", "human:morgan").await.unwrap();
    let (ptr, _) = cb.get_branch("main").await.unwrap().unwrap();
    let imports = uses.iter().map(|(name, lines)| (name.to_string(), shadow_lang::parse_file(lines).unwrap().imports)).collect();
    let before = cb.store.list("").await.unwrap();
    let found = cb.conflicts_within(&ptr, &imports).await.unwrap();
    cb.flush().await.unwrap();
    assert_eq!(cb.store.list("").await.unwrap(), before);
    let mut held = held(cb, "main").await;
    held.retain(|n| !found.iter().any(|c| c.name == *n || c.was.contains(n)));
    assert_eq!(held, Vec::<String>::new(), "all of them are told: {found:#?}");
    found
}

/// Who made each side of it, with its text.
async fn whose(cb: &mut Codebase, c: &Conflict) -> Vec<(String, String)> {
    let mut out = vec![];
    for s in &c.sides {
        let by = cb.get_changes(&s.changes).await.unwrap().remove(0);
        out.push((by.intent, s.text.clone().unwrap()));
    }
    out.sort();
    out
}

fn by(sides: &[(&str, &str)]) -> Vec<(String, String)> {
    sides.iter().map(|(who, text)| (who.to_string(), text.trim_end().to_string())).collect()
}

#[tokio::test]
async fn a_branch_tells_what_it_has_two_versions_of() {
    let limit = |n: i32| format!("fn limit(): Int {{\n  {n}\n}}");
    let mut cb = limits().await;
    let found = within(&mut cb, &[]).await;
    let [c] = &found[..] else { panic!("{found:#?}") };
    assert_eq!((c.name.as_str(), &c.was[..], c.library, &c.together), ("limit", &[][..], false, &None));
    assert_eq!(c.before, Some(limit(10)));
    assert_eq!(whose(&mut cb, c).await, by(&[("by feature", &limit(20)), ("by main", &limit(30))]));
    // Once somebody says what it is, it isn't told any more.
    edit(&mut cb, "main", &limit(40)).await;
    assert_eq!(within(&mut cb, &[]).await, []);
}

#[tokio::test]
async fn its_versions_read_as_the_file_does_that_has_it() {
    let app = |by: i32| {
        format!("type shop.Item = {{ price: Int }}\nfn shop.tax(n: Int): Int {{ n * 2 }}\nfn cost(i: shop.Item): Int {{ shop.tax(i.price) + {by} }}\n")
    };
    let mut cb = two(&app(1), &app(2), &app(3)).await;
    let found = within(&mut cb, &[("cost", "use shop.{Item, tax as vat}"), ("other", "use shop.{tax}")]).await;
    let [c] = &found[..] else { panic!("{found:#?}") };
    let cost = |by: i32| format!("fn cost(i: Item): Int {{\n  vat(i.price) + {by}\n}}");
    assert_eq!(c.before, Some(cost(1)));
    assert_eq!(whose(&mut cb, c).await, by(&[("by feature", &cost(2)), ("by main", &cost(3))]));
}

#[tokio::test]
async fn a_new_name_and_what_took_one_away_are_told_too() {
    for renames in ["main", "feature"] {
        let mut cb = two(SHOP, &price("price", 7, 3), &price("price", 5, 9)).await;
        let other = if renames == "main" { "feature" } else { "main" };
        rename(&mut cb, renames, "price", "cost").await;
        edit(&mut cb, renames, &price("cost", 6, 3)).await;
        edit(&mut cb, other, &price("price", 8, 3)).await;
        let found = within(&mut cb, &[]).await;
        let [c] = &found[..] else { panic!("{found:#?}") };
        assert_eq!((c.name.as_str(), &c.was[..]), ("cost", &["price".to_string()][..]));
        let text = |who: &str| price("cost", if who == renames { 6 } else { 8 }, 3);
        assert_eq!(whose(&mut cb, c).await, by(&[("by feature", &text("feature")), ("by main", &text("main"))]));
    }

    let mut cb = two(SHOP, &price("price", 7, 3), "fn total(n: Int): Int { n + 1 }").await;
    cb.edit("main", &EditRequest { deletes: vec!["price".into()], author: "human:main".into(), intent: "No price".into(), ..Default::default() })
        .await
        .unwrap();
    let c = within(&mut cb, &[]).await.remove(0);
    assert_eq!(whose(&mut cb, &c).await, by(&[("No price", ""), ("by feature", &price("price", 7, 3))]));
    assert_eq!(c.sides.iter().filter(|s| s.gone).count(), 1);
}

#[tokio::test]
async fn it_may_have_more_than_two() {
    let limit = |n: i32| format!("fn limit(): Int {{\n  {n}\n}}");
    let mut cb = fresh().await;
    edit(&mut cb, "main", &limit(10)).await;
    for branch in ["feature", "third"] {
        cb.fork("main", branch).await.unwrap();
    }
    for (branch, n) in [("main", 20), ("feature", 30), ("third", 40)] {
        edit(&mut cb, branch, &limit(n)).await;
    }
    cb.merge("third", "main", "human:morgan").await.unwrap();
    let found = within(&mut cb, &[]).await;
    let [c] = &found[..] else { panic!("{found:#?}") };
    assert_eq!(c.before, Some(limit(10)));
    assert_eq!(whose(&mut cb, c).await, by(&[("by feature", &limit(30)), ("by main", &limit(20)), ("by third", &limit(40))]));
}

/// What goes together and only waits for something else is told with what it is then.
#[tokio::test]
async fn what_goes_together_there_is_told_as_that() {
    let base = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2\n}\n";
    let one = "fn f(a: Int): Int {\n  let x = a + 1;\n  x * 2\n}\n";
    let other = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2 + y\n}\n";
    let mut cb = two(base, one, other).await;
    let c = within(&mut cb, &[]).await.remove(0);
    let together = "fn f(a: Int): Int {\n  let x = a + 1;\n  x * 2 + y\n}";
    assert_eq!(c.together.map(|t| t.text), Some(together.to_string()));
}
