//! HTTP library phase 1 over HTTP: Request.decode into records (400s that name every wrong field),
//! Json.decode, and Request.decodeQuery, in handlers that return Result<T, HttpError>.

use crate::web;

use serde_json::{Value, json};
use shadow_server::Server;

const APP: &str = r#"
type NewNote = { title: Text, priority: Option<Int>, tags: List<Text>, owner: Option<Owner> }
type Owner = { name: Text, admin: Bool }
type Note = { list: Text, title: Text, priority: Int, tags: List<Text> }
type Search = { q: Text, page: Option<Int>, exact: Bool }
type Box = { width: Int, height: Int, depth: Option<Int>, name: Text }

fn api.caller(req: Request): Result<Text, HttpError> {
  match Request.bearer(req) {
    Some(t) => if t == "s3cret" { Ok("ann") } else { Err(HttpError.unauthorized("unknown token")) },
    None => Err(HttpError.unauthorized("send Authorization: Bearer <token>")),
  }
}

// The typical JSON API handler: check the caller, read the path, decode the body.
fn api.create(req: Request): Result<Response, HttpError> {
  let _who = api.caller(req)?;
  let list = Request.need(req, "list")?;
  let body: NewNote = Request.decode(req)?;
  if Text.trim(body.title) == "" {
    Err(HttpError.new(422, "title: must not be empty"))
  } else {
    Ok(Response.json(201, Note { list: list, title: body.title, priority: Option.withDefault(body.priority, 0), tags: body.tags }))
  }
}

fn api.echo(req: Request): Result<NewNote, HttpError> {
  let body: NewNote = Request.decode(req)?;
  Ok(body)
}

// Json.decode for a value already in hand, through `?` like the others.
fn api.batch(req: Request): Result<List<Text>, HttpError> {
  let all: List<Json> = Request.decode(req)?;
  let notes: List<NewNote> = Json.decode(Json.from(all))?;
  Ok(List.map(notes, fn(n: NewNote) => n.title))
}

fn api.search(req: Request): Result<Search, HttpError> {
  let s: Search = Request.decodeQuery(req)?;
  Ok(s)
}

fn api.box(req: Request): Result<Box, HttpError> { let b: Box = Request.decodeQuery(req)?; Ok(b) }

test decodesInTests {
  let r: Result<NewNote, HttpError> = Request.decode(Request.new("POST", "/", "{\"title\": \"t\", \"tags\": []}"));
  r == Ok(NewNote { title: "t", priority: None, tags: [], owner: None })
}

type Kind = Bug | Feature | Other(Text)
type Blob = { kind: Kind, data: Bytes }

fn blob(src: Text): Result<Blob, HttpError> { Json.decode(Option.withDefault(Json.parse(src), Json.from(0))) }

// Variants are written as Json.from writes them; Bytes as base64.
test variantsAndBytes {
  blob("{\"kind\": {\"tag\": \"Other\", \"values\": [\"x\"]}, \"data\": \"aGk=\"}") == Ok(Blob { kind: Other("x"), data: Bytes.fromText("hi") })
    && blob("{\"kind\": \"Bug\", \"data\": \"\"}") == Ok(Blob { kind: Bug, data: Bytes.fromText("") })
    && blob("{\"kind\": \"Nope\", \"data\": \"\"}") == Err(HttpError.badRequest("kind: expected one of \"Bug\", \"Feature\", {\"tag\": \"Other\", ...}, found \"Nope\""))
    && blob("{\"kind\": {\"tag\": \"Other\", \"values\": [3]}, \"data\": \"\"}") == Err(HttpError.badRequest("kind.values[0]: expected Text, found 3"))
    && blob("{\"kind\": \"Bug\", \"data\": \"*\"}") == Err(HttpError.badRequest("data: expected base64 text, found \"*\""))
}

test badBodiesAre400sNamingTheField {
  let r: Result<NewNote, HttpError> = Request.decode(Request.new("POST", "/", "{\"title\": \"t\", \"tags\": [\"a\", 7]}"));
  r == Err(HttpError { status: 400, code: "bad_request", message: "tags[1]: expected Text, found 7" })
}
"#;

const ROUTES: &[(&str, &str)] = &[
    ("POST /lists/:list/notes", "api.create"),
    ("POST /echo", "api.echo"),
    ("POST /batch", "api.batch"),
    ("GET /search", "api.search"),
    ("GET /box", "api.box"),
];

async fn json_of(r: reqwest::Response) -> (u16, String, Value) {
    let status = r.status().as_u16();
    let ct = r.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    let text = r.text().await.unwrap();
    (status, ct, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn err(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn json_bodies_decode_into_records_and_bad_ones_are_400s_naming_the_field() {
    let (srv, _dir): (Server, _) = web::serve_app(APP, ROUTES, web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let post = |path: &str, body: &str, token: Option<&str>| {
        let mut r = c.post(format!("{base}{path}")).header("content-type", "application/json").body(body.to_string());
        if let Some(t) = token {
            r = r.header("authorization", format!("Bearer {t}"));
        }
        r.send()
    };

    // A good body (extra fields ignored): Ok(Response) is that response.
    let (s, ct, v) = json_of(post("/lists/inbox/notes", r#"{"title": "buy milk", "tags": ["home"], "extra": 1}"#, Some("s3cret")).await.unwrap()).await;
    assert_eq!((s, ct.as_str()), (201, "application/json"));
    assert_eq!(v, json!({ "list": "inbox", "priority": 0, "tags": ["home"], "title": "buy milk" }));

    // The caller check runs first.
    let (s, _, v) = json_of(post("/lists/inbox/notes", "{}", None).await.unwrap()).await;
    assert_eq!((s, v), (401, err("unauthorized", "send Authorization: Bearer <token>")));

    // Bad bodies: 400 with the field's path.
    let cases = [
        ("", "the request has no body: send a JSON object"),
        ("{title", "the body is not valid JSON"),
        ("[1]", "expected an object (NewNote), found a list"),
        (r#"{"tags": []}"#, "title: missing (expected Text)"),
        (r#"{"title": 7, "tags": []}"#, "title: expected Text, found 7"),
        (r#"{"title": null, "tags": []}"#, "title: expected Text, found null"),
        (r#"{"title": "t", "tags": [], "priority": "7"}"#, r#"priority: expected Int, found "7""#),
        (r#"{"title": "t", "tags": [], "priority": 7.5}"#, "priority: expected Int (a whole number), found 7.5"),
        (r#"{"title": "t", "tags": [], "priority": 99999999999999999999}"#, "priority: expected Int, found a number too big for Int"),
        (r#"{"title": "t", "tags": ["a", 7]}"#, "tags[1]: expected Text, found 7"),
        (r#"{"title": "t", "tags": {}}"#, "tags: expected a list, found an object"),
        (r#"{"title": "t", "tags": [], "owner": {"name": "ann"}}"#, "owner.admin: missing (expected Bool)"),
        (r#"{"title": "t", "tags": [], "owner": {"name": "ann", "admin": "yes"}}"#, r#"owner.admin: expected Bool, found "yes""#),
        // All that is wrong, in the order of the fields' names.
        ("{}", "tags: missing (expected a list); title: missing (expected Text)"),
        (
            r#"{"title": 7, "tags": ["a", 7, null], "priority": "7", "owner": {"name": 1}}"#,
            "owner.admin: missing (expected Bool); owner.name: expected Text, found 1; priority: expected Int, found \"7\"; \
             tags[1]: expected Text, found 7; tags[2]: expected Text, found null; title: expected Text, found 7",
        ),
    ];
    for (body, msg) in cases {
        let (s, ct, v) = json_of(post("/lists/inbox/notes", body, Some("s3cret")).await.unwrap()).await;
        assert_eq!((s, ct.as_str(), v), (400, "application/json", err("bad_request", msg)), "body {body}");
    }
    // Of many the first 20.
    for (many, more) in [(19, false), (20, true), (5_000, true)] {
        let body = json!({ "title": 0, "tags": vec![1; many] }).to_string();
        let (_, _, v) = json_of(post("/echo", &body, None).await.unwrap()).await;
        let mut msg: Vec<_> = (0..many.min(20)).map(|i| format!("tags[{i}]: expected Text, found 1")).collect();
        msg.push(if more { "and more" } else { "title: expected Text, found 0" }.into());
        assert_eq!(v, err("bad_request", &msg.join("; ")));
    }
    // The handler's own check: a 422 with the status's word.
    let (s, _, v) = json_of(post("/lists/inbox/notes", r#"{"title": "  ", "tags": []}"#, Some("s3cret")).await.unwrap()).await;
    assert_eq!((s, v), (422, err("invalid", "title: must not be empty")));

    // Ok(record) is 200 JSON; Option fields may be null or missing.
    let (s, _, v) = json_of(post("/echo", r#"{"title": "t", "priority": null, "tags": []}"#, None).await.unwrap()).await;
    assert_eq!((s, v), (200, json!({ "owner": null, "priority": null, "tags": [], "title": "t" })));

    // Json.decode inside a handler, with a path into the list.
    let (s, _, v) = json_of(post("/batch", r#"[{"title": "a", "tags": []}, {"title": "b", "tags": []}]"#, None).await.unwrap()).await;
    assert_eq!((s, v), (200, json!(["a", "b"])));
    let (s, _, v) = json_of(post("/batch", r#"[{"title": "a", "tags": []}, {"tags": []}]"#, None).await.unwrap()).await;
    assert_eq!((s, v), (400, err("bad_request", "[1].title: missing (expected Text)")));

    // The query string into a record, whose fields are a text, a number that may be missing and a yes or no.
    let (s, _, v) = json_of(c.get(format!("{base}/search?q=milk&page=2&exact=true")).send().await.unwrap()).await;
    assert_eq!((s, v), (200, json!({ "exact": true, "page": 2, "q": "milk" })));
    let (s, _, v) = json_of(c.get(format!("{base}/search?q=milk")).send().await.unwrap()).await;
    assert_eq!((s, v), (200, json!({ "exact": false, "page": null, "q": "milk" })));
    let (s, _, v) = json_of(c.get(format!("{base}/search?q=milk&page=two")).send().await.unwrap()).await;
    assert_eq!((s, v), (400, err("bad_request", "query: page must be a whole number")));
    let (s, _, v) = json_of(c.get(format!("{base}/search?qq=milk&exact=maybe")).send().await.unwrap()).await;
    assert_eq!((s, v), (400, err("bad_request", "query: exact must be true or false; q is required")));
    let (s, _, v) = json_of(c.get(format!("{base}/box?height=9.5&depth=x")).send().await.unwrap()).await;
    assert_eq!((s, v), (400, err("bad_request", "query: depth must be a whole number; height must be a whole number; name is required; width is required")));
    srv.stop().await;
}

const NUMBERS: &str = r#"
type Sent = { n: Int, any: Json }
type Got = { n: Int, any: Json, first: Option<Int> }
type Asked = { n: Int }

fn sent(req: Request): Result<Got, HttpError> {
  let b: Sent = Request.decode(req)?;
  Ok(Got { n: b.n, any: b.any, first: Option.andThen(Json.at(b.any, 0), Json.int) })
}
fn asked(req: Request): Result<Asked, HttpError> { let a: Asked = Request.decodeQuery(req)?; Ok(a) }
fn named(n: Int): Text { Int.toText(n) }
fn sum(a: Int, b: Int): Int { a + b }
"#;

/// Compared as text: a client that reads JSON numbers as doubles would not see a rounded one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_int_keeps_every_digit_from_the_request_to_the_answer() {
    let routes = [("POST /sent", "sent"), ("GET /asked", "asked"), ("GET /named/:n", "named"), ("GET /sum/:a/:b", "sum")];
    let (srv, _dir): (Server, _) = web::serve_app(NUMBERS, &routes, web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let text = async |r: reqwest::RequestBuilder| {
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    for n in ["9007199254740993", "9223372036854775807", "-9223372036854775808"] {
        let body = format!(r#"{{"n": {n}, "any": [{n}]}}"#);
        assert_eq!(text(c.post(format!("{base}/sent")).body(body)).await, (200, format!(r#"{{"any":[{n}],"first":{n},"n":{n}}}"#)));
        assert_eq!(text(c.get(format!("{base}/asked?n={n}"))).await, (200, format!(r#"{{"n":{n}}}"#)));
        assert_eq!(text(c.get(format!("{base}/named/{n}"))).await, (200, n.to_string()));
    }
    let more = "9223372036854775808";
    let (s, e) = text(c.post(format!("{base}/sent")).body(format!(r#"{{"n": {more}, "any": []}}"#))).await;
    assert!(s == 400 && e.contains("n: expected Int, found a number too big for Int"), "{s} {e}");
    assert_eq!(text(c.get(format!("{base}/asked?n={more}"))).await.0, 400);
    assert_eq!(text(c.get(format!("{base}/named/{more}"))).await, (400, err("bad_request", "n must be a whole number").to_string()));
    let both = "a must be a whole number; b must be a whole number";
    assert_eq!(text(c.get(format!("{base}/sum/x/1.5"))).await, (400, err("bad_request", both).to_string()));
    srv.stop().await;
}

const PATCHES: &str = r#"
type Task = { title: Text, owner: Option<Text>, done: Bool }
type TaskPatch = { title: Patch<Text>, owner: Patch<Option<Text>>, done: Patch<Bool> }

fn or<a>(p: Patch<a>, old: a): a { match p { Patch.Set(new) => new, Keep => old } }

fn patched(j: Text): Result<Task, HttpError> {
  let old = Task { title: "old", owner: Some("ann"), done: true };
  let p: TaskPatch = Request.decode(Request.new("PATCH", "/", j))?;
  Ok(Task { title: or(p.title, old.title), owner: or(p.owner, old.owner), done: or(p.done, old.done) })
}

test aMissingFieldIsKept { patched("{}") == Ok(Task { title: "old", owner: Some("ann"), done: true }) }
test aValueIsSet { patched("{\"title\": \"new\", \"owner\": \"bo\", \"done\": false}") == Ok(Task { title: "new", owner: Some("bo"), done: false }) }
test nullIsAValueOfAnOption { patched("{\"owner\": null}") == Ok(Task { title: "old", owner: None, done: true }) }
test nullIsNoText { patched("{\"title\": null}") == Err(HttpError.badRequest("title: expected Text, found null")) }
test aWrongValueIsNamed { patched("{\"done\": 1}") == Err(HttpError.badRequest("done: expected Bool, found 1")) }
// What a client sends reads back as what it meant.
test aPatchIsWrittenAsItIsRead {
  let p = TaskPatch { title: Patch.Set("new"), owner: Patch.Set(None), done: Keep };
  Json.encode(p) == "{\"owner\":null,\"title\":\"new\"}" && Request.decode(Request.new("PATCH", "/", Json.encode(p))) == Ok(p)
}
fn tasks.patch(req: Request): Result<TaskPatch, HttpError> { Request.decode(req) }

// A type of the program's own by these names is what they mean there.
type Msg = Set(Int) | Clear
fn msg(m: Msg): Int { match m { Set(n) => n, Clear => 0 } }
test ownNamesComeFirst { msg(Set(3)) == 3 }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_patch_tells_a_missing_field_from_null() {
    // Promoting runs the tests above.
    let (srv, _dir) = web::serve_app(PATCHES, &[("PATCH /tasks/:id", "tasks.patch")], web::local()).await;
    let patch = |body: &str| reqwest::Client::new().patch(format!("http://{}/tasks/1", srv.addr)).body(body.to_string()).send();
    let (s, _, v) = json_of(patch(r#"{"title": "new", "owner": null}"#).await.unwrap()).await;
    assert_eq!((s, v), (200, json!({ "title": "new", "owner": null })));
    let (s, _, v) = json_of(patch(r#"{"done": null}"#).await.unwrap()).await;
    assert_eq!((s, v), (400, err("bad_request", "done: expected Bool, found null")));
    srv.stop().await;
}
