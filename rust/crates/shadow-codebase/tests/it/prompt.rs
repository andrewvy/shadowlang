//! Code that is typed at a prompt: its type and effects are worked out, and it is held to every
//! rule that saved code is held to.

use shadow_codebase::prompt::{Checked, Named};
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::ast::{Label, Type};
use shadow_core::error::ShadowError;
use shadow_lang::surface::SStmt;
use shadow_lang::{Typed, parse_typed};
use shadow_store::MemoryStore;
use std::sync::Arc;

const SAVED: &str = "type User = { name: Text, email: Text@Personal }
fn user(): User { User { name: \"Ada\", email: \"a@b.example\" } }
fn twice<e>(f: fn(Int) -> Int / {e}, n: Int): Int / {e} { f(f(n)) }";

async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(SAVED.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.unwrap();
    cb
}

async fn check(cb: &mut Codebase, given: &[Named], src: &str) -> Result<Checked, Box<ShadowError>> {
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let place = cb.place(ns).await.unwrap();
    let Ok(Typed::Statements(s)) = parse_typed(src) else { panic!("{src}") };
    let [SStmt::Expr { e, .. }] = &s[..] else { panic!("{src}") };
    cb.check_typed(&place, &[], given, e, src).await
}

/// The type and the effects of `src`.
async fn is(cb: &mut Codebase, given: &[Named], src: &str) -> String {
    let c = check(cb, given, src).await.unwrap_or_else(|e| panic!("{src}: {}", e.to_json()));
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let naming = cb.naming(&ns);
    format!("{} / {{{}}}", c.shown(cb, &naming), c.performs(cb, &naming).join(", "))
}

#[tokio::test]
async fn an_expression_has_the_type_and_the_effects_that_it_performs() {
    let mut cb = codebase().await;
    for (src, what) in [
        ("1 + 2", "Int / {}"),
        ("user()", "User / {}"),
        ("Clock.now()", "Int / {Clock}"),
        ("twice(fn(n) => n + Random.int(3), 1)", "Int / {Random}"),
        ("fn(n: Int) => Log.info(\"${n}\")", "fn(Int) -> Unit / {Log} / {}"),
        ("[]", "List<a> / {}"),
        ("<p>Hi</p>", "Html / {}"),
        ("[<p>Hi</p>, <br />]", "List<Html> / {}"),
        ("<button on:click={1}>One</button>", "Html<Int> / {}"),
    ] {
        assert_eq!(is(&mut cb, &[], src).await, what, "{src}");
    }
    assert!(check(&mut cb, &[], "[]").await.unwrap().is_open());
}

#[tokio::test]
async fn a_value_keeps_its_label() {
    let mut cb = codebase().await;
    let email = check(&mut cb, &[], "user().email").await.unwrap();
    assert_eq!(email.label, Label::Personal);
    let given = [Named { name: "email".into(), ty: Type::Text, label: Label::Personal }];
    // What is made of it is as personal, and goes nowhere that it couldn't go in saved code.
    assert_eq!(is(&mut cb, &given, "email ++ \"!\"").await, "Text@Personal / {}");
    assert!(check(&mut cb, &given, "Log.info(email)").await.is_err());
}

#[tokio::test]
async fn mistakes_say_where_they_are() {
    let mut cb = codebase().await;
    let e = check(&mut cb, &[], "1 + usr()").await.unwrap_err();
    assert!(e.to_json().to_string().contains("S0201"), "{}", e.to_json());
    let e = check(&mut cb, &[], "1 + \"a\"").await.unwrap_err();
    assert!(e.to_json().to_string().contains("S0302"), "{}", e.to_json());
}
