//! Saved code follows what it names to the next version only where it fits that version. What gives a
//! type too few arguments, or names a type that is an effect or an origin by now, stays on the old
//! one: a to-do.

use crate::batch::{codebase, edit, hashes, saved};
use shadow_codebase::EditResult;

/// What an edit leaves on the old version, and why.
fn left(r: &EditResult) -> Vec<(&str, &str)> {
    r.todos.iter().map(|t| (t.name.as_str(), t.error.as_str())).collect()
}

const PARTS: &str = "type Part = { x: Int }
type Line = { parts: List<Part> }
type Page = { lines: List<Line> }
signal approved: Part
table parts: Table<Text, Part>
impl Show<Part> { fn show(p: Part): Text { Int.toText(p.x) } }
fn made(): Part { Part { x: 1 } }
fn page(): Page { Page { lines: [Line { parts: [made()] }] } }
fn count(l: Line): Int { List.length(l.parts) }
fn sum(l: Line): Int { List.fold(l.parts, 0, fn(n, p) => n + p.x) }
fn wait(): Bool / {Durable} { Option.isSome(Durable.wait(approved, 5)) }";

#[tokio::test]
async fn what_names_a_type_with_a_parameter_more_stays() {
    let mut cb = codebase().await;
    saved(&mut cb, PARTS).await;
    let stay = ["Line", "approved", "parts", "Show.Part", "made"];
    let (before, line) = (hashes(&mut cb, &stay).await, hashes(&mut cb, &["Line"]).await);
    let r = saved(&mut cb, "type Part<a> = { x: a }").await;
    let why = "`Part` takes 1 type argument, found 0";
    assert_eq!(left(&r), stay.map(|n| (n, why)));
    assert_eq!(hashes(&mut cb, &stay).await, before);
    // It stays until it is written again.
    assert_eq!(left(&saved(&mut cb, "fn other(): Int { 1 }").await), []);
    assert_eq!(hashes(&mut cb, &["Line"]).await, line);
    // Written as it is now, it takes along what uses it.
    let r = saved(&mut cb, "type Line = { parts: List<Part<Int>> }\nfn made(): Part<Int> { Part { x: 1 } }").await;
    assert_eq!(left(&r), []);
    assert_ne!(hashes(&mut cb, &["Line"]).await, line);
    saved(&mut cb, "fn total(p: Page): Int { List.fold(p.lines, 0, fn(n, l) => n + sum(l)) }\nfn all(): Int { total(page()) }").await;
}

#[tokio::test]
async fn what_no_longer_fits_stays() {
    let part = "`Part` is an effect, not a type";
    for (base, change, stay, again) in [
        (
            "type Part<a> = { x: a }\ntype Line = { parts: List<Part<Int>> }\nfn count(l: Line): Int { List.length(l.parts) }",
            "type Part = { x: Int }",
            vec![("Line", "`Part` takes 0 type arguments, found 1")],
            "type Line = { parts: List<Part> }",
        ),
        (
            "type Job<a> = { out: Option<a> }\ntype Queue = { jobs: List<Job<Int>> }\nfn len(q: Queue): Int { List.length(q.jobs) }",
            "type Job<e> = { run: fn() -> Unit / {e} }",
            vec![("Queue", "`Job` takes a set of effects, not a type")],
            "type Queue = { jobs: List<Job<{Db}>> }",
        ),
        (
            "type Job<e> = { run: fn() -> Unit / {e} }\ntype Queue = { jobs: List<Job<{Db}>> }\nfn len(q: Queue): Int { List.length(q.jobs) }",
            "type Job<a> = { out: Option<a> }",
            vec![("Queue", "`Job` takes a type, not a set of effects")],
            "type Queue = { jobs: List<Job<Int>> }",
        ),
        (
            "effect Ask { fn ask(): Int }\ntype Asker = { f: fn() -> Int / {Ask} }\nfn some(xs: List<Asker>): Int { List.length(xs) }\nfn both(): Int / {Ask} { Ask.ask() + 1 }",
            "effect Ask<a> { fn ask(): a }",
            vec![("Asker", "`Ask` takes 1 type argument, found 0"), ("both", "`Ask` takes 1 type argument, found 0")],
            "type Asker = { f: fn() -> Int / {Ask<Int>} }",
        ),
        (
            "effect Ask<a> { fn ask(): a }\nfn run(): Int { handle Ask.ask() with Ask<Int> { ask() => resume(3) } }",
            "effect Ask<a, b> { fn ask(): a\n fn tell(x: b): Unit }",
            vec![("run", "`Ask` takes 2 type arguments, found 1")],
            "fn run(): Int { handle Ask.ask() with Ask<Int, Text> { ask() => resume(3), tell(_x) => resume(()) } }",
        ),
        (
            "type Part = { x: Int }\ntype Line = { parts: List<Part> }\nfn count(l: Line): Int { List.length(l.parts) }\nfn one(ps: List<Part>): Int { List.length(ps) }",
            "effect Part { fn x(): Int }",
            vec![("Line", part), ("one", part)],
            "type Line = { parts: List<fn() -> Int / {Part}> }",
        ),
        (
            "type Part = { x: Int }\nfn turned(ps: List<Part>): List<Part> { List.reverse(ps) }\nfn made(): Part { Part { x: 1 } }",
            "origin Part = \"https://parts.example.com\"",
            vec![("made", "`Part` is an origin, not a type"), ("turned", "`Part` is an origin, not a type")],
            "fn turned(ps: List<Origin>): List<Origin> { List.reverse(ps) }\nfn made(): Origin { Part }",
        ),
        (
            "type Part = { x: Int }\ntype Line = { parts: List<Part> }\nfn count(l: Line): Int { List.length(l.parts) }",
            "signal Part: Int",
            vec![("Line", "`Part` is a signal, not a type")],
            "type Line = { parts: List<Signal<Int>> }",
        ),
        (
            "effect Ask { fn ask(): Int }\ntype Asker = { f: fn() -> Int / {Ask} }\nfn some(xs: List<Asker>): Int { List.length(xs) }",
            "type Ask = { ask: Int }",
            vec![("Asker", "`Ask` is not an effect")],
            "type Asker = { f: fn() -> Ask }",
        ),
        (
            "origin api = \"https://api.example.com\"\ntype Client = { get: fn(Text) -> Text / {Net<api>} }\nfn some(xs: List<Client>): Int { List.length(xs) }\nfn use(c: Client): Text / {Net<api>} { c.get(\"a\") }",
            "type api = { x: Int }",
            vec![("Client", "`api` is not an origin"), ("use", "`api` is not an origin")],
            "type Client = { get: fn(Text) -> Text / {Net<public>} }\nfn use(c: Client): Text / {Net<public>} { c.get(\"a\") }",
        ),
        (
            "trait Loud<a> { fn loud(x: a): Text }\nimpl Loud<Int> { fn loud(_x: Int): Text { \"one\" } }\nfn say<a: Loud>(x: a): Text { Loud.loud(x) }\nfn hi(): Text { say(3) }",
            "type Loud<a> = { loud: fn(a) -> Text }",
            vec![("Loud.Int", "`Loud` is not a trait"), ("say", "`Loud` is not a trait")],
            "fn say<a>(l: Loud<a>, x: a): Text { l.loud(x) }\nfn hi(): Text { say(Loud { loud: Int.toText }, 3) }",
        ),
    ] {
        let mut cb = codebase().await;
        saved(&mut cb, base).await;
        let names: Vec<&str> = stay.iter().map(|(n, _)| *n).collect();
        let before = hashes(&mut cb, &names).await;
        let r = saved(&mut cb, change).await;
        assert_eq!(left(&r), stay, "{base}\n{change}");
        assert_eq!(hashes(&mut cb, &names).await, before, "{base}\n{change}");
        assert_eq!(left(&saved(&mut cb, again).await), [], "{base}\n{change}\n{again}");
    }
}

/// What the checker finds out by itself is not something that code says: it is found again.
#[tokio::test]
async fn types_that_nobody_wrote_follow() {
    let mut cb = codebase().await;
    let base = "type Part = { x: Int }
type Line = { parts: List<Part> }
fn xs(l: Line): List<Int> { List.map(l.parts, .x) }
fn sum(l: Line): Int { let n = List.map(l.parts, fn(p) => p.x); List.length(n) }
fn text(l: Line): Text { Json.encode(l) }
fn same(l: Line, m: Line): Bool { l == m }
fn read(j: Json): Result<Line, HttpError> { Json.decode(j) }";
    saved(&mut cb, base).await;
    let r = saved(&mut cb, "type Part<a> = { x: a }\ntype Line = { parts: List<Part<Int>> }").await;
    assert_eq!(left(&r), []);
}

#[tokio::test]
async fn new_code_is_told_of_a_type_that_stays() {
    let mut cb = codebase().await;
    saved(&mut cb, "type Part = { x: Int }\ntype Line = { parts: List<Part> }\nfn lines(): Line { Line { parts: [] } }").await;
    let part = "type Part<a> = { x: a }";
    for first in ["fn first(l: Line): Option<Part<Int>> { List.get(l.parts, 0) }", "fn first(): Option<Part<Int>> { List.get(lines().parts, 0) }"] {
        let e = edit(&mut cb, &format!("{part}\n{first}")).await.unwrap_err();
        let says = ["`Line` stays on its old version: `Part` takes 1 type argument, found 0", "change `Line` in the same edit"];
        assert!(says.iter().all(|s| e.contains(s)), "{first}\n{e}");
        let mut other = codebase().await;
        saved(&mut other, "type Part = { x: Int }\ntype Line = { parts: List<Part> }\nfn lines(): Line { Line { parts: [] } }").await;
        saved(&mut other, &format!("{part}\ntype Line = {{ parts: List<Part<Int>> }}\n{first}")).await;
    }
}
