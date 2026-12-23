//! What a signature says about effects is all a definition performs, through a whole edit.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

/// Save `src`: the error of an edit that fails to check, as JSON (message, label, notes, help).
async fn edit(cb: &mut Codebase, src: &str) -> Result<(), String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|_| ()).map_err(|e| e.to_json().to_string())
}

async fn refused(cb: &mut Codebase, src: &str) -> String {
    match edit(cb, src).await {
        Ok(()) => panic!("expected this to be refused:\n{src}"),
        Err(e) => e,
    }
}

const LIFT: &str = "fn lift<e>(f: fn() -> Unit / {e}): fn() -> Unit / {e} { f }";

/// `first` handed from one function to the next `n` times, and run by the last one.
fn relay(n: usize, eff: &str, first: &str) -> String {
    let steps: String = (1..n).rev().map(|i| format!("  let step{i} = fn(f) => step{}(lift(f));\n", i + 1)).collect();
    format!("fn relay(): Unit{eff} {{\n  let step{n} = fn(f) => lift(f)();\n{steps}  step1({first})\n}}")
}

#[tokio::test]
async fn an_effect_is_found_however_many_functions_it_goes_through() {
    let mut cb = codebase().await;
    edit(&mut cb, LIFT).await.unwrap();
    for n in [2, 60] {
        let e = refused(&mut cb, &relay(n, "", "fn() => Db.put(\"k\", \"v\")")).await;
        assert!(e.contains("S0401") && e.contains("undeclared effect `Db` in `relay`"), "{n} functions: {e}");
        edit(&mut cb, &relay(n, " / {Db}", "fn() => Db.put(\"k\", \"v\")")).await.unwrap();
        edit(&mut cb, &relay(n, "", "fn() => ()")).await.unwrap();
    }
}

#[tokio::test]
async fn an_effect_that_would_contain_itself_is_refused() {
    let mut cb = codebase().await;
    edit(
        &mut cb,
        &format!("{LIFT}\neffect Put<a> {{ fn put(x: a): Unit }}\nfn same<a>(x: a, f: fn(a) -> a): a {{ f(x) }}\nfn apply<a>(f: fn(a) -> a): Unit {{ () }}"),
    )
    .await
    .unwrap();
    for body in [
        "let g = same(lift(fn() => ()), fn(me) => fn() => Put.put(me)); ()",
        "let g = same(lift(fn() => ()), fn(me) => fn() => { let x: Int = Fail.fail(me); () }); ()",
        "apply(fn(me) => fn() => Put.put(me))",
        "apply(fn(me) => fn() => Put.put([lift(me)]))",
    ] {
        let e = refused(&mut cb, &format!("fn go(): Unit {{ {body} }}")).await;
        assert!(e.contains("S0309") && e.contains("this would have to contain itself"), "{body}: {e}");
    }
}

#[tokio::test]
async fn a_guard_passes_on_a_function_with_its_effects() {
    let mut cb = codebase().await;
    edit(&mut cb, &format!("{LIFT}\nfn page(f: fn() -> Unit, req: Request): Response {{ f(); Response.ok(\"x\") }}")).await.unwrap();
    // `Db` reaches the type of `f` through two calls.
    let e = refused(
        &mut cb,
        "fn app(): Router {\n  let f = lift(lift(fn() => Db.put(\"k\", \"v\")));\n  Router.routes([Route.with(fn(req: Request) => Ok(f), Router.routes([Route.get(\"/\", page)]))])\n}",
    )
    .await;
    assert!(e.contains("S0403") && e.contains("a function that performs `Db` is used where `fn() -> Unit` is expected"), "{e}");
}

#[tokio::test]
async fn an_effect_can_carry_a_function_and_its_effects() {
    let mut cb = codebase().await;
    let src = r#"
effect Put<a> { fn put(x: a): Unit }

fn collect<a, e>(f: fn() -> Unit / {Put<a>, e}): List<a> / {e} {
  handle f() with Put(xs: List<a> = []) { put(x) => resume((), List.append(xs, x)), return(v) => xs }
}

fn runAll<e>(fs: List<fn() -> Unit / {e}>): Unit / {e} { List.fold(fs, (), fn(u, f) => f()) }

fn both(): Unit / {Db} { runAll(collect(fn() => { Put.put(lift(fn() => Db.put("k", "v"))); Put.put(lift(fn() => Db.put("l", "w"))) })) }
"#;
    edit(&mut cb, &format!("{LIFT}\n{src}")).await.unwrap();
    let e = refused(&mut cb, "fn both(): Unit { runAll(collect(fn() => Put.put(lift(fn() => Db.put(\"k\", \"v\"))))) }").await;
    assert!(e.contains("S0401") && e.contains("undeclared effect `Db` in `both`"), "{e}");
    // An error names an effect as it is written.
    let e = refused(&mut cb, "fn hidden(): Unit { let f: fn() -> Unit = fn() => Put.put(1); f() }").await;
    assert!(e.contains("a function that performs `Put<Int>` is used where `fn() -> Unit` is expected"), "{e}");
}

#[tokio::test]
async fn an_effect_has_one_type_in_a_set() {
    let mut cb = codebase().await;
    edit(
        &mut cb,
        "effect Ask<a> { fn ask(): a }
fn number(): Int / {Ask<Int>} { Ask.ask() }
fn text(): Text / {Ask<Text>} { Ask.ask() }
fn fails(x: Text): Unit / {Fail<Text>} { Fail.fail(x) }
fn catchInt<e>(f: fn() -> Unit / {Fail<Int>, e}): Result<Unit, Int> / {e} { catch(f) }",
    )
    .await
    .unwrap();
    for (src, first, second, label) in [
        // Written together.
        ("fn go(x: Int): Unit / {Fail<Int>, Fail<Text>} { Fail.fail(x) }", "Fail<Int>", "Fail<Text>", "this names `Fail` twice"),
        ("fn go(f: fn() -> Unit / {Fail<Int>, Fail<Text>}): Int { 1 }", "Fail<Int>", "Fail<Text>", "this names `Fail` twice"),
        // Performed by one body, in the order they are written.
        ("fn go(b: Bool): Unit / {Fail<Text>} { if b { Fail.fail(\"a\") } else { Fail.fail(1) } }", "Fail<Text>", "Fail<Int>", "this performs `Fail<Int>`"),
        ("fn go(): Text / {Ask<Text>} { let n = number(); let t = text(); \"${n} ${t}\" }", "Ask<Int>", "Ask<Text>", "this performs `Ask<Text>`"),
        // Also when a handler around both would take them.
        (
            "fn go(b: Bool): Bool { match catch(fn() => if b { Fail.fail(\"a\") } else { Fail.fail(1) }) { Ok(_) => true, Err(_) => false } }",
            "Fail<Text>",
            "Fail<Int>",
            "this performs `Fail<Int>`",
        ),
        // Brought together by a function and the one that it is given.
        (
            "fn go(): Result<Unit, Text> { match catch(fn() => catchInt(fn() => fails(\"hi\"))) { Ok(_) => Ok(()), Err(t) => Err(t) } }",
            "Fail<Int>",
            "Fail<Text>",
            "`catchInt` is given both here",
        ),
    ] {
        let e = refused(&mut cb, src).await;
        assert!(e.contains("\"S0333\"") && e.contains(&format!("`{first}` and `{second}` in one effect set")) && e.contains(label), "{src}\n{e}");
    }
    for src in [
        // The same type twice, some of it found only here.
        "fn one(b: Bool): Unit / {Fail<List<Int>>} { if b { Fail.fail([]) } else { Fail.fail([1]) } }",
        // One handled before the other joins it.
        "fn two(): Unit / {Fail<Text>} { match catch(fn() => Fail.fail(1)) { Ok(_) => fails(\"a\"), Err(n) => Fail.fail(\"bad number ${n}\") } }",
        "fn three(): Result<Unit, Int> / {Fail<Text>} { let r = catchInt(fn() => Fail.fail(1)); fails(\"a\"); r }",
        // A handler inside, for a function that may fail with anything.
        "fn four<e>(f: fn() -> Int / {e}): Int / {e} { match catch(fn() => { let n = f(); if n < 0 { Fail.fail(n) } else { n } }) { Ok(n) => n, Err(n) => 0 - n } }",
    ] {
        edit(&mut cb, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"));
    }
}

/// Code that names an effect of a module by a `use` line is shown with its full name, so that can
/// be written too.
#[tokio::test]
async fn an_effect_of_a_module_goes_by_its_full_name() {
    let mut cb = codebase().await;
    edit(&mut cb, "effect mail.Post { fn send(to: Text): Bool }\neffect mail.Ask<a> { fn ask(): a }").await.unwrap();
    edit(&mut cb, "use mail.{Ask, Post}\nfn greet(): Bool / {Ask<Text>, Post} { Post.send(Ask.ask()) }").await.unwrap();
    let main = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&main).await.unwrap();
    let shown = cb.print(&cb.naming(&ns), "greet", &ns["greet"], &[]).unwrap();
    let head = shown.lines().next().unwrap();
    assert!(head.contains("mail.Ask<Text>") && head.contains("mail.Post"), "{shown}");
    edit(&mut cb, &shown.replace("mail.Post.send(mail.Ask.ask())", "!mail.Post.send(mail.Ask.ask())")).await.unwrap();
    edit(&mut cb, "fn twice<e>(f: fn() -> Bool / {mail.Post, e}): Bool / {mail.Post, e} { f() && f() }").await.unwrap();

    let e = refused(&mut cb, "fn lost(): Bool / {mail.Pots} { true }").await;
    assert!(e.contains("unknown effect `mail.Pots`"), "{e}");
    let e = refused(&mut cb, "fn lost(): Bool / {e} { true }").await;
    assert!(e.contains("unknown effect parameter `e`"), "{e}");
}

#[tokio::test]
async fn a_handler_needs_something_to_handle() {
    let mut cb = codebase().await;
    let e = refused(&mut cb, "fn safe<e>(f: fn() -> Unit / {e}): Result<Unit, Text> / {e} { catch(f) }").await;
    assert!(e.contains("\"S0334\"") && e.contains("this `catch` can never catch anything"), "{e}");
    assert!(e.contains("name it in the type of the function that performs it, as in `f: fn() -> Unit / {Fail<Text>, e}`"), "{e}");
    edit(&mut cb, "fn safe<e>(f: fn() -> Unit / {Fail<Text>, e}): Result<Unit, Text> / {e} { catch(f) }").await.unwrap();

    let logged = |eff: &str| {
        format!(
            "effect Note {{ fn note(s: Text): Unit }}
fn quiet<e>(f: fn() -> Int / {{{eff}}}): Int / {{e}} {{ handle f() with Note {{ note(_) => resume(()) }} }}"
        )
    };
    let e = refused(&mut cb, &logged("e")).await;
    assert!(e.contains("\"S0334\"") && e.contains("this handler of `Note` can never run") && e.contains("as in `f: fn() -> Unit / {Note, e}`"), "{e}");
    edit(&mut cb, &logged("Note, e")).await.unwrap();
    // A handler whose body performs nothing at all is only unused.
    edit(&mut cb, "fn none(): Int { handle 1 with Note { note(_) => resume(()) } }").await.unwrap();
}

#[tokio::test]
async fn handlers_stay_apart_from_functions_only_where_they_can() {
    let mut cb = codebase().await;
    edit(&mut cb, "effect Ask<a> { fn ask(): a }\ntype Hook<f> = { name: Text, run: f }").await.unwrap();
    // `f` may fail too, and this must not catch it.
    let own = "match catch(fn() => { let n = f(); if n > 1 { Fail.fail(\"big\") } else { n } }) { Ok(n) => n, Err(_) => 0 }";
    for (params, eff, shown) in [
        ("page: Html<fn() -> Unit / {e}>, f: fn() -> Int / {e}", "e", "Html<fn() -> Unit / {e}>"),
        ("f: fn() -> Int / {e}", "Ask<fn() -> Unit / {e}>, e", "Ask<fn() -> Unit / {e}>"),
    ] {
        let e = refused(&mut cb, &format!("fn run<e>({params}): Int / {{{eff}}} {{ {own} }}")).await;
        assert!(e.contains("\"S0335\"") && e.contains(&format!("a function inside `{shown}` can't be kept apart from the handlers of `run`")), "{e}");
        assert!(e.contains("`run` handles `Fail` itself"), "{e}");
        // Without a handler of its own there is nothing to keep apart.
        edit(&mut cb, &format!("fn run<e>({params}): Int / {{{eff}}} {{ f() }}")).await.unwrap();
    }
    for params in [
        "page: Html<Int>, f: fn() -> Int / {e}",
        "page: Html<fn() -> Unit / {Db}>, f: fn() -> Int / {e}",
        "hooks: List<Hook<fn() -> Int / {e}>>, other: Option<fn() -> Unit / {e}>, f: fn() -> Int / {e}",
        "page: Html<fn() -> Unit / {Fail<Text>}>, f: fn() -> Int / {Fail<Text>, e}",
    ] {
        edit(&mut cb, &format!("fn run<e>({params}): Int / {{e}} {{ {own} }}")).await.unwrap_or_else(|e| panic!("{params}\n{e}"));
    }
}

/// A handler that was saved before its effect changed is checked against the effect as it is now:
/// it stays on the old version when it no longer answers every operation, by the right names.
#[tokio::test]
async fn a_saved_handler_has_to_fit_its_effect_as_it_is_now() {
    let before = "effect Ask { fn ask(n: Int): Int }
fn helper(): Int / {Ask} { Ask.ask(1) }
fn run(): Int { let x = 5; handle helper() with Ask { ask(n) => resume(n + x) } }";
    for (after, why) in [
        ("effect Ask { fn ask(n: Int): Int  fn more(): Int }\nfn helper(): Int / {Ask} { Ask.more() }", "the handler does not handle `more`"),
        ("effect Ask { fn ask(): Int }\nfn helper(): Int / {Ask} { Ask.ask() }", "`ask` takes 0 parameters, the clause names 1"),
        ("effect Ask { fn ask(n: Int, m: Int): Int }\nfn helper(): Int / {Ask} { Ask.ask(1, 2) }", "`ask` takes 2 parameters, the clause names 1"),
        ("effect Ask { fn tell(n: Int): Int }\nfn helper(): Int / {Ask} { Ask.tell(1) }", "`Ask` has no operation `ask`"),
    ] {
        let mut cb = codebase().await;
        edit(&mut cb, before).await.unwrap();
        let req = EditRequest { source: Some(after.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        let r = cb.edit("main", &req).await.unwrap();
        let todos: Vec<(&str, &str)> = r.todos.iter().map(|t| (t.name.as_str(), t.error.as_str())).collect();
        assert!(matches!(&todos[..], [("run", e)] if e.contains(why)), "{after}: {todos:?}");
    }
}

/// The methods of a trait perform effects as functions do: the program's own, a table's, by the
/// name it has now, and an origin's.
#[tokio::test]
async fn a_traits_methods_perform_the_effects_they_name() {
    let mut cb = codebase().await;
    edit(&mut cb, "effect Ask { fn ask(): Int }\ntable links: Table<Text, Int>\ntable users: Table<Text, Int>\norigin api = \"https://api.example.com\"")
        .await
        .unwrap();
    for (from, to) in [("links", "archive"), ("users", "links")] {
        let req = EditRequest { renames: vec![(from.into(), to.into())], author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        cb.edit("main", &req).await.unwrap();
    }
    let size = "trait Size<a> { fn size(x: a): Int / {Ask, Db<archive>, Fail<a>, Http<api>} }
fn sum<a: Size>(x: a, y: a): Int / {Ask, Db<archive>, Fail<a>, Http<api>} { Size.size(x) + Size.size(y) }
fn first<a: Size>(x: a): Result<Int, a> / {Db<archive>, Http<api>} { handle catch(fn() => Size.size(x)) with Ask { ask() => resume(3) } }
impl Size<Text> { fn size(x: Text): Int / {Ask, Db<archive>, Fail<Text>} { match Table.get(archive, x) { Some(n) => n + Ask.ask(), None => Fail.fail(x) } } }";
    edit(&mut cb, size).await.unwrap();
    for (src, why) in [
        ("fn quiet<a: Size>(x: a): Int / {Ask, Fail<a>, Http<api>} { Size.size(x) }", "undeclared effect `Db<archive>`"),
        ("fn other<a: Size>(x: a): Result<Int, Text> / {Ask, Db<archive>, Http<api>} { catch(fn() => Size.size(x)) }", "S0302"),
        ("impl Size<Int> { fn size(x: Int): Int / {Fail<Text>} { x } }", "may not perform `Fail<Text>`"),
        ("impl Size<Int> { fn size(x: Int): Int { if x < 0 { Fail.fail(\"no\") } else { x } } }", "performs `Fail<Text>`"),
        ("impl Size<Int> { fn size(x: Int): Int { Option.withDefault(Table.get(links, \"a\"), x) } }", "performs `Db<links>`"),
        ("trait Odd<a> { fn odd(x: a): Int / {Fail<Int>, Fail<Text>} }", "S0333"),
    ] {
        let e = refused(&mut cb, src).await;
        assert!(e.contains(why), "{src}\n{e}");
    }
}

/// `<public>` is what code says that reaches any public address. An origin that it names may be a private one.
#[tokio::test]
async fn a_call_on_a_named_origin_is_said_by_its_name() {
    let mut cb = codebase().await;
    let api = "origin Api = \"http://api.internal\"
fn ok<a, b>(r: Result<a, b>): Bool { match r { Ok(_) => true, Err(_) => false } }
fn read(): Bool / {Http<Api>} { ok(Http.read(Api, Request.get(\"/\"))) }
fn any(o: Origin): Bool / {Http} { ok(Http.read(o, Request.get(\"/\"))) }
fn outside(o: Origin): Bool / {Http<public>} { ok(Http.read(o, Request.get(\"/\"))) }
fn both(): Bool / {Http} { read() || any(Api) || outside(Api) }
fn passes(): Bool / {Http<public>} { outside(Api) }
fn run<e>(f: fn() -> Bool / {e}): Bool / {e} { f() }";
    edit(&mut cb, api).await.unwrap();
    for (src, why) in [
        ("fn f(): Bool / {Http<public>} { ok(Http.read(Api, Request.get(\"/\"))) }", "undeclared effect `Http<Api>`"),
        ("fn f(): Bool / {Http<public>} { read() }", "undeclared effect `Http<Api>`"),
        ("fn f(): Bool / {Http<public>} { run(read) }", "undeclared effect `Http<Api>`"),
        ("fn f(): Bool / {Http<public>} { any(Api) }", "undeclared effect `Http`"),
        ("fn f(): Bool / {Http<public>} { let read = Http.read; ok(read(Api, Request.get(\"/\"))) }", "undeclared effect `Http`"),
        ("fn f(): Bool / {Net<public>} { ok(Http.send(Api, Request.post(\"/\"))) }", "undeclared effect `Net<Api>`"),
        ("fn needs(f: fn() -> Bool / {Http<public>}): Bool / {Http<public>} { f() }\nfn f(): Bool / {Http<public>} { needs(read) }", "S0403"),
    ] {
        let e = refused(&mut cb, src).await;
        assert!(e.contains(why), "{src}\n{e}");
    }
}

/// What a type says a function performs has to exist.
#[tokio::test]
async fn an_effect_in_a_type_has_to_exist() {
    let mut cb = codebase().await;
    edit(&mut cb, "effect Ask { fn ask(): Int }").await.unwrap();
    for src in [
        "trait Odd<a> { fn odd(x: a): Int / {Asks} }",
        "type Job = { run: fn() -> Int / {Asks} }",
        "type Job = Now(fn(fn() -> Int / {Asks}) -> Int)",
        "fn run(f: fn() -> Int / {Asks}): Int { 1 }",
        "fn run(): Int { let f: fn() -> Int / {Asks} = fn() => 1; 1 }",
    ] {
        let e = refused(&mut cb, src).await;
        assert!(e.contains("S0402") && e.contains("unknown effect `Asks`") && e.contains("a similar name exists: `Ask`"), "{src}\n{e}");
    }
}

/// A test may perform any effect, and its type doesn't say so.
#[tokio::test]
async fn code_cannot_use_a_test() {
    let mut cb = codebase().await;
    let base = "test notes.saves { Db.put(\"k\", \"v\"); true }
fn run<e>(f: fn() -> Bool / {e}): Bool / {e} { f() }
fn fine(): Bool { true }
fn uses(): Bool { fine() }";
    edit(&mut cb, base).await.unwrap();
    for (src, test) in [
        ("fn quiet(): Bool { notes.saves() }", "notes.saves"),
        ("fn quiet(): Bool { run(notes.saves) }", "notes.saves"),
        ("fn quiet(): fn() -> Bool { notes.saves }", "notes.saves"),
        ("use notes.{saves}\nfn quiet(): List<fn() -> Bool> { [saves] }", "notes.saves"),
        ("test again { notes.saves() }", "notes.saves"),
        ("test loud { Db.put(\"k\", \"v\"); true }\nfn quiet(): Bool { loud() }", "loud"),
        ("test loops { loops() }", "loops"),
    ] {
        let e = refused(&mut cb, src).await;
        assert!(e.contains("S0408") && e.contains(&format!("`{test}` is a test, and code can't use one")), "{src}\ngot {e}");
    }

    // What called a function that becomes a test keeps the function.
    let req =
        EditRequest { source: Some("test fine { Db.put(\"k\", \"v\"); true }".into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let r = cb.edit("main", &req).await.unwrap();
    let left: Vec<(&str, String)> = r.todos.iter().map(|t| (t.name.as_str(), t.error.to_string())).collect();
    assert!(matches!(&left[..], [("uses", why)] if why.contains("`fine` is a test")), "{left:?}");
}
