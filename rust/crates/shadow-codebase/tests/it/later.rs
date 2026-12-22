//! A handler around a call that keeps a function has ended when the function runs. The checker
//! refuses that: `catch` or `handle` goes inside the function.

use shadow_codebase::{Codebase, EditRequest, EditResult};
use shadow_store::MemoryStore;
use std::sync::Arc;

/// `tenant` runs a function under a handler of `Db`, and so does `rows` for tables.
const SHARED: &str = r#"
type One = { a: Int }
table ones: Table<Int, One>
effect Ask { fn ask(): Int }

fn tenant<a, e>(f: fn() -> a / {Db, e}): a / {Db, e} {
  handle f() with Db { put(k, v) => resume(Db.put("t/" ++ k, v)) }
}
fn rows<a, e>(f: fn() -> a / {Db, e}): a / {Db, e} {
  handle f() with Db { write(changes) => resume(Db.write(changes)) }
}
fn asks(): Unit / {Stream, Ask} { Stream.write(Int.toText(Ask.ask())) }
fn puts(): Unit / {Stream, Db} { Db.put("a", "1"); Stream.write("x") }
fn streamed<e>(f: fn() -> Unit / {Stream, e}): Response / {e} { Response.stream(200, "text/plain", f) }
fn view(n: Int): Html<Int> { <p>{Int.toText(n)}</p> }
"#;

async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    edit(&mut cb, SHARED).await.unwrap();
    cb
}

/// Save `src`: the error of an edit that fails to check, as JSON (message, label, notes, help).
async fn edit(cb: &mut Codebase, src: &str) -> Result<EditResult, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map_err(|e| e.to_json().to_string())
}

/// Each source is refused as S0337, with an error that says all of this.
async fn all_refused(cases: &[(&str, &[&str])]) {
    let mut wrong = vec![];
    for (src, says) in cases {
        match edit(&mut codebase().await, src).await {
            Ok(_) => wrong.push(format!("{src}\nis not refused")),
            Err(e) => wrong.extend(says.iter().chain(&["S0337"]).filter(|s| !e.contains(**s)).map(|s| format!("{src}\nwants {s}\ngot {e}"))),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

async fn all_fine(sources: &[&str]) {
    let mut wrong = vec![];
    for src in sources {
        if let Err(e) = edit(&mut codebase().await, src).await {
            wrong.push(format!("{src}\n{e}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

#[tokio::test]
async fn an_effect_of_your_own_is_handled_inside_a_function_that_runs_later() {
    all_refused(&[
        (
            r#"fn f(): Result<Response, Text> { catch(fn() => Response.stream(200, "text/plain", fn() => Fail.fail("no"))) }"#,
            &[
                "`Response.stream` runs a function that performs `Fail<Text>` when nothing can handle it any more",
                "the body of a streamed answer runs once the answer is on its way",
                "this performs `Fail<Text>`",
                "fn() => match catch(fn() => ...)",
            ],
        ),
        (
            r#"fn f(): Response { handle Response.stream(200, "text/plain", asks) with Ask { ask() => resume(40) } }"#,
            &["performs `Ask`", "fn() => handle ... with ..."],
        ),
        // Whoever calls this can't handle it any better.
        (r#"fn f(): Response / {Ask} { Response.stream(200, "text/plain", asks) }"#, &["`Response.stream`", "`Ask`"]),
        (
            r#"fn f(): Response / {Ask} { Response.socket([], fn(m: Text) => [Int.toText(Ask.ask())]) }"#,
            &["`Response.socket`", "a socket runs its functions as messages come in"],
        ),
        (r#"fn f(): Response / {Ask} { Response.socketWith([], fn() => [Int.toText(Ask.ask())], fn(m: Text) => []) }"#, &["`Response.socketWith`"]),
        (r#"fn f(): Response / {Ask} { Response.binarySocket([], fn(m: SocketMessage) => { Ask.ask(); [] }) }"#, &["`Response.binarySocket`"]),
        (
            r#"fn f(): Response / {Ask} { Response.binarySocketWith([], fn() => [], fn(m: SocketMessage) => { Ask.ask(); [] }) }"#,
            &["`Response.binarySocketWith`"],
        ),
        (
            r#"fn f(): Response / {Ask} { Live.app("t", fn() => Ask.ask(), fn(m: Int, n: Int) => n + m, view) }"#,
            &["`Live.app`", "a live view runs its functions as people use the page"],
        ),
        (r#"fn f(): Response / {Ask} { Live.app("t", fn() => 1, fn(m: Int, n: Int) => n + Ask.ask(), view) }"#, &["`Live.app`"]),
        (
            r#"fn f(): Response / {Ask} {
              Live.appWith("t", fn() => 1, fn(m: Int, n: Int) => n, view, fn(n: Int) => [Sub.every(1000 + Ask.ask(), 1)])
            }"#,
            &["`Live.appWith`"],
        ),
        (r#"fn f(): Sub<Int> / {Ask} { Sub.task("k", fn() => Ask.ask(), fn(n: Int) => n) }"#, &["`Sub.task`", "a task runs in the background"]),
        (r#"fn job(n: Int): Unit / {Ask} { Ask.ask(); () } fn f(): Unit / {Jobs, Ask} { Jobs.enqueue(job, 1) }"#, &["`Jobs.enqueue`", "a job runs on its own"]),
        // As a value, and passed on by a function of one's own.
        (r#"fn f(): Response / {Ask} { let s = Response.stream; s(200, "text/plain", asks) }"#, &["`Response.stream`"]),
        (r#"fn f(): Response / {Ask} { streamed(asks) }"#, &["`streamed` runs a function that performs `Ask`", "it passes a function on that runs later"]),
        (
            r#"fn twice<e>(f: fn() -> Unit / {Stream, e}): Response / {e} { streamed(fn() => { f(); f() }) }
               fn g(): Result<Response, Text> { catch(fn() => twice(fn() => Fail.fail("no"))) }"#,
            &["`twice` runs a function that performs `Fail<Text>`"],
        ),
        (
            r#"fn even<e>(n: Int, f: fn() -> Unit / {Stream, e}): Response / {e} { if n == 0 { streamed(f) } else { odd(n - 1, f) } }
               fn odd<e>(n: Int, f: fn() -> Unit / {Stream, e}): Response / {e} { even(n - 1, f) }
               fn g(): Response / {Ask} { odd(1, asks) }"#,
            &["`odd` runs a function that performs `Ask`"],
        ),
    ])
    .await;
    all_fine(&[
        r#"fn f(): Response { Response.stream(200, "text/plain", fn() => handle asks() with Ask { ask() => resume(40) }) }"#,
        r#"fn f(): Response { streamed(fn() => match catch(fn() => Fail.fail("no")) { Ok(_) => (), Err(e) => Stream.write(e) }) }"#,
        // What makes the answer fails right here.
        r#"fn f(n: Int): Result<Response, Text> { catch(fn() => if n < 0 { Fail.fail("no") } else { Response.stream(200, "text/plain", fn() => Stream.write("x")) }) }"#,
        // Only the function that is kept counts.
        r#"fn both<a, b>(f: fn() -> Unit / {Stream, a}, g: fn() -> Text / {b}): Response / {a, b} { Response.stream(200, g(), f) }
           fn h(): Result<Response, Text> { catch(fn() => both(fn() => Stream.write("x"), fn() => Fail.fail("no"))) }"#,
    ])
    .await;
}

#[tokio::test]
async fn a_route_handles_the_effects_of_your_own() {
    all_refused(&[
        (
            r#"fn page(_req: Request): Response / {Fail<Text>} { Fail.fail("no") }
               fn app(): Router { Router.routes([Route.get("/x", page)]) }"#,
            &["`Route.get` runs a function that performs `Fail<Text>`", "a route's handlers, guards and layers run when a request comes in"],
        ),
        (
            r#"fn guard(_req: Request): Result<Int, Response> / {Ask} { Ok(Ask.ask()) }
               fn page(n: Int, _req: Request): Response { Response.ok(Int.toText(n)) }
               fn app(): Router { Router.routes([Route.with(guard, Router.routes([Route.get("/x", page)]))]) }"#,
            &["`Route.with` runs a function that performs `Ask`"],
        ),
        (
            r#"fn layer(req: Request, next: fn(Request) -> Response): Response / {Ask} { Ask.ask(); next(req) }
               fn app(): Router { Router.routes([]) |> Router.layer(layer) }"#,
            &["`Router.layer` runs a function that performs `Ask`"],
        ),
    ])
    .await;
    all_fine(&[
        // A layer may guard against what its routes can't do.
        r#"fn layer(req: Request, next: fn(Request) -> Response / {Fail<Text>}): Response { match catch(fn() => next(req)) { Ok(r) => r, Err(e) => Response.ok(e) } }
           fn app(): Router { Router.routes([]) |> Router.layer(layer) }"#,
    ])
    .await;
}

#[tokio::test]
async fn a_handler_of_a_built_in_effect_does_not_cover_what_runs_later() {
    all_refused(&[
        (
            r#"fn f(): Response / {Db} {
              handle Response.stream(200, "text/plain", fn() => Db.put("a", "1")) with Db { put(k, v) => resume(Db.put("t/" ++ k, v)) }
            }"#,
            &[
                "`Response.stream` runs a function that can perform `Db.put` when the handler around it has ended",
                "the handler of `Db`",
                "By then `Db.put` would go to the environment, as if there had been no handler",
                "fn() => handle ... with Db { ... }",
            ],
        ),
        (
            r#"fn f(): Response / {Db} { tenant(fn() => Response.stream(200, "text/plain", puts)) }"#,
            &["`tenant` runs this under its handler of `Db`", "fn() => tenant(...)"],
        ),
        (r#"fn page(): Response / {Db} { streamed(puts) } fn f(): Response / {Db} { tenant(page) }"#, &["`page` runs a function that can perform `Db.put`"]),
        (r#"fn page(): Response / {Db} { streamed(puts) } fn f(): Response / {Db} { tenant(fn() => page()) }"#, &["`page`"]),
        (r#"fn f(): Response / {Db} { let body = fn() => Db.put("a", "1"); tenant(fn() => streamed(body)) }"#, &["`streamed`"]),
        (r#"fn f(): Response / {Db} { tenant(fn() => tenant(fn() => streamed(puts))) }"#, &["`streamed`"]),
        // Through a wrapper around the wrapper.
        (
            r#"fn outer<a, e>(f: fn() -> a / {Db, e}): a / {Db, e} { tenant(fn() => f()) }
               fn f(): Response / {Db} { outer(fn() => streamed(puts)) }"#,
            &["`outer` runs this under its handler of `Db`"],
        ),
        // The one that keeps its parameter has the handler, whatever it will be given.
        (
            r#"fn f<e>(body: fn() -> Unit / {Stream, e}): Response / {Db, e} { tenant(fn() => streamed(body)) }"#,
            &["`streamed` runs a function that can perform `Db.put`"],
        ),
        // A table's rows go through `Db.write`, and jobs do too.
        (
            r#"fn f(): Response / {Db<ones>, Db} { rows(fn() => streamed(fn() => Table.put(ones, 1, One { a: 1 }))) }"#,
            &["can perform `Table.put`", "`rows` runs this under its handler of `Db`"],
        ),
        (r#"fn job(n: Int): Unit { () } fn f(): Response / {Db, Jobs} { rows(fn() => streamed(fn() => Jobs.enqueue(job, 1))) }"#, &["`Jobs.enqueue`"]),
        (
            r#"fn f(): Response / {Db} {
              tenant(fn() => Live.app("t", fn() => 1, fn(m: Int, n: Int) => { Db.put("a", "1"); n + m }, view))
            }"#,
            &["`Live.app` runs a function that can perform `Db.put`"],
        ),
    ])
    .await;
    all_fine(&[
        r#"fn f(): Response / {Db} { Response.stream(200, "text/plain", fn() => tenant(puts)) }"#,
        r#"fn f(): Response / {Db} { let a = tenant(fn() => Db.get("a")); streamed(fn() => tenant(puts)) }"#,
        // The handler has nothing to say about reads.
        r#"fn f(): Response / {Db} { tenant(fn() => streamed(fn() => Stream.write(Option.withDefault(Db.get("a"), "")))) }"#,
        // A job runs on its own, and a handler of `Db.write` takes its place in the queue.
        r#"fn job(n: Int): Unit / {Db} { Db.put("a", "1") } fn f(): Unit / {Db, Jobs} { tenant(fn() => Jobs.enqueue(job, 1)) }"#,
        r#"fn job(n: Int): Unit / {Db} { Db.put("a", "1") } fn f(): Unit / {Db, Jobs} { rows(fn() => Jobs.enqueue(job, 1)) }"#,
        // In a test the body runs right away.
        r#"fn page(_req: Request): Response / {Db} { streamed(puts) }
           fn app(): Router { Router.routes([Route.get("/x", page)]) }
           test t { tenant(fn() => Response.body(Router.handle(app(), Request.get("/x")))) == "x" }"#,
    ])
    .await;
}

#[tokio::test]
async fn an_edit_that_puts_a_function_off_looks_at_its_callers() {
    let mut cb = codebase().await;
    let soon = r#"fn run<e>(f: fn() -> Unit / {Stream, e}): Response / {Stream, e} { f(); Response.ok("") }"#;
    let later = r#"fn run<e>(f: fn() -> Unit / {Stream, e}): Response / {Stream, e} { streamed(f) }"#;
    let callers = r#"
fn asking(): Response / {Stream} { handle run(asks) with Ask { ask() => resume(1) } }
fn keeping(): Response / {Stream, Db} { tenant(fn() => run(puts)) }"#;
    let left = |r: EditResult| {
        let mut all: Vec<_> = r.todos.into_iter().map(|t| format!("{}: {}", t.name, t.error)).collect();
        all.sort();
        all
    };
    let r = edit(&mut cb, &format!("{soon}{callers}")).await.unwrap();
    assert_eq!(left(r), [""; 0]);
    let r = edit(&mut cb, later).await.unwrap();
    assert_eq!(
        left(r),
        [
            "asking: `run` runs a function that performs `Ask` when nothing can handle it any more (line 2, col 43)",
            "keeping: `run` runs a function that can perform `Db.put` when the handler around it has ended (line 3, col 56)",
        ]
    );
    // Together they are refused, whichever comes first.
    for src in [format!("{later}{callers}"), format!("{callers}\n{later}")] {
        let e = edit(&mut codebase().await, &src).await.unwrap_err();
        assert!(e.contains("S0337"), "{e}");
    }
}
