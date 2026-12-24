//! Language changes newer than the corpus, through a whole edit: they check, and what `view` prints
//! reads back to the same hash.

use serde_json::json;
use shadow_codebase::fix::FixOptions;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::strip::def_key;
use shadow_lang::lint::{Level, LintConfig};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

async fn edit(cb: &mut Codebase, src: &str) -> Result<bool, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|r| r.noop).map_err(|e| e.to_string())
}

async fn view(cb: &mut Codebase, name: &str) -> String {
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    cb.view(&ns, name).await.unwrap()
}

/// Every name prints to source that hashes to what is stored.
async fn round_trips(cb: &mut Codebase, names: &[&str]) {
    for n in names {
        let src = view(cb, n).await;
        assert_eq!(edit(cb, &src).await, Ok(true), "{n} printed as\n{src}");
    }
}

#[tokio::test]
async fn a_keyword_can_name_a_record_field() {
    let mut cb = codebase().await;
    let src = r#"
type Cred = { type: Text, alg: Int, fn: Bool }

fn cred(): Cred { Cred { type: "public-key", alg: 0 - 7, fn: true } }

fn kind(c: Cred): Text { c.type }

fn retyped(c: Cred): Cred { Cred { type: "other", ..c } }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    assert!(view(&mut cb, "Cred").await.contains("type: Text"));
    round_trips(&mut cb, &["Cred", "cred", "kind", "retyped"]).await;
    // Still not a name for anything else.
    assert!(edit(&mut cb, "fn type(): Int { 1 }").await.is_err());
    assert!(edit(&mut cb, "fn f(): Int { let type = 1; type }").await.is_err());
}

#[tokio::test]
async fn a_bare_html_parameter_of_a_function_that_answers_no_markup_has_no_events() {
    let mut cb = codebase().await;
    let src = r#"
type Msg = Clicked | Typed(Text)

// The result is not markup: body has no events, so it can go to Response.html.
fn shell(title: Text, body: Html): Response {
  Response.html(200, Html.page(title, <main>{body}</main>))
}

// The result is markup: still generic, so a wrapper passes its part's events through.
fn card(body: Html): Html { <div class="card">{body}</div> }

fn view(n: Int): Html<Msg> { card(<button on:click={Clicked}>{n}</button>) }

fn page(): Response { shell("Home", card(<p>hi</p>)) }

fn size(h: Html): Int { Text.length(Html.render(h)) }

test shellServesAPage { Response.status(page()) == 200 && size(<b>x</b>) == 8 }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["shell", "card", "view", "page", "size"]).await;
    // Markup with events can't reach a function whose bare Html parameter has none.
    let err = edit(&mut cb, "fn bad(): Response { shell(\"x\", <button on:click={Clicked}>go</button>) }").await.unwrap_err();
    assert!(err.contains("Never") || err.contains("Msg"), "{err}");
}

#[tokio::test]
async fn markup_in_a_signature_reads_as_it_was_written() {
    let mut cb = codebase().await;
    // Each with its type, as lists have it.
    let functions = [
        ("fn home(ts: List<Text>): Html { <ul>{List.map(ts, fn(t) => <li>{t}</li>)}</ul> }", "fn(List<Text>) -> Html"),
        ("fn page(parts: List<Html>): Html { <main>{parts}</main> }", "fn(List<Html>) -> Html"),
        ("fn list<a: Render>(xs: List<a>): Html { <ol>{List.map(xs, fn(x) => <li>{x}</li>)}</ol> }", "<a: Render> fn(List<a>) -> Html"),
        ("fn shell(body: Html): Response { Response.html(200, body) }", "fn(Html) -> Response"),
        ("fn sure(): Html<Int> { <button on:click={1}>Yes</button> }", "fn() -> Html<Int>"),
        // Where a bare `Html` would say that events go through, one without any says so.
        ("fn still(): Html<Never> { <p>Still</p> }", "fn() -> Html<Never>"),
        ("fn beside(a: Html, b: Html<Never>): Html { <p>{a}</p> }", "fn(Html, Html<Never>) -> Html"),
        // The type parameter that the code names stays.
        (
            "fn named<msg>(ts: List<Text>): Html<msg> { let rows: List<Html<msg>> = List.map(ts, fn(t) => <li>{t}</li>); <ul>{rows}</ul> }",
            "<msg> fn(List<Text>) -> Html<msg>",
        ),
    ];
    assert_eq!(edit(&mut cb, &functions.map(|(code, _)| code).join("\n")).await, Ok(false));
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let listed = cb.ls(&ns).await.unwrap();
    for (code, sig) in functions {
        let name = code[3..].split(['(', '<']).next().unwrap();
        let head = code.split_once('{').unwrap().0;
        assert!(view(&mut cb, name).await.starts_with(&format!("{head}{{\n")), "{}", view(&mut cb, name).await);
        assert_eq!(listed.iter().find(|l| l.name == name).unwrap().sig, sig);
        round_trips(&mut cb, &[name]).await;
    }
}

#[tokio::test]
async fn markup_keeps_the_messages_it_sends() {
    let mut cb = codebase().await;
    let src = r#"
type Counter = Set(Int) | Reset

type Form = Rename(Text) | Clear

type Boxed<a> = { v: a }

impl<a: Render> Render<Boxed<a>> { fn render(b: Boxed<a>): Html { <p>{b.v}</p> } }

effect Ask<a> { fn ask(): a }

fn button(): Html<Counter> { <button on:click={Set(41)}>set</button> }

fn card<a: Render>(x: a): Html { <div>{x}</div> }

fn frame<m>(x: Html<m>): Html<m> { <div>{x}{[x]}{Some(x)}</div> }

fn plain(): Html { card([card("a"), <b>b</b>]) }

fn boxed(): Html<Form> { <div>{Boxed { v: <b>b</b> }}{card(3)}</div> }

fn framed(): Html<Counter> { <div>{frame(button())}{Boxed { v: 1 }}</div> }

fn asked(): Html<Counter> / {Ask<Html<Counter>>} { <div>{Ask.ask()}</div> }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for body in [
        "Html<Form> { card(button()) }",
        "Html<Counter> { card(button()) }",
        "Html { card([Some(button())]) }",
        "Html { Render.render(button()) }",
        "List<Html<Form>> { List.map([button()], Html.of) }",
        "Html<Counter> { <div>{Boxed { v: button() }}</div> }",
    ] {
        let e = edit_err(&mut cb, &format!("fn bad(): {body}")).await;
        assert!(e.contains("S0321") && e.contains("`Html<Counter>` has no `Render` here"), "{body}: {e}");
    }
    // A type that only the signature's effects settle counts too.
    let e = edit_err(&mut cb, "fn bad(): Html<Form> / {Ask<Html<Counter>>} { <div>{Ask.ask()}</div> }").await;
    assert!(e.contains("S0302") && e.contains("Html<Counter>"), "{e}");
}

/// Edit `src`, which has a match that leaves something out, and give what it says is missing.
/// With the arms that the error offers it is complete.
async fn missing(cb: &mut Codebase, src: &str) -> String {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let Err(e) = cb.edit("main", &req).await else { panic!("expected {src} to fail to check") };
    let e = &e.to_json()["errors"][0];
    assert_eq!(e["id"], "S0306", "{e}");
    let (help, line) = (&e["help"][0]["edits"][0], src.lines().last().unwrap());
    let at = help["span"]["start"]["col"].as_u64().unwrap() as usize - 1;
    let completed = src.replace(line, &format!("{}{}{}", &line[..at], help["text"].as_str().unwrap(), &line[at..]));
    edit(cb, &completed).await.unwrap_or_else(|e| panic!("{completed}\n{e}"));
    let missing: Vec<&str> = e["missing"].as_array().unwrap().iter().map(|m| m.as_str().unwrap()).collect();
    let message = e["message"].as_str().unwrap();
    assert!(missing == ["_"] || message.ends_with(&format!("missing: {}", missing.join(", "))), "{message}");
    missing.join(" | ")
}

#[tokio::test]
async fn a_match_is_complete_when_its_patterns_take_every_value_together() {
    let mut cb = codebase().await;
    let types = "type Light = Red | Amber | Green
type Tree = Leaf | Node(Tree, Int, Tree)
type Two<a, b> = Two(a, b)
opaque type Id = Num(Int) | Name(Text) for id.shown";
    let complete = "fn a(r: Result<Bool, Text>): Int { match r { Ok(true) => 1, Ok(false) => 2, Err(_) => 3 } }
fn b(o: Option<Option<Int>>): Int { match o { None => 1, Some(None) => 2, Some(Some(0)) => 3, Some(Some(n)) => n } }
fn c(x: Two<Light, Bool>): Int { match x { Two(Red, _) => 1, Two(_, true) => 2, Two(Amber, false) => 3, Two(Green, false) => 4 } }
fn d(t: Tree): Int { match t { Leaf => 0, Node(Leaf, n, Leaf) => n, Node(l, n, Leaf) => d(l) + n, Node(l, n, r) => d(l) + n + d(r) } }
fn e<a>(x: Two<Option<a>, Option<a>>): Int { match x { Two(None, None) => 0, Two(Some(_), None) => 1, Two(None, Some(_)) => 1, Two(Some(_), Some(_)) => 2 } }
fn id.shown(i: Id): Text { match i { Num(0) => \"none\", Num(n) => \"${n}\", Name(\"\") => \"empty\", Name(t) => t } }";
    assert_eq!(edit(&mut cb, &format!("{types}\n{complete}")).await, Ok(false));
    round_trips(&mut cb, &["a", "b", "c", "d", "e", "id.shown"]).await;

    for (src, left) in [
        ("fn f(r: Result<Bool, Text>): Int { match r { Ok(true) => 1, Err(_) => 3 } }", "Ok(false)"),
        ("fn f(r: Result<Bool, Text>): Int { match r { Ok(true) => 1 } }", "Ok(false) | Err"),
        ("fn f(r: Result<Bool, Text>): Int { match r { Err(\"\") => 1, Ok(false) => 3 } }", "Ok(true) | Err(_)"),
        ("fn f(o: Option<Option<Int>>): Int { match o { Some(Some(n)) => n, None => 1 } }", "Some(None)"),
        ("fn f(o: Option<Int>): Int { match o { Some(1) => 1, Some(2) => 2 } }", "Some(_) | None"),
        // What no arm names goes by its name, as before.
        ("fn f(l: Light): Int { match l { Amber => 1 } }", "Red | Green"),
        ("fn f(t: Tree): Int { match t { Leaf => 1 } }", "Node"),
        ("fn f(b: Bool): Int { match b { true => 1 } }", "false"),
        ("fn f(n: Int): Int { match n { 1 => 1 } }", "_"),
        (
            "fn f(x: Two<Light, Light>): Int { match x { Two(Red, Red) => 1, Two(Green, _) => 2, Two(_, Amber) => 3 } }",
            "Two(Red, Green) | Two(Amber, Red) | Two(Amber, Green)",
        ),
        // More than four are one.
        ("fn f(x: Two<Light, Light>): Int { match x { Two(Red, Red) => 1, Two(Green, Green) => 2, Two(Amber, Amber) => 3 } }", "Two(_, _)"),
        ("fn f(t: Tree): Int { match t { Leaf => 1, Node(Node(_, 1, _), _, Leaf) => 2, Node(Leaf, _, _) => 3 } }", "Node(Node(_, _, _), _, _)"),
        ("fn f<a>(x: Two<a, Option<a>>): Int { match x { Two(_, None) => 1 } }", "Two(_, Some(_))"),
    ] {
        assert_eq!(missing(&mut cb, src).await, left, "{src}");
    }
    let e = edit_err(&mut cb, "fn f(t: Tree): Int { match t { } }").await;
    assert!(e.contains("missing: Leaf, Node") && e.contains("`Leaf` and `Node` not covered"), "{e}");
    let e = edit_err(&mut cb, "fn f(r: Result<Bool, Text>): Int { match r { Ok(true) => 1, Err(_) => 3 } }").await;
    assert!(e.contains("`Ok(false)` not covered") && e.contains("add an arm for `Ok(false)`") && e.contains(", Ok(false) => ?todo"), "{e}");
}

#[tokio::test]
async fn a_pattern_takes_as_many_arguments_as_its_constructor_has() {
    let mut cb = codebase().await;
    assert_eq!(edit(&mut cb, "type Two = Two(Int, Text)").await, Ok(false));
    for (pattern, says) in [
        ("None(x)", "pattern `None` takes no arguments"),
        ("None(_)", "pattern `None` takes no arguments"),
        ("None(1, \"x\")", "pattern `None` takes no arguments"),
        ("Some", "pattern `Some` takes 1 argument"),
        ("Some(x, y)", "pattern `Some` takes 1 argument"),
        ("Some(Two(x))", "pattern `Two` takes 2 fields but has 1"),
        ("Some(Two(x, y, z))", "pattern `Two` takes 2 fields but has 3"),
        ("Some(Two(_, None(x)))", "mismatched types"),
    ] {
        let e = edit_err(&mut cb, &format!("fn f(n: Int, o: Option<Two>, t: Text): Int {{ match o {{ {pattern} => n, _ => 0 }} }}")).await;
        assert!(e.contains(says), "{pattern}\n{e}");
    }
    assert_eq!(edit(&mut cb, "fn f(o: Option<Two>): Int { match o { None() => 0, Some(Two(x, _)) => x } }").await, Ok(false));
}

/// The arms that a match says are never reached, by the code of each.
async fn never_reached(cb: &mut Codebase, src: &str) -> Vec<String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let r = cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
    let found = r.warnings.iter().filter(|w| w["lint"] == "unreachable_pattern");
    found
        .map(|w| {
            let at = |end: &str| w["span"][end]["col"].as_u64().unwrap() as usize - 1;
            format!("{}: {}", src[at("start")..at("end")].trim_end_matches(','), w["label"].as_str().unwrap())
        })
        .collect()
}

#[tokio::test]
async fn an_arm_that_the_earlier_ones_leave_nothing_for_is_said_to_be_unreachable() {
    let mut cb = codebase().await;
    assert_eq!(edit(&mut cb, "type Light = Red | Amber | Green\ntype Two<a, b> = Two(a, b)\ntype Id = Id(Int)").await, Ok(false));
    for (src, never) in [
        (
            "fn f(r: Result<Bool, Text>): Int { match r { Ok(true) => 1, Ok(false) => 2, Ok(_) => 3, Err(_) => 4 } }",
            &["Ok(_) => 3: the earlier arms already match all of this"][..],
        ),
        ("fn f(l: Light): Int { match l { Red => 1, Amber => 2, Green => 3, _ => 4 } }", &["_ => 4: the earlier arms already match all of this"]),
        (
            "fn f(x: Two<Light, Bool>): Int { match x { Two(Red, _) => 1, Two(_, true) => 2, Two(Red, false) => 3, Two(_, false) => 4 } }",
            &["Two(Red, false) => 3: an earlier arm already matches this"],
        ),
        ("fn f(n: Int): Int { match n { 1 => 1, x => x, 2 => 2 } }", &["2 => 2: an earlier arm matches everything"]),
        (
            "fn f(b: Bool): Int { match (match b { true => false, false => true, _ => b }) { true => 1, false => 2 } }",
            &["_ => b: the earlier arms already match all of this"],
        ),
        ("fn f(r: Result<Bool, Text>): Int { match r { Ok(true) => 1, Ok(false) => 2, Err(_) => 4 } }", &[]),
        ("fn f(n: Int): Int { match n { 1 => 1, 2 => 2, _ => 3 } }", &[]),
        // Its `else` has to be there.
        ("fn f(i: Id): Int { let Id(n) = i else { 0 }; n }", &[]),
    ] {
        assert_eq!(never_reached(&mut cb, src).await, never, "{src}");
        // `shadow lint` finds the same in what is stored.
        let h = cb.ns_hash_of("main").await.unwrap();
        let ns = cb.get_ns(&h).await.unwrap();
        let stored = cb.lint_namespace(&ns, &LintConfig::default()).await.unwrap().warnings;
        assert_eq!(stored.iter().filter(|w| w["lint"] == "unreachable_pattern").count(), never.len(), "{src}");
    }
}

/// The names in patterns that an edit refuses, each with what is written in its place.
async fn misnamed(cb: &mut Codebase, src: &str) -> Vec<String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let Err(e) = cb.edit("main", &req).await else { return vec![] };
    let e = e.to_json();
    let all = e["errors"].as_array().unwrap_or_else(|| panic!("{src}\n{e}"));
    assert!(e["lintDenied"] == true && all.iter().all(|w| w["lint"] == "constructor_as_name"), "{src}\n{e}");
    let edits: Vec<_> = all.iter().flat_map(|w| w["help"][0]["edits"].as_array().unwrap().clone()).collect();
    let fixed = shadow_lang::diagnostics::apply_edits(src, &edits);
    // It may still leave something out, which the name took.
    let again = edit(cb, &fixed).await;
    assert!(again.as_ref().err().is_none_or(|e| e.contains("not covered")), "{fixed}\n{again:?}");
    let col = |e: &serde_json::Value, end: &str| e["span"][end]["col"].as_u64().unwrap() as usize - 1;
    edits.iter().map(|e| format!("{}: {}", &src[col(e, "start")..col(e, "end")], e["text"].as_str().unwrap())).collect()
}

#[tokio::test]
async fn a_name_in_a_pattern_that_was_meant_to_be_a_constructor_is_refused() {
    let mut cb = codebase().await;
    let types = "type Light = Red | Green\ntype Job = Done | InProgress(Int, Text)\ntype Box<a> = Box(a)\ntype Id = Order(Int)";
    assert_eq!(edit(&mut cb, types).await, Ok(false));
    for (src, meant) in [
        ("fn f(l: Light): Int { match l { red => 1, green => 2 } }", &["red: Red", "green: Green"][..]),
        ("fn f(l: Light): Int { match l { Red => 1, green => 2 } }", &["green: Green"]),
        ("fn f(l: Light): Light { match l { Red => l, green => green } }", &[]),
        ("fn f(o: Option<Light>): Int { match o { Some(red) => 1, none => 2 } }", &["red: Red", "none: None"]),
        ("fn f(r: Result<Int, Text>): Int { match r { Ok(n) => n, err => 2 } }", &["err: Err(_)"]),
        ("fn f(j: Job): Int { match j { in_progress => 1, Done => 2 } }", &["in_progress: InProgress(_, _)"]),
        // The second of two names, and one inside a type with an argument.
        ("fn f(j: Option<Job>): Int { match j { Some(InProgress(n, done)) => n, _ => 0 } }", &[]),
        ("fn f(b: Box<Result<Light, Int>>): Int { match b { Box(Ok(green)) => 1, _ => 0 } }", &["green: Green"]),
        ("fn f(o: Option<Light>): Int { let Some(red) = o else { 0 }; 1 }", &["red: Red"]),
        ("fn f(o: Option<Light>): Option<Light> { let Some(red) = o else { o }; Some(red) }", &[]),
        ("fn f(ls: List<Light>): List<Int> { List.map(ls, fn(l) => match l { red => 1, _ => 2 }) }", &["red: Red"]),
        // Every value of the type is an `Order`.
        ("fn f(i: Id): Int { match i { order => 1 } }", &[]),
        ("fn f(l: Light): Int { match l { Red => 1, other => 2 } }", &[]),
    ] {
        assert_eq!(misnamed(&mut cb, src).await, meant, "{src}");
    }
}

#[tokio::test]
async fn a_comment_that_was_to_divide_is_reported() {
    let mut cb = codebase().await;
    let src = "fn one(): Int { 1 }\n\nfn half(n: Int): Int {\n  n // 2\n}";
    let req = |source: &str| EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let r = cb.edit("main", &req(src)).await.unwrap();
    let [w] = &r.warnings[..] else { panic!("{:?}", r.warnings) };
    assert_eq!((&w["lint"], &w["def"], &w["span"]["start"]), (&json!("division_as_comment"), &json!("half"), &json!({"line": 4, "col": 5})));
    let fixed = shadow_lang::diagnostics::apply_edits(src, w["help"][0]["edits"].as_array().unwrap());
    assert_eq!(fixed, src.replace("//", "/"));
    assert!(cb.edit("main", &req(&fixed)).await.unwrap().warnings.is_empty());
    let allowed = LintConfig { levels: Some([("division_as_comment".to_string(), Level::Allow)].into()), allow: None };
    assert!(cb.edit("main", &EditRequest { lints: Some(allowed), ..req(src) }).await.unwrap().warnings.is_empty());
}

#[tokio::test]
async fn a_text_that_names_a_value_where_it_was_to_hold_it_is_reported() {
    let mut cb = codebase().await;
    edit(&mut cb, "type User = { name: Text }\ntype Fill = { key: Text, value: Text }\nfn fill(t: Text, key: Text, v: Text): Text { t ++ key ++ v }")
        .await
        .unwrap();
    // The code, where it says a name, and the code with the fixes. Without a fix it says why not.
    let reported = [
        // The ways that other languages have.
        (r#"fn f(name: Text): Text { "Hi {name}" }"#, "`{name}` puts no value into this text", r#"fn f(name: Text): Text { "Hi ${name}" }"#),
        (
            r#"fn f(u: User, n: Int): Text { "😀é {u.name}, #{n} and %{n}, {other} {n: 1}" }"#,
            "`{u.name}`, `#{n}` and `%{n}` put no value into this text",
            r#"fn f(u: User, n: Int): Text { "😀é ${u.name}, ${n} and ${n}, {other} {n: 1}" }"#,
        ),
        (r#"fn f(n: Int): Text { "{{n}} {{ n }} { n }" }"#, "`{{n}}` and `{{ n }}` put no value into this text", r#"fn f(n: Int): Text { "${n} ${n} { n }" }"#),
        (r#"fn f(u: User): Text { "$u.name. $5 $$u" }"#, "`$u.name` puts no value into this text", r#"fn f(u: User): Text { "${u.name}. $5 $$u" }"#),
        (r#"fn f(n: Int, m: Int): Text { "${n} {m}" }"#, "`{m}` puts no value into this text", r#"fn f(n: Int, m: Int): Text { "${n} ${m}" }"#),
        // A raw text.
        (r#"fn f(n: Int): Text { """a ${n}""" }"#, "`${n}` puts no value into a raw text", r#"fn f(n: Int): Text { "a ${n}" }"#),
        (r#"fn f(n: Int): Text { """{"a": "${n}"}""" }"#, "`${n}` puts no value into a raw text", ""),
        // Whatever gives the name.
        (r#"fn f(): Text { let n = 1; "n {n}" }"#, "`{n}` puts no value into this text", r#"fn f(): Text { let n = 1; "n ${n}" }"#),
        (
            r#"fn f(o: Option<Int>): Text { match o { Some(n) => "n {n}", None => "{n}" } }"#,
            "`{n}` puts no value into this text",
            r#"fn f(o: Option<Int>): Text { match o { Some(n) => "n ${n}", None => "{n}" } }"#,
        ),
        (
            r#"fn f(xs: List<Int>): List<Text> { List.map(xs, fn(n) => "{n}") }"#,
            "`{n}` puts no value into this text",
            r#"fn f(xs: List<Int>): List<Text> { List.map(xs, fn(n) => "${n}") }"#,
        ),
        // Markup.
        (r#"fn f(n: Int): Html { <p>a $n</p> }"#, "`$n` puts no value into this text", r#"fn f(n: Int): Html { <p>a {n}</p> }"#),
        (r#"fn f(n: Int): Html { <p>{"a {n}"}</p> }"#, "`{n}` puts no value into this text", r#"fn f(n: Int): Html { <p>{"a ${n}"}</p> }"#),
        (r#"fn f(n: Int): Html { <a href="/a/{n}">a</a> }"#, "`{n}` puts no value into this attribute", r#"fn f(n: Int): Html { <a href={"/a/${n}"}>a</a> }"#),
        (r#"fn f(n: Int): Html { <a href='$n'>a</a> }"#, "`$n` puts no value into this attribute", r#"fn f(n: Int): Html { <a href={n}>a</a> }"#),
        (
            r#"fn f(n: Int): Attribute { Html.attr("title", "a {n}") }"#,
            "`{n}` puts no value into this text",
            r#"fn f(n: Int): Attribute { Html.attr("title", "a ${n}") }"#,
        ),
        // The one of the two that nothing fills in.
        (
            r#"fn f(n: Text, m: Int): Text { fill("{n} {m}", "{n}", n) }"#,
            "`{m}` puts no value into this text",
            r#"fn f(n: Text, m: Int): Text { fill("{n} ${m}", "{n}", n) }"#,
        ),
    ];
    let req = |src: &str| EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    for (src, says, fixed) in reported {
        // Nor does anything say that the name is used nowhere.
        let r = cb.edit("main", &req(src)).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
        let [w] = &r.warnings[..] else { panic!("{src}\n{:?}", r.warnings) };
        assert_eq!((&w["lint"], &w["message"]), (&json!("name_in_text"), &json!(says)), "{src}");
        let first = says[1..].split('`').next().unwrap();
        let at = src.find(first).map(|at| 1 + src[..at].encode_utf16().count());
        assert_eq!(w["span"]["start"]["col"].as_u64().map(|c| c as usize), at, "{src}");
        let got = w["help"][0]["edits"].as_array().map_or(String::new(), |edits| shadow_lang::diagnostics::apply_edits(src, edits));
        assert_eq!(got, fixed, "{src}");
        if !got.is_empty() {
            let r = cb.edit("main", &req(&got)).await.unwrap_or_else(|e| panic!("{got}\n{}", e.to_json()));
            assert!(r.warnings.is_empty(), "{got}\n{:?}", r.warnings);
        }
    }
    // Where a text says a name on purpose.
    for src in [
        r#"fn f(name: Text): List<Text> { [name] ++ Text.split("Hi {name}", "{name}") }"#,
        r#"fn f(name: Text): Text { let t = "Hi {{name}}"; fill(t, "{{name}}", name) }"#,
        r#"fn f(name: Text): Fill { Fill { key: "{name}", value: name } }"#,
        r#"fn f(name: Text): Text { "\$name and \${name} are ${name}" }"#,
        r#"fn f(id: Text): Text { """query($id: ID!) { user(id: $id) { id } }""" ++ id }"#,
        r#"fn f(id: Text): Text { "query($id: ID!) { user(id: $id) { id } }" ++ id }"#,
        r#"fn f(color: Text, id: Int): Text { "a{color:red} {\"id\": 1} { id } {} {0} {id" ++ color ++ "${id}" }"#,
        r#"fn f(id: Int): Html { <form live action={"/a/${id}"} method="post" live-then="/issues/{id}"></form> }"#,
        r#"fn f(price: Int): Html { <p>only ${price}</p> }"#,
        r#"fn f(name: Text): Text { "{other} $other" ++ name }"#,
    ] {
        let r = cb.edit("main", &req(src)).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
        assert!(r.warnings.is_empty(), "{src}\n{:?}", r.warnings);
    }
    // Code that is stored has no `\$` in it any more, so there a `$` says nothing.
    edit(&mut cb, r#"fn f(name: Text): Text { "\$name {name}" }"#).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let r = cb.lint_namespace(&ns, &LintConfig::default()).await.unwrap();
    assert_eq!(r.warnings.iter().map(|w| w["message"].as_str().unwrap()).collect::<Vec<_>>(), ["`{name}` puts no value into this text"]);
}

/// Why an edit is refused, by the first of its errors.
async fn refused(cb: &mut Codebase, src: &str) -> serde_json::Value {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let e = cb.edit("main", &req).await.err().unwrap_or_else(|| panic!("{src}: was accepted")).to_json();
    if e["errors"][0].is_null() { e } else { e["errors"][0].clone() }
}

#[tokio::test]
async fn a_pattern_names_a_constructor_as_a_value_does() {
    let mut cb = codebase().await;
    let types = "type shop.State = Paid(Int) | Open\ntype bill.State = Paid(Int) | Late\ntype shop.Door = Open | Shut\ntype Size = Less | More";
    assert_eq!(edit(&mut cb, types).await, Ok(false));
    for (name, src) in [
        ("a", "fn a(s: shop.State): Int { match s { shop.Paid(n) => n, shop.State.Open => 0 } }"),
        ("b", "fn b(s: shop.State): Int { let shop.Paid(n) = s else { 0 }; n }"),
        ("c", "fn c(s: Option<shop.State>): Int { match s { Option.Some(shop.Paid(n)) => n, builtin.Some(Open) => 1, Option.None => 0 } }"),
        ("d", "fn d(): Option<Option<Int>> { Option.Some(Option.None) }"),
        // Two types there have it.
        ("e", "fn e(s: shop.State, d: shop.Door): Int { match s { shop.Open => (match d { shop.Open => 1, _ => 2 }), _ => 3 } }"),
        ("g", "fn g(o: Ordering, s: Size): Int { match o { builtin.Less => (match s { Size.Less => 1, _ => 2 }), Ordering.Equal => 3, _ => 4 } }"),
    ] {
        edit(&mut cb, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"));
        round_trips(&mut cb, &[name]).await;
    }
    assert!(view(&mut cb, "c").await.contains("Some(Paid(n)) => n,\n    Some(Open) => 1,\n    None => 0,"));
    for (pattern, help) in [
        ("shop.Payd(n)", "a constructor with a similar name exists: `Paid`"),
        ("OPEN", "a constructor with a similar name exists: `Open`"),
        ("Just(n)", "it is called `Some` here"),
        ("Nothing", "write `None`"),
        ("TRUE", "booleans are lowercase: write `true`"),
        ("builtin.Paid(n)", "a constructor with a similar name exists: `Paid`"),
        ("Zero", "or write `_` for any value"),
    ] {
        let e = refused(&mut cb, &format!("fn f(s: shop.State): Int {{ match s {{ {pattern} => 1, _ => 0 }} }}")).await;
        assert!(e["id"] == "S0203" && e["help"][0]["message"].as_str().unwrap().contains(help), "{pattern}\n{e}");
    }
    // One of another type that has the same constructor.
    for (pattern, whose) in [("bill.Paid(n)", "bill.State"), ("bill.State.Paid(n)", "bill.State"), ("shop.Door.Open", "shop.Door")] {
        let src = format!("fn f(s: shop.State): Int {{ match s {{ {pattern} => 1, _ => 0 }} }}");
        let e = refused(&mut cb, &src).await;
        assert_eq!(e["id"], "S0305", "{e}");
        assert!(e["label"].as_str().unwrap().ends_with(&format!("of `{whose}`")), "{e}");
        let fixed = shadow_lang::diagnostics::apply_edits(&src, e["help"][0]["edits"].as_array().unwrap());
        assert_eq!(fixed, src.replace(pattern.split('(').next().unwrap(), pattern.split('(').next().unwrap().rsplit('.').next().unwrap()));
        assert!(edit(&mut cb, &fixed).await.is_ok(), "{fixed}");
    }
    // A bare name is the value's own.
    assert!(edit(&mut cb, "fn f(s: bill.State): Int { match s { Paid(n) => n, _ => 0 } }").await.is_ok());
}

#[tokio::test]
async fn a_let_with_an_else_takes_any_pattern() {
    let mut cb = codebase().await;
    assert_eq!(edit(&mut cb, "type shop.State = Paid(Int) | Open").await, Ok(false));
    for (name, src) in [
        ("a", "fn a(s: shop.State): Int { let Open = s else { 0 }; 1 }"),
        ("b", "fn b(s: shop.State): Int { let shop.Open = s else { 0 }; 1 }"),
        ("c", "fn c(o: Option<Int>): Int { let None = o else { 0 }; 1 }"),
        ("d", "fn d(b: Bool): Int { let true = b else { 0 }; 1 }"),
        ("e", "fn e(t: Text): Int { let \"GET\" = t else { 0 }; 1 }"),
        ("g", "fn g(n: Int): Int { let -1 = n else { 0 }; 1 }"),
        // Without an `else` it is a name.
        ("h", "fn h(s: shop.State): shop.State { let Kept = s; Kept }"),
    ] {
        edit(&mut cb, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"));
        round_trips(&mut cb, &[name]).await;
    }
    for (src, says, fixed) in [
        ("fn f(o: Option<Int>): Int { let n = o else { 0 }; n }", "`n` takes every value", "let Some(n) = o else { 0 };"),
        ("fn f(o: Option<Int>): Int { let n: Int = o else { 0 }; n }", "`n` takes every value", "let Some(n) = o else { 0 };"),
        ("fn f(o: Option<Int>): Int { let _ = o else { 0 }; 1 }", "`_` takes every value", "let Some(_) = o else { 0 };"),
        ("fn f(s: shop.State): Int { let shop.Open = s; 1 }", "expected `else` after a `let` with a pattern", ""),
        ("fn f(n: Int): Int { let 1 = n; 1 }", "expected `else` after a `let` with a pattern", ""),
    ] {
        let e = refused(&mut cb, src).await;
        assert!(e["message"].as_str().unwrap().contains(says), "{src}\n{e}");
        if let Some(edits) = e["help"][0]["edits"].as_array() {
            let after = shadow_lang::diagnostics::apply_edits(src, edits);
            assert!(after.contains(fixed) && !fixed.is_empty(), "{after}");
            assert!(edit(&mut cb, &after).await.is_ok(), "{after}");
        }
    }
}

#[tokio::test]
async fn names_that_are_given_at_once_are_different() {
    let mut cb = codebase().await;
    assert_eq!(edit(&mut cb, "type Two<a, b> = Two(a, b)\ntype P = { a: Int, b: Int }\neffect Put { fn put(a: Int, b: Int): Int }").await, Ok(false));
    for (src, col) in [
        ("fn f(t: Two<Int, Int>): Int { match t { Two(x, x) => x } }", 48),
        ("fn f(t: Two<Int, Two<Int, Int>>): Int { match t { Two(x, Two(_, x)) => x } }", 65),
        ("fn f(o: Option<Two<Int, Int>>): Int { let Some(Two(x, x)) = o else { 0 }; x }", 55),
        ("fn f(p: P): Int { let { a, b: a } = p; a }", 31),
        ("fn f(xs: List<Int>): Int { List.fold(xs, 0, fn(x, x) => x) }", 51),
        ("fn f(): Int { handle { Put.put(1, 2) } with Put { put(a, a) => resume(a) } }", 58),
    ] {
        let e = refused(&mut cb, src).await;
        assert_eq!((&e["id"], &e["pos"]["col"]), (&"S0205".into(), &col.into()), "{src}\n{e}");
    }
    // Two arms, and two names one after the other, are not given at once.
    for (name, src) in [
        ("a", "fn a(o: Option<Two<Int, Int>>): Int { match o { Some(Two(x, _)) => (match o { Some(Two(_, x)) => x, _ => x }), None => 0 } }"),
        ("b", "fn b(p: P): Int { let { a } = p; let a = a + 1; a }"),
        // One that isn't used needs no name.
        ("c", "fn c(xs: List<Int>): Int { List.fold(xs, 0, fn(_, x) => x) + List.length(List.map(xs, fn(_: Int) => 1)) }"),
        ("d", "fn d(xs: List<Int>): Int { List.fold(xs, 0, fn(_, _) => 1) }"),
        ("e", "fn e(): Int { handle { Put.put(1, 2) } with Put { put(_, _) => resume(3) } }"),
    ] {
        edit(&mut cb, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"));
        round_trips(&mut cb, &[name]).await;
    }
    let e = refused(&mut cb, "fn f(_: Int): Int { 1 }").await;
    assert!(e["id"] == "S0105" && e["help"][0]["message"].as_str().unwrap().contains("as in `_n: Int`"), "{e}");
}

#[tokio::test]
async fn a_let_annotation_prints_and_reads_back() {
    let mut cb = codebase().await;
    let src = r#"
type Pair = { a: Int, b: Text }

fn empties(): Int {
  let xs: List<Int> = [];
  let p: Option<Pair> = None;
  let _: List<Text> = [];
  List.length(xs) + Option.withDefault(Option.map(p, fn(q: Pair) => q.a), 0)
}
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    let printed = view(&mut cb, "empties").await;
    assert!(
        printed.contains("let xs: List<Int> = [];") && printed.contains("let p: Option<Pair> = None;") && printed.contains("let _: List<Text> = [];"),
        "{printed}"
    );
    round_trips(&mut cb, &["empties"]).await;
}

#[tokio::test]
async fn an_opaque_type_prints_with_who_may_see_inside() {
    let mut cb = codebase().await;
    let src = r#"
opaque type Token = { raw: Text } for tokens.issue, tokens.read
opaque type Turn<a> = Mine(a) | Yours for tokens.turn
opaque type Sealed = { n: Int }
fn tokens.issue(raw: Text): Token { Token { raw: raw } }
fn tokens.read(t: Token): Text { t.raw }
fn tokens.turn(n: Int): Turn<Int> { Mine(n) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    assert_eq!(view(&mut cb, "Token").await, "opaque type Token = {\n  raw: Text\n} for tokens.issue, tokens.read");
    assert_eq!(view(&mut cb, "Turn").await, "opaque type Turn<a> =\n  | Mine(a)\n  | Yours for tokens.turn");
    round_trips(&mut cb, &["Token", "Turn", "Sealed", "tokens.issue"]).await;
    // Saved as printed, the type still keeps others out.
    let printed = view(&mut cb, "Token").await;
    let e = edit_err(&mut cb, &format!("{printed}\nfn forged(): Token {{ Token {{ raw: \"x\" }} }}")).await;
    assert!(e.contains("S0326"), "{e}");
}

/// The error of an edit that fails to check, as JSON (message, label, notes, help).
async fn edit_err(cb: &mut Codebase, src: &str) -> String {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    match cb.edit("main", &req).await {
        Ok(_) => panic!("expected {src} to fail to check"),
        Err(e) => e.to_json().to_string(),
    }
}

#[tokio::test]
async fn a_lambda_that_may_return_early_has_the_type_of_that() {
    let mut cb = codebase().await;
    let src = r#"
fn never(): Never { never() }

fn result(r: Result<Int, Text>): Result<Unit, Text> {
  let f = fn(r: Result<Int, Text>) => { r?; never() };
  f(r)
}

fn option(n: Option<Int>): Option<Unit> { let f = fn(n: Option<Int>) => { n?; never() }; f(n) }

fn neither(): Int { let f = fn(n: Int) => never(); f(1) + 1 }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["result", "option", "neither"]).await;
    for (takes, found) in [("Result<Int, Text>", "Result<_, Text>"), ("Option<Int>", "Option<_>")] {
        let e = edit_err(&mut cb, &format!("fn f(x: {takes}): Int {{ let f = fn(x: {takes}) => {{ x?; never() }}; f(x) }}")).await;
        assert!(e.contains(&format!("expected `Int`, found `{found}`")), "{e}");
    }
}

#[tokio::test]
async fn a_name_is_declared_and_given_once() {
    let mut cb = codebase().await;
    assert_eq!(edit(&mut cb, "type P = { x: Int, y: Int }\nfn at(p: P): P { P { x: 1, ..p } }").await, Ok(false));
    for (src, want) in [
        ("fn go(): P { P { x: 1, x: 2, y: 3 } }", "field `x` is given twice in `P` literal"),
        ("fn go(p: P): P { P { x: 1, x: 2, ..p } }", "field `x` is given twice in `P` literal"),
        ("type Q = A(Int) | B | A(Text)", "constructor `A` is declared twice in `Q`"),
    ] {
        let e = edit_err(&mut cb, src).await;
        assert!(e.contains(want) && e.contains("S0205"), "{e}");
    }
}

/// The order a record's fields are written in counts only where two of them do something.
#[tokio::test]
async fn a_record_literal_keeps_the_order_its_fields_run_in() {
    let mut cb = codebase().await;
    let src =
        "type P = { x: Int, y: Int, z: Int }\nfn log(n: Int): Int / {Log} { Log.info(\"${n}\"); n }\nfn go(p: P, r: Option<Int>): Option<P> / {Log} { None }";
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    let go = |body: &str| format!("fn go(p: P, r: Option<Int>): Option<P> / {{Log}} {{ {body} }}");
    for (written, printed, others) in [
        // Plain values, and one that does something: by name.
        ("Some(P { z: 1, y: 2, x: 3 })", "P { x: 3, y: 2, z: 1 }", vec!["Some(P { x: 3, y: 2, z: 1 })"]),
        ("Some(P { z: log(1), y: 2, x: 3 })", "P { x: 3, y: 2, z: log(1) }", vec!["Some(P { y: 2, x: 3, z: log(1) })"]),
        // Two that do something, by name already.
        ("Some(P { x: log(1), z: log(2), y: 2 })", "P { x: log(1), y: 2, z: log(2) }", vec!["Some(P { y: 2, x: log(1), z: log(2) })"]),
        // As written.
        ("Some(P { y: 2, z: log(1), x: log(2) })", "P { z: log(1), x: log(2), y: 2 }", vec!["Some(P { z: log(1), y: 2, x: log(2) })"]),
        ("Some(P { z: log(1), x: log(2), ..p })", "P { z: log(1), x: log(2), ..p }", vec!["Some(P { z: log(1), y: p.y, x: log(2) })"]),
        ("Some(P { z: r?, y: log(1), ..p })", "P { z: r?, y: log(1), ..p }", vec!["Some(P { x: p.x, z: r?, y: log(1) })"]),
        // A `?` inside a lambda doesn't leave this function.
        (
            "let f = fn(g: fn(Option<Int>) -> Option<Int>) => 1; Some(P { z: f(fn(o) => Some(o?)), y: f(fn(o) => Some(o?)), ..p })",
            "P { y: f(fn(o) => Some(o?)), z: f(fn(o) => Some(o?)), ..p }",
            vec![],
        ),
    ] {
        assert_eq!(edit(&mut cb, &go(written)).await, Ok(false), "{written}");
        let shown = view(&mut cb, "go").await;
        assert!(shown.contains(printed), "{shown}");
        let ns = cb.ns_hash_of("main").await.unwrap();
        for same in others.into_iter().map(go).chain([shown]) {
            assert_eq!(edit(&mut cb, &same).await, Ok(true), "{same}");
            assert_eq!(cb.ns_hash_of("main").await.unwrap(), ns, "{same}");
        }
    }
}

#[tokio::test]
async fn http_error_is_a_record_and_question_mark_says_how_to_reach_it() {
    let mut cb = codebase().await;
    // Built and read like any record; Result handlers use it with `?`.
    let src = r#"
fn teapot(): HttpError { HttpError { status: 418, code: "teapot", message: "short" } }

fn statusOf(e: HttpError): Int { e.status }

fn age(t: Text): Result<Int, Text> { match Text.toInt(t) { Some(n) => Ok(n), None => Err("not a number") } }

// std.Result.mapErr, which this bare codebase has no std for.
fn mapErr<a, x, y>(r: Result<a, x>, f: fn(x) -> y): Result<a, y> { match r { Ok(v) => Ok(v), Err(e) => Err(f(e)) } }

fn api.age(req: Request): Result<Int, HttpError> {
  let t = Request.need(req, "t")?;
  let n = mapErr(age(t), HttpError.badRequest)?;
  if n < 0 { Err(HttpError.new(422, "age: must not be negative")) } else { Ok(n) }
}
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["teapot", "statusOf", "api.age"]).await;
    // `?` from another error type into a handler's HttpError: map it.
    let e = edit_err(&mut cb, "fn a(t: Text): Result<Int, HttpError> { let n = age(t)?; Ok(n) }").await;
    assert!(
        e.contains("S0302")
            && e.contains("this fails with `Text`, but the function's errors are `HttpError`")
            && e.contains("Result.mapErr(r, HttpError.badRequest)"),
        "{e}"
    );
}

#[tokio::test]
async fn decode_reads_records_from_the_type_the_caller_wants() {
    let mut cb = codebase().await;
    let src = r#"
type Owner = { name: Text, admin: Bool }
type Kind = Bug | Feature | Other(Text)
type NewNote = { title: Text, priority: Option<Int>, tags: List<Text>, owner: Option<Owner>, kind: Kind, extra: Json, raw: Bytes }

// The annotation chooses the record, through `?`.
fn notes.create(req: Request): Result<NewNote, HttpError> {
  let body: NewNote = Request.decode(req)?;
  Ok(body)
}

// So does the Result a function returns, or an argument's type.
fn notes.parse(j: Json): Result<NewNote, HttpError> { Json.decode(j) }

fn notes.title(n: NewNote): Text { n.title }

fn notes.titleOf(j: Json): Result<Text, HttpError> { Ok(notes.title(Json.decode(j)?)) }

type Search = { q: Text, page: Option<Int> }

fn notes.search(req: Request): Result<Search, HttpError> { let s: Search = Request.decodeQuery(req)?; Ok(s) }

// A generic decoder passes its bound on.
fn notes.decodeAll<a: Decode>(js: List<Json>): Result<List<a>, HttpError> {
  List.fold(js, Ok([]), fn(acc: Result<List<a>, HttpError>, j: Json) => match acc {
    Ok(xs) => match Json.decode(j) { Ok(x) => Ok(List.append(xs, x)), Err(e) => Err(e) },
    Err(e) => Err(e),
  })
}

fn notes.owners(js: List<Json>): Result<List<Owner>, HttpError> { notes.decodeAll(js) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["notes.create", "notes.parse", "notes.titleOf", "notes.search", "notes.decodeAll", "notes.owners"]).await;
}

#[tokio::test]
async fn a_user_impl_of_decode_replaces_the_structural_one() {
    let mut cb = codebase().await;
    let src = r#"
opaque type Email = { address: Text } for email.make, Decode.Email

fn email.make(t: Text): Result<Email, Text> { if Text.contains(t, "@") { Ok(Email { address: t }) } else { Err("not an email address") } }

impl Decode<Email> {
  fn decode(j: Json): Result<Email, Text> {
    match Json.text(j) { Some(t) => email.make(t), None => Err("expected an email address") }
  }
}

fn email.read(j: Json): Result<Email, HttpError> { Json.decode(j) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["email.read"]).await;
    // A record that holds one uses it too, so nothing but `email.make` makes an Email.
    let src = "type Signup = { email: Email, others: List<Email> }
fn email.signup(req: Request): Result<Signup, HttpError> { Request.decode(req) }";
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["email.signup"]).await;
}

#[tokio::test]
async fn an_encode_returns_what_its_type_is_written_as() {
    let mut cb = codebase().await;
    let src = r#"
opaque type Token = { raw: Text } for token.of, Encode.Token
fn token.of(raw: Text): Token { Token { raw: raw } }
impl Encode<Token> { fn encode(t: Token): Text { t.raw } }

opaque type Day = { n: Int } for Encode.Day
impl Encode<Day> { fn encode(d: Day): Int { let n = d.n + 1; n } }

opaque type Flag = { on: Bool } for Encode.Flag
impl Encode<Flag> { fn encode(f: Flag): Bool { f.on } }

opaque type Point = { x: Int, y: Int } for Encode.Point
impl Encode<Point> { fn encode(p: Point): Json { Json.from([p.x, p.y]) } }

opaque type Box<a> = { of: a } for Encode.Box
impl<a: Encode> Encode<Box<a>> { fn encode(b: Box<a>): Json { Json.from(b.of) } }

type Card = { token: Token, box: Box<Day>, flags: List<Flag> }
fn written(c: Card): Text { Json.encode(c) }
fn any<a: Encode>(x: a): Response { Response.json(200, [x]) }
fn method(t: Token): Json { Encode.encode(t) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for (name, ret) in [("Token", "Text"), ("Day", "Int"), ("Flag", "Bool"), ("Point", "Json")] {
        let shown = view(&mut cb, &format!("Encode.{name}")).await;
        assert!(shown.contains(&format!("): {ret} {{")) && !shown.contains(&format!("Json.from({name}")), "{shown}");
    }
    round_trips(&mut cb, &["Encode.Token", "Encode.Day", "Encode.Flag", "Encode.Point", "Encode.Box", "written", "any", "method"]).await;
    // Only the three kinds of value that JSON has besides `Json` itself.
    let e = edit_err(&mut cb, "type P = { x: Int }\nimpl Encode<P> { fn encode(p: P): List<Int> { [p.x] } }").await;
    assert!(e.contains("S0323") && e.contains("`encode` returns what the value is written as: `Text`, `Int`, `Bool` or `Json`"), "{e}");
    let e = edit_err(&mut cb, "type P = { x: Int }\nimpl Encode<P> { fn encode(p: P): Text { p.x } }").await;
    assert!(e.contains("expected `Text`, found `Int`"), "{e}");
}

#[tokio::test]
async fn what_has_no_json_is_refused_and_says_what_to_write() {
    let mut cb = codebase().await;
    let types = "opaque type Token = { raw: Text } for tok\nfn tok(): Token { Token { raw: \"\" } }\ntype Holder = { token: Token, n: Int }\ntype Hook = { run: fn(Int) -> Int }";
    assert_eq!(edit(&mut cb, types).await, Ok(false));
    let own = "write `impl Encode<Token> { fn encode(x: Token): Text { ... } }`, and name it in the type's `for` list if it needs to see inside";
    for write in ["Json.from(x)", "Json.encode(x)", "Response.json(200, x)", "Request.withJson(Request.get(\"/\"), x)", "Encode.encode(x)"] {
        for ty in ["Token", "List<Token>", "Holder", "Option<Holder>", "Result<Int, Token>"] {
            let e = edit_err(&mut cb, &format!("fn f(x: {ty}): Unit {{ {write}; () }}")).await;
            assert!(e.contains("S0321") && e.contains("`Token` is opaque, so it has no structural `Encode`") && e.contains(own), "{write} of {ty}\n{e}");
        }
    }
    for (ty, why) in [
        ("Hook", "`Hook` has no `Encode`: it contains a function"),
        ("Secret<Text>", "a secret cannot be written as JSON; read it with `declassify(s, \\\"reason\\\")` first"),
        ("Response", "has no `Encode`"),
        ("Asset<Image>", "`Asset` is not data: write what you need of it, such as its name or its URL"),
    ] {
        let e = edit_err(&mut cb, &format!("fn f(x: {ty}): Json @Secret {{ Json.from(x) }}")).await;
        assert!(e.contains("S0321") && e.contains(why), "{ty}\n{e}");
    }
    // Code for any type has to ask for it.
    let e = edit_err(&mut cb, "fn f<a>(x: a): Json { Json.from([x]) }").await;
    assert!(e.contains("S0321") && e.contains("type parameter `a` has no `Encode` bound") && e.contains("`<a: Encode>`"), "{e}");
    // Nothing is written of the elements of an empty list.
    assert_eq!(edit(&mut cb, "fn f(): Json { Json.from([]) }").await, Ok(false));
}

#[tokio::test]
async fn what_cannot_be_compared_is_refused_and_says_what_to_do() {
    let mut cb = codebase().await;
    let types = r#"
opaque type Token = { raw: Text } for tok
fn tok(): Token { Token { raw: "" } }
type Holder = { token: Token, n: Int }
type Box<a> = Empty | Full(a)
type Hook = { run: fn(Int) -> Int }"#;
    assert_eq!(edit(&mut cb, types).await, Ok(false));
    let own = [
        ("==", "Eq", "write `impl Eq<Token> { fn eq(x: Token, y: Token): Bool { ... } }`, and name it in the type's `for` list if it needs to see inside"),
        ("!=", "Eq", "an opaque type says itself when two of `Token` are equal"),
        ("<", "Order", "write `impl Order<Token> { fn compare(x: Token, y: Token): Ordering { ... } }`, and name it"),
        (">=", "Order", "an opaque type says itself which of two `Token` comes first"),
    ];
    for (op, tr, says) in own {
        for ty in ["Token", "List<Token>", "Holder", "Option<Holder>", "Box<Token>", "Result<Int, Box<Token>>"] {
            let e = edit_err(&mut cb, &format!("fn f(x: {ty}, y: {ty}): Bool {{ x {op} y }}")).await;
            let what = format!("`Token` is opaque, so it has no structural `{tr}`");
            assert!(e.contains("S0321") && e.contains(&what) && e.contains(&format!("`{op}` needs `{tr}<Token>`")) && e.contains(says), "{op} of {ty}\n{e}");
        }
    }
    let secret = "compare a secret with a text by `Secret.equals(s, text)`";
    let function = "comes from a type's structure only for data: functions do not have it";
    let refused = [
        ("==", "Secret<Text>", secret),
        ("==", "Box<Secret<Int>>", secret),
        ("<", "Secret<Text>", "secrets cannot be shown, ordered or hashed"),
        ("==", "fn(Int) -> Int", function),
        ("!=", "List<Box<fn(Int) -> Int>>", function),
        ("==", "Hook", "`Hook` has no `Eq`: it contains a function"),
        ("==", "Option<Secret<Text>>", secret),
        ("<", "Option<Token>", "`Token` is opaque, so it has no structural `Order`"),
        ("==", "Router", "`Router` is not data: compare what it was made from, such as a name or a number"),
        ("<", "Response", "functions, requests and responses do not have it"),
        ("<", "Html", "`Html` is not data"),
    ];
    for (op, ty, why) in refused {
        let e = edit_err(&mut cb, &format!("fn f(x: {ty}, y: {ty}): Bool {{ x {op} y }}")).await;
        assert!(e.contains("S0321") && e.contains(why), "{op} of {ty}\n{e}");
    }
    // Code for any type has to ask for it.
    for (op, tr) in [("==", "Eq"), ("<", "Order")] {
        let e = edit_err(&mut cb, &format!("fn f<a>(x: a, y: a): Bool {{ [x] {op} [y] }}")).await;
        assert!(e.contains("S0321") && e.contains(&format!("type parameter `a` has no `{tr}` bound")) && e.contains(&format!("`<a: {tr}>`")), "{e}");
    }
    for (src, why) in [
        ("fn f(x: Option<Token>): Bool { x < None }", "`Token` is opaque, so it has no structural `Order`"),
        ("fn f(x: Option<Token>): Bool { let none = None; x == none }", "`Token` is opaque, so it has no structural `Eq`"),
        ("fn f(x: fn(Int) -> Option<Int>): Bool { x == Some }", function),
    ] {
        let e = edit_err(&mut cb, src).await;
        assert!(e.contains("S0321") && e.contains(why), "{src}\n{e}");
    }
    // Two sides of two types, and one of an Option.
    let e = edit_err(&mut cb, "fn f(x: Int, y: Text): Bool { x < y }").await;
    assert!(e.contains("S0302") && e.contains("`<` compares two values of the same type"), "{e}");
    let e = edit_err(&mut cb, "fn f(limit: Option<Int>): Bool { limit < 3 }").await;
    assert!(e.contains("S0302") && e.contains("as in `Option.withDefault(limit, 0) < 3`"), "{e}");

    // All of these can, and nothing has to say what an empty list is a list of.
    let fine = r#"
fn requests(a: Request, b: Request, x: Response, y: Response): Bool { a == b || x == y }
fn origins(a: Origin, b: Origin): Bool { a != b }
fn bytes(a: Bytes, b: Bytes): Bool { a < b || Hash.hash(a) == Hash.hash(b) || Show.show([a]) == "" }
fn data(a: Box<List<Bool>>, b: Box<List<Bool>>, j: Json, k: Json): Bool { a < b || a == b || j <= k }
fn empty(a: List<Int>): Bool { a == [] || Some([]) == None }
fn bounded<a: Eq, b: Order>(x: a, y: a, z: b): Bool { Full(x) == Full(y) || [z] < [] }
// These two ask only whether there is anything.
fn missing<a>(x: Option<a>, xs: List<a>): Bool { x == None || [] != xs }
fn missingAny(s: Option<Secret<Text>>, t: List<Token>, h: Option<Hook>): Bool { s != None || t == [] || None == h }
fn unknown(): Bool { let least = fn(a, b) => if a < b { a } else { b }; least(1, 2) == 1 }"#;
    assert_eq!(edit(&mut cb, fine).await, Ok(false));
}

#[tokio::test]
async fn a_type_whose_parts_need_each_other_without_end_needs_an_impl_of_its_own() {
    let mut cb = codebase().await;
    let src = r#"
type Ranked<a> = { items: List<a> }
impl<a: Show> Order<Ranked<a>> {
  fn compare(x: Ranked<a>, y: Ranked<a>): Ordering { Order.compare(Show.show(x.items), Show.show(y.items)) }
}
type Listed<a> = { items: List<a> }
impl<a: Order> Show<Listed<a>> { fn show(x: Listed<a>): Text { Int.toText(List.length(x.items)) } }
type Side<a> = { listed: Listed<a> }

// Each of the two alone is fine, also in a type that is inside itself.
type Tree = { ranked: Ranked<Tree>, n: Int }
type Row = { listed: Listed<Row>, n: Int }
fn trees(a: Tree, b: Tree): Ordering { Order.compare(a, b) }
fn rows(a: Row): Text { Show.show(a) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["trees", "rows"]).await;
    for (ty, of, why) in [
        ("type Node = { r: Ranked<Node>, l: Listed<Node> }", "Node", "its `Order` is made with its `Show`, which is made with its `Order`"),
        ("type Up<a> = { up: Option<Up<List<a>>>, r: Ranked<a> }", "Up<Int>", "there are types inside that are nested more than 32 deep"),
        ("type Rise<a> = { r: Ranked<Side<Rise<List<a>>>>, n: Int }", "Rise<Int>", "there are types inside that are nested more than 32 deep"),
    ] {
        let e = edit_err(&mut cb, &format!("{ty}\nfn f(x: {of}): Ordering {{ Order.compare(x, x) }}")).await;
        for part in ["S0323", &format!("`{of}` has no `Order` from its structure"), why, &format!("write `impl Order<{of}> {{ ... }}`")] {
            assert!(e.contains(part), "{ty}: {part}\n{e}");
        }
        // With it there is one.
        let own =
            format!("{ty}\nimpl Order<{of}> {{ fn compare(_a: {of}, _b: {of}): Ordering {{ Equal }} }}\nfn f(x: {of}): Ordering {{ Order.compare(x, x) }}");
        assert_eq!(edit(&mut cb, &own).await, Ok(false), "{ty}");
    }
}

#[tokio::test]
async fn bad_decodes_say_what_to_write() {
    let mut cb = codebase().await;
    assert_eq!(edit(&mut cb, "type Note = { title: Text }\nopaque type Token = { t: Text } for tok\nfn tok(): Token { Token { t: \"\" } }").await, Ok(false));
    // Nothing says which record: the annotation is the fix.
    let e = edit_err(&mut cb, "fn a(req: Request): Result<Text, HttpError> { let x = Request.decode(req)?; Ok(\"x\") }").await;
    assert!(
        e.contains("S0324") && e.contains("cannot tell which `Decode` impl `Request.decode` uses") && e.contains("let body: NewNote = Request.decode(req)?;"),
        "{e}"
    );
    let e = edit_err(&mut cb, "fn a(req: Request): Result<Text, HttpError> { let x = Request.decode(req)?; Ok(x.title) }").await;
    assert!(e.contains("S0308") && e.contains("decodes into the type the caller wants back"), "{e}");
    let e = edit_err(&mut cb, "fn a(j: Json): Text { match Json.decode(j) { Ok(n) => n.title, Err(e) => e.message } }").await;
    assert!(e.contains("S0308") && e.contains("`Json.decode` decodes into the type the caller wants back"), "{e}");
    // Not data.
    let e = edit_err(&mut cb, "type F = { f: fn(Int) -> Int }\nfn a(j: Json): Result<F, HttpError> { Json.decode(j) }").await;
    assert!(e.contains("S0321") && e.contains("`F` has no `Decode`: it contains a function"), "{e}");
    let e = edit_err(&mut cb, "fn a(j: Json): Result<Request, HttpError> { Json.decode(j) }").await;
    assert!(e.contains("S0321") && e.contains("has no `Decode`"), "{e}");
    // An opaque type is built only by the functions it names.
    let e = edit_err(&mut cb, "type Wrapped = { token: Token }\nfn a(j: Json): Result<Wrapped, HttpError> { Json.decode(j) }").await;
    assert!(e.contains("`Token` is opaque, so it has no structural `Decode`") && e.contains("without the functions the type names"), "{e}");
    // A query parameter is text.
    let e = edit_err(&mut cb, "type S = { q: Text, tags: List<List<Text>> }\nfn a(req: Request): Result<S, HttpError> { Request.decodeQuery(req) }").await;
    assert!(e.contains("`S` has no `Form`") && e.contains("a query parameter is text") && e.contains("`tags: List<List<Text>>`"), "{e}");
}

/// A field of a form or a query is a text, a number, yes or no, or what `Decode` reads from one. A
/// list has several of them.
#[tokio::test]
async fn a_form_has_fields_that_are_read_from_a_text_or_a_number() {
    let mut cb = codebase().await;
    let types = r#"
opaque type Day = { n: Int } for Decode.Day
impl Decode<Day> { fn decode(j: Json): Result<Day, Text> { match Json.int(j) { Some(n) => Ok(Day { n: n }), None => Err("no day") } } }
type Kind = New | Used
type Size = Small | Of(Int)
type Point = { x: Int, y: Int }
opaque type Token = { raw: Text } for token.of
fn token.of(raw: Text): Token { Token { raw: raw } }

// One for every `Upto`, one that needs more of what is inside, and one that reads a whole form.
type Upto<a> = { most: a }
impl<a: Decode + Order> Decode<Upto<a>> { fn decode(j: Json): Result<Upto<a>, Text> { let of: a = Decode.decode(j)?; Ok(Upto { most: of }) } }
type Line<a> = { of: a }
impl<a: Form> Decode<Line<a>> { fn decode(j: Json): Result<Line<a>, Text> { let of: a = Form.fromForm(j)?; Ok(Line { of: of }) } }
type Span<a> = { from: a, until: Option<a> }

// What these are written as is no text.
type Level = Low | High
impl Encode<Level> { fn encode(_l: Level): Json { Json.object([], []) } }
impl Decode<Level> { fn decode(j: Json): Result<Level, Text> { if Json.keys(j) == [] { Ok(Low) } else { Err("no level") } } }
opaque type Bag = { items: List<Text> } for Encode.Bag, Decode.Bag
impl Encode<Bag> { fn encode(b: Bag): Json { Json.from(b.items) } }
impl Decode<Bag> { fn decode(j: Json): Result<Bag, Text> { let items: List<Text> = Decode.decode(j)?; Ok(Bag { items: items }) } }
"#;
    assert_eq!(edit(&mut cb, types).await, Ok(false));
    let fine = r#"
type Find = { q: Text, n: Option<Int>, day: Day, or: Option<Day>, kind: Kind, was: Option<Kind>, sold: Option<Bool>, most: Upto<Int>, tags: List<Text>, days: List<Day>, kinds: List<Kind> }
type Ends = { span: Line<Span<Day>>, few: Upto<Upto<Int>> }
fn byQuery(req: Request): Result<Find, HttpError> { Request.decodeQuery(req) }
fn byBody(f: FormBody<Span<Kind>>): Text { "" }
fn byBoxes(f: FormBody<Find>): Int { List.length(f.value.days) }
fn byPath(p: Path<Span<Day>>): Text { "" }
fn all(): Router { Router.routes([Route.post("/", byBody), Route.get("/:from/:until", byPath)]) }
fn ends(j: Json): Result<Ends, Text> { Form.fromForm(j) }
fn plain(j: Json): Result<Span<Text>, Text> { Form.fromForm(j) }
fn passed<a: Form>(j: Json): Result<a, Text> { Form.fromForm(j) }
fn through(j: Json): Result<Span<Day>, Text> { passed(j) }
"#;
    assert_eq!(edit(&mut cb, fine).await, Ok(false));
    round_trips(&mut cb, &["byQuery", "all", "ends", "plain", "through"]).await;

    // Each field that is none of these is named, and why a closed type can't be read.
    for (ty, notes) in [
        ("Point", &["`f: Point`"][..]),
        ("Size", &["`f: Size`"]),
        ("Option<Option<Day>>", &["`f: Option<Option<Day>>`"]),
        // None is an empty list, and a list has no holes.
        ("Option<List<Kind>>", &["`f: Option<List<Kind>>`"]),
        ("List<Option<Day>>", &["`f: List<Option<Day>>`"]),
        ("List<List<Text>>", &["`f: List<List<Text>>`"]),
        ("List<Size>", &["`f: List<Size>`"]),
        ("List<Token>", &["`f: List<Token>`", "would build `Token` without the functions the type names"]),
        ("Json", &["`f: Json`"]),
        ("Bag", &["`f: Bag`"]),
        ("Option<Level>", &["`f: Option<Level>`"]),
        ("Option<Token>", &["`f: Option<Token>`", "would build `Token` without the functions the type names"]),
    ] {
        let e = edit_err(&mut cb, &format!("type F = {{ f: {ty}, day: Day }}\nfn a(req: Request): Result<F, HttpError> {{ Request.decodeQuery(req) }}")).await;
        for part in notes {
            assert!(e.contains(part) && !e.contains("`day: Day`"), "{ty}: {part}\n{e}");
        }
        assert_eq!(e.contains("without the functions the type names"), ty.contains("Token"), "{ty}\n{e}");
    }
    let e = edit_err(&mut cb, "type F = { f: Size }\nfn a(b: FormBody<F>): Text { \"\" }\nfn r(): Route { Route.post(\"/\", a) }").await;
    let each = "each is a Text, an Int, a Bool, a type whose constructors take no arguments, one with an `impl Decode` such as `std.Date`, or an Option";
    for part in ["a form field is text", &format!("{each} or a List of one of these")] {
        assert!(e.contains(part), "{part}\n{e}");
    }
    // A path has one text for each of its names.
    let e = edit_err(
        &mut cb,
        "type F = { kinds: List<Kind>, day: Option<Day> }\nfn a(p: Path<F>): Text { \"\" }\nfn r(): Route { Route.get(\"/:kinds/:day\", a) }",
    )
    .await;
    for part in ["so these fields cannot come from one: `kinds: List<Kind>`", &format!("{each} of one of these")] {
        assert!(e.contains(part), "{part}\n{e}");
    }
    // What a function is generic over can be anything.
    let e = edit_err(&mut cb, "fn a<k: Decode>(j: Json): Result<Span<k>, Text> { Form.fromForm(j) }").await;
    assert!(e.contains("`from: k` and `until: Option<k>`"), "{e}");
    // One that is made with itself has no end.
    let e = edit_err(&mut cb, "type Node = { n: Int, l: Line<Node> }\nfn a(j: Json): Result<Node, Text> { Form.fromForm(j) }").await;
    for part in ["S0323", "`Node` has no `Form` from its structure", "its `Form` is made with its `Decode`, which is made with its `Form`"] {
        assert!(e.contains(part), "{part}\n{e}");
    }
}

#[tokio::test]
async fn an_effect_and_a_trait_have_no_parameter_for_effects() {
    let mut cb = codebase().await;
    for src in [
        "effect Run<e> { fn run(f: fn() -> Int / {e}): Int }",
        "effect Run<e> { fn next(): fn() -> Int / {e} }",
        "trait Go<e> { fn go(x: Int, f: fn() -> Int / {e}): Int }",
    ] {
        let e = edit_err(&mut cb, src).await;
        assert!(e.contains("S0311") && e.contains("`e` can't stand for effects here"), "{src}: {e}");
    }
    // The type arguments of a local effect are types.
    let src = r#"
type Step<a, x> = { run: fn(a) -> a / {Fail<x>} }

fn go(s: Step<Int, Text>): Int / {Fail<Text>} { s.run(1) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
}

#[tokio::test]
async fn routers_are_values_whose_handlers_guards_and_layers_have_a_routers_shape() {
    let mut cb = codebase().await;
    let src = r#"
type Account = { name: Text }

fn app.caller(req: Request): Result<Account, HttpError> { Ok(Account { name: "ann" }) }
fn app.logged<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {Log, e} { Log.info(Request.path(req)); next(req) }
fn app.home(req: Request): Text { "home" }
fn app.me(a: Account, req: Request): Account / {Db} { a }

fn app.router(): Router {
  Router.fallback(
    Router.layer(Router.routes([
      Route.get("/", app.home),
      Route.any("/files/*path", app.home),
      Router.nest("/api", Router.routes([Route.with(app.caller, Router.routes([Route.get("/me", app.me)]))])),
    ]), app.logged),
    app.home,
  )
}
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    // A router function is pure: naming handlers that perform effects performs none.
    assert!(view(&mut cb, "app.router").await.contains("fn app.router(): Router {"));
    round_trips(&mut cb, &["app.router", "app.logged"]).await;

    // A handler takes a guard's value, then parameters an extractor fills.
    let e = edit_err(&mut cb, "fn bad(id: Text, n: Int): Text { id }\nfn r(): Router { Router.routes([Route.get(\"/x/:id\", bad)]) }").await;
    assert!(
        e.contains("`fn(Text, Int) -> Text` is not a handler a router can call")
            && e.contains("`Route.get` needs `Handler<fn(Text, Int) -> Text>`")
            && e.contains("parameter 2 is `Int`, which no extractor fills"),
        "{e}"
    );
    let e = edit_err(&mut cb, "fn g(t: Text): Result<Text, HttpError> { Ok(t) }\nfn r(): Router { Router.routes([Route.with(g, Router.routes([]))]) }").await;
    assert!(e.contains("is not a guard a router can call"), "{e}");
    // A layer takes the request and what comes next.
    let e = edit_err(&mut cb, "fn l(req: Request): Response { Response.ok(\"x\") }\nfn r(): Router { Router.layer(Router.routes([]), l) }").await;
    assert!(e.contains("expected `fn(Request, fn(Request) -> Response) -> Response`, found `fn(Request) -> Response`"), "{e}");
    // A Route is not a Router: a list of routes becomes one with Router.routes.
    let e = edit_err(&mut cb, "fn h(req: Request): Text { \"x\" }\nfn r(): Router { Route.get(\"/\", h) }").await;
    assert!(e.contains("expected `Router`, found `Route`"), "{e}");
    // Router<c>: routes whose handlers take a guard's value are a Router<c> until a guard
    // passes one on; with none, or the wrong one, the checker says so.
    let e = edit_err(&mut cb, "fn r(): Router { Router.routes([Route.get(\"/me\", app.me)]) }").await;
    assert!(e.contains("expected `Router`, found `Router<Account>`") && e.contains("put them under a guard that passes on `Account`"), "{e}");
    let e = edit_err(
        &mut cb,
        "fn g(req: Request): Result<Int, HttpError> { Ok(1) }\nfn r(): Router { Router.routes([Route.with(g, Router.routes([Route.get(\"/me\", app.me)]))]) }",
    )
    .await;
    assert!(e.contains("expected `Account`, found `Int`") || e.contains("expected `Int`, found `Account`"), "{e}");
    assert_eq!(edit(&mut cb, "fn app.signedIn(): Router<Account> { Router.routes([Route.get(\"/me\", app.me)]) }").await, Ok(false));
    assert!(view(&mut cb, "app.signedIn").await.contains("fn app.signedIn(): Router<Account> {"));
    round_trips(&mut cb, &["app.signedIn"]).await;
}

#[tokio::test]
async fn a_trait_is_told_from_the_value_that_it_is_for() {
    let mut cb = codebase().await;
    let form = "`Form` is a trait, and a `Form<NewBook>` its impl for `NewBook`, not a `NewBook`";
    let sent = "a handler gets a form that was sent as `FormBody<NewBook>`, and the `NewBook` is its `value`";
    let json = "a handler gets JSON that was sent as `Body<NewBook>`, and the `NewBook` is its `value`";
    for (code, says) in [
        ("fn add(form: Form<NewBook>): Text { form.title }", [form, sent]),
        ("fn add(form: Form<NewBook>): Text { form.value.title }", [form, sent]),
        ("fn add(form: Form<NewBook>): Text { titleOf(form) }", [form, sent]),
        ("fn add(form: Form<NewBook>): Text { \"\" }\nfn r(): Router { Router.routes([Route.post(\"/books\", add)]) }", [form, sent]),
        (
            "fn add(req: Request, form: Form<NewBook>): Text { \"\" }\nfn r(): Router { Router.routes([Route.post(\"/books\", add)]) }",
            ["parameter 2 is `Form<NewBook>`, which no extractor fills", sent],
        ),
        ("fn add(book: Decode<NewBook>): Text { titleOf(book) }", ["`Decode` is a trait", json]),
        ("fn add(book: Show<NewBook>): Text { book.title }", ["`Show` is a trait", "to take a `NewBook`, write `NewBook`"]),
    ] {
        let e = edit_err(&mut cb, &format!("type NewBook = {{ title: Text }}\nfn titleOf(b: NewBook): Text {{ b.title }}\n{code}")).await;
        assert!(says.iter().all(|s| e.contains(s)), "{code}: {e}");
    }
    // What the impl itself has can still be used.
    assert_eq!(edit(&mut cb, "fn shown(x: Show<Int>): Text { x.show(1) }").await, Ok(false));
}

/// What stands at the place of an error in `src`, with its code and message.
fn placed(src: &str, e: &serde_json::Value) -> String {
    let at = |p: &serde_json::Value| (p["line"].as_u64().unwrap() as usize, p["col"].as_u64().unwrap() as usize);
    let ((line, from), (_, to)) = (at(&e["span"]["start"]), at(&e["span"]["end"]));
    let line: Vec<char> = src.lines().nth(line - 1).unwrap().chars().collect();
    format!("{} {} [{}]", e["id"].as_str().unwrap(), e["message"].as_str().unwrap(), line[from - 1..to - 1].iter().collect::<String>())
}

#[tokio::test]
async fn a_type_is_not_in_an_effect_of_its_own_functions() {
    let mut cb = codebase().await;
    // Until it was refused, `Loop` was the version before in there, so each edit made a new one.
    assert_eq!(edit(&mut cb, "type Loop = { run: fn() -> Int }\ntype Step = Stop").await, Ok(false));
    for (src, says) in [
        ("type Loop = { run: fn() -> Int / {Fail<Loop>} }", "S0310 `Loop` can't name itself in an effect [Loop]"),
        ("type Step = Stop | Go(fn(Int) -> Option<Step> / {Db, Fail<List<Step>>})", "S0310 `Step` can't name itself in an effect [Step]"),
        ("type New<a> = {\n  next: fn(a) -> Int / {Clock, Fail<New<a>>}\n}", "S0310 `New` can't name itself in an effect [New<a>]"),
    ] {
        assert_eq!(placed(src, &refused(&mut cb, src).await), says);
    }
    // Beside the effect it is what it always is.
    let src = "type Loop = { run: fn(Loop) -> Option<Loop> / {Fail<Text>} }";
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    assert_eq!(edit(&mut cb, src).await, Ok(true));
}

#[tokio::test]
async fn a_name_that_an_edit_writes_is_never_the_version_before() {
    let mut cb = codebase().await;
    let before = "effect Ask { fn ask(): Int }\ntrait Loud<a> { fn loud(x: a): Text }\ntype Part = { n: Int }\n\
        type shop.Loop = { n: Int }\ntype shop.Money = { cents: Int }\ntype shop.Price = { of: shop.Money }";
    assert_eq!(edit(&mut cb, before).await, Ok(false));
    // Only a type can be a part of itself.
    for (src, says) in [
        ("effect Ask { fn ask(): Int, fn run(f: fn() -> Int / {Ask}): Int }", "S0310 `Ask` can't name itself [Ask]"),
        ("trait Loud<a> { fn loud(x: a): Text, fn with(x: a, l: List<Loud<a>>): Text }", "S0310 `Loud` can't name itself [Loud<a>]"),
        ("signal Part: Option<Part>", "S0310 `Part` can't name itself [Part]"),
        ("use shop.{Loop}\ntype shop.Loop = { run: fn() -> Int / {Fail<Loop>} }", "S0310 `shop.Loop` can't name itself in an effect [Loop]"),
    ] {
        assert_eq!(placed(src, &refused(&mut cb, src).await), says);
    }
    // Under the short name of a `use` line it is itself too, and its own text gives the same type.
    let short = "use shop.{Loop}\ntype shop.Loop = { next: Option<Loop>, n: Int }";
    assert_eq!(edit(&mut cb, short).await, Ok(false));
    round_trips(&mut cb, &["shop.Loop"]).await;
    // One that is named so comes first, like one that is named in full.
    let short = "use shop.{Money}\ntype shop.Price = { of: Money<Int> }\ntype shop.Money<a> = { cents: a }";
    assert_eq!(edit(&mut cb, short).await, Ok(false));
    round_trips(&mut cb, &["shop.Price"]).await;
    let ring = "use shop.{Money}\ntype shop.Price = { of: Money }\ntype shop.Money = { price: Option<shop.Price> }";
    let e = edit_err(&mut cb, ring).await;
    assert!(e.contains("S0310") && e.contains("`shop.Price` and `shop.Money` refer to each other"), "{e}");
}

/// Each sort of thing that a name can stand for, and code that uses it.
const SORTS: [(&str, &[&str]); 9] = [
    ("type Thing = { n: Int }", &["fn usesThing(x: Thing): Int { x.n }", "type HasThing = { of: Thing }"]),
    (
        "type Thing = LowThing | HighThing(Int)",
        &["fn usesThing(x: Thing): Thing { x }", "fn usesThing(): Int { match HighThing(1) { HighThing(n) => n, LowThing => 0 } }"],
    ),
    ("effect Thing { fn op(): Int }", &["fn usesThing(): Int / {Thing} { Thing.op() }", "type HasThing = { run: fn() -> Int / {Thing} }"]),
    ("trait Thing<a> { fn m(x: a): Int }", &["fn usesThing<a: Thing>(x: a): Int { Thing.m(x) }", "impl Thing<Int> { fn m(x: Int): Int { x } }"]),
    ("origin Thing = \"https://api.example.com\"", &["fn usesThing(): Origin { Thing }", "type HasThing = { get: fn() -> Text / {Net<Thing>} }"]),
    ("signal Thing: Int", &["fn usesThing(): Signal<Int> { Thing }"]),
    (
        "table Thing: Table<Int, Text>",
        &["fn usesThing(): Option<Text> / {Db<Thing>} { Table.get(Thing, 1) }", "type HasThing = { get: fn() -> Text / {Db<Thing>} }"],
    ),
    ("fn Thing(n: Int): Int { n }", &["fn usesThing(): Int { Thing(1) }"]),
    ("test Thing { 1 == 1 }", &[]),
];

#[tokio::test]
async fn code_uses_a_name_as_what_the_edit_makes_it() {
    let mut cb = codebase().await;
    let mut accepted = vec![];
    for (i, (was, uses)) in SORTS.iter().enumerate() {
        for (j, (now, _)) in SORTS.iter().enumerate().filter(|(j, _)| *j != i) {
            let named = |text: &str| text.replace("Thing", &format!("Thing{i}{j}"));
            assert_eq!(edit(&mut cb, &named(was)).await, Ok(false));
            for code in *uses {
                // What is accepted uses the new one, so that its text means the same.
                if edit(&mut cb, &named(&format!("{now}\n{code}"))).await.is_ok() {
                    let name = code.split(['(', '<', ' ']).nth(1).unwrap();
                    round_trips(&mut cb, &[&named(name)]).await;
                    accepted.push(*code);
                }
            }
        }
    }
    // A record or one of several can be the type of the same things.
    assert_eq!(accepted, ["type HasThing = { of: Thing }", "fn usesThing(x: Thing): Thing { x }"]);
    // As long as the name is what it was, all this code is right.
    for (i, (now, uses)) in SORTS.iter().enumerate() {
        for (j, code) in uses.iter().enumerate() {
            let src = format!("{now}\n{code}").replace("Thing", &format!("Same{i}{j}"));
            assert_eq!(edit(&mut cb, &src).await, Ok(false), "{src}");
        }
    }
}

#[tokio::test]
async fn only_a_type_is_the_type_of_something() {
    let mut cb = codebase().await;
    let declared = "signal picked: List<Int>\norigin Api = \"https://api.example.com\"\ntrait Area<a> { fn area(x: a): Int }\ntype U = { a: Int }\ntable users: Table<Text, U>";
    assert_eq!(edit(&mut cb, declared).await, Ok(false));
    for (src, says, help) in [
        ("fn f(x: picked): Int { 1 }", "S0202 `picked` is a signal, not a type [picked]", "the type of `picked` is `Signal<List<Int>>`"),
        ("type T = { a: Int, b: Option<picked> }", "S0202 `picked` is a signal, not a type [picked]", "the type of `picked` is `Signal<List<Int>>`"),
        ("fn f(): Api { Api }", "S0202 `Api` is an origin, not a type [Api]", "the type of `Api` is `Origin`"),
        ("fn f(x: Area): Int { 1 }", "S0202 `Area` is a trait, not a type [Area]", "take a type parameter, as in `fn f<a: Area>(x: a)`"),
        ("fn f(xs: List<users>): Int { 1 }", "S0202 `users` is a table, not a type [users]", "the type of a table is what its declaration says"),
        ("fn f(xs: List<Show>): Int { 1 }", "S0202 `Show` is a trait, not a type [Show]", "take a type parameter, as in `fn f<a: Show>(x: a)`"),
    ] {
        let e = refused(&mut cb, src).await;
        assert_eq!(placed(src, &e), says);
        assert!(e["help"][0]["message"].as_str().unwrap().contains(help), "{e}");
    }
    for effect in ["Db", "Fail<Text>"] {
        let e = refused(&mut cb, &format!("fn f(x: {effect}): Int {{ 1 }}")).await;
        assert!(e["id"] == "S0330" && e["message"].as_str().unwrap().ends_with("is an effect, not a type"), "{e}");
    }
    assert_eq!(edit(&mut cb, "fn f(): Origin { Api }\nfn g(): Signal<List<Int>> { picked }\nfn h(x: Area<Int>): Int { x.area(1) }").await, Ok(false));
}

#[tokio::test]
async fn text_interpolation_checks_and_prints_back_as_written() {
    let mut cb = codebase().await;
    let src = r#"
type Money = { cents: Int }

impl ToText<Money> {
  fn toText(m: Money): Text { "$" ++ Int.toText(m.cents / 100) }
}

fn greet(name: Text, n: Int): Text { "Hi ${name}, ${n} left: ${n > 1}" }

fn price(m: Money): Text { "costs ${m}, not \${m}" }

fn nested(xs: List<Int>): Text { "${"n=${List.length(xs)}"}!" }

fn plain(): Text { "a ${"$"}{b} and \${c}" }

fn byHand(n: Int): Text { "n: " ++ Text.of(n) }

fn mixed(x: Text, n: Int): Text { x ++ "${n}" }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    assert!(view(&mut cb, "greet").await.contains(r#""Hi ${name}, ${n} left: ${n > 1}""#), "{}", view(&mut cb, "greet").await);
    assert!(view(&mut cb, "price").await.contains(r#""costs ${m}, not \${m}""#), "{}", view(&mut cb, "price").await);
    // A hand-written chain of the same shape is the same code, so it prints as text too.
    assert!(view(&mut cb, "byHand").await.contains(r#""n: ${n}""#), "{}", view(&mut cb, "byHand").await);
    round_trips(&mut cb, &["greet", "price", "nested", "plain", "byHand", "mixed"]).await;
    // Code without `${` keeps the hash it always had: `++` and literals are unchanged.
    let before = view(&mut cb, "mixed").await;
    assert!(before.contains(r#"x ++ "${n}""#), "{before}");
}

/// An element that is made with calls can have what markup refuses.
#[tokio::test]
async fn what_markup_refuses_prints_as_the_calls() {
    let mut cb = codebase().await;
    let src = r#"
fn named(): Html { Html.el("p", [Html.attr("className", "a")], [Html.text("x")]) }

fn twice(): Html { Html.el("p", [Html.attr("id", "a"), Html.attr("ID", "b")], [Html.text("x")]) }

fn dollar(): Html { Html.el("p", [Html.attr("title", "costs \${n}")], [Html.text("\${n}")]) }

fn around(): Html { <div>{twice()}<b>{Html.el("i", [Html.attr("htmlFor", "a")], [])}</b></div> }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for (name, has) in [("named", r#"Html.attr("className", "a")"#), ("twice", r#"Html.attr("ID", "b")"#), ("dollar", r#"<p title={"costs \${n}"}>"#)] {
        let text = view(&mut cb, name).await;
        assert!(text.contains(has), "{text}");
    }
    round_trips(&mut cb, &["named", "twice", "dollar", "around"]).await;
}

#[tokio::test]
async fn text_interpolation_says_what_it_cannot_show() {
    let mut cb = codebase().await;
    let none = edit_err(&mut cb, r#"fn f(who: Option<Text>): Text { "hi ${who}" }"#).await;
    assert!(none.contains("ToText") && none.contains("None shows"), "{none}");
    let rec = edit_err(&mut cb, "type P = { name: Text }\nfn f(p: P): Text { \"hi ${p}\" }").await;
    assert!(rec.contains("impl ToText<P>"), "{rec}");
    let open = edit_err(&mut cb, "fn f(n: Int): Text { \"hi ${n\" }").await;
    assert!(open.contains("never closed") || open.contains("expected"), "{open}");
}

#[tokio::test]
async fn a_pipe_runs_as_the_call_and_prints_back_as_a_pipe() {
    let mut cb = codebase().await;
    let src = r#"
fn double(n: Int): Int { n * 2 }

fn add(a: Int, b: Int): Int { a + b }

fn chain(xs: List<Int>): Text { xs |> List.map(double) |> List.filter(fn(n: Int) => n > 2) |> List.length |> Int.toText }

fn loose(a: Int, b: Int): Int { a + b |> add(1) |> double }

fn tries(t: Text): Option<Int> { let n = t |> Text.toInt?; Some(n |> add(1)) }

fn inText(n: Int): Text { "got ${n |> double}" }

fn lam(n: Int): Int { n |> (fn(x: Int) => x + 1) }

fn operand(n: Int): Int { (n |> double) + 1 }

fn nested(xs: List<Int>): Int { List.length(List.map(xs, double)) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for (name, want) in [
        ("chain", "xs |> List.map(double) |> List.filter(fn(n: Int) => n > 2) |> List.length |> Int.toText"),
        ("loose", "a + b |> add(1) |> double"),
        ("tries", "let n = t |> Text.toInt?;"),
        ("inText", "\"got ${n |> double}\""),
        ("lam", "n |> (fn(x: Int) => x + 1)"),
        ("operand", "(n |> double) + 1"),
        // Nested calls stay nested calls: nothing is turned into a pipe.
        ("nested", "List.length(List.map(xs, double))"),
    ] {
        let v = view(&mut cb, name).await;
        assert!(v.contains(want), "{name} printed as\n{v}");
    }
    round_trips(&mut cb, &["chain", "loose", "tries", "inText", "lam", "operand", "nested"]).await;
    // The pipe is kept as written, so the same call written both ways is two versions.
    assert_eq!(edit(&mut cb, "fn nested(xs: List<Int>): Int { xs |> List.map(double) |> List.length }").await, Ok(false));
}

#[tokio::test]
async fn more_sugar_checks_and_prints_back_as_written() {
    let mut cb = codebase().await;
    let src = r#"
type Person = { name: Text, age: Int, city: Text }

fn names(ps: List<Person>): List<Text> { List.map(ps, fn(p) => p.name) }

fn total(xs: List<Int>): Int { List.fold(xs, 0, fn(acc, x) => acc + x) }

fn piped(ps: List<Person>): Int { ps |> List.map(fn(p) => p.age) |> List.length }

fn ageOf(ps: List<Person>, n: Text): Int {
  let Some(p) = List.get(List.filter(ps, fn(q) => q.name == n), 0) else { 0 };
  let { name, age: years } = p;
  years + Text.length(name)
}

fn check(n: Int): Result<Int, Text> { if n > 10 { Err("big") } else { Ok(n) } }

fn parsed(t: Text): Text {
  let Some(n) = Text.toInt(t) else { "not a number" };
  let Ok(v) = check(n) else { "too big" };
  "ok ${v}"
}

fn body(): Text {
  """
    {"name": "Ada"}
    line two \n ${x}
  """
}

fn one(): Text { """say "hi" """ }

fn make(name: Text, age: Int): Person { Person { name, age, city: "Oslo" } }

fn moved(p: Person, city: Text): Person { Person { city, ..p } }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for (name, want) in [
        ("names", "List.map(ps, fn(p) => p.name)"),
        ("total", "fn(acc, x) => acc + x"),
        ("piped", "ps |> List.map(fn(p) => p.age) |> List.length"),
        ("ageOf", "let Some(p) = List.get(List.filter(ps, fn(q) => q.name == n), 0) else {"),
        ("ageOf", "let { name, age: years } = p;"),
        ("parsed", "let Ok(v) = check(n) else {"),
        ("body", "  \"\"\"\n    {\"name\": \"Ada\"}\n    line two \\n ${x}\n  \"\"\""),
        ("one", "\"\"\"say \"hi\" \"\"\""),
        ("make", "Person { age, city: \"Oslo\", name }"),
        ("moved", "Person { city, ..p }"),
    ] {
        let v = view(&mut cb, name).await;
        assert!(v.contains(want), "{name} printed as\n{v}");
    }
    round_trips(&mut cb, &["names", "total", "piped", "ageOf", "parsed", "body", "one", "make", "moved"]).await;
}

#[tokio::test]
async fn a_type_can_have_the_name_of_a_built_in_trait_or_effect() {
    let mut cb = codebase().await;
    let src = r#"
type Order = { id: Text, total: Int }

type Show = { title: Text }

type Fail = { why: Text }

impl Order<Order> { fn compare(a: Order, b: Order): Ordering { Order.compare(a.total, b.total) } }

impl byId: Order<Order> { fn compare(a: Order, b: Order): Ordering { Order.compare(a.id, b.id) } }

fn less(a: Order, b: Order): Bool { a < b }

fn most<a: Order + Show>(xs: List<a>): Text { Show.show(List.max(xs)) }

fn title(s: Show): Text { most([s.title]) }

fn refuse(f: Fail): Int / {Fail<Text>} { Fail.fail(f.why) }

fn refused(f: Fail): Text { handle { refuse(f); "" } with Fail { fail(why) => why } }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["Order", "Order.Order", "byId", "less", "most", "title", "refuse", "refused"]).await;
    // A trait and an effect of your own still come first.
    assert_eq!(edit(&mut cb, "trait Hash<a> { fn short(x: a): Text }\nimpl Hash<Show> { fn short(s: Show): Text { s.title } }").await, Ok(false));
    let e = edit_err(&mut cb, "impl Hash<Fail> { fn hash(f: Fail): Int { 1 } }").await;
    assert!(e.contains("S0323") && e.contains("short"), "{e}");
    // And another kind of thing is still none.
    let e = edit_err(&mut cb, "type Row = { n: Int }\nimpl Row<Row> { fn compare(a: Row, b: Row): Ordering { Equal } }").await;
    assert!(e.contains("S0320") && e.contains("`Row` is a type, not a trait"), "{e}");
}

#[tokio::test]
async fn the_fix_for_a_misspelt_trait_goes_where_its_name_is() {
    let mut cb = codebase().await;
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let src = |show: &str| {
        format!(
            "type Point = {{ x: Int }}\nimpl {show}<Point> {{ fn show(p: Point): Text {{ \"\" }} }}\nimpl short: {show}<Point> {{ fn show(p: Point): Text {{ \".\" }} }}\nfn shown<a: Eq + {show}>(x: a): Text {{ Show.show(x) }}\n"
        )
    };
    let fixed = cb.fix_source(&ns, &src("Shw"), &FixOptions { maybe: true, ..Default::default() }).await.unwrap();
    assert_eq!(fixed.source, src("Show"));
}

#[tokio::test]
async fn a_question_mark_comes_before_else_and_with() {
    let mut cb = codebase().await;
    let src = r#"
effect Ask { fn ask(): Int }

fn asked(n: Int): Result<Int, Text> / {Ask} { if n > 0 { Ok(n + Ask.ask()) } else { Err("low") } }

fn found(r: Result<Option<Int>, Text>): Result<Int, Text> { let Some(n) = r? else { Err("none") }; Ok(n) }

fn answered(n: Int): Result<Int, Text> { Ok(handle asked(n)? with Ask { ask() => resume(1) }) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["asked", "found", "answered"]).await;
    // One that touches a name is still a hole, and what is missing is named after the `?`.
    assert_eq!(edit(&mut cb, "fn later(n: Int): Int { n + ?rest }").await, Ok(false));
    for (src, says) in [
        ("fn f(n: Int): Int { n ?rest }", "expected `;` or `}` after this expression, found `?`"),
        ("fn f(r: Option<Int>): Option<Int> { let a = r? let b = 1; Some(a + b) }", "found `let`"),
    ] {
        let e = edit_err(&mut cb, src).await;
        assert!(e.contains(says), "{src}: {e}");
    }
}

#[tokio::test]
async fn a_lambda_without_types_needs_somewhere_to_learn_them() {
    let mut cb = codebase().await;
    let err = edit_err(&mut cb, "fn bad(): Int { let f = fn(x) => x; 1 }").await;
    assert!(err.contains("cannot tell the type of parameter `x`"), "{err}");
    // Used in the body, the parameter's type is found there.
    assert_eq!(edit(&mut cb, "fn fine(): Int { let f = fn(x) => x + 1; f(2) }").await, Ok(false));
}

#[tokio::test]
async fn reading_inside_a_secret_with_your_own_function_is_declassifying() {
    let mut cb = codebase().await;
    // Secret.map hands the value to the program's function: a prefix compared with
    // Secret.equals would read the secret a character at a time. So it performs Declassify.
    let e = edit_err(&mut cb, "fn guess(s: Secret<Text>): Bool { Secret.equals(Secret.map(s, fn(t: Text) => Text.substring(t, 0, 1)), \"a\") }").await;
    assert!(e.contains("Declassify"), "{e}");
    assert_eq!(edit(&mut cb, "fn openly(s: Secret<Text>): Secret<Text> / {Declassify} { Secret.map(s, fn(t: Text) => Text.trim(t)) }").await, Ok(false));
    // Picking a field of sealed JSON runs no program code, so it needs nothing.
    assert_eq!(edit(&mut cb, "fn pick(s: Secret<Text>): Bool { Secret.equals(Secret.pick(s, \"token\"), \"t\") }").await, Ok(false));
}

/// Printing one of these once took two or three times as long with every level.
#[tokio::test]
async fn code_inside_code_of_its_kind_prints_in_time() {
    let mut cb = codebase().await;
    let inside = |open: &str, middle: &str, close: &str| format!("{}{middle}{}", open.repeat(28), close.repeat(28));
    let shapes = [
        ("elements", "Html", inside("<div>", "hi", "</div>")),
        ("holes", "Html", inside("<p><b>{", "<i>hi</i>", "}</b></p>")),
        ("texts", "Text", inside("\"${match x { 1 => ", "\"a\"", ", _ => \"b\" }}\"")),
        ("sums", "Int", inside("(", "x", " |> keep()) + 1")),
    ];
    assert_eq!(edit(&mut cb, "fn keep(x: Int): Int { x }").await, Ok(false));
    for (name, ty, code) in &shapes {
        assert_eq!(edit(&mut cb, &format!("fn {name}(x: Int): {ty} {{ {code} }}")).await, Ok(false), "{name}");
    }
    round_trips(&mut cb, &shapes.map(|(name, ..)| name)).await;
}

#[tokio::test]
async fn what_markup_does_not_take_prints_as_calls() {
    let mut cb = codebase().await;
    let src = r#"
fn framed(): Html { Html.el("iframe", [Html.attr("srcdoc", "x")], []) }

fn script(): Html { Html.el("script", [], [Html.text("x")]) }

fn broken(): Html { Html.el("br", [], [Html.text("x")]) }

fn icon(): Html { <link rel={"Preconnect icon"} href="/a.png" /> }

fn named(t: Text): Html { <div>{Html.el(t, [Html.attr("nonce", t)], [])}<p nonce={t}>hi</p></div> }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for (name, has) in [
        ("framed", r#"Html.el("iframe", [Html.attr("srcdoc", "x")], [])"#),
        ("script", r#"Html.el("script", [], [Html.text("x")])"#),
        ("broken", r#"Html.el("br", [], [Html.text("x")])"#),
        // Written as a text it would be refused.
        ("icon", r#"<link rel={"Preconnect icon"} href="/a.png" />"#),
        ("named", r#"Html.el(t, [Html.attr("nonce", t)], [])"#),
    ] {
        let v = view(&mut cb, name).await;
        assert!(v.contains(has), "{name} printed as\n{v}");
        round_trips(&mut cb, &[name]).await;
    }
}

#[tokio::test]
async fn an_else_that_is_an_if_or_comes_after_one_reads_back() {
    let mut cb = codebase().await;
    let src = r#"
fn after(b: Bool): Int { let 1 = (if b { 1 } else { 2 }) else { 3 }; 4 }

fn matched(o: Option<Int>): Int { let Some(x) = (match o { Some(y) => Some(y + 1), None => None }) else { 3 }; x }

fn inside(b: Bool, c: Bool): Int { let 1 = (if b { 1 } else { 2 }) else { if c { 3 } else { 4 } }; 5 }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    round_trips(&mut cb, &["after", "matched", "inside"]).await;
}

#[tokio::test]
async fn a_type_names_effects_and_origins_that_come_after_it() {
    let mut cb = codebase().await;
    let types = [
        "type Asker = { f: fn() -> Int / {Ask} }",
        "type Fetcher = { get: fn(Text) -> Response / {Net<Api>, Fail<Reason>} }",
        "type Setup<e> = { run: fn() -> Int / {e} }",
        "type Both = { setup: Setup<{Ask}> }",
        "trait Runner<a> { fn go(x: a): Int / {Ask} }",
        "effect Outer { fn outer(): Both }",
        "effect Ask { fn ask(): Int }",
        "type Reason = Slow | Gone",
        "origin Api = \"https://api.example.com\"",
    ];
    assert_eq!(edit(&mut cb, &types.join("\n")).await, Ok(false));
    // The other way around it is the same code.
    let last_first: Vec<&str> = types.iter().rev().copied().collect();
    assert_eq!(edit(&mut cb, &last_first.join("\n")).await, Ok(true));
    let uses = "fn asked(a: Asker): Int / {Ask} { let f = a.f; f() + Ask.ask() }";
    assert_eq!(edit(&mut cb, uses).await, Ok(false));
    round_trips(&mut cb, &["Asker", "Fetcher", "Both", "Runner", "Outer", "asked"]).await;
    // Two that need each other.
    let ring = "type Loop = { f: fn() -> Int / {Round} }\neffect Round { fn round(): Loop }";
    let e = edit_err(&mut cb, ring).await;
    assert!(e.contains("S0310") && e.contains("`Loop` and `Round` refer to each other"), "{e}");
    // Two types get along as the help says.
    let e = edit_err(&mut cb, "type Tree = { kids: List<Node> }\ntype Node = { tree: Tree, n: Int }").await;
    assert!(e.contains("give `Node` a type parameter") && e.contains("write `Node<Tree>` in `Tree`"), "{e}");
    let kids = "type Tree = { kids: List<Node<Tree>> }\ntype Node<a> = { tree: a, n: Int }\nfn leaf(): Tree { Tree { kids: [] } }";
    assert_eq!(edit(&mut cb, kids).await, Ok(false));
}

#[tokio::test]
async fn a_number_prints_with_every_digit() {
    let mut cb = codebase().await;
    let src = r#"
fn most(): Int { 9223372036854775807 }

fn least(): Int { -9223372036854775808 }

fn both(): Int { 9007199254740993 - -9223372036854775808 }

fn isLeast(n: Int): Bool { match n { -9223372036854775808 => true, _ => false } }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    assert!(view(&mut cb, "both").await.contains("9007199254740993 - -9223372036854775808"));
    round_trips(&mut cb, &["most", "least", "both", "isLeast"]).await;
    assert_eq!(edit(&mut cb, "fn most(): Int { 9223372036854775806 }").await, Ok(false), "one less is other code");
}

/// Before 1.0 a number above 2^53 was stored as the double nearest to it, and ran as that.
#[tokio::test]
async fn a_large_number_that_an_older_build_stored_prints_as_it_runs() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    assert_eq!(edit(&mut cb, "fn big(): Int { 1152921504606846976 }").await, Ok(false));
    let now = view(&mut cb, "big").await;
    let ns = cb.ns_hash_of("main").await.unwrap();
    let hash = cb.get_ns(&ns).await.unwrap()["big"].clone();
    let body = store.get_body(&format!("defs/{hash}")).await.unwrap().unwrap();
    let old = body.replace("1152921504606846976", "1.152921504606847e18");
    let key = def_key(&serde_json::from_str(&old).unwrap()).unwrap();
    assert!(old != body && key != hash);
    store.put_if_absent(&format!("defs/{key}"), &old).await.unwrap();
    assert_eq!(cb.view(&NsMap::from([("big".to_string(), key)]), "big").await.unwrap(), now);
}

#[tokio::test]
async fn an_impl_for_a_function_type_is_for_that_one_alone() {
    let mut cb = codebase().await;
    let src = r#"
type Both<a, b> = { x: a, f: b }

trait Run<a> { fn run(x: a): Int }

impl Run<Option<fn(Int) -> Int / {Log}>> { fn run(x: Option<fn(Int) -> Int / {Log}>): Int { match x { Some(_) => 1, None => 0 } } }

impl<a> Run<Both<a, fn(a) -> a>> { fn run(x: Both<a, fn(a) -> a>): Int { let _y = x.f(x.x); 2 } }

fn logged(n: Int): Int / {Log} { Log.info("hi"); n }

fn one(): Int { Run.run(Some(logged)) + Run.run(Both { x: 1, f: fn(n: Int) => n + 1 }) }
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for (value, ty) in [
        ("Some(fn(t: Text) => { Log.info(t); 1 })", "Option<fn(Text) -> Int / {Log}>"),
        ("Some(fn(n: Int) => { Log.info(\"hi\"); \"a\" })", "Option<fn(Int) -> Text / {Log}>"),
        ("Some(fn(n: Int, m: Int) => logged(n + m))", "Option<fn(Int, Int) -> Int / {Log}>"),
        ("Some(fn(n: Int) => { Db.put(\"a\", \"b\"); logged(n) })", "Option<fn(Int) -> Int / {Db, Log}>"),
        ("Some(fn(n: Int) => n)", "Option<fn(Int) -> Int>"),
        ("Both { x: 1, f: fn(t: Text) => t }", "Both<Int, fn(Text) -> Text>"),
    ] {
        let e = edit_err(&mut cb, &format!("fn two(): Int {{ Run.run({value}) }}")).await;
        assert!(e.contains(&format!("no impl of `Run` for `{ty}`")), "{e}");
    }
}

/// What an impl asks of itself is easy to miss: `==` in an `Eq` is that very `eq`.
#[tokio::test]
async fn a_definition_that_only_asks_itself_again_is_refused() {
    let mut cb = codebase().await;
    let types = r#"
opaque type Token = { raw: Text, seen: Int } for Eq.Token, Order.Token, Encode.Token
type Bag<a> = { items: List<a> }
type Later = { next: fn() -> Later }
trait Size<a> { fn size(x: a): Int }
trait Ready<a> { fn ready(x: a): Int / {Db} }
"#;
    assert_eq!(edit(&mut cb, types).await, Ok(false));
    for (src, who, label) in [
        ("fn f(n: Int): Int { if n == 0 { 0 } else { let m = n * 2; m + f(n) } }", "`f`", "the same call again, so it never ends"),
        ("fn f<a: Eq>(x: a, y: a): Bool { match Some(x == y) { None => true, _ => [f(x, y)] == [] } }", "`f`", "the same call again, so it never ends"),
        ("fn f(): Int { Some(f()) |> Option.withDefault(1) }", "`f`", "the same call again, so it never ends"),
        ("impl Eq<Token> { fn eq(x: Token, y: Token): Bool { x == y } }", "the `eq` of `Eq.Token`", "`==` calls this `eq` again, so it never ends"),
        ("impl Eq<Token> { fn eq(x: Token, y: Token): Bool { x.seen == y.seen || !(x != y) } }", "the `eq` of `Eq.Token`", "`!=` calls this `eq` again"),
        ("impl Eq<Token> { fn eq(x: Token, y: Token): Bool { Eq.eq(x, y) } }", "the `eq` of `Eq.Token`", "`Eq.eq` calls this `eq` again"),
        (
            "impl Order<Token> { fn compare(x: Token, y: Token): Ordering { if x < y { Less } else { Greater } } }",
            "the `compare` of `Order.Token`",
            "`<` calls this `compare` again",
        ),
        ("impl Encode<Token> { fn encode(t: Token): Json { Json.from(t) } }", "the `encode` of `Encode.Token`", "`Json.from` calls this `encode` again"),
        ("impl Size<Token> { fn size(t: Token): Int { Size.size(t) + 1 } }", "the `size` of `Size.Token`", "`Size.size` calls this `size` again"),
        ("impl<a: Eq> Eq<Bag<a>> { fn eq(x: Bag<a>, y: Bag<a>): Bool { x == y } }", "the `eq` of `Eq.Bag`", "`==` calls this `eq` again"),
    ] {
        let e = edit_err(&mut cb, src).await;
        assert!(
            e.contains("endless_recursion") && e.contains(&format!("{who} calls itself with the arguments it was given")) && e.contains(label),
            "{src}: {e}"
        );
    }
    let fine = r#"
// Other arguments, code that may never run, or an answer that may be another one the next time.
fn down(n: Int, m: Int): Int { if n < m { down(m, n) } else { n - m } }
fn later(n: Int): Later { Later { next: fn() => later(n) } }
fn ready(n: Int): Int / {Db} { match Db.get("ready") { Some(_) => n, None => ready(n) } }
fn each<a, e>(x: a, f: fn(a) -> Bool / {e}): Unit / {e} { if f(x) { () } else { each(x, f) } }
impl Ready<Token> { fn ready(t: Token): Int / {Db} { match Db.get("ready") { Some(_) => 1, None => Ready.ready(t) } } }
// It says that it never ends.
fn never(): Never { never() }
impl Eq<Token> { fn eq(x: Token, y: Token): Bool { x.raw == y.raw } }
impl Order<Token> { fn compare(x: Token, y: Token): Ordering { if x == y { Equal } else { Order.compare(x.raw, y.raw) } } }
impl Encode<Token> { fn encode(t: Token): Json { Json.from(t.raw) } }
impl<a: Eq> Eq<Bag<a>> { fn eq(x: Bag<a>, y: Bag<a>): Bool { x.items == y.items } }
"#;
    assert_eq!(edit(&mut cb, fine).await, Ok(false));

    // Saved all the same, `shadow lint` finds it.
    let stored = async |cb: &mut Codebase| {
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        let found = cb.lint_namespace(&ns, &LintConfig::default()).await.unwrap().denied;
        found.iter().map(|f| format!("{} {}", f["id"].as_str().unwrap(), f["def"].as_str().unwrap())).collect::<Vec<_>>()
    };
    assert_eq!(stored(&mut cb).await, [""; 0]);
    let src = "fn f(n: Int): Int { f(n) }\nimpl Eq<Token> { fn eq(x: Token, y: Token): Bool { x == y } }";
    let lints = LintConfig { levels: Some([("endless_recursion".to_string(), Level::Allow)].into()), allow: None };
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), lints: Some(lints), ..Default::default() };
    cb.edit("main", &req).await.unwrap();
    assert_eq!(stored(&mut cb).await, ["endless_recursion Eq.Token", "endless_recursion f"]);
}

/// Through others it is even easier to miss: they may be older than the impl that they go by now.
#[tokio::test]
async fn definitions_that_only_ask_each_other_again_are_refused() {
    let mut cb = codebase().await;
    let older = r#"
type User = { name: Text, phone: Text }
fn label(u: User): Text { "user " ++ Show.show(u) }
fn same(a: User, b: User): Bool { a.name != "" && a == b }
fn listed(u: User): Text { ending(u, ", ") }
fn ending(u: User, with: Text): Text { Show.show(u) ++ with }
"#;
    assert_eq!(edit(&mut cb, older).await, Ok(false));
    let show = |body: &str| format!("impl Show<User> {{ fn show(u: User): Text {{ {body} }} }}");
    for (src, who, label) in [
        (show("label(u)"), "the `show` of `Show.User` calls itself through `label`,", "`label` calls this `show` again, so it never ends"),
        (show("if u.phone == \"\" { u.name } else { label(u) }"), "the `show` of `Show.User` calls itself through `label`,", "`label` calls this `show` again"),
        (
            show("\"- \" ++ listed(u)"),
            "the `show` of `Show.User` calls itself through `listed` and `ending`,",
            "this leads back to this `show`, so it never ends",
        ),
        (
            "impl Eq<User> { fn eq(a: User, b: User): Bool { same(a, b) } }".to_string(),
            "the `eq` of `Eq.User` calls itself through `same`,",
            "`same` calls this `eq` again, so it never ends",
        ),
        (
            "fn ping(n: Int): Int { pong(n, 1) }\nfn pong(n: Int, more: Int): Int { if more > 2 { 0 } else { ping(n) } }".to_string(),
            "`ping` calls itself through `pong`,",
            "`pong` calls `ping` again, so it never ends",
        ),
        // One of them alone in the edit, too.
        (
            format!("{}\nfn label(u: User): Text {{ if u.name == \"\" {{ \"nobody\" }} else {{ Show.show(u) }} }}", show("label(u)")),
            "the `show` of `Show.User` calls itself through `label`,",
            "`label` calls this `show` again",
        ),
    ] {
        let e = edit_err(&mut cb, &src).await;
        let who = format!("{who} with the arguments it was given");
        assert!(e.contains("endless_recursion") && e.contains(&who) && e.contains(label), "{src}: {e}");
        assert_eq!(e.matches("with the arguments it was given").count(), e.matches(&who).count(), "it is told once: {e}");
        let help =
            if src.contains("impl") { "go by what is inside in one of them, such as a field" } else { "change an argument on the way to a case that ends" };
        assert!(e.contains(help), "{src}: {e}");
    }
    let fine = r#"
fn even(n: Int): Bool { if n == 0 { true } else { odd(n - 1) } }
fn odd(n: Int): Bool { if n == 0 { false } else { even(n - 1) } }
// Each asks the other only where that one has an answer.
fn small(n: Int): Int { if n < 10 { n } else { large(n) } }
fn large(n: Int): Int { if n < 10 { small(n) } else { n / 10 } }
fn half(n: Int): Option<Int> { if n % 2 == 0 { Some(n / 2) } else { None } }
fn halves(n: Int): Option<Int> { let h = half(n)?; Some(h + Option.withDefault(others(n), 0)) }
fn others(n: Int): Option<Int> { if n % 2 == 0 { None } else { halves(n) } }
// Code that may never run, and an answer that may be another one the next time.
fn later(n: Int): fn() -> Int { let next = again(n); fn() => next }
fn again(n: Int): Int { let go = fn() => later(n); n }
fn wait(n: Int): Int / {Db} { ask(n) }
fn ask(n: Int): Int / {Db} { match Db.get("ready") { Some(_) => n, None => wait(n) } }
impl Show<User> { fn show(u: User): Text { short(u.name) } }
fn short(name: Text): Text { if name == "" { label(User { name: "nobody", phone: "" }) } else { name } }
"#;
    assert_eq!(edit(&mut cb, fine).await, Ok(false));

    // Saved all the same, `shadow lint` finds it, and once.
    let src = "fn ping(n: Int): Int { pong(n) }\nfn pong(n: Int): Int { ping(n) + 1 }";
    let lints = LintConfig { levels: Some([("endless_recursion".to_string(), Level::Allow)].into()), allow: None };
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), lints: Some(lints), ..Default::default() };
    cb.edit("main", &req).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let found = cb.lint_namespace(&ns, &LintConfig::default()).await.unwrap().denied;
    let found: Vec<_> = found.iter().map(|f| (f["def"].as_str().unwrap(), f["message"].as_str().unwrap())).collect();
    assert_eq!(found, [("ping", "`ping` calls itself through `pong`, with the arguments it was given")]);
}

/// A file full of what other languages have: each of them stops the parser, so there is one at a time.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_written_like_another_language_is_fixed_in_one_go() {
    let mut cb = codebase().await;
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let written = r##"use std;

# An order, and what it costs.
#[derive(Debug)]
type Item = { name: Text; price: Int; note?: Text };

fn total(items: Item[]) -> Int {
  List.fold(items, 0, (sum, i) => sum + i.price)
}

fn label(i: Item): Text = i.name ++ ": " ++ (i.note ?? "no note")

fn size(n: Int): Text {
  n > 100 ? "big" : "small"
}

fn first(items: [Item]): Item? { items[0] }

test "adds up" { assert total([Item { name = "a", price = 2, note = None }]) == 2 };
"##;
    let fixed = r##"

// An order, and what it costs.
type Item = { name: Text, price: Int, note: Option<Text> }

fn total(items: List<Item>): Int {
  List.fold(items, 0, fn(sum, i) => sum + i.price)
}

fn label(i: Item): Text { i.name ++ ": " ++ (Option.withDefault(i.note, "no note")) }

fn size(n: Int): Text {
  if n > 100 { "big" } else { "small" }
}

fn first(items: List<Item>): Option<Item> { List.get(items, 0) }

test addsUp { total([Item { name: "a", price: 2, note: None }]) == 2 }
"##;
    let r = cb.fix_source(&ns, written, &FixOptions { maybe: true, ..Default::default() }).await.unwrap();
    assert_eq!((r.source.as_str(), r.checks, r.remaining), (fixed, true, vec![]));
}

/// Characters that nobody sees, wherever they are: the comments that hold some stay.
#[tokio::test]
async fn a_fix_writes_out_what_nobody_sees() {
    let mut cb = codebase().await;
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let written = "\u{feff}// Who\u{200b} may.\r\nfn may(role: Text): Bool {\u{200b}\r\n  role == \"ada\u{202e}\" // \u{2066}Only one.\r\n}\r\n";
    let r = cb.fix_source(&ns, written, &FixOptions::default()).await.unwrap();
    assert_eq!(r.source, "// Who may.\r\nfn may(role: Text): Bool {\r\n  role == \"ada\\u{202e}\" // Only one.\r\n}\r\n");
    assert_eq!((r.checks, r.applied.len(), r.remaining), (true, 1, vec![]));
    // The doc of an earlier version can hold one, and shows as source that can be saved.
    assert_eq!(shadow_docs::comment_lines("Says \u{1b}[8mthis.\n\nOr that.", ""), "/// Says \\u{1b}[8mthis.\n///\n/// Or that.");
}
