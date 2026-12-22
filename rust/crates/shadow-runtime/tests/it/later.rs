//! A function that `Response.stream` keeps runs once the handlers around the call have ended. If
//! it performs what one of those answers, it stops instead of going past that handler to the
//! environment. The checker refuses the code it can follow; here a function takes a way it can't.

use crate::regions::{check, check_stops};

const SRC: &str = r#"
type One = { a: Int }
table ones: Table<Int, One>

fn tenant<a, e>(f: fn() -> a / {Db, e}): a / {Db, e} {
  handle f() with Db { put(k, v) => resume(Db.put("t/" ++ k, v)) }
}
fn rows<a, e>(f: fn() -> a / {Db, e}): a / {Db, e} {
  handle f() with Db { read(t, plan) => resume(Db.read(t, plan)), write(changes) => resume(Db.write(changes)) }
}
fn give<a, b, e>(x: a, f: fn(a) -> b / {e}): b / {e} { f(x) }
fn later<e>(f: fn() -> Unit / {Stream, e}): Response / {e} { give(f, fn(g) => Response.stream(200, "text/plain", g)) }

fn puts(): Unit / {Stream, Db} { Db.put("a", "1"); Stream.write("put") }
fn gets(): Unit / {Stream, Db} { Stream.write(Option.withDefault(Db.get("a"), "none")) }
fn saves(): Unit / {Stream, Db<ones>} { Table.put(ones, 1, One { a: 1 }); Stream.write("saved") }
fn looks(): Unit / {Stream, Db<ones>} { Stream.write(Int.toText(Table.count(ones))) }
fn job(n: Int): Unit { () }
fn queues(): Unit / {Stream, Jobs} { Jobs.enqueue(job, 1); Stream.write("queued") }

fn put(_req: Request): Response / {Db} { later(puts) }
fn putInside(_req: Request): Response / {Db} { later(fn() => tenant(puts)) }
fn get(_req: Request): Response / {Db} { later(gets) }
fn save(_req: Request): Response / {Db<ones>} { later(saves) }
fn look(_req: Request): Response / {Db<ones>} { later(looks) }
fn queue(_req: Request): Response / {Jobs} { later(queues) }
fn routes(): Router {
  Router.routes([
    Route.get("/put", put),
    Route.get("/inside", putInside),
    Route.get("/get", get),
    Route.get("/save", save),
    Route.get("/look", look),
    Route.get("/queue", queue),
  ])
}
fn body(r: Router, path: Text): Text / {Test} { Response.body(Router.handle(r, Request.get(path))) }

fn tenants(req: Request, next: fn(Request) -> Response / {Db}): Response / {Db} { tenant(fn() => next(req)) }
fn allRows(req: Request, next: fn(Request) -> Response / {Db}): Response / {Db} { rows(fn() => next(req)) }

fn putUnderLayer(): Text / {Test} { body(routes() |> Router.layer(tenants), "/put") }
fn insideUnderLayer(): Text / {Test} { body(routes() |> Router.layer(tenants), "/inside") }
fn getUnderLayer(): Text / {Test} { body(routes() |> Router.layer(tenants), "/get") }
fn saveUnderLayer(): Text / {Test} { body(routes() |> Router.layer(allRows), "/save") }
fn lookUnderLayer(): Text / {Test} { body(routes() |> Router.layer(allRows), "/look") }
fn queueUnderLayer(): Text / {Test} { body(routes() |> Router.layer(allRows), "/queue") }
fn queueUnderTenants(): Text / {Test} { body(routes() |> Router.layer(tenants), "/queue") }

fn alone(): List<Text> / {Test, Db} { [body(routes(), "/put"), Option.withDefault(Db.get("a"), "none")] }
fn inside(): List<Text> / {Test, Db} { [body(routes(), "/inside"), Option.withDefault(Db.get("t/a"), "none")] }
// These handlers are still there when the body runs.
fn around(): List<Text> / {Test, Db} { [tenant(fn() => body(routes(), "/put")), Option.withDefault(Db.get("t/a"), "none")] }
fn rowsAround(): List<Text> / {Test, Db} { rows(fn() => [body(routes(), "/save"), body(routes(), "/look"), body(routes(), "/queue")]) }
// Of two, one has ended.
fn aroundAndLayer(): Text / {Test, Db} { tenant(fn() => body(routes() |> Router.layer(tenants), "/put")) }
"#;

#[test]
fn a_function_that_runs_later_does_not_go_past_a_handler() {
    let ended = |op: &str| {
        format!(
            "{op} ran when the handler of Db around Response.stream had ended: the body of a streamed answer runs once the answer is on its way. Put the handler inside the function that Response.stream is given, not around the call"
        )
    };
    check_stops(
        SRC,
        &[
            ("putUnderLayer", &ended("Db.put")),
            ("insideUnderLayer", &ended("Db.put")),
            ("saveUnderLayer", &ended("Table.put")),
            ("lookUnderLayer", &ended("Table.count")),
            ("queueUnderLayer", &ended("Jobs.enqueue")),
            ("aroundAndLayer", &ended("Db.put")),
        ],
    );
}

#[test]
fn what_no_ended_handler_answers_goes_on() {
    check(
        SRC,
        &[
            ("getUnderLayer", r#""none""#),
            ("queueUnderTenants", r#""queued""#),
            ("alone", r#"["put", "1"]"#),
            ("inside", r#"["put", "1"]"#),
            ("around", r#"["put", "1"]"#),
            ("rowsAround", r#"["saved", "1", "queued"]"#),
        ],
    );
}
