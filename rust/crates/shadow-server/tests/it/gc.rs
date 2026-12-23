//! `shadow gc` against a running server.

use async_trait::async_trait;
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::StoredObject;
use shadow_core::hash::sha256_hex;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::gc::{GcOptions, blob_key, collect_events, collect_files, collect_garbage, file_meta_key, parse_duration};
use shadow_server::events::{EventHub, topic_dir};
use shadow_server::handler::touch_file;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore, StoreInfo};
use std::sync::Arc;

const DAY: f64 = 24.0 * 3_600_000.0;

fn sha(s: &str) -> String {
    sha256_hex(s)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

fn b64(s: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(s)
}

fn app() -> String {
    r#"
type Doc = { title: Text, file: Text }
table docs: Table<Text, Doc>

fn docs.upload(req: Request): Response / {Db} {
  match List.get(Request.files(req), 0) {
    Some(f) => {
      let h = Files.save(f);
      match Request.query(req, "keep") {
        Some(id) => { Table.put(docs, id, Doc { title: f.filename, file: h }); Response.created(h) },
        None => Response.created(h),
      }
    },
    None => Response.badRequest("no file"),
  }
}

fn docs.forget(id: Text): Response / {Db} {
  Table.delete(docs, id);
  Response.noContent()
}

fn docs.file(h: Text): Response {
  Response.file(h, "text/plain; charset=utf-8")
}

fn logo(): Response {
  Response.file("LOGO", "image/png")
}
"#
    .replace("LOGO", &sha("logo bytes"))
}

fn map(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

async fn edit(envs: &mut Environments, source: &str, renames: Vec<(String, String)>, deletes: Vec<String>) {
    let req = EditRequest { source: Some(source.into()), renames, deletes, author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
}

async fn ns(envs: &mut Environments) -> (String, NsMap) {
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let m = envs.cb.get_ns(&h).await.unwrap();
    (h, m)
}

struct Fx {
    store: Arc<dyn ObjectStore>,
    envs: Environments,
    dir: tempfile::TempDir,
}

async fn deployed(source: &str, routes: IndexMap<String, String>, grants: Vec<String>) -> Fx {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    edit(&mut envs, source, vec![], vec![]).await;
    envs.create("prod", Some(routes), Some(grants), None, "human:morgan").await.unwrap();
    let (h, _) = ns(&mut envs).await;
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    Fx { store, envs, dir }
}

async fn start(fx: &Fx) -> (Server, String) {
    let envs =
        Environments::new(Codebase::new(fx.store.clone()), Keyring::new(fx.dir.path().join("server-keys"), fx.store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, db: Some(db(fx)), ..Default::default() };
    let srv = serve(Codebase::new(fx.store.clone()), envs, "prod", opts, Log::none()).await.unwrap();
    let base = format!("http://{}", srv.addr);
    (srv, base)
}

/// The environment's SQLite database, a file in the fixture's folder.
fn db(fx: &Fx) -> Box<dyn shadow_db::Database> {
    let url = format!("sqlite:{}", fx.dir.path().join("prod.db").display());
    shadow_db::open_database(&url, &[&shadow_db_sqlite::DRIVER], None, None).unwrap()
}

/// Every row of the database as text, the way `shadow gc --db` reads them.
async fn sql_rows(fx: &Fx) -> Option<Vec<String>> {
    let (db, store) = (db(fx), fx.store.clone());
    let defs = shadow_runtime::CodebaseDefs::new(Codebase::new(store.clone()));
    tokio::task::spawn_blocking(move || shadow_db::SqlTables::open(db, defs, "prod", Some(store)).unwrap().texts().unwrap()).await.ok()
}

async fn upload(c: &reqwest::Client, base: &str, text: &str, keep: Option<&str>) -> String {
    let b = "----shadowgc";
    let body = format!("--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\n{text}\r\n--{b}--\r\n");
    let url = match keep {
        Some(k) => format!("{base}/docs?keep={k}"),
        None => format!("{base}/docs"),
    };
    let r = c.post(url).header("content-type", format!("multipart/form-data; boundary={b}")).body(body).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 201);
    r.text().await.unwrap()
}

fn docs_app_routes() -> IndexMap<String, String> {
    map(&[("POST /docs", "docs.upload"), ("DELETE /docs/:id", "docs.forget"), ("GET /files/:h", "docs.file"), ("GET /logo", "logo")])
}

#[test]
fn parse_duration_reads_units() {
    assert_eq!(parse_duration("7d").unwrap(), 7.0 * DAY);
    assert_eq!(parse_duration("90m").unwrap(), 90.0 * 60_000.0);
    assert_eq!(parse_duration("1.5h").unwrap(), 1.5 * 3_600_000.0);
    assert_eq!(parse_duration("0").unwrap(), 0.0);
    assert!(parse_duration("soon").unwrap_err().message().contains("duration"));
    assert!(parse_duration("1.h").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_removes_old_event_entries_above_a_floor_and_head_stays() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let hub = EventHub::new(store.clone(), "prod", 20, 1000);
    for i in 1..=6 {
        hub.publish("room.a", &format!("m{i}")).await.unwrap();
    }
    let dir = topic_dir("prod", "room.a").unwrap();
    // Make 1..4 old.
    for i in 1..=4 {
        let o = store.get(&format!("{dir}{i}")).await.unwrap().unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&o.body).unwrap();
        v["time"] = serde_json::json!(v["time"].as_f64().unwrap() - 10.0 * DAY);
        store.put_if_match(&format!("{dir}{i}"), &v.to_string(), Some(&o.etag)).await.unwrap().unwrap();
    }
    let dry = collect_events(store.as_ref(), "prod", &GcOptions { dry_run: true, ..Default::default() }).await.unwrap();
    assert_eq!(dry.len(), 1);
    assert_eq!((dry[0].head, dry[0].floor, dry[0].removed), (6, 5, 4));
    assert!(store.get(&format!("{dir}1")).await.unwrap().is_some(), "a dry run changes nothing");
    let r = collect_events(store.as_ref(), "prod", &GcOptions::default()).await.unwrap();
    assert_eq!(r[0].removed, 4);
    assert!(store.get(&format!("{dir}1")).await.unwrap().is_none());
    assert_eq!(store.get(&format!("{dir}floor")).await.unwrap().unwrap().body, "5");
    assert_eq!(hub.head("room.a").await.unwrap(), 6);
    assert_eq!(hub.floor("room.a").await.unwrap(), 5);
    // Running again finds nothing more.
    let again = collect_events(store.as_ref(), "prod", &GcOptions::default()).await.unwrap();
    assert_eq!(again[0].removed, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_removes_files_nothing_points_at_after_the_grace_period() {
    let mut fx = deployed(&app(), docs_app_routes(), vec!["Db".into()]).await;
    let (srv, base) = start(&fx).await;
    let c = reqwest::Client::new();
    let kept = upload(&c, &base, "kept by a row", Some("d1")).await;
    let orphan = upload(&c, &base, "nobody points at me", None).await;
    let forgotten = upload(&c, &base, "pointed at, then forgotten", Some("d2")).await;
    let mentioned = upload(&c, &base, "mentioned in an event", None).await;
    EventHub::new(fx.store.clone(), "prod", 20, 1000).publish("room.a", &format!("new file {mentioned}")).await.unwrap();
    // The file the code serves.
    fx.store.put_if_absent(&blob_key("prod", &sha("logo bytes")), &b64("logo bytes")).await.unwrap();
    assert_eq!(c.delete(format!("{base}/docs/d2")).send().await.unwrap().status().as_u16(), 204);

    let rows = sql_rows(&fx).await;
    // Inside the grace period nothing goes.
    let r = collect_garbage(&mut fx.envs, "prod", &GcOptions { files_grace_ms: Some(DAY), sql_rows: rows.clone(), ..Default::default() }).await.unwrap();
    assert_eq!(r.files.total, 5);
    assert!(r.files.removed.is_empty());
    // A file from before saves were recorded.
    fx.store.put_if_absent(&blob_key("prod", &sha("old")), &b64("old")).await.unwrap();
    // Two days later the unreferenced ones go, except the old file, which only now starts its grace period...
    let r = collect_garbage(
        &mut fx.envs,
        "prod",
        &GcOptions { files_grace_ms: Some(DAY), now: Some(now() + 2 * DAY as i64), sql_rows: rows.clone(), ..Default::default() },
    )
    .await
    .unwrap();
    let mut removed = r.files.removed.clone();
    removed.sort();
    let mut want = vec![orphan.clone(), forgotten.clone()];
    want.sort();
    assert_eq!(removed, want);
    assert_eq!(r.files.referenced, 3); // kept (row), mentioned (event), logo (code)
    assert_eq!(r.files.waiting, 1);
    // ...because this run marked it: a day after that, it goes too.
    let r = collect_garbage(
        &mut fx.envs,
        "prod",
        &GcOptions { files_grace_ms: Some(DAY), now: Some(now() + 3 * DAY as i64 + 1000), sql_rows: rows.clone(), ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(r.files.removed, vec![sha("old")]);
    assert_eq!(c.get(format!("{base}/files/{kept}")).send().await.unwrap().status().as_u16(), 200);
    assert_eq!(c.get(format!("{base}/files/{orphan}")).send().await.unwrap().status().as_u16(), 404);
    assert!(fx.store.get(&file_meta_key("prod", &orphan)).await.unwrap().is_none());
    // Saving the same bytes again brings the file back.
    assert_eq!(upload(&c, &base, "nobody points at me", Some("d3")).await, orphan);
    assert_eq!(c.get(format!("{base}/files/{orphan}")).send().await.unwrap().text().await.unwrap(), "nobody points at me");
    srv.stop().await;
}

/// A store where a request saves the same bytes again while the collector deletes them.
struct Racing {
    inner: Arc<dyn ObjectStore>,
    blob: String,
    sha: String,
}

#[async_trait]
impl ObjectStore for Racing {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn describe(&self) -> shadow_store::Result<StoreInfo> {
        self.inner.describe().await
    }
    async fn delete(&self, key: &str) -> shadow_store::Result<bool> {
        let gone = self.inner.delete(key).await?;
        if key == self.blob {
            touch_file(self.inner.as_ref(), "prod", &self.sha, now()).await.unwrap();
        }
        Ok(gone)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_save_racing_the_collector_keeps_the_file() {
    let fx = deployed(&app(), docs_app_routes(), vec!["Db".into()]).await;
    let h = sha("racing");
    touch_file(fx.store.as_ref(), "prod", &h, now() - 10 * DAY as i64).await.unwrap();
    fx.store.put_if_absent(&blob_key("prod", &h), &b64("racing")).await.unwrap();
    let racing: Arc<dyn ObjectStore> = Arc::new(Racing { inner: fx.store.clone(), blob: blob_key("prod", &h), sha: h.clone() });
    let mut envs = Environments::new(Codebase::new(racing.clone()), Keyring::new(fx.dir.path().join("k2"), racing).unwrap(), EnvOptions::default());
    let r = collect_files(&mut envs, "prod", &GcOptions { files_grace_ms: Some(DAY), ..Default::default() }).await.unwrap();
    assert_eq!(r.restored, 1);
    assert!(r.removed.is_empty());
    assert!(fx.store.get(&blob_key("prod", &h)).await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_of_an_environment_with_sql_tables_are_kept_unless_its_rows_are_read() {
    let mut fx = deployed(&app(), docs_app_routes(), vec!["Db".into()]).await;
    let h = sha("in a sql row");
    touch_file(fx.store.as_ref(), "prod", &h, now() - 10 * DAY as i64).await.unwrap();
    fx.store.put_if_absent(&blob_key("prod", &h), &b64("in a sql row")).await.unwrap();
    fx.store.put_if_absent(&shadow_runtime::tablecheck::sql_state_key("prod"), r#"{"engine":"sqlite","tables":{},"edges":{}}"#).await.unwrap();
    let r = collect_garbage(&mut fx.envs, "prod", &GcOptions::default()).await.unwrap();
    assert_eq!(r.files.kept_for_sql, Some(true));
    assert_eq!(r.files.referenced, 1);
    assert!(shadow_deploy::gc::format_gc(&r).contains("shadow gc prod --db <url>"));
    // With the rows read from the database, a file a row mentions stays and the rest can go.
    let o = GcOptions { sql_rows: Some(vec![format!(r#"{{"key":"d1","file":"{h}"}}"#)]), ..Default::default() };
    let r = collect_garbage(&mut fx.envs, "prod", &o).await.unwrap();
    assert_eq!((r.files.referenced, r.files.removed.len(), r.files.kept_for_sql), (1, 0, None));
    let r = collect_garbage(&mut fx.envs, "prod", &GcOptions { sql_rows: Some(vec![]), ..Default::default() }).await.unwrap();
    assert_eq!(r.files.removed, vec![h]);
}

#[test]
fn hashes_in_finds_runs_like_the_regex() {
    let mut s = std::collections::BTreeSet::new();
    let a = "a".repeat(64);
    let b = "0".repeat(64);
    shadow_deploy::gc::hashes_in(&format!("x{a}{b}ff y {}", "1".repeat(63)), &mut s);
    assert_eq!(s.into_iter().collect::<Vec<_>>(), vec![b, a]);
}

/// A file saved in parts (Files.receive) is kept and removed as one, and the parts of an upload
/// that never finished go once it began longer ago than the grace period.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_removes_large_files_with_their_parts_and_unfinished_uploads() {
    let source = app()
        + r#"
fn docs.receive(req: Request): Result<Text, HttpError> / {Db, Receive} {
  let sent = Files.receive(req)?;
  let file = List.get(Request.files(sent), 0);
  let sha = match file { Some(f) => f.sha256, None => "" };
  match Request.query(req, "keep") { Some(id) => { Table.put(docs, id, Doc { title: "large", file: sha }); Ok(sha) }, None => Ok(sha) }
}
fn docs.large(): Router { Router.limit(Router.routes([Route.post("/large", docs.receive)]), Limits { body: 10485760 }) }
"#;
    let mut fx = deployed(&source, map(&[("ROUTER", "docs.large"), ("GET /files/:h", "docs.file")]), vec!["Db".into()]).await;
    let (srv, base) = start(&fx).await;
    let c = reqwest::Client::new();
    let send = async |fill: u8, keep: &str| {
        let r = c.post(format!("{base}/large{keep}")).body(vec![fill; 5 * 1024 * 1024]).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        r.text().await.unwrap()
    };
    let (kept, orphan) = (send(1, "?keep=d1").await, send(2, "").await);
    let begun = now() - 3_600_000;
    for n in 0..2 {
        fx.store.put_if_absent(&shadow_deploy::gc::file_part_key("prod", &format!("{begun}-left"), n), "left").await.unwrap();
    }
    let parts = async |fx: &Fx| fx.store.list("data/prod/blobs/parts/").await.unwrap().len();
    assert_eq!(parts(&fx).await, 6);
    let rows = sql_rows(&fx).await;
    let at = |ms: f64| GcOptions { files_grace_ms: Some(DAY), now: Some(now() + ms as i64), sql_rows: rows.clone(), ..Default::default() };

    let r = collect_garbage(&mut fx.envs, "prod", &at(0.0)).await.unwrap();
    assert_eq!((r.files.total, r.files.referenced, r.files.waiting, r.files.unfinished), (2, 1, 1, 0));
    // The unfinished one is a day old first.
    let r = collect_garbage(&mut fx.envs, "prod", &GcOptions { dry_run: true, ..at(DAY - 1_800_000.0) }).await.unwrap();
    assert_eq!((r.files.removed.len(), r.files.unfinished, parts(&fx).await), (0, 1, 6));
    let r = collect_garbage(&mut fx.envs, "prod", &at(DAY - 1_800_000.0)).await.unwrap();
    assert_eq!((r.files.removed.len(), r.files.unfinished, parts(&fx).await), (0, 1, 4));
    assert!(shadow_deploy::gc::format_gc(&r).contains("removed 1 upload that never finished"), "{}", shadow_deploy::gc::format_gc(&r));
    let r = collect_garbage(&mut fx.envs, "prod", &at(2.0 * DAY)).await.unwrap();
    assert_eq!((r.files.removed, r.files.unfinished, parts(&fx).await), (vec![orphan.clone()], 0, 2));
    let get = async |h: &str| c.get(format!("{base}/files/{h}")).send().await.unwrap();
    assert_eq!(get(&orphan).await.status().as_u16(), 404);
    assert_eq!(get(&kept).await.bytes().await.unwrap(), vec![1; 5 * 1024 * 1024]);
    // Sent again, it is there again.
    assert_eq!(send(2, "").await, orphan);
    assert_eq!(get(&orphan).await.bytes().await.unwrap(), vec![2; 5 * 1024 * 1024]);
    srv.stop().await;
}
