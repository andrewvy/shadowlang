//! No route answers with secret data, however its handler came to be one, and none decides whether
//! a schedule runs again.

use crate::live::Live;

const MEMBER: &str = r#"type Member = { id: Text, apiKey: Text @Secret, email: Text @Personal }
fn member(): Member { Member { id: "m1", apiKey: "k", email: "a@b.c" } }
fn show(req: Request): Result<Member, HttpError> { Ok(member()) }
fn hello(req: Request): Text { member().id }
fn mail(req: Request): Text @Personal { member().email }
"#;

const WHY: &str = "leave it out, or say why it may leave with asPublic(Response.json(200, value), \"reason\")";

#[tokio::test]
async fn a_route_that_answers_with_a_secret_is_not_promoted() {
    let mut live = Live::new(&[("GET /show", "show"), ("GET /hello", "hello"), ("GET /mail", "mail")]).await;
    live.create("app", &[("ROUTER", "app")]).await;

    // Nothing in the code says that `show` is a handler. The environment does.
    live.edit(MEMBER).await;
    assert_eq!(live.blocked("live").await, [format!("GET /show: the handler show answers with secret data: it holds Member.apiKey; {WHY}")]);

    // What the type looks like from outside is what counts.
    let shown = "impl Encode<Member> { fn encode(m: Member): Json { Json.object([\"id\", \"email\"], [Json.from(m.id), Json.from(m.email)]) } }
fn who(req: Request): Result<Member, Response> { Err(Response.text(401, \"sign in\")) }
fn mine(m: Member, req: Request): Text { m.id }
fn app(): Router { Router.routes([Route.get(\"/show\", show), Route.with(who, Router.routes([Route.get(\"/mine\", mine), Route.get(\"/again\", again)]))]) }
fn again(m: Member, req: Request): Member { m }";
    assert_eq!(live.edit(shown).await, [""; 0]);
    assert_eq!(live.blocked("live").await, [""; 0]);
    assert_eq!(live.blocked("app").await, [""; 0]);

    // An impl that gives out more reaches routes that were made before it.
    let more = "impl Encode<Member> { fn encode(m: Member): Json { Json.object([\"id\", \"key\"], [Json.from(m.id), Json.from(m.apiKey)]) } }";
    assert_eq!(live.edit(more).await, ["app"]);
    let own = |route: &str, f: &str| format!("{route}: the handler {f} answers with secret data: the impl for Member gives it out; {WHY}");
    assert_eq!(live.blocked("live").await, [own("GET /show", "show")]);
    assert_eq!(live.blocked("app").await, [own("GET /again in app", "again"), own("GET /show", "show")]);

    // It may leave where the code says why.
    let told = "fn show(req: Request): Response / {Declassify} { asPublic(Response.json(200, member()), \"shown once to its owner\") }
fn again(m: Member, req: Request): Response { Response.json(200, m.id) }";
    assert_eq!(live.edit(told).await, [""; 0]);
    assert_eq!(live.blocked("live").await, [""; 0]);
}

#[tokio::test]
async fn no_secret_decides_whether_a_schedule_runs_again() {
    let mut live = Live::new(&[("SCHEDULE night daily at 03:00 Europe/Paris", "night")]).await;
    live.edit(MEMBER).await;
    live.edit("fn night(): Result<Int, Text> @Secret { if member().apiKey == \"k\" { Err(\"no\") } else { Ok(1) } }").await;
    let why = "runs again after an `Err`, and what it answers is labelled @Secret, so that would show something secret; if anyone may know what is decided there, say so with asPublic(value, \"reason\")";
    let blocked = [format!("schedule night (daily at 03:00 Europe/Paris) {why}")];
    assert_eq!(live.blocked("live").await, blocked);

    for fine in [
        "fn night(): Option<Int> @Secret { Text.toInt(member().apiKey) }",
        "fn night(): Result<Int, Text> / {Declassify} { if asPublic(member().apiKey == \"k\", \"which key it is\") { Err(\"no\") } else { Ok(1) } }",
        "fn night(): Result<Member, Text> { Ok(member()) }",
    ] {
        live.edit(fine).await;
        assert_eq!(live.blocked("live").await, [""; 0], "{fine}");
    }

    // Any `Err` counts. A type that an earlier version saved may have one of its own.
    live.saved_before("type Outcome = Fine | Err").await;
    live.edit("fn night(): Outcome @Secret { if member().apiKey == \"k\" { Outcome.Err } else { Outcome.Fine } }").await;
    assert_eq!(live.blocked("live").await, blocked);
}
