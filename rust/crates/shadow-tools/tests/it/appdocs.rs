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

#[tokio::test]
async fn an_environment_documents_its_routes_schedules_and_tables() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    cb.edit("main", &EditRequest { source: Some(APP.into()), author: "human:a".into(), intent: "app".into(), ..Default::default() }).await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let routes: IndexMap<String, String> =
        [("GET /notes/:id", "api.note"), ("PUT /notes/:id", "api.save"), ("GET /", "api.home"), ("SCHEDULE nightly daily at 03:00 UTC", "nightly")]
            .into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
    envs.create("prod", Some(routes), Some(vec!["Db".into(), "Log".into()]), None, "human:a").await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &h, "human:a", PromoteOptions::default()).await.unwrap();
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
