//! No route answers with secret data, however its handler came to be one.

use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

async fn edit(envs: &mut Environments, source: &str) -> Vec<String> {
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let r = envs.cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    r.todos.into_iter().map(|t| t.name).collect()
}

/// What keeps the branch from being promoted.
async fn blocked(envs: &mut Environments, env: &str) -> Vec<String> {
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    envs.evaluate(env, &ns, &PromoteOptions::default()).await.unwrap_or_else(|e| panic!("{}", e.to_json())).0.blocked
}

const MEMBER: &str = r#"type Member = { id: Text, apiKey: Text @Secret, email: Text @Personal }
fn member(): Member { Member { id: "m1", apiKey: "k", email: "a@b.c" } }
fn show(req: Request): Result<Member, HttpError> { Ok(member()) }
fn hello(req: Request): Text { member().id }
fn mail(req: Request): Text @Personal { member().email }
"#;

const WHY: &str = "leave it out, or say why it may leave with asPublic(Response.json(200, value), \"reason\")";

#[tokio::test]
async fn a_route_that_answers_with_a_secret_is_not_promoted() {
    let dir = std::env::temp_dir().join(format!("shadow-secrets-{}", std::process::id()));
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(&dir, store).unwrap(), EnvOptions::default());
    let routes = |all: &[(&str, &str)]| Some(all.iter().map(|(r, f)| (r.to_string(), f.to_string())).collect());
    envs.create("live", routes(&[("GET /show", "show"), ("GET /hello", "hello"), ("GET /mail", "mail")]), None, None, "agent:a").await.unwrap();
    envs.create("app", routes(&[("ROUTER", "app")]), None, None, "agent:a").await.unwrap();

    // Nothing in the code says that `show` is a handler. The environment does.
    edit(&mut envs, MEMBER).await;
    assert_eq!(blocked(&mut envs, "live").await, [format!("GET /show: the handler show answers with secret data: it holds Member.apiKey; {WHY}")]);

    // What the type looks like from outside is what counts.
    let shown = "impl Encode<Member> { fn encode(m: Member): Json { Json.object([\"id\", \"email\"], [Json.from(m.id), Json.from(m.email)]) } }
fn who(req: Request): Result<Member, Response> { Err(Response.text(401, \"sign in\")) }
fn mine(m: Member, req: Request): Text { m.id }
fn app(): Router { Router.routes([Route.get(\"/show\", show), Route.with(who, Router.routes([Route.get(\"/mine\", mine), Route.get(\"/again\", again)]))]) }
fn again(m: Member, req: Request): Member { m }";
    assert_eq!(edit(&mut envs, shown).await, [""; 0]);
    assert_eq!(blocked(&mut envs, "live").await, [""; 0]);
    assert_eq!(blocked(&mut envs, "app").await, [""; 0]);

    // An impl that gives out more reaches routes that were made before it.
    let more = "impl Encode<Member> { fn encode(m: Member): Json { Json.object([\"id\", \"key\"], [Json.from(m.id), Json.from(m.apiKey)]) } }";
    assert_eq!(edit(&mut envs, more).await, ["app"]);
    let own = |route: &str, f: &str| format!("{route}: the handler {f} answers with secret data: the impl for Member gives it out; {WHY}");
    assert_eq!(blocked(&mut envs, "live").await, [own("GET /show", "show")]);
    assert_eq!(blocked(&mut envs, "app").await, [own("GET /again in app", "again"), own("GET /show", "show")]);

    // It may leave where the code says why.
    let told = "fn show(req: Request): Response / {Declassify} { asPublic(Response.json(200, member()), \"shown once to its owner\") }
fn again(m: Member, req: Request): Response { Response.json(200, m.id) }";
    edit(&mut envs, told).await;
    let left = blocked(&mut envs, "live").await;
    assert_eq!(left, ["GET /show needs Declassify, which live does not grant"]);
    let _ = std::fs::remove_dir_all(&dir);
}
