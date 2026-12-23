//! The live script (`shadow-runtime/data/live.js`) is made from Shadowlang: `shadow-runtime/live/live.shd`, translated to
//! JavaScript by `to_js.shd`. After a change to a file in that folder, write it again with
//!
//! LIVE_SCRIPT=write cargo test -p shadow-libs --test it live_script

use crate::common::{Loaded, load};
use serde_json::{Value as Json, json};
use shadow_runtime::{Value, show_value};
use std::path::PathBuf;

#[path = "live/random.rs"]
mod random;

fn runtime(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shadow-runtime").join(file)
}

fn read(file: &str) -> String {
    std::fs::read_to_string(runtime(file)).unwrap().replace("\r\n", "\n")
}

/// Every function of `code`, as the JSON the translator reads. Functions that call each other have a hash together.
async fn cores(code: &mut Loaded) -> Vec<Json> {
    let all = code.cb.storage_closure(code.ns.values().cloned()).await.unwrap();
    let hashes = all.iter().flat_map(|h| std::iter::once(h.to_string()).chain((0..40).map(move |i| format!("{h}.{i}"))));
    let defs = hashes.filter_map(|hash| {
        let core = serde_json::to_string(&*code.cb.try_def(&hash)?).unwrap();
        Some(json!({ "hash": hash, "core": core }))
    });
    defs.collect()
}

/// The script that starts with `start` and goes on with `next`. `page` answers the operations of `effect`.
async fn script(code: &mut Loaded, start: &str, next: &str, effect: &str, page: &str) -> String {
    made(code, start, next, effect, page).await.unwrap_or_else(|why| panic!("{why}"))
}

async fn made(code: &mut Loaded, start: &str, next: &str, effect: &str, page: &str) -> Result<String, String> {
    let translator = load(&[&read("live/to_js.shd")]).await;
    let program = json!({
        "defs": cores(code).await,
        "start": code.ns[start],
        "next": code.ns[next],
        "effect": effect,
        "builtins": read("live/builtins.js"),
        "page": page,
    });
    let made = translator.runtime(20_000_000_000).call(&translator.ns["toJs"], vec![Value::json(program)]).map_err(|e| e.text.clone()).unwrap();
    match &made {
        Value::Ctor(c) => match (&*c.c, &c.a[0]) {
            ("Ok", Value::Text(js)) => Ok(js.to_string()),
            ("Err", Value::Text(why)) => Err(why.to_string()),
            _ => panic!("{}", show_value(&made)),
        },
        _ => panic!("{}", show_value(&made)),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_live_script_is_what_its_source_makes() {
    let mut code = load(&[&read("live/page.shd"), &read("live/live.shd")]).await;
    let effect = code.ns["Page"].clone();
    let made = script(&mut code, "live.start", "live.next", &effect, &read("live/page.js")).await;
    if std::env::var("LIVE_SCRIPT").is_ok_and(|v| v == "write") {
        std::fs::write(runtime("data/live.js"), &made).unwrap();
    }
    assert!(made == read("data/live.js"), "data/live.js is not what live/ makes: LIVE_SCRIPT=write cargo test -p shadow-libs --test it live_script");
}

/// Runs a script in Node: what it prints, or None where Node is not installed.
fn node(js: &str) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("it.js"), js).unwrap();
    let Ok(out) = std::process::Command::new("node").arg(dir.path().join("it.js")).output() else {
        eprintln!("Node is not installed: skipping");
        return None;
    };
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    Some(String::from_utf8(out.stdout).unwrap())
}

/// `<of>.run` of 0 up to `<of>.count()`, in both. A case may also fail.
async fn compare(source: &str, of: &str) {
    let mut code = load(&[source]).await;
    let page = "const begin = (count, run) => { for (let i = 0; i < count(); i++) { let said; try { said = JSON.stringify(run(i)); } catch { said = \"failed\"; } console.log(said); } };";
    let js = script(&mut code, &format!("{of}.count"), &format!("{of}.run"), "", page).await;
    if let Some(said) = node(&js) {
        same(&code, &format!("{of}.run"), &format!("{of}.count"), &said, source);
    }
}

/// Whether each line that JavaScript said is what the interpreter says.
fn same(code: &Loaded, run: &str, count: &str, said: &str, source: &str) {
    let mut off = vec![];
    for (i, js) in said.lines().enumerate() {
        let here = match code.call(run, vec![Value::Int(i as i64)]) {
            Ok(Value::Text(t)) => serde_json::to_string(&*t).unwrap(),
            Ok(other) => panic!("{}", show_value(&other)),
            // How long a list or a text may get is a limit of servers.
            Err(e) if e.contains(" grew past ") => continue,
            Err(_) => "failed".into(),
        };
        // Both are JSON, but not all writers escape the same characters.
        let same = |a: &str, b: &str| a == b || matches!((serde_json::from_str::<Json>(a), serde_json::from_str::<Json>(b)), (Ok(x), Ok(y)) if x == y);
        if !same(js, &here) {
            off.push(format!("case {i}\n  JavaScript:  {js}\n  interpreter: {here}"));
        }
    }
    let shown = if source.len() < 20_000 { source } else { "" };
    let Value::Int(all) = code.call(count, vec![]).unwrap() else { panic!() };
    assert_eq!(said.lines().count() as i64, all);
    assert!(off.is_empty(), "{} of {all} cases differ:\n{}\n{shown}", off.len(), off[..off.len().min(5)].join("\n"));
}

/// `live/edges.shd`: thousands of small cases.
#[tokio::test(flavor = "multi_thread")]
async fn javascript_answers_what_the_interpreter_does() {
    compare(include_str!("live/edges.shd"), "edges").await;
}

/// Each with few built-ins, so that one that needs more than it says shows.
#[tokio::test(flavor = "multi_thread")]
async fn small_programs_answer_the_same() {
    let types = "type R = { a: Int, b: Text }\ntype V = One | Two(Int)\nfn yes(b: Bool): Text { if b { \"yes\" } else { \"no\" } }\n";
    let programs = [
        // Comparing records, what a type makes, and texts, each alone.
        "fn t.run(i: Int): Text { yes(R { a: i, b: \"x\" } == R { a: 1, b: \"x\" }) }",
        "fn t.run(i: Int): Text { yes([Two(i)] == [Two(1)]) ++ yes(Two(i) == One) }",
        "fn t.run(i: Int): Text { yes(Int.toText(i) ++ \"\\u{ffff}\" < \"1\\u{10000}\") }",
        "fn t.run(i: Int): Text { Text.join(Text.split(\"e\\u{301}a1e\\u{301}b2\", Int.toText(i)), \"|\") }",
        // A Some of what could be taken for a None.
        "fn wrap<a>(x: a): Option<a> { Some(x) }\nfn say(o: Option<Option<Unit>>): Text { match o { Some(Some(_)) => \"two\", Some(None) => \"one\", None => \"none\" } }\nfn t.run(i: Int): Text { say(match i { 0 => None, 1 => wrap(None), 2 => wrap(wrap(())), _ => Option.map(wrap(1), fn(_n: Int) => wrap(())) }) ++ yes(wrap(None) == Some(wrap(()))) }",
        // A list that grows in place is nobody else's.
        "fn t.run(i: Int): Text { let all = List.range(0, i); let more = List.fold(all, [9], fn(out: List<Int>, x: Int) => if x == 1 { out } else { List.append(out, x) }); let twice = List.fold(all, all, fn(out: List<Int>, x: Int) => List.append(out, List.length(all) + x)); let nested = List.fold([all, all], [], fn(out: List<List<Int>>, x: List<Int>) => List.append(out, List.map([x], fn(y: List<Int>) => List.length(List.append(y, 1))))); Json.encode(Json.from([more, twice, all, List.concat([], List.fold(nested, [], fn(o: List<Int>, x: List<Int>) => List.concat(o, x)))])) }",
        // A record as a statement, before a dot, and given back.
        "fn rec(i: Int): R { R { a: i, b: \"x\" } }\nfn t.run(i: Int): Text { let _ = R { a: 1 / i, b: \"y\" }; Int.toText(R { a: i, b: \"z\" }.a + rec(i).a) }",
        "fn t.run(i: Int): Text { let f = fn(x: Int) => R { a: x, b: \"q\" }.b; f(i) }",
        // As deep as a list is long.
        "fn down(n: Int, sum: Int): Int { if n == 0 { sum } else { down(n - 1, sum + n) } }\nfn t.run(i: Int): Text { Int.toText(down(i * 50000, 0)) }",
        "fn first(xs: List<Int>, n: Int): Option<Int> { match List.get(xs, 0) { Some(x) => if n == 0 { Some(x) } else { let m = n - 1; first(xs, m) }, None => None } }\nfn t.run(i: Int): Text { Int.toText(Option.withDefault(first([i], 50000), 7)) }",
        // Each round keeps its own names.
        "fn all(n: Int, fs: List<fn(Int) -> Int>): List<Int> { if n == 0 { List.map(fs, fn(f: fn(Int) -> Int) => f(1)) } else { all(n - 1, List.append(fs, fn(x: Int) => x + n)) } }\nfn t.run(i: Int): Text { Text.join(List.map(all(i + 2, []), Int.toText), \",\") }",
    ];
    for program in programs {
        compare(&format!("{types}{program}\nfn t.count(): Int {{ 4 }}\n"), "t").await;
    }
}

/// Random programs, with nested Options, functions that call themselves last, and effects whose order shows. For a longer run:
/// `LIVE_SEED=100 LIVE_COUNT=500 cargo test -p shadow-libs --test it random_programs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn random_programs_answer_the_same() {
    let from = |name: &str, or: u64| std::env::var(name).map_or(or, |v| v.parse().unwrap());
    let (seed, count) = (from("LIVE_SEED", 1), from("LIVE_COUNT", 12));
    let page = r#"let log = [];
const Say_say = n => { log.push(n); return n; };
const begin = (count, run) => { for (let i = 0; i < count(); i++) { let said; log = []; try { said = run(i); said = JSON.stringify(log.join(" ") + ": " + said); } catch { said = "failed"; } console.log(said); } };"#;
    let next = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(seed));
    let work = (0..4)
        .map(|_| {
            let next = next.clone();
            // Debug builds need more stack for deep programs than a worker has.
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                    loop {
                        let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if at >= seed + count {
                            return;
                        }
                        let source = random::Random::new(at).program();
                        rt.block_on(async {
                            let mut code = load(&[&source]).await;
                            let effect = code.ns["Say"].clone();
                            let js = script(&mut code, "j.count", "j.run", &effect, page).await;
                            if let Some(said) = node(&js) {
                                same(&code, "t.run", "j.count", &said, &format!("LIVE_SEED={at}\n{source}"));
                            }
                        });
                    }
                })
                .unwrap()
        })
        .collect::<Vec<_>>();
    for w in work {
        if let Err(why) = w.join() {
            std::panic::resume_unwind(why);
        }
    }
}

/// The left side of an operator, and the first argument, before the second.
#[tokio::test(flavor = "multi_thread")]
async fn what_happens_keeps_its_order() {
    let source = "effect Say { fn say(n: Int): Int }\nfn two(a: Int, b: Int): Int { a - b }\nfn go(): Bool / {Say} { let _ = two(Say.say(1), Say.say(2)); let _ = Say.say(3) + Say.say(4); let _ = Say.say(5) == Say.say(6); Say.say(7) > Say.say(8) && Say.say(10) >= Say.say(9) || Say.say(11) < Say.say(12) }";
    let mut code = load(&[source]).await;
    let effect = code.ns["Say"].clone();
    let page = "const Say_say = n => { console.log(n); return n; };\nconst begin = go => go();";
    let js = script(&mut code, "go", "go", &effect, page).await;
    if let Some(said) = node(&js) {
        assert_eq!(said.split_whitespace().collect::<Vec<_>>().join(" "), "1 2 3 4 5 6 7 8 11 12");
    }
}

/// What the translator doesn't know, it names: nothing is left out without a word.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_run_in_the_browser_is_refused() {
    let cases = [
        (
            "type Card = { id: Int, note: Text }\nimpl Eq<Card> { fn eq(a: Card, b: Card): Bool { a.id == b.id } }\nfn go(n: Int): Bool { List.contains([Card { id: n, note: \"a\" }], Card { id: 1, note: \"b\" }) }",
            "comparing by",
        ),
        ("fn same<a: Eq>(x: a, y: a): Bool { x == y }\nfn go(n: Int): Bool { same(n, 1) }", "does not run in the browser"),
        ("table notes: Table<Text, Text>\nfn go(n: Int): Option<Text> / {Db<notes>} { Table.get(notes, Int.toText(n)) }", "does not run in the browser"),
        ("fn go(n: Int): Unit / {Log} { Log.info(Int.toText(n)) }", "Log.info does not run in the browser"),
        ("fn go(n: Int): Result<Int, Text> { catch(fn() => if n == 1 { Fail.fail(\"no\") } else { n }) }", "does not run in the browser"),
        (
            "fn half(n: Int): Option<Int> { if n % 2 == 0 { Some(n / 2) } else { None } }\nfn go(n: Int): Option<Int> { Some(half(n)? + 1) }",
            "try does not run in the browser",
        ),
        ("fn go(n: Int): Text { Show.show([n]) }", "does not run in the browser"),
    ];
    for (source, why) in cases {
        let mut code = load(&[source]).await;
        match made(&mut code, "go", "go", "", "const begin = 0;").await {
            Ok(js) => panic!("{source}\nbecame\n{js}"),
            Err(said) => assert!(said.contains(why), "{source}\nwas refused with: {said}"),
        }
    }
}

/// What an expression says to `Say` and how it fails stay, also where its value is read only sometimes, or never.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_happens_is_left_out() {
    let head = "effect Say { fn say(n: Int): Int }\nfn yes(b: Bool): Text { if b { \"yes\" } else { \"no\" } }\nfn id<a>(x: a): a { x }\nfn both(b: Bool, x: Bool): Bool { b && x }\nfn t.run(k: Int): Text { handle go(k) with Say(log = []) { say(n) => resume(n, List.append(log, n)), return(x) => Text.join(List.map(log, Int.toText), \" \") ++ \": \" ++ x } }\nfn count(): Int { 3 }\n";
    let programs = [
        // The right side of `&&` and `||` runs only sometimes, so a value from before can't move there.
        "fn go(k: Int): Text / {Say} { let b = k == 1; let x = Say.say(1) == 1; yes(b && x) }",
        "fn go(k: Int): Text / {Say} { let b = k == 1; let x = Say.say(1) == 1; yes(b || x) }",
        "fn go(k: Int): Text / {Say} { let b = k == 1; yes(both(b, Say.say(1) == 1)) ++ yes(b) }",
        "fn go(k: Int): Text { let b = k == 1; let x = 1 / k == 1; yes(b && x) }",
        // Nobody reads the value, but it is made.
        "fn go(k: Int): Text / {Say} { let _ = { let v = Say.say(k); v }; \"done\" }",
        "fn go(k: Int): Text / {Say} { let _ = id(Say.say(k)); \"done\" }",
        "fn go(k: Int): Text { let _ = { let v = 1 / k; v }; \"done\" }",
        "fn hush(k: Int): Unit / {Say} { let _ = Say.say(k); let _ = Say.say(k + 1); () }\nfn more(k: Int): Unit / {Say} { let u = hush(k); u }\nfn go(k: Int): Text / {Say} { let _ = more(k); let _ = more(k + 5); \"done\" }",
        // A type that holds itself with other arguments.
        "type Two<a, b> = { x: a, y: b, next: Option<Two<b, a>> }\nfn show(o: Option<Option<Int>>): Text { match o { None => \"none\", Some(None) => \"some none\", Some(Some(n)) => Int.toText(n) } }\nfn next(t: Two<Int, Option<Int>>): Option<Option<Int>> { match t.next { Some(n) => Some(n.x), None => None } }\nfn go(k: Int): Text { show(next(Two { x: 1, y: Some(2), next: Some(Two { x: if k == 0 { None } else { Some(k) }, y: 3, next: None }) })) }",
        // A record taken apart.
        "type R = { a: Int, b: Text }\nfn made(k: Int): R / {Say} { R { a: Say.say(k), b: \"x\" } }\nfn go(k: Int): Text / {Say} { let { a, b: c } = made(k); let { a: d } = made(k + 1); c ++ Int.toText(a) ++ c ++ Int.toText(d) }",
        "fn go(k: Int): Text { let n = 9007199254740990; Text.join(List.map(List.range(n, n + k + 2), Int.toText), \",\") }",
    ];
    let page = r#"let log = [];
const Say_say = n => { log.push(n); return n; };
const begin = (count, run) => { for (let i = 0; i < count(); i++) { let said; log = []; try { said = run(i); said = JSON.stringify(log.join(" ") + ": " + said); } catch { said = "failed"; } console.log(said); } };"#;
    for program in programs {
        let source = format!("{head}{program}\n");
        let mut code = load(&[&source]).await;
        let effect = code.ns["Say"].clone();
        let js = script(&mut code, "count", "go", &effect, page).await;
        if let Some(said) = node(&js) {
            same(&code, "t.run", "count", &said, &source);
        }
    }
}
