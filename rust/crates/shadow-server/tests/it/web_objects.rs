//! The Objects effect over HTTP: compare-and-swap writes into the store `--objects` names (a
//! folder here), listings in pages, and grants narrowed to a key prefix (`Objects<p/a/>`), which
//! the promote accepts and every call is checked against. And the Seal effect with the server's
//! master key, and Signing.newKey's keys.

use crate::web;

use shadow_store::{DirStore, ObjectStore};
use std::sync::Arc;

const APP: &str = r#"
fn q(req: Request, name: Text): Text { Option.withDefault(Request.query(req, name), "") }

fn get(req: Request): Response / {Objects} {
  match Objects.get(q(req, "key")) {
    Some(o) => Response.withHeader(Response.text(200, o.body), "x-etag", o.etag),
    None => Response.text(404, "none"),
  }
}

fn create(req: Request): Text / {Objects} {
  let body = Request.body(req);
  if Objects.putIfAbsent(q(req, "key"), body) { "made" } else { "exists" }
}

fn swap(req: Request): Text / {Objects} {
  let body = Request.body(req);
  let tag = if q(req, "etag") == "" { None } else { Some(q(req, "etag")) };
  match Objects.putIfMatch(q(req, "key"), body, tag) {
    Some(t) => "swapped " ++ t,
    None => "changed meanwhile",
  }
}

fn listing(req: Request): Text / {Objects} {
  let cursor = if q(req, "cursor") == "" { None } else { Some(q(req, "cursor")) };
  let page = Objects.list(q(req, "prefix"), cursor);
  Text.join(page.keys, ",") ++ "|" ++ Option.withDefault(page.next, "")
}

fn remove(req: Request): Text / {Objects} {
  if Objects.delete(q(req, "key")) { "deleted" } else { "none" }
}

fn sealed(req: Request): Text / {Seal} { Seal.seal(q(req, "context"), Secret.wrap(Request.body(req))) }

fn opened(req: Request): Text / {Seal} {
  match Seal.open(q(req, "context"), Request.body(req)) {
    Ok(s) => if Secret.equals(s, q(req, "expect")) { "opens" } else { "opens to something else" },
    Err(e) => "refused: " ++ e,
  }
}

fn keyed(req: Request): Text / {Random} {
  let k = Signing.newKey();
  match Signing.publicKey(k) {
    Ok(pk) => match Signing.sign(k, Bytes.fromText("x")) {
      Ok(sig) => if Signing.verify(pk, Bytes.fromText("x"), sig) { pk } else { "bad" },
      Err(e) => e,
    },
    Err(e) => e,
  }
}
"#;

const ROUTES: &[(&str, &str)] =
    &[("GET /get", "get"), ("PUT /create", "create"), ("POST /swap", "swap"), ("GET /list", "listing"), ("DELETE /remove", "remove")];

fn url(base: &str, path: &str, q: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in q {
        s.append_pair(k, v);
    }
    format!("{base}{path}?{}", s.finish())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn objects_compare_and_swap_into_the_folder_it_names() {
    let folder = tempfile::tempdir().unwrap();
    let objects: Arc<dyn ObjectStore> = Arc::new(DirStore::open(folder.path()).unwrap());
    let opts = shadow_server::ServeOptions { objects: Some(objects.clone()), ..web::local() };
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &["Objects"], opts).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let text = |r: reqwest::Response| async move { (r.status().as_u16(), r.text().await.unwrap()) };

    assert_eq!(text(c.put(url(&base, "/create", &[("key", "notes/a")])).body("one").send().await.unwrap()).await, (200, "made".into()));
    assert_eq!(text(c.put(url(&base, "/create", &[("key", "notes/a")])).body("two").send().await.unwrap()).await, (200, "exists".into()));
    // In the folder, where any other program using that store sees it.
    assert_eq!(objects.get("notes/a").await.unwrap().unwrap().body, "one");
    let r = c.get(url(&base, "/get", &[("key", "notes/a")])).send().await.unwrap();
    let etag = r.headers().get("x-etag").unwrap().to_str().unwrap().to_string();
    assert_eq!(r.text().await.unwrap(), "one");
    let (s, t) = text(c.post(url(&base, "/swap", &[("key", "notes/a"), ("etag", &etag)])).body("three").send().await.unwrap()).await;
    assert!(s == 200 && t.starts_with("swapped "), "{s} {t}");
    // The tag it named is gone: a second swap with it is refused.
    assert_eq!(text(c.post(url(&base, "/swap", &[("key", "notes/a"), ("etag", &etag)])).body("four").send().await.unwrap()).await.1, "changed meanwhile");
    assert_eq!(objects.get("notes/a").await.unwrap().unwrap().body, "three");
    // No tag: only if there is no object.
    assert_eq!(text(c.post(url(&base, "/swap", &[("key", "notes/a")])).body("five").send().await.unwrap()).await.1, "changed meanwhile");
    assert!(text(c.post(url(&base, "/swap", &[("key", "notes/b")])).body("b").send().await.unwrap()).await.1.starts_with("swapped "));

    // Listings: in byte order, under the prefix only, paged by the cursor.
    objects.put_if_absent("notes/c", "c").await.unwrap();
    objects.put_if_absent("other/x", "x").await.unwrap();
    assert_eq!(text(c.get(url(&base, "/list", &[("prefix", "notes/")])).send().await.unwrap()).await.1, "notes/a,notes/b,notes/c|");
    assert_eq!(text(c.get(url(&base, "/list", &[("prefix", "notes/"), ("cursor", "notes/a")])).send().await.unwrap()).await.1, "notes/b,notes/c|");
    for i in 0..1001 {
        objects.put_if_absent(&format!("many/{i:05}"), "x").await.unwrap();
    }
    let page = text(c.get(url(&base, "/list", &[("prefix", "many/")])).send().await.unwrap()).await.1;
    let (keys, next) = page.split_once('|').unwrap();
    assert_eq!((keys.split(',').count(), next), (1000, "many/00999"));
    assert_eq!(text(c.get(url(&base, "/list", &[("prefix", "many/"), ("cursor", next)])).send().await.unwrap()).await.1, "many/01000|");

    assert_eq!(text(c.delete(url(&base, "/remove", &[("key", "notes/b")])).send().await.unwrap()).await.1, "deleted");
    assert_eq!(text(c.delete(url(&base, "/remove", &[("key", "notes/b")])).send().await.unwrap()).await.1, "none");
    assert_eq!(c.get(url(&base, "/get", &[("key", "notes/b")])).send().await.unwrap().status().as_u16(), 404);

    // Keys a folder could be tricked by are the handler's error, before the store sees them.
    for bad in ["../x", "/etc/passwd", "a//b", "a\\b", ""] {
        let r = c.get(url(&base, "/get", &[("key", bad)])).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 500, "{bad}");
    }
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prefix_grant_reaches_only_keys_under_it() {
    let objects: Arc<dyn ObjectStore> = Arc::new(shadow_store::MemoryStore::new());
    objects.put_if_absent("p/b/secret", "theirs").await.unwrap();
    let opts = shadow_server::ServeOptions { objects: Some(objects.clone()), ..web::local() };
    // The promote accepts routes typed `{Objects}` under a narrowed grant: the keys are checked as they are called.
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &["Objects<p/a/>"], opts).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    assert_eq!(c.put(url(&base, "/create", &[("key", "p/a/mine")])).body("1").send().await.unwrap().text().await.unwrap(), "made");
    assert_eq!(objects.get("p/a/mine").await.unwrap().unwrap().body, "1");
    assert_eq!(c.get(url(&base, "/list", &[("prefix", "p/a/")])).send().await.unwrap().text().await.unwrap(), "p/a/mine|");
    for (path, q) in [
        ("/get", ("key", "p/b/secret")),
        ("/get", ("key", "p/ab/x")),
        ("/list", ("prefix", "p/")),
        ("/list", ("prefix", "")),
        ("/remove", ("key", "p/b/secret")),
    ] {
        let r = if path == "/remove" { c.delete(url(&base, path, &[q])).send().await } else { c.get(url(&base, path, &[q])).send().await }.unwrap();
        let (s, body) = (r.status().as_u16(), r.text().await.unwrap());
        // The error stays in the server's log (effect Objects<..> is not granted); the caller sees a 500.
        assert_eq!(s, 500, "{path} {q:?}: {body}");
    }
    assert_eq!(c.put(url(&base, "/create", &[("key", "p/b/new")])).body("1").send().await.unwrap().status().as_u16(), 500);
    assert!(objects.get("p/b/new").await.unwrap().is_none());
    assert_eq!(objects.get("p/b/secret").await.unwrap().unwrap().body, "theirs");
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn objects_need_a_store_and_a_grant() {
    // No --objects: the call fails, saying how to start the server.
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &["Objects"], web::local()).await;
    let r = reqwest::get(url(&format!("http://{}", srv.addr), "/get", &[("key", "a")])).await.unwrap();
    assert_eq!(r.status().as_u16(), 500);
    srv.stop().await;
}

/// Any text is a key of `Db`, and none of them a path: two keys are two values, in a folder too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_text_is_a_key_of_db() {
    let app = r#"
fn keys(): List<Text> { ["", " ", "%", "%2E", ".", "..", "../x", "/etc/passwd", "a//b", "a\\b", "a:b*", "nul", "x."] }
fn save(_req: Request): Int / {Db} {
  let _saved = List.map(keys(), fn(k) => Db.put(k, "of " ++ k));
  Db.put("gone", "x");
  Db.delete("gone");
  List.length(Db.keys(""))
}
fn read(_req: Request): Bool / {Db} {
  let found = List.map(keys(), fn(k) => Option.withDefault(Db.get(k), "none"));
  found == List.map(keys(), fn(k) => "of " ++ k) && Db.keys("") == List.sort(keys()) && Db.keys("..") == ["..", "../x"]
}
"#;
    let folder = tempfile::tempdir().unwrap();
    let (srv, _dir) =
        web::serve_app_in(Arc::new(DirStore::open(folder.path()).unwrap()), app, &[("POST /", "save"), ("GET /", "read")], &["Db"], web::local()).await;
    let base = format!("http://{}/", srv.addr);
    let saved = reqwest::Client::new().post(&base).send().await.unwrap().text().await.unwrap();
    let read = reqwest::get(&base).await.unwrap().text().await.unwrap();
    assert_eq!((saved.as_str(), read.as_str()), ("13", "true"));
    srv.stop().await;
}

#[test]
fn prefix_grants_are_checked() {
    use shadow_lang::core::{grant_allows_code, grant_covers, object_prefix_ok};
    let g = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(grant_covers(&g(&["Objects<p/a/>"]), "Objects<p/a/x>"));
    assert!(grant_covers(&g(&["Objects<p/a/>"]), "Objects<p/a/>"));
    assert!(!grant_covers(&g(&["Objects<p/a/>"]), "Objects<p/ab>"));
    assert!(!grant_covers(&g(&["Objects<p/a/>"]), "Objects<p/>"));
    assert!(grant_covers(&g(&["Objects"]), "Objects<anything>"));
    // A narrowed grant is narrower than a bare one, never wider.
    assert!(!grant_covers(&g(&["Objects<p/a/>"]), "Objects"));
    assert!(grant_covers(&g(&["Objects"]), "Objects<p/a/>"));
    assert!(grant_covers(&g(&["Objects<p/>"]), "Objects<p/a/>"));
    assert!(grant_allows_code(&g(&["Objects<p/a/>"]), "Objects"));
    assert!(!grant_allows_code(&g(&["Db<links>"]), "Objects"));
    // Only Objects narrows by prefix.
    assert!(!grant_covers(&g(&["Db<links>"]), "Db<linksx>"));
    for ok in ["p/", "p/a/", "uploads/2026/"] {
        assert!(object_prefix_ok(ok), "{ok}");
    }
    for bad in ["", "p", "/p/", "p//", "../", "p/../", "a b/", "p\\/"] {
        assert!(!object_prefix_ok(bad), "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seal_uses_the_servers_master_key() {
    let key = shadow_runtime::seal::MasterKey::fixed([3; 32]);
    let opts = shadow_server::ServeOptions { master_key: Some(key), ..web::local() };
    let (srv, _dir) =
        web::serve_app_granting(APP, &[("POST /seal", "sealed"), ("POST /open", "opened"), ("GET /key", "keyed")], &["Seal", "Random"], opts).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let sealed = c.post(url(&base, "/seal", &[("context", "backups\nkey")])).body("s3cret").send().await.unwrap().text().await.unwrap();
    // The format of Shadow Hub's sealed files: base64(iv, tag, ciphertext), opened with the same key and context.
    let plain = shadow_runtime::seal::open_with(&[3; 32], b"backups\nkey", &sealed).unwrap();
    assert_eq!(plain, b"s3cret");
    let open = |ctx: &'static str, expect: &'static str, body: String| {
        let c = c.clone();
        let u = url(&base, "/open", &[("context", ctx), ("expect", expect)]);
        async move { c.post(u).body(body).send().await.unwrap().text().await.unwrap() }
    };
    assert_eq!(open("backups\nkey", "s3cret", sealed.clone()).await, "opens");
    assert!(open("backups\nother", "s3cret", sealed.clone()).await.starts_with("refused: "));
    let theirs = shadow_runtime::seal::seal_with(&[3; 32], [9; 12], b"backups\nkey", b"s3cret");
    assert_eq!(open("backups\nkey", "s3cret", theirs).await, "opens");
    let pk = c.get(format!("{base}/key")).send().await.unwrap().text().await.unwrap();
    assert!(pk.starts_with("ed25519+mldsa65:") && pk.len() > 2000, "{pk}");
    srv.stop().await;
}
