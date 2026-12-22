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

        /// Reads one note.
        fn api.note(req: Request): Option<Note> { Some(Note { id: 1, by: token.make("a") }) }
        fn api.tea(req: Request): Teapot { Teapot { size: 1 } }
        fn api.signedIn(req: Request): Result<Text, HttpError> { Ok("me") }
        fn api.mine(me: Text, req: Request): List<Note> { [] }
        fn api.router(): Router { Router.routes([
          Route.get("/notes/:id", api.note), Route.get("/tea", api.tea), Route.with(api.signedIn, Router.routes([Route.get("/mine", api.mine)]))
        ]) }
    "#;
    let (mut envs, _dir) = promoted(APP, &[("ROUTER", "api.router")], &[]).await;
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
    assert_eq!(r, ["/mine api.mine: true 200 List<Note>, 0 any", "/notes/:id api.note: true 200 Note, 404 text", "/tea api.tea: true 0 any"]);
    assert_eq!((app.routes[1].summary.as_str(), app.routes[1].sig.as_str()), ("Reads one note.", "fn(Request) -> Option<Note>"));

    // A type is written as its own `Encode` says.
    let oa = shadow_tools::appdocs::openapi(&mut envs, "prod", &map, "Notes").await.unwrap();
    let note = &oa["paths"]["/notes/{id}"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["properties"];
    assert_eq!((note["by"]["type"].as_str(), note["by"]["title"].as_str(), note["id"]["type"].as_str()), (Some("string"), Some("Token"), Some("integer")));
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
