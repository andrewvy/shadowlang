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
