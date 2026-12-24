//! An app's docs from what an environment serves, and the same as OpenAPI.

use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const APP: &str = r#"
/// A note someone wrote.
type Note = { id: Text, body: Text @Personal }

table notes: Table<Text, Note>

/// Reads one note.
fn api.note(id: Text): Option<Note> / {Db} { Table.get(notes, id) }

/// Saves a note.
fn api.save(id: Text, body: Text): Unit / {Db} { Table.put(notes, id, Note { id: id, body: body }) }

fn api.home(): Html { <p>Hi</p> }

/// Tidies up.
fn nightly(): Unit / {Log} { Log.info("tick") }
"#;

/// `app` promoted to prod with these routes and grants.
async fn promoted(app: &str, routes: &[(&str, &str)], grants: &[&str]) -> (Environments, tempfile::TempDir) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    cb.edit("main", &EditRequest { source: Some(app.into()), author: "human:a".into(), intent: "app".into(), ..Default::default() }).await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let routes: IndexMap<String, String> = routes.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), Some(grants.iter().map(|g| g.to_string()).collect()), None, "human:a").await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &h, "human:a", PromoteOptions::default()).await.unwrap();
    (envs, dir)
}

/// What a route says is read from its handler, whatever promote made to serve it: a route through
/// a guard or an impl is served by a definition of its own.
#[tokio::test]
async fn a_route_is_documented_from_its_handler() {
    const APP: &str = r#"
        opaque type Token = { raw: Text } for token.make, Encode.Token
        fn token.make(raw: Text): Token { Token { raw: raw } }
        impl Encode<Token> { fn encode(t: Token): Text { "tok:" ++ t.raw } }
        type Note = { id: Int, by: Token }
        type Teapot = { size: Int }
        impl Respond<Teapot> { fn respond(t: Teapot): Response { Response.text(418, "short") } }
        type Pour = { cups: Int }

        /// Reads one note.
        fn api.note(req: Request): Option<Note> { Some(Note { id: 1, by: token.make("a") }) }
        fn api.tea(req: Request): Teapot { Teapot { size: 1 } }
        fn api.pour(p: Body<Pour>): Result<Option<Teapot>, HttpError> { Ok(None) }
        fn api.signedIn(req: Request): Result<Text, HttpError> { Ok("me") }
        fn api.mine(me: Text, req: Request): List<Note> { [] }
        fn api.router(): Router { Router.routes([
          Route.get("/notes/:id", api.note), Route.get("/tea", api.tea), Route.with(api.signedIn, Router.routes([Route.get("/mine", api.mine)]))
        ]) }
    "#;
    let (mut envs, _dir) = promoted(APP, &[("ROUTER", "api.router"), ("POST /tea", "api.pour")], &[]).await;
    let map = envs.cb.doc_map("main").await.unwrap();
    let app = shadow_tools::appdocs::app_docs(&mut envs, "prod", &map).await.unwrap();
    let r: Vec<String> = app
        .routes
        .iter()
        .map(|r| {
            let answers: Vec<String> = r.answers.iter().map(|a| format!("{} {}", a.status, a.ty.as_deref().unwrap_or(&a.kind))).collect();
            format!("{} {}: {} {}", r.path, r.handler, r.request, answers.join(", "))
        })
        .collect();
    assert_eq!(
        r,
        [
            "/mine api.mine: true 200 List<Note>, 0 error",
            "/notes/:id api.note: true 200 Note, 404 error",
            "/tea api.tea: true 0 any",
            "/tea api.pour: false 400 error, 404 error, 0 any",
        ]
    );
    assert_eq!(app.routes[3].takes().as_deref(), Some("body Pour"), "a route by itself says what it takes too");
    assert_eq!(app.routes[0].guards, ["api.signedIn"]);
    assert_eq!((app.routes[1].summary.as_str(), app.routes[1].sig.as_str()), ("Reads one note.", "fn(Request) -> Option<Note>"));

    // A type is written as its own `Encode` says.
    let oa = shadow_tools::appdocs::openapi(&mut envs, "prod", &map, "Notes").await.unwrap();
    let note = &oa["paths"]["/notes/{id}"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["properties"];
    assert_eq!((note["by"]["type"].as_str(), note["by"]["title"].as_str(), note["id"]["type"].as_str()), (Some("string"), Some("Token"), Some("integer")));
    let missing = &oa["paths"]["/notes/{id}"]["get"]["responses"]["404"]["content"]["application/json"]["schema"]["properties"]["error"];
    assert_eq!(missing["required"].to_string(), r#"["code","message"]"#);
    assert_eq!(oa["paths"]["/tea"]["post"]["requestBody"]["content"]["application/json"]["schema"]["title"], "Pour");
}

/// What a caller sends is in the types of a handler's parameters, so the docs say it: the fields of
/// the path and the query, the body, and what stands in front of the handler.
#[tokio::test]
async fn a_typed_route_says_what_it_takes() {
    const APP: &str = r#"
        type Size = Small | Large | Other(Text)
        opaque type Day = { n: Int } for shop.day, Encode.Day
        fn shop.day(n: Int): Day { Day { n: n } }
        impl Encode<Day> { fn encode(d: Day): Text { Int.toText(d.n) } }
        type Book = { id: Int, title: Text, size: Size, on: Day }
        type NewBook = { title: Text, size: Size }
        type Page<a> = { items: List<a>, next: Option<Int> }
        type BookAt = { id: Int }
        type Find = { q: Text, page: Option<Int>, per: Int }
        type Words = { q: Text }
        type Maybe = { q: Option<Text> }
        type Tags = { tags: List<Text> }
        type Rating = { stars: Int, note: Option<Text> }
        type Agent = { name: Text }
        impl Extract<Agent> { fn extract(req: Request): Result<Agent, HttpError> { Ok(Agent { name: "curl" }) } }
        type Staff = { name: Text }
        fn shop.clerk(req: Request): Result<Staff, HttpError> { Ok(Staff { name: "ada" }) }
        fn shop.owner(who: Staff, req: Request): Result<Staff, Response> { Ok(who) }

        fn shop.book(at: Path<BookAt>): Result<Option<Book>, HttpError> { Ok(None) }
        fn shop.find(q: Query<Find>): Page<Book> { Page { items: [], next: None } }
        fn shop.words(q: Query<Words>): Text { q.value.q }
        fn shop.maybe(q: Query<Maybe>): Text { "" }
        fn shop.tagged(q: Query<Tags>): Text { "" }
        fn shop.home(req: Request): Text { "hi" }
        fn shop.browser(a: Agent): Text { a.name }
        fn shop.add(who: Staff, b: Body<NewBook>): Book { Book { id: 1, title: b.value.title, size: b.value.size, on: shop.day(1) } }
        fn shop.rate(who: Staff, at: Path<BookAt>, f: FormBody<Rating>): Unit { () }
        fn shop.router(): Router { Router.routes([
          Route.get("/", shop.home), Route.get("/agent", shop.browser), Route.get("/books", shop.find), Route.get("/books/:id", shop.book),
          Route.get("/words", shop.words), Route.get("/maybe", shop.maybe), Route.get("/tagged", shop.tagged),
          Route.with(shop.clerk, Router.routes([Route.post("/books", shop.add), Route.with(shop.owner, Router.routes([Route.post("/books/:id/:how", shop.rate)]))]))
        ]) }
    "#;
    let (mut envs, _dir) = promoted(APP, &[("ROUTER", "shop.router")], &[]).await;
    let map = envs.cb.doc_map("main").await.unwrap();
    let app = shadow_tools::appdocs::app_docs(&mut envs, "prod", &map).await.unwrap();
    let r: Vec<String> = app
        .routes
        .iter()
        .map(|r| {
            let answers: Vec<String> = r.answers.iter().map(|a| if a.status == 0 { a.kind.clone() } else { a.status.to_string() }).collect();
            format!("{} {} [{}] {}", r.method, r.path, answers.join(" "), r.takes().unwrap_or_default())
        })
        .collect();
    assert_eq!(
        r,
        [
            "GET / [200] ",
            "GET /agent [200 error] Agent",
            "GET /books [200 400] query page: Option<Int>, per: Int, q: Text",
            "POST /books [200 400 error] body NewBook; guard shop.clerk",
            "GET /books/:id [200 400 404 error] path id: Int",
            "POST /books/:id/:how [204 400 415 any] path id: Int; form note: Option<Text>, stars: Int; guard shop.clerk; guard shop.owner",
            // Sent twice it is an error, and nothing is wrong with any list of texts.
            "GET /maybe [200 400] query q: Option<Text>",
            "GET /tagged [200] query tags: List<Text>",
            "GET /words [200 400] query q: Text",
        ]
    );
    assert_eq!((app.routes[0].request, app.routes[3].request), (true, false));
    let types: Vec<String> = app.types.iter().map(|t| format!("{} {}", t.name, t.shape)).collect();
    assert_eq!(
        types,
        [
            "Agent { name: Text }",
            "Page { items: List<a>, next: Option<Int> }",
            "Book { id: Int, on: Day, size: Size, title: Text }",
            "Day Text",
            "Size Small | Large | Other(Text)",
            "NewBook { size: Size, title: Text }",
        ]
    );

    let oa = shadow_tools::appdocs::openapi(&mut envs, "prod", &map, "Shop").await.unwrap();
    let find = &oa["paths"]["/books"]["get"]["parameters"];
    let find: Vec<String> = find.as_array().unwrap().iter().map(|p| format!("{} {} {} {}", p["in"], p["name"], p["required"], p["schema"]["type"])).collect();
    assert_eq!(find, [r#""query" "page" false "integer""#, r#""query" "per" true "integer""#, r#""query" "q" true "string""#]);
    let found = &oa["paths"]["/books"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["properties"];
    assert_eq!(found["items"]["items"]["title"], "Book");
    let add = &oa["paths"]["/books"]["post"];
    let body = &add["requestBody"]["content"]["application/json"]["schema"];
    assert_eq!((body["title"].as_str(), body["required"].to_string()), (Some("NewBook"), r#"["size","title"]"#.to_string()));
    assert_eq!(body["properties"]["size"]["anyOf"][0]["enum"].to_string(), r#"["Small","Large"]"#);
    assert_eq!(body["properties"]["size"]["anyOf"][1]["properties"]["tag"]["const"], "Other");
    assert!(add["responses"]["400"].is_object() && add["responses"]["4XX"].is_object() && !add["responses"]["default"].is_object());
    let rate = &oa["paths"]["/books/{id}/{how}"]["post"];
    let at: Vec<String> = rate["parameters"].as_array().unwrap().iter().map(|p| format!("{} {}", p["name"], p["schema"]["type"])).collect();
    assert_eq!(at, [r#""id" "integer""#, r#""how" "string""#]);
    assert!(rate["responses"]["415"].is_object() && !add["responses"]["415"].is_object());
    let form = &rate["requestBody"]["content"]["application/x-www-form-urlencoded"]["schema"];
    assert_eq!((form["properties"]["note"]["type"].as_str(), form["required"].to_string()), (Some("string"), r#"["stars"]"#.to_string()));
}

/// A field of a query, a path or a form can be of a type that JSON has as a text or a number.
#[tokio::test]
async fn a_route_says_which_dates_and_choices_it_takes() {
    const APP: &str = r#"
        opaque type Day = { n: Int } for Encode.Day, Decode.Day
        impl Encode<Day> { fn encode(d: Day): Text { "day ${d.n}" } }
        impl Decode<Day> { fn decode(j: Json): Result<Day, Text> { match Json.int(j) { Some(n) => Ok(Day { n: n }), None => Err("expected a day") } } }
        type Kind = New | Used
        type Span<a> = { from: a, until: Option<a>, kind: Kind, #[default(Used)] or: Kind, sold: Option<Bool>, #[default([])] days: List<a> }
        type On = { day: Day }
        fn app.find(q: Query<Span<Day>>): Text { "" }
        fn app.send(f: FormBody<Span<Day>>): Text { "" }
        fn app.on(at: Path<On>): Text { "" }
    "#;
    let (mut envs, _dir) = promoted(APP, &[("GET /find", "app.find"), ("POST /find", "app.send"), ("GET /days/:day", "app.on")], &[]).await;
    let map = envs.cb.doc_map("main").await.unwrap();
    let app = shadow_tools::appdocs::app_docs(&mut envs, "prod", &map).await.unwrap();
    let routes: Vec<String> = app
        .routes
        .iter()
        .map(|r| format!("{} {} {}", r.path, r.takes().unwrap_or_default(), r.answers.iter().map(|a| a.status.to_string()).collect::<Vec<_>>().join(" ")))
        .collect();
    let fields = "days: List<Day>, from: Day, kind: Kind, or: Kind = Used, sold: Option<Bool>, until: Option<Day>";
    assert_eq!(routes, ["/days/:day path day: Day 200 400".to_string(), format!("/find query {fields} 200 400"), format!("/find form {fields} 200 400 415")]);
    let oa = shadow_tools::appdocs::openapi(&mut envs, "prod", &map, "Days").await.unwrap();
    let query = oa["paths"]["/find"]["get"]["parameters"].as_array().unwrap();
    let query: Vec<String> = query.iter().map(|p| format!("{} {} {}", p["name"].as_str().unwrap(), p["required"], p["schema"])).collect();
    assert_eq!(
        query,
        [
            r#"days false {"type":"array","items":{"type":"string","title":"Day"}}"#,
            r#"from true {"type":"string","title":"Day"}"#,
            r#"kind true {"enum":["New","Used"],"title":"Kind"}"#,
            r#"or false {"enum":["New","Used"],"title":"Kind","default":"Used"}"#,
            r#"sold false {"type":"boolean"}"#,
            r#"until false {"type":"string","title":"Day"}"#,
        ]
    );
    let form = &oa["paths"]["/find"]["post"]["requestBody"]["content"]["application/x-www-form-urlencoded"]["schema"];
    assert_eq!(form["required"].to_string(), r#"["from","kind"]"#);
}

/// A request may leave out what has a default, and an answer never does.
#[tokio::test]
async fn a_route_says_what_a_request_may_leave_out() {
    const APP: &str = r#"
        type Level = Low | High(Int)
        type Mark = { n: Int }
        impl Encode<Mark> { fn encode(m: Mark): Int { m.n } }
        type Task = {
          title: Text, #[default(0)] rank: Int, #[default([High(1), Low])] levels: List<Level>, #[default(Some("x"))] note: Option<Text>,
          #[default(Mark { n: 1 })] mark: Mark
        }
        type Door = { code: Text @Secret, floor: Int }
        type Visit = { #[default("Ada")] who: Text @Personal, #[default([Door { floor: 1, code: "4711" }])] doors: List<Door>, #[default(2)] n: Int }
        type Find = { #[default("*")] q: Text, #[default(Some(20))] per: Option<Int>, #[default(1)] page: Int, #[default(true)] open: Bool }
        fn app.add(b: Body<Task>): Task { b.value }
        fn app.find(q: Query<Find>): Text { q.value.q }
        fn app.send(f: FormBody<Find>): Text { f.value.q }
        fn app.visit(b: Body<Visit>): Int { b.value.n }
        fn app.visits(v: Query<Who>): Int { v.value.n }
        type Who = { #[default("Ada")] who: Text @Personal, #[default(2)] n: Int }
    "#;
    let routes =
        [("POST /tasks", "app.add"), ("GET /find", "app.find"), ("POST /find", "app.send"), ("POST /visits", "app.visit"), ("GET /visits", "app.visits")];
    let (mut envs, _dir) = promoted(APP, &routes, &[]).await;
    let map = envs.cb.doc_map("main").await.unwrap();
    let app = shadow_tools::appdocs::app_docs(&mut envs, "prod", &map).await.unwrap();
    let takes: Vec<String> = app.routes.iter().filter_map(|r| r.takes()).collect();
    let fields = "open: Bool, page: Int = 1, per: Option<Int> = Some(20), q: Text = \"*\"";
    assert_eq!(
        takes,
        [format!("query {fields}"), format!("form {fields}"), "body Task".into(), "query n: Int = 2, who: Text = ..".into(), "body Visit".into()]
    );
    let shape = |name: &str| &app.types.iter().find(|t| t.name == name).unwrap().shape;
    assert_eq!(
        shape("Task"),
        r#"{ levels: List<Level> = [High(1), Low], mark: Mark = Mark { n: 1 }, note: Option<Text> = Some("x"), rank: Int = 0, title: Text }"#
    );
    // Whoever may read these docs may not see what has a label.
    assert_eq!(shape("Visit"), "{ doors: List<Door> = .., n: Int = 2, who: Text = .. }");

    let oa = shadow_tools::appdocs::openapi(&mut envs, "prod", &map, "Tasks").await.unwrap();
    let add = &oa["paths"]["/tasks"]["post"];
    let (asked, answered) = (&add["requestBody"]["content"]["application/json"]["schema"], &add["responses"]["200"]["content"]["application/json"]["schema"]);
    assert_eq!((asked["required"].to_string(), answered["required"].to_string()), (r#"["title"]"#.into(), r#"["levels","mark","rank","title"]"#.into()));
    let defaults = |schema: &serde_json::Value| -> Vec<String> {
        schema["properties"].as_object().unwrap().iter().filter_map(|(f, s)| Some(format!("{f} {}", s.get("default")?))).collect()
    };
    // How a type with an `Encode` of its own is written, only its code says.
    assert_eq!(defaults(asked), [r#"levels [{"tag":"High","values":[1]},"Low"]"#, r#"note "x""#, "rank 0"]);
    assert_eq!(defaults(answered), Vec::<String>::new());
    let query = oa["paths"]["/find"]["get"]["parameters"].as_array().unwrap();
    let query: Vec<String> = query.iter().map(|p| format!("{} {} {}", p["name"].as_str().unwrap(), p["required"], p["schema"]["default"])).collect();
    assert_eq!(query, ["open false null", "page false 1", "per false 20", r#"q false "*""#]);
    let form = &oa["paths"]["/find"]["post"]["requestBody"]["content"]["application/x-www-form-urlencoded"]["schema"];
    assert_eq!((defaults(form), form["required"].to_string()), (vec!["page 1".into(), "per 20".into(), r#"q "*""#.into()], "[]".into()));
    let visit = &oa["paths"]["/visits"]["post"]["requestBody"]["content"]["application/json"]["schema"];
    assert_eq!((defaults(visit), visit["required"].to_string()), (vec!["n 2".into()], "[]".into()));
    let who = oa["paths"]["/visits"]["get"]["parameters"].as_array().unwrap();
    assert!(who.iter().all(|p| p["required"] == false) && !oa.to_string().contains("Ada"), "{who:?}");
}

#[tokio::test]
async fn an_environment_documents_its_routes_schedules_and_tables() {
    let routes = [("GET /notes/:id", "api.note"), ("PUT /notes/:id", "api.save"), ("GET /", "api.home"), ("SCHEDULE nightly daily at 03:00 UTC", "nightly")];
    let (mut envs, _dir) = promoted(APP, &routes, &["Db", "Log"]).await;
    let map = envs.cb.doc_map("main").await.unwrap();

    let app = shadow_tools::appdocs::app_docs(&mut envs, "prod", &map).await.unwrap();
    let r: Vec<String> = app.routes.iter().map(|r| format!("{} {} {}", r.method, r.path, r.handler)).collect();
    assert_eq!(r, ["GET / api.home", "GET /notes/:id api.note", "PUT /notes/:id api.save"]);
    let get = &app.routes[1];
    assert_eq!(get.summary, "Reads one note.");
    assert_eq!(get.answers.iter().map(|a| a.status).collect::<Vec<_>>(), [200, 404]);
    assert_eq!(get.answers[0].ty.as_deref(), Some("Note"));
    assert_eq!((get.params[0].name.as_str(), get.params[0].place.as_str()), ("id", "path"));
    assert!(get.effects.iter().any(|e| e.starts_with("Db")));
    let put = &app.routes[2];
    assert_eq!((put.params[1].name.as_str(), put.params[1].place.as_str()), ("body", "body"));
    assert_eq!(put.answers[0].status, 204);
    assert!(app.routes[0].page);
    assert_eq!(app.schedules.len(), 1);
    assert_eq!(
        (app.schedules[0].name.as_str(), app.schedules[0].when.as_str(), app.schedules[0].summary.as_str()),
        ("nightly", "daily at 03:00 UTC", "Tidies up.")
    );
    let t = &app.tables[0];
    assert_eq!((t.name.as_str(), t.key.as_str(), t.row.as_str()), ("notes", "Text", "Note"));
    assert!(t.fields.iter().any(|f| f.name == "body" && f.label.as_deref() == Some("Personal")));

    let oa = shadow_tools::appdocs::openapi(&mut envs, "prod", &map, "Notes").await.unwrap();
    assert_eq!(oa["openapi"], "3.1.0");
    let op = &oa["paths"]["/notes/{id}"]["get"];
    assert_eq!(op["operationId"], "api.note");
    assert_eq!(op["parameters"][0]["name"], "id");
    assert_eq!(op["responses"]["200"]["content"]["application/json"]["schema"]["properties"]["body"]["type"], "string");
    assert!(op["responses"]["404"].is_object());
    assert_eq!(oa["paths"]["/notes/{id}"]["put"]["requestBody"]["content"]["text/plain"]["schema"]["type"], "string");
    assert!(oa["paths"]["/notes/{id}"]["put"]["responses"]["204"].is_object());
    assert!(oa["paths"]["/"]["get"]["responses"]["200"]["content"]["text/html"].is_object());

    // A renamed table goes by its new name throughout, whatever the environment's grants call it.
    let narrowed = "fn api.note(id: Text): Option<Note> / {Db<notes>} { Table.get(notes, id) }";
    let req = |source: Option<&str>, renames| EditRequest {
        source: source.map(str::to_string),
        renames,
        author: "human:a".into(),
        intent: "app".into(),
        ..Default::default()
    };
    envs.cb.edit("main", &req(Some(narrowed), vec![])).await.unwrap();
    envs.cb.edit("main", &req(None, vec![("notes".into(), "memos".into())])).await.unwrap();
    envs.configure("prod", None, Some(vec!["Db".into(), "Db<notes>".into(), "Log".into()]), None, "human:a", None).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &h, "human:a", PromoteOptions::default()).await.unwrap();
    let app = shadow_tools::appdocs::app_docs(&mut envs, "prod", &map).await.unwrap();
    assert_eq!((app.tables[0].name.as_str(), app.routes[1].effects.as_slice()), ("memos", &["Db<memos>".to_string()][..]));
    assert_eq!(app.grants, ["Db", "Db<memos>", "Log"]);
}
