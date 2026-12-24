//! What a handler returns is answered as JSON through the `Encode` of the types inside it, on every
//! kind of route. Promote refuses a route whose answer has no JSON, and leaves one that answers
//! plain data at its handler, as before there was an `Encode`.

use crate::web;
use crate::web_respond::env_with;

use serde_json::{Value, json};
use shadow_deploy::env::PromoteOptions;

const APP: &str = r#"
opaque type Price = { cents: Int } for price.of, Encode.Price
fn price.of(cents: Int): Price { Price { cents: cents } }
impl Encode<Price> { fn encode(p: Price): Text { Int.toText(p.cents) ++ "c" } }
type Item = { name: Text, price: Price, was: Option<Price> }
type Refused = { why: Text, limit: Price }
type Plain = { name: Text, n: Int }
type Page = { item: Item }
impl Respond<Page> { fn respond(p: Page): Response { Response.json(203, p.item) } }

fn item(name: Text): Item { Item { name: name, price: price.of(350), was: None } }

fn app.item(name: Text): Option<Item> { if name == "none" { None } else { Some(item(name)) } }
fn app.items(_req: Request): List<Item> { [item("a"), item("b")] }
fn app.price(_req: Request): Price { price.of(5) }
fn app.kept(name: Text): Result<Option<Item>, HttpError> { if name == "bad" { Err(HttpError.badRequest("no")) } else { Ok(app.item(name)) } }
fn app.page(name: Text): Result<Page, HttpError> { Ok(Page { item: item(name) }) }
fn app.plain(name: Text): Plain { Plain { name: name, n: 1 } }
fn app.text(_req: Request): Text { "text" }

fn app.who(req: Request): Result<Text, HttpError> { match Request.bearer(req) { Some(t) => Ok(t), None => Err(HttpError.unauthorized("who?")) } }
fn app.stamped<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {e} { Response.withHeader(next(req), "x-stamp", "1") }
fn app.mine(who: Text, _req: Request): List<Price> { [price.of(Text.length(who))] }
fn app.routed(req: Request): Option<Item> { app.item(Option.withDefault(Request.param(req, "name"), "none")) }
fn app.routedPlain(_req: Request): Plain { Plain { name: "p", n: 2 } }
fn app.router(): Router {
  Router.merge(
    Router.routes([Route.get("/r/items/:name", app.routed), Route.get("/r/plain", app.routedPlain)]),
    Router.layer(Router.routes([Route.get("/r/layered/:name", app.routed), Route.with(app.who, Router.routes([Route.get("/r/mine", app.mine)]))]), app.stamped)
  )
}

/// A test gets the answers that the routes give.
test routerAnswersInTests {
  let get = fn(path: Text) => Response.body(Router.handle(app.router(), Request.withHeader(Request.get(path), "authorization", "Bearer abc")));
  [get("/r/items/a"), get("/r/plain"), get("/r/layered/a"), get("/r/mine")]
    == ["{\"name\":\"a\",\"price\":\"350c\",\"was\":null}", "{\"n\":2,\"name\":\"p\"}", "{\"name\":\"a\",\"price\":\"350c\",\"was\":null}", "[\"3c\"]"]
}
"#;

const ROUTES: &[(&str, &str)] = &[
    ("GET /item/:name", "app.item"),
    ("GET /items", "app.items"),
    ("GET /price", "app.price"),
    ("GET /kept/:name", "app.kept"),
    ("GET /page/:name", "app.page"),
    ("GET /plain/:name", "app.plain"),
    ("GET /text", "app.text"),
    ("ROUTER", "app.router"),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handlers_value_is_answered_as_its_types_are_written() {
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &[], web::local()).await;
    let c = reqwest::Client::new();
    let item = |name: &str| json!({ "name": name, "price": "350c", "was": null });
    let not_found = json!({ "error": { "code": "not_found", "message": "not found" } });
    for (path, status, want) in [
        ("/item/a", 200, item("a")),
        ("/item/none", 404, not_found.clone()),
        ("/items", 200, json!([item("a"), item("b")])),
        ("/price", 200, json!("5c")),
        ("/kept/a", 200, item("a")),
        ("/kept/none", 404, not_found.clone()),
        ("/kept/bad", 400, json!({ "error": { "code": "bad_request", "message": "no" } })),
        // The type's own answer comes before its JSON.
        ("/page/a", 203, item("a")),
        ("/plain/a", 200, json!({ "name": "a", "n": 1 })),
        ("/text", 200, json!("text")),
        ("/r/items/a", 200, item("a")),
        ("/r/items/none", 404, not_found),
        ("/r/plain", 200, json!({ "name": "p", "n": 2 })),
        ("/r/layered/a", 200, item("a")),
        ("/r/mine", 200, json!(["3c"])),
    ] {
        let r = c.get(format!("http://{}{path}", srv.addr)).bearer_auth("abc").send().await.unwrap();
        let (got, kind) = (r.status().as_u16(), r.headers()["content-type"].to_str().unwrap().to_string());
        let text = r.text().await.unwrap();
        assert_eq!((got, serde_json::from_str(&text).unwrap_or(Value::String(text))), (status, want), "{path}");
        assert_eq!(kind.starts_with("application/json"), path != "/text", "{path}: {kind}");
    }
    srv.stop().await;
}

#[tokio::test]
async fn a_route_that_answers_plain_data_stays_at_its_handler() {
    let (mut envs, h) = env_with(APP, ROUTES).await;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let at = p.record.entries;
    for (route, handler) in [("GET /plain/:name", "app.plain"), ("GET /text", "app.text"), ("GET /r/plain", "app.routedPlain")] {
        assert_eq!(at[route], ns[handler], "{route}");
    }
    for (route, handler) in [("GET /item/:name", "app.item"), ("GET /items", "app.items"), ("GET /price", "app.price"), ("GET /r/items/:name", "app.routed")] {
        assert_ne!(at[route], ns[handler], "{route}");
    }
    // What a type is written as is part of the routes that answer it, and of no other.
    let (mut envs, h) = env_with(
        &APP.replace("++ \"c\"", "++ \" cents\"").replace("test routerAnswersInTests", "test old").replace("350c", "350 cents").replace("3c", "3 cents"),
        ROUTES,
    )
    .await;
    let other = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap().record.entries;
    let moved: Vec<&String> = at.keys().filter(|r| at[*r] != other[*r]).collect();
    assert_eq!(
        moved,
        [
            "GET /item/:name",
            "GET /items",
            "GET /price",
            "GET /kept/:name",
            "GET /page/:name",
            "ROUTER",
            "GET /r/items/:name",
            "GET /r/layered/:name",
            "GET /r/mine"
        ]
    );
}

/// A type moves on, and its impls can't follow. A route says so, whether an environment names its
/// handler or a router does: it never does without them quietly.
#[tokio::test]
async fn no_route_does_without_an_impl_that_was_left_behind() {
    let src = "type User = { name: Text, key: Text }
type Team = { users: List<User> }
type Seen = { name: Text, key: Text }
type Ask = { name: Text, key: Text }
type New = { name: Text, key: Text }
type Caller = { name: Text, key: Text }
impl Encode<User> { fn encode(u: User): Text { u.name } }
impl Respond<Seen> { fn respond(s: Seen): Response { Response.text(200, s.name) } }
impl Form<Ask> { fn fromForm(_j: Json): Result<Ask, Text> { Ok(Ask { name: \"\", key: \"\" }) } }
impl Decode<New> { fn decode(_j: Json): Result<New, Text> { Ok(New { name: \"\", key: \"\" }) } }
impl Extract<Caller> { fn extract(_req: Request): Result<Caller, HttpError> { Ok(Caller { name: \"\", key: \"\" }) } }
fn team(_req: Request): Team { Team { users: [] } }
fn seen(_req: Request): Option<Seen> { None }
fn ask(q: Query<Ask>): Text { q.value.key }
fn new(b: Body<New>): Text { b.value.key }
fn caller(c: Caller): Text { c.key }
fn fine(_req: Request): Text { \"\" }";
    let routes = [("GET /team", "team"), ("GET /seen", "seen"), ("GET /ask", "ask"), ("POST /new", "new"), ("GET /caller", "caller"), ("GET /fine", "fine")];
    let (mut envs, h) = env_with(src, &routes).await;
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let edit = |source: String| shadow_codebase::EditRequest { source: Some(source), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let types: String = ["User", "Seen", "Ask", "New", "Caller"].iter().map(|t| format!("type {t} = {{ nick: Text, key: Text }}\n")).collect();
    let r = envs.cb.edit("main", &edit(types)).await.unwrap();
    let left: Vec<&str> = r.todos.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(left, ["Decode.New", "Encode.User", "Extract.Caller", "Form.Ask", "Respond.Seen"]);
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let e = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err().unwrap().to_string();
    let behind = |name: &str| format!("`{name}` is still for an earlier version of its type; change it, or delete it with `shadow delete {name}`");
    for part in [
        format!("GET /team: what the handler team returns can't be answered: {}", behind("Encode.User")),
        format!("GET /seen: what the handler seen returns can't be answered: {}", behind("Respond.Seen")),
        format!("GET /ask: the handler ask reads Query<Ask>: {}", behind("Form.Ask")),
        format!("POST /new: the handler new reads Body<New>: {}", behind("Decode.New")),
        format!("GET /caller: the handler caller takes Caller: {}", behind("Extract.Caller")),
    ] {
        assert!(e.contains(&part), "wants {part}\ngot {e}");
    }
    assert!(!e.contains("GET /fine"), "{e}");
    // Without the impls, the types are written and read by their structure. A caller has none.
    let deletes = left.iter().filter(|n| **n != "Extract.Caller").map(|n| n.to_string()).collect();
    let source = "impl Extract<Caller> { fn extract(_req: Request): Result<Caller, HttpError> { Ok(Caller { nick: \"\", key: \"\" }) } }";
    envs.cb.edit("main", &shadow_codebase::EditRequest { deletes, ..edit(source.into()) }).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
}

#[tokio::test]
async fn a_route_whose_answer_has_no_json_is_refused() {
    let src = "opaque type Token = { raw: Text } for tok
fn tok(): Token { Token { raw: \"\" } }
type Session = { token: Token }
fn a(_req: Request): Option<Session> { Some(Session { token: tok() }) }
fn b(_req: Request): Result<List<Token>, HttpError> { Ok([tok()]) }
fn c(_req: Request): Secret<Text> { Secret.wrap(\"s\") }
fn d(_req: Request): fn(Int) -> Int { fn(n) => n }
fn router(): Router { Router.routes([Route.get(\"/r\", fine)]) }
fn fine(_req: Request): Text { \"\" }";
    let (mut envs, h) = env_with(src, &[("GET /a", "a"), ("GET /b", "b"), ("GET /c", "c"), ("GET /d", "d"), ("ROUTER", "router")]).await;
    let e = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err().unwrap().to_string();
    let token = "`Token` is opaque, so it has no structural `Encode`; writing its structure would show what only the functions the type names may see: write `impl Encode<Token> { fn encode(x: Token): Text { ... } }`";
    for part in [
        format!("GET /a: what the handler a returns can't be answered: {token}"),
        format!("GET /b: what the handler b returns can't be answered: {token}"),
        "GET /c: what the handler c returns can't be answered: `Secret` is opaque, so it has no structural `Encode`; a secret cannot be written as JSON".into(),
        "GET /d: what the handler d returns can't be answered: `fn(Int) -> Int` has no `Encode`".into(),
    ] {
        assert!(e.contains(&part), "wants {part}\ngot {e}");
    }
    // In code, naming such a handler for a route is refused already.
    let edit = shadow_codebase::EditRequest {
        source: Some("fn router(): Router { Router.routes([Route.get(\"/r\", a)]) }".into()),
        author: "agent:a".into(),
        intent: "x".into(),
        ..Default::default()
    };
    let e = envs.cb.edit("main", &edit).await.err().unwrap().to_string();
    assert!(e.contains("router: `Token` is opaque, so it has no structural `Encode`: `Route.get` needs `Encode<Token>`"), "{e}");
}
