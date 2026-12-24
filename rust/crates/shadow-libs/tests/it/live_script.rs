//! The live script (`shadow-runtime/data/live.js`) is made from Shadowlang: `shadow-runtime/live/live.shd`, translated to
//! JavaScript by `to_js.shd`. After a change to a file in that folder, write it again with
//!
//! LIVE_SCRIPT=write cargo test -p shadow-libs --test it live_script

use crate::common::{Loaded, load, load_as, load_with};
use base64::Engine;
use serde_json::{Value as Json, json};
use shadow_core::asset::read_asset_body;
use shadow_runtime::handlers::{FrozenDefs, StaticHandler};
use shadow_runtime::island::cores;
use shadow_runtime::{Runtime, RuntimeOptions, Value, show_value};
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;

#[path = "live/random.rs"]
mod random;
#[path = "live/views.rs"]
mod views;

fn runtime(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shadow-runtime").join(file)
}

fn read(file: &str) -> String {
    std::fs::read_to_string(runtime(file)).unwrap().replace("\r\n", "\n")
}

/// What the translator is given. `entries` are the functions that `begin` gets.
struct Program<'a> {
    entries: Vec<&'a str>,
    effect: &'a str,
    page: &'a str,
}

/// The script that starts with `start` and goes on with `next`. `page` answers the operations of `effect`.
async fn script(code: &mut Loaded, start: &str, next: &str, effect: &str, page: &str) -> String {
    made(code, start, next, effect, page).await.unwrap_or_else(|why| panic!("{why}"))
}

async fn made(code: &mut Loaded, start: &str, next: &str, effect: &str, page: &str) -> Result<String, String> {
    translated(code, Program { entries: vec![start, next], effect, page }).await
}

async fn translator() -> Loaded {
    load(&[&read("live/rules.shd"), &read("live/to_js.shd")]).await
}

impl Program<'_> {
    /// With all the code that it reaches.
    fn json(&self, code: &Loaded) -> Result<Json, String> {
        let entries: Vec<_> = self.entries.iter().map(|n| code.ns[*n].clone()).collect();
        Ok(json!({
            "defs": cores(&*FrozenDefs::of(&code.cb), &entries).map_err(|e| e.text.clone())?,
            "entries": entries,
            "given": [],
            "assets": [],
            "effect": self.effect,
            "builtins": read("live/builtins.js"),
            "page": self.page,
        }))
    }
}

async fn translated(code: &mut Loaded, p: Program<'_>) -> Result<String, String> {
    let translator = translator().await;
    let program = p.json(code)?;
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

/// `made`, unless it is to be written to `file` first.
fn up_to_date(file: &str, made: &str) {
    if std::env::var("LIVE_SCRIPT").is_ok_and(|v| v == "write") {
        std::fs::write(runtime(file), made).unwrap();
    }
    assert!(made == read(file), "{file} is not what live/ makes: LIVE_SCRIPT=write cargo test -p shadow-libs --test it live_script");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_live_script_is_what_its_source_makes() {
    let mut code = load(&[&read("live/page.shd"), &read("live/dom.shd"), &read("live/live.shd")]).await;
    let effect = code.ns["Page"].clone();
    let made = script(&mut code, "live.start", "live.next", &effect, &format!("{}\n{}", read("live/page.js"), read("live/begin.js"))).await;
    up_to_date("data/live.js", &made);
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

/// `live/edges.shd`: thousands of small cases, and `live/json.shd`: reading JSON.
#[tokio::test(flavor = "multi_thread")]
async fn javascript_answers_what_the_interpreter_does() {
    compare(include_str!("live/edges.shd"), "edges").await;
    compare(include_str!("live/json.shd"), "t").await;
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
        // How deep JSON may go.
        "fn t.run(i: Int): Text { let n = 125 + i; let of = fn(open: Text, close: Text) => yes(Option.isSome(Json.parse(Text.repeat(open, n) ++ \"1\" ++ Text.repeat(close, n)))); of(\"[\", \"]\") ++ of(\"{\\\"a\\\":\", \"}\") }",
        // Each round keeps its own names.
        "fn all(n: Int, fs: List<fn(Int) -> Int>): List<Int> { if n == 0 { List.map(fs, fn(f: fn(Int) -> Int) => f(1)) } else { all(n - 1, List.append(fs, fn(x: Int) => x + n)) } }\nfn t.run(i: Int): Text { Text.join(List.map(all(i + 2, []), Int.toText), \",\") }",
    ];
    for program in programs {
        compare(&format!("{types}{program}\nfn t.count(): Int {{ 4 }}\n"), "t").await;
    }
}

/// What `live/rules.shd` lets markup hold in the browser is what the server lets it hold.
#[tokio::test(flavor = "multi_thread")]
async fn markup_may_hold_the_same_in_the_browser() {
    use shadow_runtime::html;
    let source = "fn t.tag(t: Text): Bool { !Option.isSome(rules.tag(t)) }\nfn t.attr(t: Text): Bool { !Option.isSome(rules.attr(t)) }";
    let code = load(&[&read("live/rules.shd"), source]).await;
    let yes = |name: &str, x: &str| match code.call(name, vec![Value::text(x)]) {
        Ok(Value::Bool(b)) => b,
        other => panic!("{name} of {x:?}: {:?}", other.map(|v| show_value(&v))),
    };
    let mut names: Vec<String> = "script base object embed applet frame frameset iframe animate animatetransform set handler listener foreignobject template style svg math form a p h1 x-y x- -x x--y 1a a1 a-1 a_b a.b é SCRIPT Script live-island live-island-x onclick ONCLICK OnClick on o only srcdoc srcDoc live-on live-app live-src live LIVE-ON http-equiv HTTP-EQUIV :a _a a: a=b a>b a/b"
        .split(' ')
        .map(String::from)
        .chain(["", " ", "a b", "a\n", "a\0", "\u{212a}ey", "on\u{212a}", "\u{17f}rc", "ſcript", "scr\u{131}pt", "a\u{301}"].map(String::from))
        .chain(html::VOID.iter().chain(html::URL_ATTRS).flat_map(|n| [n.to_string(), n.to_uppercase()]))
        .collect();
    // Every character alone, after an `a`, and before one.
    names.extend((0..0x180u32).filter_map(char::from_u32).flat_map(|c| [c.to_string(), format!("a{c}"), format!("{c}a")]));
    for x in &names {
        // A Text is NFC.
        let Value::Text(x) = Value::text(x.as_str()) else { panic!() };
        let nothing = Value::list(vec![]);
        let Value::List(none) = &nothing else { panic!() };
        assert_eq!(yes("t.tag", &x), html::element(&x, none, none).is_ok(), "<{x:?}>");
        assert_eq!(yes("t.attr", &x), html::attr(&x, None).is_ok(), "{x:?}=");
        assert_eq!(yes("rules.void", &x), html::VOID.contains(&&*x), "{x:?} is empty");
        assert_eq!(yes("rules.links", &x), html::URL_ATTRS.contains(&&*x), "{x:?} is a link");
    }
    let (schemes, marks) = (
        [
            "javascript",
            "JavaScript",
            "java script",
            "data",
            "http",
            "HTTPS",
            "mailto",
            "tel",
            "vbscript",
            "",
            "x",
            "1x",
            "a+b.c-d",
            "ｊavascript",
            "é",
            "/a",
            "?a",
            "#a",
            ".",
        ],
        ["", " ", "\t", "\n", "\0", "\u{7f}", "\u{85}", "\u{a0}", "\u{ad}", "\u{200b}", "\u{feff}", "\u{2028}", "/", "&"],
    );
    for s in schemes {
        for m in marks {
            for url in [
                format!("{m}{s}:alert(1)"),
                format!("{s}{m}:alert(1)"),
                format!("{s}:{m}//a.b/c?d=e:f"),
                format!("{s}{m}"),
                format!("j{m}{s}:{m}x"),
                format!("{m}{m}{s}{m}:"),
            ] {
                let Value::Text(url) = Value::text(url.as_str()) else { panic!() };
                let Ok(Value::Text(link)) = code.call("rules.link", vec![Value::Text(url.clone())]) else { panic!("{url:?}") };
                assert_eq!(&*link, html::safe_url(&url), "{url:?}");
            }
        }
    }
}

/// So may `rel` and `as`: both leave out the same words, and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn a_rel_says_the_same_in_the_browser() {
    let code = load(&[&read("live/rules.shd")]).await;
    let words = ["preconnect", "DNS-Prefetch", "prerender", "prefetch", "ModulePreload", "script", "pre", "connect", "\u{212a}", "é", "preconnect\u{301}", ""];
    let spaces = [" ", "\t", "\n", "\u{c}", "\r", "\u{b}", "\u{a0}", "  ", ",", ""];
    for a in words {
        for b in words {
            for s in spaces {
                for rel in [format!("{a}{s}{b}"), format!("{s}{a}{s}{b}{s}")] {
                    let Value::Text(rel) = Value::text(rel.as_str()) else { panic!() };
                    for name in ["rel", "as"] {
                        let Ok(Value::Text(is)) = code.call("rules.words", vec![Value::text(name), Value::Text(rel.clone())]) else { panic!("{rel:?}") };
                        assert_eq!(&*is, shadow_runtime::html::safe_words(name, &rel), "{name}={rel:?}");
                    }
                }
            }
        }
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

/// Generic functions, traits, `?`, `Fail` and the rest of the language.
#[tokio::test(flavor = "multi_thread")]
async fn the_rest_of_the_language_answers_the_same() {
    compare(include_str!("live/language.shd"), "language").await;
}

/// What the translator doesn't know, it names: nothing is left out without a word.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_run_in_the_browser_is_refused() {
    let cases = [
        (
            "type Card = { id: Int, note: Text }\nimpl Eq<Card> { fn eq(a: Card, b: Card): Bool { a.id == b.id } }\ntype Deck = { top: Card }\nfn go(n: Int): Bool { Deck { top: Card { id: n, note: \"a\" } } == Deck { top: Card { id: 1, note: \"b\" } } }",
            "with an impl of its own inside",
        ),
        ("fn go(n: Int): Bool { Option.isSome(Text.toInt(Hash.of(Json.from(n)))) }", "Hash.of does not run in the browser"),
        ("table notes: Table<Text, Text>\nfn go(n: Int): Option<Text> / {Db<notes>} { Table.get(notes, Int.toText(n)) }", "does not run in the browser"),
        ("fn go(n: Int): Unit / {Log} { Log.info(Int.toText(n)) }", "Log.info does not run in the browser"),
        // JavaScript's `try` takes what `f` fails with, which is for the caller of `quiet`.
        (
            "fn quiet<a, e>(f: fn() -> a / {e}, n: Int): Result<a, Text> / {e} { catch(fn() => if n > 100 { Fail.fail(\"big\") } else { f() }) }\nfn go(n: Int): Result<Text, Text> { catch(fn() => match quiet(fn() => if n > 1 { Fail.fail(\"mine\") } else { n }, n) { Ok(x) => \"${x}\", Err(why) => why }) }",
            "catches failures around a function that it is given",
        ),
        ("fn key(): Text @Secret { \"k\" }\nfn go(n: Int): Int { let _ = key(); n }", "gives a @Secret"),
        ("type Kept = { n: Int, key: Text @Secret }\nfn go(n: Int): Int { Kept { n, key: \"k\" }.n }", "key of Kept is a @Secret"),
        ("fn go(n: Int): Html<Int> { <p live-src=\"/part\">{n}</p> }", "attribute live-src does nothing in an island"),
        ("fn go(n: Int): List<Int> { let all = Bytes.fromText(Int.toText(n)); Bytes.toList(all) }", "Bytes.fromText does not run in the browser"),
        (
            "type Upto<a> = { most: a }\nimpl<a: Decode + Order> Decode<Upto<a>> { fn decode(j: Json): Result<Upto<a>, Text> { let of: a = Decode.decode(j)?; Ok(Upto { most: Option.withDefault(List.max([of]), of) }) } }\ntype Asks = { n: Upto<Int> }\nfn go(n: Int): Result<Asks, Text> { Form.fromForm(Json.object([\"n\"], [Json.from(Int.toText(n))])) }",
            "an impl for a type with parameters, inside another type, does not run in the browser",
        ),
    ];
    for (source, why) in cases {
        let mut code = load(&[source]).await;
        match made(&mut code, "go", "go", "", "const begin = 0;").await {
            Ok(js) => panic!("{source}\nbecame\n{js}"),
            Err(said) => assert!(said.contains(why), "{source}\nwas refused with: {said}"),
        }
    }
}

/// `CHROME`, or one that is installed.
fn chrome() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CHROME") {
        return Some(path.into());
    }
    let names = ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"];
    std::env::split_paths(&std::env::var_os("PATH")?).flat_map(|dir| names.map(|n| dir.join(n))).find(|p| p.is_file())
}

/// The script of an island on a page: where it is, and what it is.
async fn script_of(code: &Loaded, page: Value) -> (String, String) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let handler = Arc::new(StaticHandler::new(store.clone(), Default::default()));
    let rt = Runtime::new(FrozenDefs::of(&code.cb), RuntimeOptions { handler, granted: None, fuel: Some(50_000_000) });
    rt.call(&code.ns["t.page"], vec![page]).unwrap_or_else(|e| panic!("{}", e.text));
    let recipe = rt.take_linked().remove(0);
    let Value::Asset(made) = rt.realize(&recipe).unwrap_or_else(|e| panic!("{}", e.text)) else { panic!() };
    let key = shadow_runtime::handlers::cache_output_key(&made.meta.sha256);
    let bytes = read_asset_body(&key, &store.get(&key).await.unwrap().unwrap().body).unwrap().1;
    (format!("/_shadow/i/{}", recipe.hex()), String::from_utf8(bytes).unwrap())
}

/// Runs a script of `tests/js` in Chrome with this case, unless there is no Chrome here.
fn in_chrome(js: &str, case: serde_json::Value) {
    let must = cfg!(target_os = "linux") && std::env::var_os("CI").is_some();
    let Some(chrome) = chrome() else {
        assert!(!must, "CI has to have Chrome for this test");
        eprintln!("Chrome is not installed: skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("case.json");
    std::fs::write(&file, case.to_string()).unwrap();
    let Ok(out) = std::process::Command::new("node").arg(runtime(js)).arg(chrome).arg(&file).output() else {
        assert!(!must, "CI has to have Node for this test");
        eprintln!("Node is not installed: skipping");
        return;
    };
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && said.trim() == "ok", "{said}");
}

/// Browsers keep a script for good, so another script has another address. What makes one is part of its address, but for the
/// Rust side: count up `MAKER` in shadow-runtime/src/island.rs when that is what changed.
#[tokio::test(flavor = "multi_thread")]
async fn another_script_has_another_address() {
    let mut now = serde_json::Map::new();
    for (name, source) in [("fields", include_str!("live/fields.shd")), ("kinds", include_str!("live/kinds.shd"))] {
        let (address, script) = script_of(&load(&[source]).await, Value::Int(1)).await;
        now.insert(name.into(), json!({ "address": address, "sha256": shadow_core::asset::sha256_hex(script.as_bytes()) }));
    }
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/it/live/scripts.json");
    let was: Json = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    for (name, is) in &now {
        let same = was[name]["address"] == is["address"] && was[name]["sha256"] != is["sha256"];
        assert!(!same, "{name} is another script at the same address: count up MAKER in shadow-runtime/src/island.rs");
    }
    let now = Json::Object(now);
    if std::env::var("LIVE_SCRIPT").is_ok_and(|v| v == "write") {
        std::fs::write(&file, format!("{}\n", serde_json::to_string_pretty(&now).unwrap())).unwrap();
    } else {
        assert!(now == was, "islands have other scripts now, at other addresses. Note them: LIVE_SCRIPT=write cargo test -p shadow-libs --test it live_script");
    }
}

/// `live/fields.shd`: typing, waiting for a pause, boxes, lists, rows that move, two islands on one page.
#[tokio::test(flavor = "multi_thread")]
async fn an_island_leaves_the_reader_what_is_theirs() {
    let code = load(&[include_str!("live/fields.shd")]).await;
    let (address, script) = script_of(&code, Value::Int(5)).await;
    let Ok(Value::Text(page)) = code.call("t.whole", vec![Value::Int(5)]) else { panic!() };
    let whole = async |source: &str| {
        let code = load(&[source]).await;
        let (address, script) = script_of(&code, Value::Int(0)).await;
        let Ok(Value::Text(page)) = code.call("t.whole", vec![Value::Int(0)]) else { panic!() };
        json!({ "code": address, "script": script, "page": &*page })
    };
    let (kinds, names) = (whole(include_str!("live/kinds.shd")).await, whole(include_str!("live/names.shd")).await);
    in_chrome(
        "tests/js/fields.cjs",
        json!({ "csp": shadow_runtime::html::csp(), "code": address, "script": script, "page": &*page, "kinds": kinds, "names": names }),
    );
}

/// `live/typing.shd`: a text field whose view takes some keys, and text that the address keeps.
#[tokio::test(flavor = "multi_thread")]
async fn an_island_answers_keys_and_keeps_the_address() {
    let code = load(&[include_str!("live/typing.shd")]).await;
    let (address, script) = script_of(&code, Value::Int(0)).await;
    let Ok(Value::Text(page)) = code.call("t.whole", vec![Value::Int(0)]) else { panic!() };
    in_chrome("tests/js/typing.cjs", json!({ "csp": shadow_runtime::html::csp(), "code": address, "script": script, "page": &*page }));
}

/// `live/engine.shd`: an engine that answers, a page in a frame, and the address.
#[tokio::test(flavor = "multi_thread")]
async fn an_island_asks_an_engine_and_shows_a_page_of_its_own() {
    let wasm = include_bytes!("live/echo.wasm");
    let code = load_with(&[include_str!("live/engine.shd")], false, vec![("echo.wasm".into(), wasm.to_vec())]).await;
    let (address, script) = script_of(&code, Value::Int(0)).await;
    let Ok(Value::Text(page)) = code.call("t.whole", vec![Value::Int(0)]) else { panic!() };
    in_chrome(
        "tests/js/engine.cjs",
        json!({
            "csp": shadow_runtime::html::csp(), "code": address, "script": script, "page": &*page,
            "engine": format!("/_shadow/a/{}.wasm", shadow_core::asset::sha256_hex(wasm)),
            "wasm": base64::engine::general_purpose::STANDARD.encode(wasm),
            "worker": shadow_runtime::html::ENGINE_JS, "workerCsp": shadow_runtime::html::ENGINE_CSP,
        }),
    );
}

/// `live/drawing.shd` draws a random page for each number. What the browser has after some of them, one after the other, is
/// what the interpreter renders for the last. For a longer run: `LIVE_SEED=1000 LIVE_COUNT=600`.
#[tokio::test(flavor = "multi_thread")]
async fn an_island_draws_what_the_interpreter_renders() {
    let from = |name: &str, or: i64| std::env::var(name).map_or(or, |v| v.parse().unwrap());
    let (seed, count) = (from("LIVE_SEED", 1), from("LIVE_COUNT", 120));
    let code = load_as(&[include_str!("live/drawing.shd")], true).await;
    let text = |name: &str, n: i64| match code.call(name, vec![Value::Int(n)]) {
        Ok(Value::Text(t)) => t.to_string(),
        other => panic!("{name} of {n}: {:?}", other.map(|v| show_value(&v))),
    };
    let (address, script) = script_of(&code, Value::Int(seed)).await;
    let states: Vec<_> = (seed..seed + count).map(|n| json!({ "n": n, "html": text("t.drawn", n) })).collect();
    let starts: Vec<_> = (0..count / 6)
        .map(|i| {
            let then: Vec<_> = (0..10).map(|k| states[((i * 6 + k * 7 + 1) % count) as usize].clone()).collect();
            json!({ "of": format!("page {i}"), "code": address, "script": script, "page": text("t.whole", seed + i), "html": text("t.drawn", seed + i), "states": then })
        })
        .collect();
    in_chrome("tests/js/island.cjs", json!({ "csp": shadow_runtime::html::csp(), "starts": starts }));
}

/// Random views of a model that lives on: only what a change touches is drawn again, and that has to be enough. For a longer
/// run: `LIVE_SEED=1000 LIVE_COUNT=200`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_island_draws_again_what_changed() {
    let from = |name: &str, or: u64| std::env::var(name).map_or(or, |v| v.parse().unwrap());
    let (seed, count) = (from("LIVE_SEED", 1), from("LIVE_COUNT", 8));
    let mut work = (seed..seed + count).map(|at| {
        // Debug builds need more stack for deep programs than a worker has.
        let run = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                let source = views::Views::new(at).program();
                let code = load(&[&source]).await;
                let mut r = random::Random::new(at);
                let (first, then) = (r.below(1000) as i64, (0..30).map(|_| r.below(100_000) as i64).collect::<Vec<_>>());
                let args = vec![Value::Int(first), Value::list(then.iter().map(|n| Value::Int(*n)).collect())];
                let drawn = match code.call("t.after", args) {
                    Ok(Value::List(all)) => all.iter().map(|t| if let Value::Text(t) = t { t.to_string() } else { panic!() }).collect::<Vec<_>>(),
                    other => panic!("LIVE_SEED={at}: {:?}\n{source}", other.map(|v| show_value(&v))),
                };
                let Ok(Value::Text(page)) = code.call("t.whole", vec![Value::Int(first)]) else { panic!() };
                let (address, script) = script_of(&code, Value::Int(first)).await;
                let states: Vec<_> = then.iter().zip(&drawn[1..]).map(|(n, html)| json!({ "n": n, "html": html })).collect();
                json!({ "of": format!("LIVE_SEED={at}"), "code": address, "script": script, "page": &*page, "html": drawn[0], "states": states })
            })
        });
        run.unwrap()
    });
    let mut starts = vec![];
    loop {
        // Four at once.
        let now: Vec<_> = work.by_ref().take(4).collect();
        if now.is_empty() {
            break;
        }
        starts.extend(now.into_iter().map(|w| w.join().unwrap_or_else(|why| std::panic::resume_unwind(why))));
    }
    in_chrome("tests/js/island.cjs", json!({ "csp": shadow_runtime::html::csp(), "starts": starts }));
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
