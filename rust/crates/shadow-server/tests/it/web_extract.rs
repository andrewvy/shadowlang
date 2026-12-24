//! HTTP library phase 5: extractors. A router handler's parameters (after a guard's value)
//! are filled before it runs: `Body<T>`, `Query<T>`, `Path<T>`, `FormBody<T>`, `Request`, or
//! a type with an `impl Extract`. The first that fails is the answer.

use crate::web;

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

async fn parts(r: reqwest::Response) -> (u16, Value) {
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn err(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

/// The tutorial's items API (examples/tutorial/14-json-api.shd), served as getting-started.md shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tutorials_items_api_fills_its_handlers_parameters_from_the_request() {
    const ITEMS: &str = include_str!("../../../../../examples/tutorial/14-json-api.shd");
    let (srv, _dir) = web::serve_app_granting(ITEMS, &[("ROUTER", "items.router")], &["Db"], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let post = |body: &str, token: Option<&str>| {
        let mut r = c.post(format!("{base}/lists/home/items")).body(body.to_string());
        if let Some(t) = token {
            r = r.header("authorization", format!("Bearer {t}"));
        }
        r.send()
    };
    assert_eq!(
        parts(post(r#"{"title": "milk", "tags": [7]}"#, None).await.unwrap()).await,
        (401, err("unauthorized", "send Authorization: Bearer <token>")),
        "the Caller extractor runs first"
    );
    assert_eq!(
        parts(post(r#"{"title": "milk", "tags": [7]}"#, Some("s3cret")).await.unwrap()).await,
        (400, err("bad_request", "tags[0]: expected Text, found 7"))
    );
    assert_eq!(parts(post("not json", Some("s3cret")).await.unwrap()).await, (400, err("bad_request", "the body is not valid JSON")));
    let (s, v) = parts(post(r#"{"title": "milk", "tags": ["shop"]}"#, Some("s3cret")).await.unwrap()).await;
    assert_eq!((s, v), (201, json!({ "list": "home", "title": "milk", "due": 0, "tags": ["shop"], "by": "ann" })));
    assert_eq!(parts(c.get(format!("{base}/search?q=milk")).send().await.unwrap()).await, (200, json!(["item:home:milk"])));
    let (s, v) = parts(c.get(format!("{base}/search?q=milk&page=two")).send().await.unwrap()).await;
    assert_eq!(s, 400, "{v}");
    assert!(v["error"]["message"].as_str().unwrap().starts_with("query: page"), "{v}");
    srv.stop().await;
}

const APP: &str = r#"
type Who = { name: Text }
type At = { org: Text, rest: Text }
type Login = { user: Text, remember: Option<Text> }

fn app.who(req: Request): Result<Who, HttpError> {
  match Request.header(req, "x-who") { Some(n) => Ok(Who { name: n }), None => Err(HttpError.unauthorized("who?")) }
}

fn app.files(w: Who, at: Path<At>, req: Request): Text { w.name ++ " " ++ Request.method(req) ++ " " ++ at.value.org ++ ":" ++ at.value.rest }
fn app.login(f: FormBody<Login>): Text { f.value.user ++ " " ++ Option.withDefault(f.value.remember, "-") }
fn app.home(): Text { "home" }

fn app.router(): Router {
  Router.routes([
    Route.get("/", app.home),
    Route.post("/login", app.login),
    Route.with(app.who, Router.routes([Route.get("/f/:org/*rest", app.files)])),
  ])
}

test app.formAndGuard {
  let login = Request.withHeader(Request.new("POST", "/login", "user=ann&remember=yes"), "content-type", "application/x-www-form-urlencoded");
  let files = Request.withHeader(Request.new("GET", "/f/acme/a/b.txt", ""), "x-who", "bo");
  Response.body(Router.handle(app.router(), login)) == "ann yes"
    && Response.body(Router.handle(app.router(), files)) == "bo GET acme:a/b.txt"
    && Response.status(Router.handle(app.router(), Request.new("GET", "/f/acme/x", ""))) == 401
    && Response.body(Router.handle(app.router(), Request.new("GET", "/", ""))) == "home"
}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forms_paths_and_a_guards_value_fill_handlers_over_http_and_in_tests() {
    let (srv, _dir) = web::serve_app_granting(APP, &[("ROUTER", "app.router")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let r = c.post(format!("{base}/login")).header("content-type", "application/x-www-form-urlencoded").body("user=ann").send().await.unwrap();
    assert_eq!(parts(r).await, (200, json!("ann -")));
    let r = c.get(format!("{base}/f/acme/docs/a%20b.txt")).header("x-who", "bo").send().await.unwrap();
    assert_eq!(parts(r).await, (200, json!("bo GET acme:docs/a b.txt")));
    assert_eq!(parts(c.get(format!("{base}/")).send().await.unwrap()).await, (200, json!("home")));
    srv.stop().await;
}

/// Such a body is no form that leaves out all its fields: the client has to send it another way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_that_is_not_a_form_is_refused_as_one() {
    let (srv, _dir) = web::serve_app_granting(APP, &[("ROUTER", "app.router")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let url = format!("http://{}/login", srv.addr);
    let refused = (415, err("unsupported_media_type", "send a form, as application/x-www-form-urlencoded or multipart/form-data"));
    let lacks = (400, err("bad_request", "form: user is required"));
    let file = "--edge\r\ncontent-disposition: form-data; name=\"user\"\r\n\r\nann\r\n--edge--\r\n";
    for (sent_as, body, want) in [
        (Some("application/x-www-form-urlencoded; charset=UTF-8"), "user=ann", (200, json!("ann -"))),
        (Some("Application/X-WWW-Form-Urlencoded"), "user=", (200, json!(" -"))),
        (Some("application/x-www-form-urlencoded"), "", lacks.clone()),
        (Some("multipart/form-data; boundary=edge"), file, (200, json!("ann -"))),
        (Some("application/json"), r#"{ "user": "ann" }"#, refused.clone()),
        (Some("text/plain"), "user=ann", refused.clone()),
        (None, "user=ann", refused),
        // Without a body it is a form with no fields, whatever it says that it is.
        (Some("application/json"), "", lacks.clone()),
        (None, "", lacks),
    ] {
        let mut r = c.post(&url).body(body);
        if let Some(t) = sent_as {
            r = r.header("content-type", t);
        }
        assert_eq!(parts(r.send().await.unwrap()).await, want, "{sent_as:?} {body}");
    }
    // Bytes that are no text are a body too.
    let r = c.post(&url).header("content-type", "application/octet-stream").body(vec![0xff, 0xfe]).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 415);
    srv.stop().await;
}

const IMPORT: &str = r#"
type Row = { name: Text }
type Import = { rows: List<Row> }
fn im.typed(b: Body<Import>): Text { "${List.length(b.value.rows)} rows" }
fn im.json(req: Request): Text {
  match Option.andThen(Option.andThen(Request.json(req), fn(j) => Json.get(j, "rows")), Json.list) {
    Some(rows) => "${List.length(rows)} rows",
    None => "no rows",
  }
}
fn im.router(): Router { Router.limit(Router.routes([Route.post("/typed", im.typed), Route.post("/json", im.json)]), Limits { body: 4194304 }) }
"#;

/// JSON is as large as the body that brings it may be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn json_is_read_up_to_the_limit_of_its_route() {
    let (srv, _dir) = web::serve_app(IMPORT, &[("ROUTER", "im.router")], web::local()).await;
    let c = reqwest::Client::new();
    let sent = |n: usize| format!(r#"{{ "rows": [{}] }}"#, vec![format!(r#"{{ "name": "{}" }}"#, "x".repeat(1000)); n].join(","));
    for path in ["/typed", "/json"] {
        let post = |body: String| c.post(format!("http://{}{path}", srv.addr)).body(body).send();
        assert_eq!(parts(post(sent(3000)).await.unwrap()).await, (200, json!("3000 rows")), "{path}");
        assert_eq!(post(sent(5000)).await.unwrap().status().as_u16(), 413, "{path}");
    }
    srv.stop().await;
}

const OWN_FORMS: &str = r#"
type Range = { from: Int, to: Int }
impl Form<Range> {
  fn fromForm(j: Json): Result<Range, Text> {
    match Option.andThen(Json.get(j, "days"), Json.text) { Some("week") => Ok(Range { from: 1, to: 7 }), _ => Err("days is `week`") }
  }
}
type Id = Id(Int)
impl Form<Id> { fn fromForm(j: Json): Result<Id, Text> { Ok(Id(List.length(Json.keys(j)))) } }

fn app.shown(r: Range): Text { Int.toText(r.from) ++ "-" ++ Int.toText(r.to) }
fn app.asked(q: Query<Range>): Text { "query " ++ app.shown(q.value) }
fn app.at(at: Path<Range>): Text { "path " ++ app.shown(at.value) }
fn app.sent(f: FormBody<Range>): Text { "form " ++ app.shown(f.value) }
fn app.many(q: Query<Id>): Int { match q.value { Id(n) => n } }
fn app.router(): Router {
  Router.routes([Route.get("/asked", app.asked), Route.get("/at/:days", app.at), Route.post("/sent", app.sent), Route.get("/many", app.many)])
}

test app.readsThemInTests {
  let form = fn(req) => Request.withHeader(req, "content-type", "application/x-www-form-urlencoded");
  let answer = fn(method, path, sent) => Response.body(Router.handle(app.router(), form(Request.new(method, path, sent))));
  answer("GET", "/asked?days=week", "") == "query 1-7" && answer("GET", "/at/week", "") == "path 1-7"
    && answer("POST", "/sent", "days=week") == "form 1-7" && answer("GET", "/many?a=1&b=2", "") == "2"
    && Text.contains(answer("GET", "/asked?from=1&to=7", ""), "days is `week`")
}
"#;

/// What a type's own `impl Form` says of a query, a path and a form holds for an app's tests as it
/// does for its server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_types_own_form_reads_queries_paths_and_forms() {
    let (srv, _dir) = web::serve_app_granting(OWN_FORMS, &[("ROUTER", "app.router"), ("GET /by-itself", "app.asked")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    for (path, wants) in [
        ("/asked?days=week", (200, json!("query 1-7"))),
        ("/by-itself?days=week", (200, json!("query 1-7"))),
        ("/at/week", (200, json!("path 1-7"))),
        ("/many?a=1&b=2", (200, json!(2))),
        ("/asked?from=1&to=7", (400, err("bad_request", "query: days is `week`"))),
        ("/at/month", (400, err("bad_request", "path: days is `week`"))),
    ] {
        assert_eq!(parts(c.get(format!("{base}{path}")).send().await.unwrap()).await, wants, "{path}");
    }
    let r = c.post(format!("{base}/sent")).header("content-type", "application/x-www-form-urlencoded").body("days=week").send().await.unwrap();
    assert_eq!(parts(r).await, (200, json!("form 1-7")));
    srv.stop().await;
}

const DEFAULTS: &str = r#"
type Level = Low | High
type Money = { cents: Int }
type Size = S(Int)
impl Decode<Size> { fn decode(j: Json): Result<Size, Text> { match Json.int(j) { Some(n) => Ok(S(n)), None => Err("not a size") } } }
type NewTask = {
  title: Text,
  #[default(Low)] level: Level,
  #[default(["a"])] tags: List<Text>,
  #[default(Money { cents: 5 })] price: Money,
  #[default(Some(3))] days: Option<Int>,
  #[default(true)] open: Bool,
  #[default(S(4))] size: Size,
}
type Find = { #[default("*")] q: Text, #[default(1)] page: Int, #[default(Some(20))] per: Option<Int>, #[default(true)] open: Bool }

fn app.add(b: Body<NewTask>): NewTask { b.value }
fn app.all(b: Body<List<NewTask>>): Text { Text.join(List.map(b.value, fn(t) => t.title ++ Int.toText(t.price.cents)), ",") }
fn app.find(q: Query<Find>): Find { q.value }
fn app.send(f: FormBody<Find>): Find { f.value }
fn app.router(): Router {
  Router.routes([Route.post("/tasks", app.add), Route.post("/all", app.all), Route.get("/find", app.find), Route.post("/find", app.send)])
}
"#;

/// JSON, a query and a form may leave out what has a default. A `null` is what it always is, and so
/// is a text that is sent empty. Browsers leave out a box that isn't checked, so that is `false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_field_that_a_request_leaves_out_is_its_default() {
    let (srv, _dir) = web::serve_app_granting(DEFAULTS, &[("ROUTER", "app.router")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let whole = |more: Value| {
        let mut task =
            json!({ "title": "t", "level": "Low", "tags": ["a"], "price": { "cents": 5 }, "days": 3, "open": true, "size": { "tag": "S", "values": [4] } });
        more.as_object().unwrap().iter().for_each(|(k, v)| task[k] = v.clone());
        task
    };
    for (path, body, want) in [
        ("tasks", json!({ "title": "t" }), Ok(whole(json!({})))),
        (
            "tasks",
            json!({ "title": "t", "level": "High", "tags": [], "days": null, "open": false }),
            Ok(whole(json!({ "level": "High", "tags": [], "days": null, "open": false }))),
        ),
        (
            "tasks",
            json!({ "title": "t", "size": 9, "price": { "cents": 0 } }),
            Ok(whole(json!({ "price": { "cents": 0 }, "size": { "tag": "S", "values": [9] } }))),
        ),
        (
            "tasks",
            json!({ "level": null, "price": {} }),
            Err(r#"level: expected one of "Low", "High", found null; price.cents: missing (expected Int); title: missing (expected Text)"#),
        ),
        ("all", json!([{ "title": "a" }, { "title": "b", "price": { "cents": 1 } }, { "title": "c" }]), Ok(json!("a5,b1,c5"))),
    ] {
        let r = c.post(format!("{base}/{path}")).header("content-type", "application/json").body(body.to_string()).send().await.unwrap();
        let want = want.map_or_else(|message| (400, err("bad_request", message)), |v| (200, v));
        assert_eq!(parts(r).await, want, "{path} {body}");
    }
    let found = |q: &str, page: i64, per: Option<i64>, open: bool| Ok(json!({ "open": open, "page": page, "per": per, "q": q }));
    for (sent, want) in [
        ("", found("*", 1, Some(20), false)),
        ("q=&page=&per=", found("", 1, None, false)),
        ("q=+x&page=+2&per=5&open=false", found(" x", 2, Some(5), false)),
        ("page=two&open=", Err("open must be true or false; page must be a whole number")),
    ] {
        let asked = c.get(format!("{base}/find?{sent}")).send().await.unwrap();
        let form = c.post(format!("{base}/find")).header("content-type", "application/x-www-form-urlencoded").body(sent).send().await.unwrap();
        for (what, r) in [("query", asked), ("form", form)] {
            let want = want.clone().map_or_else(|message| (400, err("bad_request", &format!("{what}: {message}"))), |v| (200, v));
            assert_eq!(parts(r).await, want, "{what} {sent}");
        }
    }
    srv.stop().await;
}

const CHOICES: &str = r#"
type Pet = { name: Text, age: Int, tame: Bool, note: Option<Text> }
fn app.find(q: Query<Pet>): Pet { q.value }
fn app.send(f: FormBody<Pet>): Pet { f.value }
fn app.hand(req: Request): Result<Pet, HttpError> { let p: Pet = Request.decodeQuery(req)?; Ok(p) }
fn app.router(): Router { Router.routes([Route.get("/find", app.find), Route.post("/find", app.send), Route.get("/hand", app.hand)]) }
"#;

/// A name that is misspelled is not an empty text, and a "no" that somebody chose is no yes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_query_and_a_form_are_read_as_they_are_meant_or_refused() {
    let (srv, _dir) = web::serve_app_granting(CHOICES, &[("ROUTER", "app.router")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let pet = |tame: bool| Ok(json!({ "name": "Tom", "age": 3, "tame": tame, "note": null }));
    let mut sent = vec![
        ("name=Tom&age=3".to_string(), pet(false)),
        ("name=&age=3".into(), Ok(json!({ "name": "", "age": 3, "tame": false, "note": null }))),
        ("nmae=Tom&age=3".into(), Err("name is required")),
        ("name&age=&tame=".into(), Err("age is required; tame must be true or false")),
        ("".into(), Err("age is required; name is required")),
    ];
    for (words, tame) in [
        (["true", "on", "yes", "1", "True", "YES", "+on+"], pet(true)),
        (["false", "off", "no", "0", "False", "NO", "+off+"], pet(false)),
        (["2", "maybe", "y", "null", "undefined", "tru", "yes+no"], Err("tame must be true or false")),
    ] {
        sent.extend(words.map(|word| (format!("name=Tom&age=3&tame={word}"), tame.clone())));
    }
    for (sent, want) in sent {
        let form = c.post(format!("{base}/find")).header("content-type", "application/x-www-form-urlencoded").body(sent.clone()).send();
        let (asked, hand) = (c.get(format!("{base}/find?{sent}")).send(), c.get(format!("{base}/hand?{sent}")).send());
        for (what, r) in [("form", form.await), ("query", asked.await), ("query", hand.await)] {
            let want = want.clone().map_or_else(|message| (400, err("bad_request", &format!("{what}: {message}"))), |v| (200, v));
            assert_eq!(parts(r.unwrap()).await, want, "{what} {sent}");
        }
    }
    srv.stop().await;
}

/// A motto may be empty, and keeps its spaces.
const KINDS: &str = r#"
opaque type Email = { raw: Text } for app.email, Encode.Email
fn app.email(t: Text): Result<Email, Text> { if Text.contains(t, "@") { Ok(Email { raw: t }) } else { Err("expected an email address") } }
impl Encode<Email> { fn encode(e: Email): Text { e.raw } }
impl Decode<Email> { fn decode(j: Json): Result<Email, Text> { match Json.text(j) { Some(t) => app.email(t), None => Err("expected a text") } } }

opaque type UserId = { n: Int } for app.userId, Encode.UserId
fn app.userId(n: Int): Result<UserId, Text> { if n > 0 { Ok(UserId { n: n }) } else { Err("the first user is 1") } }
impl Encode<UserId> { fn encode(id: UserId): Int { id.n } }
impl Decode<UserId> { fn decode(j: Json): Result<UserId, Text> { match Json.int(j) { Some(n) => app.userId(n), None => Err("expected the number of a user") } } }

opaque type Motto = { raw: Text } for Encode.Motto, Decode.Motto
impl Encode<Motto> { fn encode(m: Motto): Text { m.raw } }
impl Decode<Motto> { fn decode(j: Json): Result<Motto, Text> { match Json.text(j) { Some(t) => Ok(Motto { raw: t }), None => Err("expected a text") } } }

opaque type Agreed = { yes: Bool } for Encode.Agreed, Decode.Agreed
impl Encode<Agreed> { fn encode(a: Agreed): Bool { a.yes } }
impl Decode<Agreed> {
  fn decode(j: Json): Result<Agreed, Text> { match Json.bool(j) { Some(yes) => if yes { Ok(Agreed { yes: yes }) } else { Err("agree first") }, None => Err("expected yes") } }
}

type Most<a> = { of: a }
impl<a: Decode + Order> Decode<Most<a>> {
  fn decode(j: Json): Result<Most<a>, Text> { let of: a = Decode.decode(j)?; match List.max([of]) { Some(of) => Ok(Most { of: of }), None => Err("none") } }
}

type Sort = Newest | Oldest
type Who = { email: Email, motto: Motto, sort: Sort, user: UserId }
type Find = {
  sort: Option<Sort>,
  #[default(Oldest)] then: Sort,
  email: Option<Email>,
  motto: Option<Motto>,
  done: Option<Bool>,
  #[default(Some(true))] open: Option<Bool>,
  agreed: Option<Agreed>,
}
type At<a> = { sort: Sort, user: a }

fn app.join(f: FormBody<Who>): Who { f.value }
fn app.joins(q: Query<Who>): Who { q.value }
fn app.hand(req: Request): Result<Who, HttpError> { Request.decodeQuery(req) }
fn app.find(q: Query<Find>): Find { q.value }
fn app.at(at: Path<At<UserId>>): At<UserId> { at.value }
fn app.most(at: Path<At<Most<Int>>>): Int { at.value.user.of }
fn app.router(): Router {
  Router.routes([
    Route.post("/who", app.join), Route.get("/who", app.joins), Route.get("/hand", app.hand), Route.get("/find", app.find),
    Route.get("/at/:sort/:user", app.at), Route.get("/most/:sort/:user", app.most),
  ])
}
"#;

/// Whatever JSON reads from a text or a number, a query, a path and a form read too: a type goes by
/// its own `Decode`, and one whose constructors take no arguments by their names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_query_and_a_form_read_types_of_the_app_as_json_does() {
    let (srv, _dir) = web::serve_app_granting(KINDS, &[("ROUTER", "app.router"), ("GET /by-itself/:sort/:user", "app.at")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let who = |email: &str, motto: &str, sort: &str, user: i64| Ok(json!({ "email": email, "motto": motto, "sort": sort, "user": user }));
    for (sent, want) in [
        ("email=a%40b&motto=x&sort=Newest&user=7", who("a@b", "x", "Newest", 7)),
        // As it was sent if the type takes that, and else without the spaces around it.
        ("email=+a%40b&motto=+x+&sort=+Newest&user=+7+", who(" a@b", " x ", "Newest", 7)),
        // A text that looks like a number is a text for a type that takes one.
        ("email=a%40b&motto=007&sort=Oldest&user=007", who("a@b", "007", "Oldest", 7)),
        ("email=a%40b&motto=&sort=Newest&user=1", who("a@b", "", "Newest", 1)),
        ("email=a%40b&motto=++&sort=Newest&user=1", who("a@b", "  ", "Newest", 1)),
        ("", Err("email is required; motto is required; sort is required; user is required")),
        ("email=&motto=&sort=+&user=", Err("email is required; sort is required; user is required")),
        (
            "email=a&motto=x&sort=newest&user=ann",
            Err(r#"email: expected an email address; sort: expected one of "Newest", "Oldest", found "newest"; user: expected the number of a user"#),
        ),
        // What is wrong with a number is said of the number, and of a text for a type around a text.
        (
            "email=12&motto=x&sort=0&user=0",
            Err(r#"email: expected an email address; sort: expected one of "Newest", "Oldest", found "0"; user: the first user is 1"#),
        ),
    ] {
        let form = c.post(format!("{base}/who")).header("content-type", "application/x-www-form-urlencoded").body(sent).send();
        let (asked, hand) = (c.get(format!("{base}/who?{sent}")).send(), c.get(format!("{base}/hand?{sent}")).send());
        for (what, r) in [("form", form.await), ("query", asked.await), ("query", hand.await)] {
            let want = want.clone().map_or_else(|message| (400, err("bad_request", &format!("{what}: {message}"))), |v| (200, v));
            assert_eq!(parts(r.unwrap()).await, want, "{what} {sent}");
        }
    }
    let nothing = json!({ "sort": null, "then": "Oldest", "email": null, "motto": null, "done": null, "open": true, "agreed": null });
    let with = |more: Value| {
        let mut found = nothing.clone();
        more.as_object().unwrap().iter().for_each(|(k, v)| found[k] = v.clone());
        (200, found)
    };
    for (path, want) in [
        ("find", with(json!({}))),
        // Empty is None for an Option, and the default for a type that has no value for an empty text.
        ("find?sort=&then=&email=&motto=&done=&open=&agreed=", with(json!({ "open": null }))),
        (
            "find?sort=Newest&then=Newest&email=a@b&motto=m&done=no&open=0",
            with(json!({ "sort": "Newest", "then": "Newest", "email": "a@b", "motto": "m", "done": false, "open": false })),
        ),
        ("find?done=yes&open=ON&agreed=on", with(json!({ "done": true, "agreed": true }))),
        ("find?agreed=1", with(json!({ "agreed": true }))),
        ("find?agreed=no", (400, err("bad_request", "query: agreed: agree first"))),
        ("find?agreed=5", (400, err("bad_request", "query: agreed: expected yes"))),
        ("find?done=maybe&email=a", (400, err("bad_request", "query: done must be true or false; email: expected an email address"))),
        ("at/Newest/7", (200, json!({ "sort": "Newest", "user": 7 }))),
        ("by-itself/Newest/7", (200, json!({ "sort": "Newest", "user": 7 }))),
        ("at/New/x", (400, err("bad_request", r#"path: sort: expected one of "Newest", "Oldest", found "New"; user: expected the number of a user"#))),
        ("most/Oldest/7", (200, json!(7))),
        ("most/Oldest/x", (400, err("bad_request", r#"path: user: expected Int, found "x""#))),
    ] {
        assert_eq!(parts(c.get(format!("{base}/{path}")).send().await.unwrap()).await, want, "{path}");
    }
    srv.stop().await;
}

const SEVERAL: &str = r#"
type Day = Mon | Tue | Wed
opaque type Room = { n: Int } for app.room, Encode.Room
fn app.room(n: Int): Result<Room, Text> { if n > 0 { Ok(Room { n: n }) } else { Err("the first room is 1") } }
impl Encode<Room> { fn encode(r: Room): Int { r.n } }
impl Decode<Room> { fn decode(j: Json): Result<Room, Text> { match Json.int(j) { Some(n) => app.room(n), None => Err("expected the number of a room") } } }
type Trip = { name: Text, days: List<Day>, #[default([2])] seats: List<Int>, tags: List<Text>, rooms: List<Room>, yes: List<Bool>, note: Option<Text>, #[default(1)] nights: Int, paid: Bool }

fn trip.query(q: Query<Trip>): Trip { q.value }
fn trip.form(f: FormBody<Trip>): Trip { f.value }
fn trip.hand(req: Request): Json {
  let all = fn(name: Text) => [Request.queryAll(req, name), Request.formAll(req, name)];
  Json.from([[[Option.withDefault(Request.query(req, "tags"), "-")], [Option.withDefault(Request.form(req, "tags"), "-")]], all("tags"), all("none")])
}
fn trip.router(): Router { Router.routes([Route.get("/trip", trip.query), Route.post("/trip", trip.form), Route.post("/hand", trip.hand)]) }

test trip.inTests {
  let send = fn(req: Request, name: Text, value: Text) => Request.withFormField(req, name, value);
  let req = send(send(send(Request.post("/trip"), "name", "a"), "tags", "x"), "tags", "y");
  Request.formAll(req, "tags") == ["x", "y"] && Request.form(req, "tags") == Some("x") && Text.contains(Response.body(Router.handle(trip.router(), req)), "[\"x\",\"y\"]")
}
"#;

/// Under one name a query and a form can send several values, as a group of boxes does. A list has
/// all of them, in order. A field that takes one value doesn't take the first and say nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_has_all_that_is_sent_under_its_name_and_any_other_field_takes_one() {
    let (srv, _dir) = web::serve_app_granting(SEVERAL, &[("ROUTER", "trip.router")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let trip = |more: Value| {
        let mut t = json!({ "name": "a", "days": [], "seats": [], "tags": [], "rooms": [], "yes": [], "note": null, "nights": 1, "paid": false });
        more.as_object().unwrap().iter().for_each(|(k, v)| t[k] = v.clone());
        Ok(t)
    };
    let wrong: Vec<String> = (0..30).map(|i| format!("seats=x{i}")).collect();
    for (sent, want) in [
        // None is an empty list whatever the default, since browsers send nothing for boxes that aren't checked.
        ("name=a", trip(json!({}))),
        ("name=a&days=Tue", trip(json!({ "days": ["Tue"] }))),
        (
            "days=Wed&name=a&days=Mon&seats=3&seats=+1&rooms=7&rooms=8&yes=on&yes=no&tags=x&tags=x",
            trip(json!({ "days": ["Wed", "Mon"], "seats": [3, 1], "rooms": [7, 8], "yes": [true, false], "tags": ["x", "x"] })),
        ),
        // What is empty is left out, unless it is a value of its own as a text is.
        ("name=a&days=&seats=&seats=2&rooms=+&yes=&tags=&tags=x", trip(json!({ "seats": [2], "tags": ["", "x"] }))),
        (
            "name=a&days=Mon&days=Sun&rooms=1&rooms=0&rooms=x&yes=maybe",
            Err(concat!(
                r#"days[1]: expected one of "Mon", "Tue", "Wed", found "Sun"; rooms[1]: the first room is 1; "#,
                "rooms[2]: expected the number of a room; yes[0] must be true or false"
            )),
        ),
        (
            "name=a&name=b&note=&note=&nights=2&nights=2&paid=off&paid=on",
            Err("name takes 1 value, found 2; nights takes 1 value, found 2; note takes 1 value, found 2; paid takes 1 value, found 2"),
        ),
        (&wrong.join("&"), Err("name is required; ")),
    ] {
        let parted: String = sent
            .split('&')
            .map(|kv| {
                let (k, v) = kv.split_once('=').unwrap();
                format!("--edge\r\ncontent-disposition: form-data; name=\"{k}\"\r\n\r\n{}\r\n", v.replace('+', " "))
            })
            .collect::<String>()
            + "--edge--\r\n";
        let post = |path: &str, kind: &str, body: &str| c.post(format!("{base}/{path}")).header("content-type", kind).body(body.to_string()).send();
        let (urlencoded, multipart) = ("application/x-www-form-urlencoded", "multipart/form-data; boundary=edge");
        for (what, r) in [
            ("query", c.get(format!("{base}/trip?{sent}")).send().await),
            ("form", post("trip", urlencoded, sent).await),
            ("form", post("trip", multipart, &parted).await),
        ] {
            let (status, got) = parts(r.unwrap()).await;
            match &want {
                Ok(t) => assert_eq!((status, &got), (200, t), "{what} {sent}"),
                // The first 20 that are wrong are named.
                Err(m) if m.ends_with("; ") => {
                    let said = got["error"]["message"].as_str().unwrap();
                    assert!(status == 400 && said.starts_with(&format!("{what}: {m}seats[0] must be a whole number; ")), "{said}");
                    assert!(said.contains("seats[18]") && said.ends_with("; and more") && !said.contains("seats[19]"), "{said}");
                }
                Err(m) => assert_eq!((status, got), (400, err("bad_request", &format!("{what}: {m}"))), "{what} {sent}"),
            }
        }
        let all: Vec<String> = sent.split('&').filter_map(|kv| kv.strip_prefix("tags=")).map(String::from).collect();
        let first = all.first().cloned().unwrap_or("-".into());
        for (kind, body) in [(urlencoded, sent), (multipart, &*parted)] {
            let got = parts(post(&format!("hand?{sent}"), kind, body).await.unwrap()).await;
            assert_eq!(got, (200, json!([[[first], [first]], [all, all], [[], []]])), "{kind} {sent}");
        }
    }
    srv.stop().await;
}

const READ_AS_TEXT: &str = r#"
type Note = { title: Text, tag: Option<Text> }
type Find = { q: Text, tags: List<Text> }
fn app.add(b: Body<Note>): Text { b.value.title }
fn app.send(f: FormBody<Note>): Text { f.value.title }
fn app.find(q: Query<Find>): Text { q.value.q }
fn app.hand(req: Request): Text { Option.withDefault(Request.query(req, "q"), "-") ++ Text.join(Request.queryAll(req, "tags"), ",") }
fn app.field(req: Request): Text { Option.withDefault(Request.form(req, "title"), "-") ++ Text.join(Request.formAll(req, "tag"), ",") }
fn app.body(req: Request): Text { Request.body(req) }
fn app.json(req: Request): Text { match Request.json(req) { Some(_) => "JSON", None => "no JSON" } }
fn app.size(req: Request): Int { Bytes.size(Request.bodyBytes(req)) }
fn app.itself(body: Text): Text { body }
fn app.router(): Router {
  Router.routes([
    Route.post("/add", app.add), Route.post("/send", app.send), Route.get("/find", app.find), Route.get("/hand", app.hand),
    Route.post("/field", app.field), Route.post("/body", app.body), Route.post("/json", app.json), Route.post("/size", app.size),
  ])
}

test app.saysItInTests {
  let e = Option.withDefault(Bytes.fromList([233]), Bytes.fromText(""));
  let cafe = fn(before: Text, after: Text) => Bytes.join([Bytes.fromText(before ++ "caf"), e, Bytes.fromText(after)]);
  let answer = fn(path: Text, kind: Text, body: Bytes) => Response.body(Router.handle(app.router(), Request.withBytes(Request.post(path), kind, body)));
  Text.contains(answer("/add", "application/json", cafe("{ \"title\": \"", "\" }")), "the body is not UTF-8 text")
    && Text.contains(answer("/send", "application/x-www-form-urlencoded", cafe("title=", "")), "form: title is not UTF-8 text")
    && Text.contains(answer("/body", "text/plain", cafe("", "")), "the body is not UTF-8 text")
    && answer("/body", "text/plain", Bytes.fromText("café")) == "café" && answer("/size", "text/plain", cafe("", "")) == "4"
    && Text.contains(Response.body(Router.handle(app.router(), Request.get("/hand?q=caf%E9"))), "query: q is not UTF-8 text")
}
"#;

/// What is read as text has to be UTF-8. Anything else, such as "é" from a program that still sends
/// Latin-1, is refused where it is read, and never changed without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_no_text_is_refused_where_it_is_read() {
    let (srv, _dir) = web::serve_app_granting(READ_AS_TEXT, &[("ROUTER", "app.router"), ("POST /itself", "app.itself")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let refused = |message: &str| (400, err("bad_request", message));
    let ok = |text: &str| (200, json!(text));
    let part = |title: &[u8]| [b"--edge\r\ncontent-disposition: form-data; name=\"title\"\r\n\r\n", title, b"\r\n--edge--\r\n"].concat();
    let (urlencoded, multipart) = ("application/x-www-form-urlencoded", "multipart/form-data; boundary=edge");
    for (path, kind, body, want) in [
        ("add", "application/json", &b"{ \"title\": \"caf\xe9\" }"[..], refused("the body is not UTF-8 text")),
        ("add", "application/json", "{ \"title\": \"café \u{fffd}\" }".as_bytes(), ok("café \u{fffd}")),
        ("send", urlencoded, b"title=caf%E9&tag=%E9", refused("form: tag is not UTF-8 text; title is not UTF-8 text")),
        ("send", urlencoded, b"title=caf\xe9", refused("form: title is not UTF-8 text")),
        ("send", urlencoded, b"title=caf%C3%A9&unread=%E9", ok("café")),
        ("send", multipart, &part(b"caf\xe9"), refused("form: title is not UTF-8 text")),
        ("send", multipart, &part("café".as_bytes()), ok("café")),
        ("field", urlencoded, b"title=%E9", refused("form: title is not UTF-8 text")),
        ("field", urlencoded, b"title=a&tag=b&tag=%E9", refused("form: tag is not UTF-8 text")),
        ("body", "text/plain", b"caf\xe9", refused("the body is not UTF-8 text")),
        ("itself", "text/plain", b"caf\xe9", refused("the body is not UTF-8 text")),
        ("json", "application/json", b"\"caf\xe9\"", ok("no JSON")),
        ("size", "text/plain", b"caf\xe9", (200, json!(4))),
    ] {
        let r = c.post(format!("{base}/{path}")).header("content-type", kind).body(body.to_vec()).send().await.unwrap();
        assert_eq!(parts(r).await, want, "{path} {kind} {}", body.escape_ascii());
    }
    for (path, want) in [
        ("find?q=caf%E9", refused("query: q is not UTF-8 text")),
        ("find?q=a&tags=b&tags=%E9", refused("query: tags[1] is not UTF-8 text")),
        ("find?q=caf%C3%A9+%EF%BF%BD&unread=%E9", ok("café \u{fffd}")),
        ("hand?q=caf%E9", refused("query: q is not UTF-8 text")),
        ("hand?q=a&tags=b&tags=%E9", refused("query: tags is not UTF-8 text")),
        ("hand?q=a&unread=%E9", ok("a")),
    ] {
        assert_eq!(parts(c.get(format!("{base}/{path}")).send().await.unwrap()).await, want, "{path}");
    }
    // A person reads it on a page.
    let page = c.get(format!("{base}/hand?q=%E9")).header("accept", "text/html").send().await.unwrap();
    assert_eq!(page.status().as_u16(), 400);
    let page = page.text().await.unwrap();
    assert!(page.contains("<p>Query: q is not UTF-8 text.</p>"), "{page}");
    srv.stop().await;
}

/// Only `at.email` and `at.page` make an Email and a Page.
const TYPES_INSIDE: &str = r#"
opaque type Email = { raw: Text } for at.email, at.raw
fn at.email(raw: Text): Result<Email, Text> { if Text.contains(raw, "@") { Ok(Email { raw: raw }) } else { Err("not an email") } }
fn at.raw(e: Email): Text { e.raw }
impl Decode<Email> { fn decode(j: Json): Result<Email, Text> { match Json.text(j) { Some(raw) => at.email(raw), None => Err("expected text") } } }

opaque type Page<a> = { items: List<a> } for at.page, at.items
fn at.page<a>(items: List<a>): Page<a> { Page { items: items } }
fn at.items<a>(p: Page<a>): List<a> { p.items }
impl<a: Decode> Decode<Page<a>> { fn decode(j: Json): Result<Page<a>, Text> { let items: List<a> = Decode.decode(j)?; Ok(at.page(items)) } }

type Signup = { name: Text, email: Email, friends: Option<Page<Email>> }

fn app.shown(es: List<Email>): Text { Text.join(List.map(es, at.raw), ",") }
fn app.signup(b: Body<Signup>): Text {
  let friends = match b.value.friends { Some(p) => app.shown(at.items(p)), None => "none" };
  b.value.name ++ " " ++ at.raw(b.value.email) ++ " " ++ friends
}
fn app.friends(b: Body<Page<Email>>): Text { app.shown(at.items(b.value)) }
fn app.list(b: Body<List<Email>>): Text { app.shown(b.value) }
fn app.router(): Router {
  Router.routes([Route.post("/signup", app.signup), Route.post("/friends", app.friends), Route.post("/list", app.list)])
}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_typed_body_uses_the_impls_of_the_types_inside() {
    let (srv, _dir) = web::serve_app_granting(TYPES_INSIDE, &[("ROUTER", "app.router")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    for (path, body, want) in [
        ("signup", json!({ "name": "ann", "email": "a@b.c" }), Ok("ann a@b.c none")),
        ("signup", json!({ "name": "ann", "email": "a@b.c", "friends": ["b@b", "c@c"] }), Ok("ann a@b.c b@b,c@c")),
        ("signup", json!({ "name": "ann", "email": "nobody" }), Err("email: not an email")),
        ("signup", json!({ "name": "ann", "email": { "raw": "nobody" } }), Err("email: expected text")),
        ("signup", json!({ "name": "ann", "email": "a@b.c", "friends": ["x"] }), Err("friends: [0]: not an email")),
        ("friends", json!(["b@b", "c@c"]), Ok("b@b,c@c")),
        ("friends", json!({ "items": [] }), Err("expected a list, found an object")),
        ("list", json!(["a@b.c", "b@b"]), Ok("a@b.c,b@b")),
        ("list", json!(["a@b.c", { "raw": "x" }]), Err("[1]: expected text")),
    ] {
        let got = parts(c.post(format!("{base}/{path}")).body(body.to_string()).send().await.unwrap()).await;
        let want = want.map_or_else(|m| (400, err("bad_request", m)), |t| (200, json!(t)));
        assert_eq!(got, want, "{path} {body}");
    }
    srv.stop().await;
}

async fn promote(app: &str) -> Result<(), String> {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(app.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.map_err(|e| e.message())?;
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes = [("ROUTER".to_string(), "bad.router".to_string())].into_iter().collect();
    envs.create("prod", Some(routes), Some(vec![]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.map(|_| ()).map_err(|e| e.message())
}

/// A route that is given one by one, with no router around it.
const BY_ITSELF: &str = r#"
type Who = { name: Text }
type At = { list: Text, n: Int }
type Item = { title: Text }
type Find = { q: Text, most: Option<Int> }
type Size = { width: Int, height: Int }
impl Extract<Who> {
  fn extract(req: Request): Result<Who, HttpError> {
    match Request.header(req, "x-who") { Some(n) => Ok(Who { name: n }), None => Err(HttpError.unauthorized("who?")) }
  }
}
impl Respond<Item> { fn respond(i: Item): Response { Response.text(201, i.title) } }

fn add(w: Who, at: Path<At>, b: Body<Item>): Item { Item { title: "${w.name} ${at.value.list} ${at.value.n} ${b.value.title}" } }
fn find(q: Query<Find>): Text { q.value.q ++ " " ++ Int.toText(Option.withDefault(q.value.most, 10)) }
fn sent(f: FormBody<Item>, req: Request): Option<Item> { if Request.method(req) == "POST" { Some(f.value) } else { None } }
fn size(f: FormBody<Size>): Int { f.value.width * f.value.height }
fn any(w: Who, req: Request): Text { w.name ++ " " ++ Request.method(req) }
fn byPlace(list: Text, n: Int, body: Text): Text { list ++ Int.toText(n) ++ body }
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_by_itself_takes_typed_parameters_too() {
    let routes = [
        ("POST /lists/:list/:n", "add"),
        ("GET /find", "find"),
        ("POST /sent", "sent"),
        ("POST /size", "size"),
        ("ANY /any", "any"),
        ("PUT /place/:list/:n", "byPlace"),
    ];
    let (srv, _dir) = web::serve_app_granting(BY_ITSELF, &routes, &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let post = |path: &str, body: &str| c.post(format!("{base}{path}")).header("x-who", "ann").body(body.to_string()).send();
    assert_eq!(parts(post("/lists/home/2", r#"{ "title": "milk" }"#).await.unwrap()).await, (201, json!("ann home 2 milk")));
    assert_eq!(parts(post("/lists/home/two", r#"{ "title": "milk" }"#).await.unwrap()).await.0, 400);
    assert_eq!(parts(post("/lists/home/2", "{}").await.unwrap()).await, (400, err("bad_request", "title: missing (expected Text)")));
    let anybody = c.post(format!("{base}/lists/home/2")).body("{}").send().await.unwrap();
    assert_eq!(parts(anybody).await, (401, err("unauthorized", "who?")), "from left to right");
    assert_eq!(parts(c.get(format!("{base}/find?q=milk&most=3")).send().await.unwrap()).await, (200, json!("milk 3")));
    assert_eq!(parts(c.get(format!("{base}/find?q=milk&most=few")).send().await.unwrap()).await.0, 400);
    let form =
        |path: &str, body: &str| c.post(format!("{base}{path}")).header("content-type", "application/x-www-form-urlencoded").body(body.to_string()).send();
    assert_eq!(parts(form("/sent", "title=milk").await.unwrap()).await, (201, json!("milk")));
    let both = err("bad_request", "form: height is required; width must be a whole number");
    assert_eq!(parts(form("/size", "width=wide").await.unwrap()).await, (400, both));
    assert_eq!(parts(c.delete(format!("{base}/any")).header("x-who", "bo").send().await.unwrap()).await, (200, json!("bo DELETE")));
    assert_eq!(parts(c.put(format!("{base}/place/home/2")).body("x").send().await.unwrap()).await, (200, json!("home2x")));
    srv.stop().await;
}

#[tokio::test]
async fn promote_says_what_a_route_by_itself_can_not_take() {
    let src = r#"
type Who = { name: Text }
type Item = { title: Text }
type Find = { q: List<List<Text>> }
fn mixed(list: Text, n: Int, b: Body<Item>): Text { list }
fn raw(b: Body<Item>, whole: Text): Text { whole }
fn who(w: Who): Text { w.name }
fn later(b: Body<Item>, w: Who): Text { w.name }
fn wrong(q: Query<Find>): Text { "" }
fn few(a: Text): Text { a }
"#;
    let routes =
        [("POST /l/:list/:n", "mixed"), ("POST /raw", "raw"), ("GET /who", "who"), ("POST /later", "later"), ("GET /wrong", "wrong"), ("GET /few", "few")];
    let (mut envs, h) = crate::web_respond::env_with(src, &routes).await;
    let e = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err().expect("the promote is refused").to_string();
    for want in [
        "POST /l/:list/:n: the handler mixed takes Text next to Body<Item>, and only a handler that takes nothing else gets parts of the path or the body by place: with `type At = { list: Text, n: Int }`, take `at: Path<At>` and read `at.value.list`",
        "POST /raw: the handler raw takes Text next to Body<Item>, and only a handler that takes nothing else gets parts of the path or the body by place: for the body as it came, take `req: Request` and use `Request.body(req)`",
        "GET /who: the handler who takes Who first, but no guard (Route.with) is in front of it to pass one on, and Who has no `impl Extract`",
        "POST /later: the handler later takes Who, which no extractor fills: use Body<T>, Query<T>, Path<T>, FormBody<T>, Request, or a type with `impl Extract`",
        "GET /wrong: the handler wrong reads Query<Find>: `Find` has no `Form`",
        "GET /few needs a handler that takes one Request, typed parameters such as Path<T>, or no parameters; this one takes Text",
    ] {
        assert!(e.contains(want), "{want}\n{e}");
    }
}

#[tokio::test]
async fn promote_checks_what_extractors_read() {
    // Path<T> may only name the route's own parameters.
    let e = promote(
        r#"
type At = { id: Text, slug: Text }
fn bad.show(at: Path<At>): Text { at.value.id }
fn bad.router(): Router { Router.routes([Route.get("/n/:id", bad.show)]) }
"#,
    )
    .await
    .unwrap_err();
    assert!(e.contains("GET /n/:id in bad.router: the handler bad.show reads Path<At> from the path, but the route has no :slug (it has :id)"), "{e}");
    // A plain first parameter needs a guard in front of the handler to pass it on: the checker
    // says so at edit (Router<c>), and promote would too.
    let e = promote(
        r#"
type Who = { name: Text }
fn bad.me(w: Who): Text { w.name }
fn bad.router(): Router { Router.routes([Route.get("/me", bad.me)]) }
"#,
    )
    .await
    .unwrap_err();
    assert!(e.contains("expected `Router`, found `Router<Who>`"), "{e}");
    // The checker refuses a parameter no extractor fills, at edit.
    let e = promote(
        r#"
type Who = { name: Text }
fn bad.me(r: Request, w: Who): Text { w.name }
fn bad.router(): Router { Router.routes([Route.get("/me", bad.me)]) }
"#,
    )
    .await
    .unwrap_err();
    assert!(e.contains("`fn(Request, Who) -> Text` is not a handler a router can call"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_impl_fills_only_the_type_that_it_is_for() {
    let src = r#"
type Session<role> = { who: Text, role: role }
type Member = { since: Int }
type Admin = { level: Int }
impl Extract<Session<Member>> {
  fn extract(req: Request): Result<Session<Member>, HttpError> {
    Ok(Session { who: Option.withDefault(Request.header(req, "x-who"), "?"), role: Member { since: 7 } })
  }
}
fn mine(s: Session<Member>): Text { "${s.who} ${s.role.since}" }
fn all(s: Session<Admin>): Text { "${s.who} ${s.role.level}" }
fn also(b: Body<Text>, s: Session<Admin>): Text { "${s.who} ${b.value}" }
"#;
    let (srv, _dir) = web::serve_app(src, &[("GET /mine", "mine")], web::local()).await;
    let r = reqwest::Client::new().get(format!("http://{}/mine", srv.addr)).header("x-who", "bo").send().await.unwrap();
    assert_eq!(parts(r).await, (200, json!("bo 7")));
    srv.stop().await;

    let (mut envs, h) = crate::web_respond::env_with(src, &[("GET /all", "all"), ("POST /also", "also")]).await;
    let e = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err().expect("the promote is refused").to_string();
    for want in [
        "GET /all: the handler all takes Session<Admin> first, but no guard (Route.with) is in front of it to pass one on, and Session<Admin> has no `impl Extract`",
        "POST /also: the handler also takes Session<Admin>, which no extractor fills",
    ] {
        assert!(e.contains(want), "{want}\n{e}");
    }
    let router = "fn app(): Router { Router.routes([Route.get(\"/all\", all)]) }";
    let e = promote(&format!("{src}{router}").replace("app()", "bad.router()")).await.unwrap_err();
    assert!(e.contains("expected `Router`, found `Router<Session<Admin>>`"), "{e}");
}
