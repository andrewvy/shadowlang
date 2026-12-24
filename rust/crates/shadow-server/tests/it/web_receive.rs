//! Request bodies read as they arrive: Request.readStream, Request.readForm and Files.receive.

use crate::web;

use serde_json::json;
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, Server};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MIB: usize = 1024 * 1024;

const APP: &str = r#"
type Import = { rows: Int, rest: Bytes }

fn up.size(req: Request): Result<Int, HttpError> / {Receive} {
  Request.readStream(req, 0, fn(n: Int, part: Bytes) => Continue(n + Bytes.size(part)))
}

fn up.moves(req: Request): Result<Int, HttpError> / {Receive} { up.size(req) }

// The first byte only.
fn up.first(req: Request): Result<Text, HttpError> / {Receive} {
  Request.readStream(req, "", fn(_none: Text, part: Bytes) => Stop(Bytes.hex(Bytes.slice(part, 0, 1))))
}

fn up.ignore(_req: Request): Response / {Receive} { Response.text(401, "sign in") }

fn up.twice(req: Request): Result<Int, HttpError> / {Receive} {
  match up.size(req) { Ok(_) => up.size(req), Err(e) => Err(e) }
}

fn up.whole(req: Request): Text / {Receive} { Request.body(req) }

// Saves each line in a table as it comes, keeping what a part cuts in half for the next.
fn up.lines(s: Import, bytes: Bytes): Import / {Db} {
  match Bytes.find(bytes, Bytes.fromText("\n"), 0) {
    None => Import { ..s, rest: bytes },
    Some(i) => {
      Db.put("row:" ++ Int.toText(s.rows), Option.withDefault(Bytes.toText(Bytes.slice(bytes, 0, i)), "?"));
      up.lines(Import { ..s, rows: s.rows + 1 }, Bytes.slice(bytes, i + 1, Bytes.size(bytes)))
    },
  }
}
fn up.import(req: Request): Result<Text, HttpError> / {Db, Receive} {
  let done = Request.readStream(req, Import { rows: 0, rest: Bytes.fromText("") }, fn(s: Import, part: Bytes) => Continue(up.lines(s, Bytes.concat(s.rest, part))))?;
  Ok("${done.rows} rows, the last is ${Option.withDefault(Db.get("row:" ++ Int.toText(done.rows - 1)), "none")}")
}

fn up.note(all: List<Text>, part: FormPart): Step<List<Text>> {
  let line = match part {
    FormField(name, value) => "${name}=${value}",
    FileStart(field, filename, contentType) => "${field}: ${filename} (${contentType})",
    FilePart(b) => Int.toText(Bytes.size(b)),
    FileEnd => "end",
  };
  Continue(List.append(all, line))
}
fn up.form(req: Request): Result<List<Text>, HttpError> / {Receive} { Request.readForm(req, [], up.note) }

fn up.save(req: Request): Result<Text, HttpError> / {Db, Receive} {
  let sent = Files.receive(req)?;
  let files = List.map(Request.files(sent), fn(f: Upload) => "${f.field}/${f.filename}/${f.contentType}/${f.size}/${Files.save(f)}");
  let tags = Text.join(List.map(Request.formAll(sent, "tag"), fn(t: Text) => "+" ++ t), "");
  Ok(Option.withDefault(Request.form(sent, "title"), "untitled") ++ tags ++ " " ++ Text.join(files, " "))
}
fn up.file(req: Request): Response { Response.file(Option.withDefault(Request.param(req, "h"), ""), "application/octet-stream") }

// Answers while it reads.
fn up.echo(req: Request): Response / {Receive} {
  Response.stream(200, "text/plain", fn() => {
    let n = Request.readStream(req, 0, fn(n: Int, part: Bytes) => { Stream.writeBytes(part); Continue(n + Bytes.size(part)) });
    match n { Ok(n) => Stream.write("|${n}"), Err(e) => Stream.write("|failed") }
  })
}

fn up.router(): Router {
  let large = Router.routes([
    Route.post("/size", up.size), Route.post("/first", up.first), Route.post("/ignore", up.ignore), Route.post("/twice", up.twice),
    Route.post("/import", up.import), Route.post("/form", up.form), Route.post("/save", up.save), Route.post("/echo", up.echo),
  ]);
  Router.all([
    Router.limit(large, Limits { body: 67108864 }),
    Router.routes([Route.post("/small", up.size), Route.post("/moves", up.moves), Route.post("/whole", up.whole), Route.get("/files/:h", up.file)]),
  ])
}

test up.partsInTests {
  let send = fn(path: Text, body: Text) => Response.body(Router.handle(up.router(), Request.new("POST", path, body)));
  send("/size", "abc") == "3" && send("/import", "a\nb\nlast\n") == "3 rows, the last is last"
}

test up.formsInTests {
  let req = Request.withFile(Request.withFormField(Request.new("POST", "/form", ""), "title", "Trip"), "doc", "a.txt", "text/plain", "hello");
  match Request.readForm(req, "", fn(all: Text, p: FormPart) => Continue(match p { FilePart(b) => all ++ Option.withDefault(Bytes.toText(b), "?"), _ => all })) {
    Ok(t) => t == "hello",
    Err(_) => false,
  }
}

test up.receiveInTests {
  let req = Request.withFile(Request.withFormField(Request.new("POST", "/save", ""), "title", "Trip"), "doc", "a.txt", "text/plain", "hello");
  Text.startsWith(Response.body(Router.handle(up.router(), req)), "Trip doc/a.txt/text/plain/5/2cf24dba")
}
"#;

const ROUTES: &[(&str, &str)] = &[("ROUTER", "up.router")];

struct Fx {
    srv: Server,
    base: String,
    store: Arc<dyn ObjectStore>,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

async fn start(opts: ServeOptions) -> Fx {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let (srv, _dir) = web::serve_app_in(store.clone(), APP, ROUTES, &["Db"], opts).await;
    Fx { base: format!("http://{}", srv.addr), srv, store, http: reqwest::Client::new(), _dir }
}

impl Fx {
    async fn post(&self, path: &str, body: Vec<u8>) -> (u16, String) {
        self.send(path, "text/plain", body).await
    }

    async fn send(&self, path: &str, content_type: &str, body: Vec<u8>) -> (u16, String) {
        let r = self.http.post(format!("{}{path}", self.base)).header("content-type", content_type).body(body).send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    async fn keys(&self, prefix: &str) -> Vec<String> {
        self.store.list(prefix).await.unwrap()
    }

    /// Wait until the environment keeps this many objects under `blobs/parts/`.
    async fn parts(&self, n: usize) {
        for _ in 0..200 {
            if self.keys("data/prod/blobs/parts/").await.len() == n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{n} parts, not {:?}", self.keys("data/prod/blobs/parts/").await);
    }
}

/// Bytes that differ from one place to the next, so a part that is lost or out of order shows.
fn noise(n: usize) -> Vec<u8> {
    let mut x = 7u32;
    std::iter::repeat_with(|| {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        x.to_le_bytes()
    })
    .take(n.div_ceil(4))
    .flatten()
    .take(n)
    .collect()
}

fn sha(b: &[u8]) -> String {
    shadow_core::asset::sha256_hex(b)
}

const FORM: &str = "multipart/form-data; boundary=edge";

fn form(title: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = format!("--edge\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\n{title}\r\n").into_bytes();
    for (name, bytes) in files {
        out.extend(format!("--edge\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"{name}\"\r\nContent-Type: video/mp4\r\n\r\n").into_bytes());
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--edge--\r\n");
    out
}

#[tokio::test]
async fn the_tests_of_an_app_send_bodies_in_parts() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = cb.store.clone();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{}", e.message()));
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let results = envs.run_tests(&ns).await.unwrap();
    assert_eq!(results.len(), 3);
    for r in &results {
        assert!(r.pass, "{}: {:?}", r.name, r.error);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_larger_than_a_request_may_hold_is_read_in_parts() {
    // A request here holds at most 8 MiB, and the body is larger than any that is read whole.
    let fx = start(ServeOptions { request_memory: Some(8 * MIB), ..web::local() }).await;
    assert_eq!(fx.post("/size", noise(40 * MIB)).await, (200, (40 * MIB).to_string()));
    assert_eq!(fx.post("/size", vec![]).await, (200, "0".into()));
    // Rows into a table, some of them cut by a part's end.
    let rows: String = (0..3000).map(|i| format!("sku-{i},{}\n", "é".repeat(40))).collect();
    let (status, body) = fx.post("/import", rows.into_bytes()).await;
    assert_eq!((status, body), (200, format!("3000 rows, the last is sku-2999,{}", "é".repeat(40))));
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_over_the_limit_is_refused_and_one_left_unread_is_answered() {
    let fx = start(web::local()).await;
    // Its length is known: no code runs.
    let (status, body) = fx.post("/small", noise(2 * MIB)).await;
    assert_eq!((status, body.as_str()), (413, r#"{"error":{"code":"too_large","message":"request body larger than 1048576 bytes"}}"#));
    // It isn't: the route reads up to the limit and gets an error to answer with.
    let mut s = TcpStream::connect(fx.srv.addr).await.unwrap();
    s.write_all(b"POST /small HTTP/1.1\r\nhost: x\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n").await.unwrap();
    for _ in 0..20 {
        s.write_all(format!("{:x}\r\n", 64 * 1024).as_bytes()).await.unwrap();
        s.write_all(&vec![b'x'; 64 * 1024]).await.unwrap();
        s.write_all(b"\r\n").await.unwrap();
    }
    s.write_all(b"0\r\n\r\n").await.unwrap();
    let mut got = String::new();
    s.read_to_string(&mut got).await.unwrap();
    assert!(got.starts_with("HTTP/1.1 413"), "{got}");
    assert!(got.contains("request body larger than 1048576 bytes"), "{got}");
    // A route may stop early, or answer without reading.
    let big = noise(6 * MIB);
    assert_eq!(fx.post("/first", big.clone()).await, (200, format!("{:02x}", big[0])));
    assert_eq!(fx.post("/ignore", big).await, (401, "sign in".into()));
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_is_read_once_and_only_in_parts() {
    let fx = start(web::local()).await;
    assert_eq!(fx.post("/twice", b"abc".to_vec()).await.0, 500);
    assert_eq!(fx.post("/whole", b"abc".to_vec()).await.0, 500);
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_form_gives_its_fields_and_files_in_order() {
    let fx = start(web::local()).await;
    let (status, body) = fx.send("/form", FORM, form("Trip", &[("a.mp4", b"abc"), ("empty.mp4", b"")])).await;
    let want = json!(["title=Trip", "doc: a.mp4 (video/mp4)", "3", "end", "doc: empty.mp4 (video/mp4)", "end"]);
    assert_eq!((status, body.parse::<serde_json::Value>().unwrap()), (200, want));
    assert_eq!(fx.post("/form", b"abc".to_vec()).await.0, 415);
    let cut = form("Trip", &[("a.mp4", b"abc")]);
    assert_eq!(fx.send("/form", FORM, cut[..cut.len() - 12].to_vec()).await.0, 400);
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_form_whose_files_are_saved_has_all_fields_of_a_name() {
    let fx = start(web::local()).await;
    let tag = |t: &str| format!("--edge\r\ncontent-disposition: form-data; name=\"tag\"\r\n\r\n{t}\r\n").into_bytes();
    let body = [tag("sea"), tag("sun"), form("Trip", &[("a.mp4", b"abc")])].concat();
    assert_eq!(fx.send("/save", FORM, body).await, (200, format!("Trip+sea+sun doc/a.mp4/video/mp4/3/{}", sha(b"abc"))));
    fx.srv.stop().await;
}

/// The files of a form that is read as it arrives may be larger than memory, and its texts are held there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_texts_of_a_form_that_is_read_in_parts_have_a_limit() {
    let fx = start(web::local()).await;
    let text = "a".repeat(5 * MIB);
    let (status, body) = fx.send("/save", FORM, form(&text, &[("a.mp4", b"abc")])).await;
    assert!(status == 200 && body.starts_with(&text) && body.ends_with(&sha(b"abc")), "{status} {}", body.len());
    let twice = [form(&text, &[]).strip_suffix(b"--edge--\r\n").unwrap(), &form(&format!("{text}b"), &[])].concat();
    for path in ["/save", "/form"] {
        let (status, body) = fx.send(path, FORM, twice.clone()).await;
        assert!(status == 413 && body.contains("the fields of the form have more than 10 MiB of text"), "{path}: {status} {}", &body[..body.len().min(200)]);
    }
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_are_saved_as_they_arrive_and_served_in_parts() {
    let fx = start(ServeOptions { request_memory: Some(16 * MIB), ..web::local() }).await;
    let (large, small) = (noise(41 * MIB + 5), b"small".to_vec());
    let body = form("Trip", &[("a.mp4", &large), ("b.mp4", &small)]);
    let want = format!("Trip doc/a.mp4/video/mp4/{}/{} doc/b.mp4/video/mp4/5/{}", large.len(), sha(&large), sha(&small));
    assert_eq!(fx.send("/save", FORM, body).await, (200, want));
    // A small file is one object, as Files.save keeps it; a large one is parts of 4 MiB and a list.
    fx.parts(11).await;
    assert!(fx.store.get(&format!("data/prod/blobs/{}", sha(&small))).await.unwrap().is_some());
    assert_eq!(fx.keys("data/prod/blobs/lists/").await, [format!("data/prod/blobs/lists/{}", sha(&large))]);

    let r = fx.http.get(format!("{}/files/{}", fx.base, sha(&large))).send().await.unwrap();
    assert_eq!(r.headers()["content-length"], large.len().to_string().as_str());
    assert!(r.bytes().await.unwrap() == large);
    let r = fx.http.head(format!("{}/files/{}", fx.base, sha(&large))).send().await.unwrap();
    assert_eq!((r.status().as_u16(), r.headers()["content-length"].to_str().unwrap()), (200, large.len().to_string().as_str()));
    let r = fx.http.get(format!("{}/files/{}", fx.base, sha(&small))).send().await.unwrap();
    assert_eq!(r.bytes().await.unwrap(), small);
    assert_eq!(fx.http.get(format!("{}/files/{}", fx.base, sha(b"none"))).send().await.unwrap().status().as_u16(), 404);

    // The same file again is kept once. A body that is no form is one file.
    let (status, body) = fx.send("/save", "video/mp4", large.clone()).await;
    assert_eq!((status, body), (200, format!("untitled //video/mp4/{}/{}", large.len(), sha(&large))));
    fx.parts(11).await;

    // One whose parts are not all there any more breaks off.
    let mut parts = fx.keys("data/prod/blobs/parts/").await;
    parts.sort();
    fx.store.delete(parts.last().unwrap()).await.unwrap();
    for http in [&fx.http, &reqwest::Client::builder().http2_prior_knowledge().build().unwrap()] {
        let r = http.get(format!("{}/files/{}", fx.base, sha(&large))).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert!(r.bytes().await.is_err());
    }
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_that_breaks_off_leaves_nothing() {
    let fx = start(web::local()).await;
    let body = form("Trip", &[("a.mp4", &noise(12 * MIB))]);
    let mut s = TcpStream::connect(fx.srv.addr).await.unwrap();
    s.write_all(format!("POST /save HTTP/1.1\r\nhost: x\r\ncontent-type: {FORM}\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes()).await.unwrap();
    s.write_all(&body[..9 * MIB]).await.unwrap();
    fx.parts(2).await;
    drop(s);
    fx.parts(0).await;
    assert!(fx.keys("data/prod/blobs/").await.is_empty());
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_streamed_answer_reads_the_request_as_it_arrives() {
    let fx = start(web::local()).await;
    let mut s = TcpStream::connect(fx.srv.addr).await.unwrap();
    s.write_all(b"POST /echo HTTP/1.1\r\nhost: x\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n3\r\none\r\n").await.unwrap();
    // The first part is back before the second is sent.
    let mut got = String::new();
    while !got.contains("one") {
        let mut b = [0; 1024];
        let n = tokio::time::timeout(Duration::from_secs(20), s.read(&mut b)).await.unwrap().unwrap();
        assert!(n > 0, "{got}");
        got += std::str::from_utf8(&b[..n]).unwrap();
    }
    s.write_all(b"3\r\ntwo\r\n0\r\n\r\n").await.unwrap();
    s.read_to_string(&mut got).await.unwrap();
    assert!(got.contains("two") && got.contains("|6"), "{got}");
    fx.srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_for_the_body_does_not_count_towards_the_servers_time() {
    let fx = start(ServeOptions { request_ms: 300, ..web::local() }).await;
    let mut s = TcpStream::connect(fx.srv.addr).await.unwrap();
    s.write_all(b"POST /size HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: 4\r\n\r\n").await.unwrap();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        s.write_all(b"x").await.unwrap();
    }
    let mut got = String::new();
    s.read_to_string(&mut got).await.unwrap();
    assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("\r\n\r\n4"), "{got}");
    fx.srv.stop().await;
}

/// A request that would read its body on a version that was replaced starts again on the new one
/// first, whether either of them reads the body itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_moves_to_a_new_version_before_its_body_is_read() {
    let fx = start(web::local()).await;
    let mut envs =
        Environments::new(Codebase::new(fx.store.clone()), Keyring::new(fx._dir.path().join("keys"), fx.store.clone()).unwrap(), EnvOptions::default());
    let mut promote = async |source: &str| {
        let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        envs.cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{}", e.message()));
        let h = envs.cb.ns_hash_of("main").await.unwrap();
        envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    };
    // The server looks at the pointer once a minute and before a request reads its body.
    let streamed = "Request.readStream(req, 100, fn(n: Int, part: Bytes) => Continue(n + Bytes.size(part)))";
    promote(&format!("fn up.moves(req: Request): Result<Int, HttpError> / {{Receive}} {{ {streamed} }}")).await;
    assert_eq!(fx.post("/moves", b"abc".to_vec()).await, (200, "103".into()));
    // From a route that reads its body to one that has it read, and back.
    promote(r#"fn up.moves(req: Request): Result<Int, HttpError> / {Db} { Db.put("k", "v"); Ok(200 + Text.length(Request.body(req))) }"#).await;
    assert_eq!(fx.post("/moves", b"abc".to_vec()).await, (200, "203".into()));
    promote(&format!("fn up.moves(req: Request): Result<Int, HttpError> / {{Receive}} {{ {streamed} }}")).await;
    assert_eq!(fx.post("/moves", b"abc".to_vec()).await, (200, "103".into()));
    fx.srv.stop().await;
}

/// Receive needs no grant, but only a route has a body to read, and only a route that reads its
/// own body may take one larger than memory.
#[tokio::test]
async fn promote_checks_who_reads_a_body_and_how_large() {
    const SRC: &str = r#"
fn a.read(req: Request): Result<Int, HttpError> / {Receive} { Request.readStream(req, 0, fn(n: Int, p: Bytes) => Continue(n + Bytes.size(p))) }
fn a.whole(req: Request): Int { Text.length(Request.body(req)) }
fn a.streamed(): Router { Router.limit(Router.routes([Route.post("/a", a.read)]), Limits { body: 10737418240 }) }
fn a.held(): Router { Router.limit(Router.routes([Route.post("/a", a.whole)]), Limits { body: 10737418240 }) }
"#;
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(SRC.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{}", e.message()));
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let router = |name: &str| Some([("ROUTER".to_string(), name.to_string())].into_iter().collect());

    envs.create("streamed", router("a.streamed"), Some(vec![]), None, "human:morgan").await.unwrap();
    let p = envs.promote("streamed", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    assert_eq!(p.evidence.routed.unwrap()[0].describe(), "from a.streamed: a.read; reads up to 10 GiB");

    envs.create("held", router("a.held"), Some(vec![]), None, "human:morgan").await.unwrap();
    let e = envs.promote("held", &h, "human:morgan", PromoteOptions::default()).await.err().unwrap().to_string();
    assert!(e.contains("POST /a has a limit of 10 GiB, but its body is read into memory first"), "{e}");

    let e = envs.create("granted", router("a.streamed"), Some(vec!["Receive".into()]), None, "human:morgan").await.err().unwrap().to_string();
    assert!(e.contains("Receive"), "{e}");
}
