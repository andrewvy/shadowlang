//! `shadow gc` and `shadow migrate` against a running server.

use async_trait::async_trait;
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::hash::sha256_hex;
use shadow_core::{StoredObject, short_hash};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::gc::{
    GcOptions, MigrateOptions, blob_key, collect_events, collect_files, collect_garbage, file_meta_key, migrate_environment, migrate_tables, parse_duration,
};
use shadow_server::events::{EventHub, topic_dir};
use shadow_server::handler::touch_file;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore, StoreInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    envs.create("prod", Some(routes), Some(grants), None, "human:spring").await.unwrap();
    let (h, _) = ns(&mut envs).await;
    envs.promote("prod", &h, "human:spring", PromoteOptions::default()).await.unwrap();
    Fx { store, envs, dir }
}

async fn start(fx: &Fx) -> (Server, String) {
    let envs =
        Environments::new(Codebase::new(fx.store.clone()), Keyring::new(fx.dir.path().join("server-keys"), fx.store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, ..Default::default() };
    let srv = serve(Codebase::new(fx.store.clone()), envs, "prod", opts, Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    (srv, base)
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

    // Inside the grace period nothing goes.
    let r = collect_garbage(&mut fx.envs, "prod", &GcOptions { files_grace_ms: Some(DAY), ..Default::default() }).await.unwrap();
    assert_eq!(r.files.total, 5);
    assert!(r.files.removed.is_empty());
    // A file from before saves were recorded.
    fx.store.put_if_absent(&blob_key("prod", &sha("old")), &b64("old")).await.unwrap();
    // Two days later the unreferenced ones go, except the old file, which only now starts its grace period...
    let r =
        collect_garbage(&mut fx.envs, "prod", &GcOptions { files_grace_ms: Some(DAY), now: Some(now() + 2 * DAY as i64), ..Default::default() }).await.unwrap();
    let mut removed = r.files.removed.clone();
    removed.sort();
    let mut want = vec![orphan.clone(), forgotten.clone()];
    want.sort();
    assert_eq!(removed, want);
    assert_eq!(r.files.referenced, 3); // kept (row), mentioned (event), logo (code)
    assert_eq!(r.files.waiting, 1);
    // ...because this run marked it: a day after that, it goes too.
    let r = collect_garbage(&mut fx.envs, "prod", &GcOptions { files_grace_ms: Some(DAY), now: Some(now() + 3 * DAY as i64 + 1000), ..Default::default() })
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

// ---------- shadow migrate ----------

const V1: &str = r#"
type Link = { url: Text, hits: Int }
table links: Table<Text, Link>

fn add(code: Text, url: Text): Bool / {Db} {
  Table.insert(links, code, Link { url: url, hits: 0 })
}

fn get(code: Text): Option<Link> / {Db} {
  Table.get(links, code)
}
"#;

const V2: &str = r#"
type Link = { url: Text, hits: Int, title: Text }
fn linkFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: "" } }
fn linkToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: l.hits } }
table links: Table<Text, Link> { from LinkV1 up linkFromV1 down linkToV1 }

fn add(code: Text, url: Text): Bool / {Db} {
  Table.insert(links, code, Link { url: url, hits: 0, title: "" })
}
"#;

fn link_routes() -> IndexMap<String, String> {
    map(&[("POST /links/:code", "add"), ("GET /links/:code", "get")])
}

async fn row_shape(store: &Arc<dyn ObjectStore>, key: &str) -> String {
    let o = store.get(&format!("data/prod/t/links/k{key}")).await.unwrap().unwrap();
    serde_json::from_str::<serde_json::Value>(&o.body).unwrap()["h"].as_str().unwrap().to_string()
}

async fn refresh(c: &reqwest::Client, base: &str) {
    c.post(format!("{base}/.well-known/shadow/refresh")).send().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migrate_rewrites_every_row_to_the_served_shape_so_a_later_version_can_drop_the_old_migration() {
    let mut fx = deployed(V1, link_routes(), vec!["Db".into()]).await;
    let (srv, base) = start(&fx).await;
    let c = reqwest::Client::new();
    for k in ["a", "b", "c"] {
        c.post(format!("{base}/links/{k}")).body(format!("https://{k}")).send().await.unwrap();
    }
    let (_, v1) = ns(&mut fx.envs).await;
    edit(&mut fx.envs, V2, vec![(short_hash(&v1["Link"]), "LinkV1".into())], vec![]).await;
    let (h2, v2) = ns(&mut fx.envs).await;
    fx.envs.promote("prod", &h2, "human:spring", PromoteOptions::default()).await.unwrap();
    refresh(&c, &base).await;
    c.post(format!("{base}/links/d")).body("https://d").send().await.unwrap(); // already in the new shape
    assert_eq!(row_shape(&fx.store, "d").await, v2["Link"]);

    edit(&mut fx.envs, "table links: Table<Text, Link>", vec![], vec!["linkFromV1".into(), "linkToV1".into()]).await;

    let dry = migrate_environment(&mut fx.envs, fx.store.clone(), "prod", &MigrateOptions { dry_run: true, ..Default::default() }).await.unwrap().1;
    assert_eq!((dry[0].rows, dry[0].rewritten), (4, 3));
    assert_eq!(row_shape(&fx.store, "a").await, v1["Link"], "a dry run writes nothing");

    let (served, r) = migrate_environment(&mut fx.envs, fx.store.clone(), "prod", &MigrateOptions::default()).await.unwrap();
    assert_eq!(served, h2);
    let r = &r[0];
    assert_eq!((r.table.as_str(), r.rows, r.rewritten, r.failed.len()), ("links", 4, 3, 0));
    assert_eq!(r.shapes.iter().map(|(k, v)| (k.clone(), *v)).collect::<Vec<_>>(), vec![(v2["Link"].clone(), 4)]);
    assert_eq!(r.pruned, Some(vec![v1["Link"].clone()]));
    assert_eq!(row_shape(&fx.store, "a").await, v2["Link"]);
    let got: serde_json::Value = serde_json::from_str(&c.get(format!("{base}/links/a")).send().await.unwrap().text().await.unwrap()).unwrap();
    assert_eq!(got, serde_json::json!({ "url": "https://a", "hits": 0, "title": "" }));
    // Running it again finds nothing to do.
    let again = migrate_environment(&mut fx.envs, fx.store.clone(), "prod", &MigrateOptions::default()).await.unwrap().1;
    assert_eq!(again[0].rewritten, 0);
    // The version without the migration promotes.
    let (h3, _) = ns(&mut fx.envs).await;
    let p = fx.envs.promote("prod", &h3, "human:spring", PromoteOptions::default()).await.unwrap();
    assert_eq!(p.record.ns.as_deref(), Some(h3.as_str()));
    // --table names a table it serves.
    let e = migrate_environment(&mut fx.envs, fx.store.clone(), "prod", &MigrateOptions { only: vec!["nope".into()], ..Default::default() }).await.unwrap_err();
    assert_eq!(e.message(), "prod serves no table named nope (it serves links)");
    srv.stop().await;
}

/// A store where another writer changes row `kb` just before the migration writes it.
struct RacingRow {
    inner: Arc<dyn ObjectStore>,
    raced: AtomicBool,
}

#[async_trait]
impl ObjectStore for RacingRow {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        if key == "data/prod/t/links/kb" && !self.raced.swap(true, Ordering::SeqCst) {
            // The other writer: the same row in the new shape, one hit later.
            let cur = self.inner.get(key).await?.unwrap();
            self.inner.put_if_match(key, &body.replace(r#""hits":0"#, r#""hits":1"#), Some(&cur.etag)).await?.unwrap();
        }
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn describe(&self) -> shadow_store::Result<StoreInfo> {
        self.inner.describe().await
    }
    async fn delete(&self, key: &str) -> shadow_store::Result<bool> {
        self.inner.delete(key).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migrate_refuses_a_one_way_rewrite_unless_asked_and_never_overwrites_a_concurrent_write() {
    let mut fx = deployed(V1, link_routes(), vec!["Db".into()]).await;
    let (srv, base) = start(&fx).await;
    let c = reqwest::Client::new();
    for k in ["a", "b"] {
        c.post(format!("{base}/links/{k}")).body(format!("https://{k}")).send().await.unwrap();
    }
    let (_, v1) = ns(&mut fx.envs).await;
    edit(&mut fx.envs, &V2.replace(" down linkToV1", ""), vec![(short_hash(&v1["Link"]), "LinkV1".into())], vec![]).await;
    let (h2, _) = ns(&mut fx.envs).await;
    fx.envs.promote("prod", &h2, "human:spring", PromoteOptions { one_way: true, ..Default::default() }).await.unwrap();
    let e = migrate_environment(&mut fx.envs, fx.store.clone(), "prod", &MigrateOptions::default()).await.unwrap_err();
    assert!(regex::Regex::new("blocks rolling back.*--one-way").unwrap().is_match(&e.message()), "{}", e.message());
    assert!(fx.store.get("data/prod/t/links/ka").await.unwrap().is_some());
    // A writer changes row b between the migration's read and its write: the migration re-reads and keeps the change.
    let racing = Arc::new(RacingRow { inner: fx.store.clone(), raced: AtomicBool::new(false) });
    let (rec, _) = fx.envs.get("prod").await.unwrap().unwrap();
    let prev = rec.entry_history.as_ref().and_then(|h| h.iter().rev().find_map(|e| e.clone()));
    let r = migrate_tables(&mut fx.envs.cb, racing.clone(), "prod", &rec.entries, prev.as_ref(), &MigrateOptions { one_way: true, ..Default::default() })
        .await
        .unwrap();
    assert!(racing.raced.load(Ordering::SeqCst));
    assert_eq!(r[0].one_way, Some(true));
    assert_eq!((r[0].rows, r[0].rewritten, r[0].failed.len()), (2, 1, 0));
    refresh(&c, &base).await;
    let got: serde_json::Value = serde_json::from_str(&c.get(format!("{base}/links/b")).send().await.unwrap().text().await.unwrap()).unwrap();
    assert_eq!(got, serde_json::json!({ "url": "https://b", "hits": 1, "title": "" }));
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migrate_has_nothing_to_rewrite_when_tables_live_in_sql() {
    let mut fx = deployed(V1, link_routes(), vec!["Db".into()]).await;
    fx.store.put_if_absent(&shadow_runtime::tablecheck::sql_state_key("prod"), r#"{"engine":"sqlite","tables":{},"edges":{}}"#).await.unwrap();
    let e = migrate_environment(&mut fx.envs, fx.store.clone(), "prod", &MigrateOptions::default()).await.unwrap_err();
    assert_eq!(e.code, "usage");
    assert!(e.message().starts_with("prod keeps its tables in sqlite, where they already migrated"), "{}", e.message());
}
