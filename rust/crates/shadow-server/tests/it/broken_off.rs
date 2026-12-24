//! What breaks off on its way is never taken for whole. A phone that loses its connection has sent
//! half of a note, and the half must not take the place of the note that is there. An export that
//! fails at its thousandth row must not look like all of it to whoever saves it.

use crate::web;
use shadow_server::Server;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::sleep;

const APP: &str = r#"
type Note = { id: Text, title: Text }
type At = { id: Text }
fn put(id: Text, body: Text): Text / {Db} { Db.put(id, body); "saved" }
fn form(sent: FormBody<Note>): Text / {Db} { put(sent.value.id, sent.value.title) }
fn count(at: Path<At>, sent: Body<Int>): Text / {Db} { put(at.value.id, "${sent.value}") }
fn bytes(at: Path<At>, req: Request): Text / {Db} { put(at.value.id, "${Bytes.size(Request.bodyBytes(req))}") }
fn get(id: Text): Text / {Db} { Option.withDefault(Db.get(id), "none") }
"#;

const ROUTES: &[(&str, &str)] =
    &[("PUT /notes/:id", "put"), ("POST /form", "form"), ("PUT /counts/:id", "count"), ("PUT /bytes/:id", "bytes"), ("GET /notes/:id", "get")];

async fn serve() -> (Server, tempfile::TempDir) {
    web::serve_app_granting(APP, ROUTES, &["Db"], web::local()).await
}

async fn saved(srv: &Server, id: &str) -> String {
    reqwest::get(format!("http://{}/notes/{id}", srv.addr)).await.unwrap().text().await.unwrap()
}

const FORM: &str = "application/x-www-form-urlencoded";

/// Requests that stop halfway, each with a name for what it would save: the line and the type of
/// its body, how it says where the body ends, and what comes of it.
fn halves(end: &str) -> Vec<(String, String, String)> {
    let mut out = vec![];
    for (route, ctype, body) in [
        ("PUT /notes/", "text/plain", "only the first"),
        ("PUT /counts/", "application/json", "12"),
        ("PUT /bytes/", "application/octet-stream", "only the first"),
        ("POST /form", FORM, "title=only+the+first&id="),
    ] {
        for (says, sent) in [("content-length: 100", body.to_string()), ("transfer-encoding: chunked", format!("{:x}\r\n{body}\r\n", body.len()))] {
            let id = format!("{end}-{}", out.len());
            let (line, sent) = match route {
                // The name is the last thing that came.
                "POST /form" => (route.to_string(), if says.ends_with("100") { format!("{sent}{id}") } else { format!("{sent}{:x}\r\n{id}\r\n", id.len()) }),
                _ => (format!("{route}{id}"), sent),
            };
            out.push((id, format!("{line} HTTP/1.1\r\nhost: x\r\ncontent-type: {ctype}\r\n{says}\r\n\r\n"), sent));
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_a_request_is_refused_and_changes_nothing() {
    let (srv, _dir) = serve().await;
    let refused = r#"{"error":{"code":"bad_request","message":"the request's body broke off before its end"}}"#;
    // One that says it won't send any more still hears why.
    for (id, head, half) in halves("told") {
        let mut s = TcpStream::connect(srv.addr).await.unwrap();
        s.write_all(format!("{head}{half}").as_bytes()).await.unwrap();
        s.shutdown().await.unwrap();
        let mut said = String::new();
        s.read_to_string(&mut said).await.unwrap();
        assert!(said.starts_with("HTTP/1.1 400 ") && said.ends_with(refused), "{head}: {said}");
        assert_eq!(saved(&srv, &id).await, "none", "{head}");
    }
    // One that is gone, with a word (FIN) or without (RST).
    for end in ["closed", "reset"] {
        for (_, head, half) in halves(end) {
            let mut s = TcpStream::connect(srv.addr).await.unwrap();
            if end == "reset" {
                s.set_zero_linger().unwrap();
            }
            s.write_all(format!("{head}{half}").as_bytes()).await.unwrap();
            // The server is reading the body by then.
            sleep(Duration::from_millis(20)).await;
        }
    }
    sleep(Duration::from_millis(300)).await;
    for end in ["closed", "reset"] {
        for (id, head, _) in halves(end) {
            assert_eq!(saved(&srv, &id).await, "none", "{head}");
        }
    }
    // A chunk that doesn't say its size ends nothing either.
    let mut s = TcpStream::connect(srv.addr).await.unwrap();
    s.write_all(b"PUT /notes/chunk HTTP/1.1\r\nhost: x\r\ntransfer-encoding: chunked\r\n\r\n4\r\nonly\r\nzz\r\n the first\r\n0\r\n\r\n").await.unwrap();
    let mut said = vec![0; 12];
    s.read_exact(&mut said).await.unwrap();
    assert_eq!((said.as_slice(), saved(&srv, "chunk").await.as_str()), (&b"HTTP/1.1 400"[..], "none"));
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_a_request_over_http2_changes_nothing_either() {
    let (srv, _dir) = serve().await;
    let h2 = reqwest::Client::builder().http2_prior_knowledge().build().unwrap();
    let half = |after: Option<std::io::Error>| {
        let first = futures::stream::iter([Ok("only the first")]);
        let rest = futures::stream::once(async move {
            match after {
                Some(e) => Err(e),
                None => std::future::pending().await,
            }
        });
        reqwest::Body::wrap_stream(futures::StreamExt::chain(first, rest))
    };
    let put = |id: &str| h2.put(format!("http://{}/notes/{id}", srv.addr));
    // What it sends can't be read any further, and what a browser does when somebody leaves the page.
    assert!(put("failed").body(half(Some(std::io::Error::other("the file is gone")))).send().await.is_err());
    assert!(tokio::time::timeout(Duration::from_millis(200), put("left").body(half(None)).send()).await.is_err());
    sleep(Duration::from_millis(300)).await;
    assert_eq!((saved(&srv, "failed").await, saved(&srv, "left").await), ("none".into(), "none".into()));
    let whole = put("whole").body("all of it").send().await.unwrap();
    assert_eq!((whole.version(), whole.status().as_u16()), (reqwest::Version::HTTP_2, 200));
    assert_eq!(saved(&srv, "whole").await, "all of it");
    srv.stop().await;
}

/// Answers of a server that go wrong at their second part, or at once, and one that doesn't.
fn answers(origin: u16) -> String {
    format!(
        r#"
origin Origin = "http://127.0.0.1:{origin}"
fn share(a: Int, b: Int): Int {{ a / b }}
fn rows(second: Int): Unit / {{Stream}} {{ Stream.write("a,b\n"); Stream.write("1,${{share(4, second)}}\n") }}
fn whole(): Response {{ Response.stream(200, "text/csv", fn() => rows(2)) }}
fn half(): Response {{ Response.stream(200, "text/csv", fn() => rows(0)) }}
fn none(): Response {{ Response.stream(200, "text/csv", fn() => Stream.write("${{share(4, 0)}}")) }}
fn passed(req: Request): Response / {{Net<Origin>}} {{ Http.forward(Origin, req) }}
"#
    )
}

/// A server that answers each connection with this and closes it.
async fn origin(answer: &'static str) -> u16 {
    let listens = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listens.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listens.accept().await {
            let _ = s.read(&mut [0; 4096]).await;
            let _ = s.write_all(answer.as_bytes()).await;
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_an_answer_says_that_it_is_not_all() {
    let port = origin("HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n4\r\na,b\n\r\n").await;
    let routes = &[("GET /whole", "whole"), ("GET /half", "half"), ("GET /none", "none"), ("GET /passed", "passed")];
    let (srv, _dir) = web::serve_app_granting(&answers(port), routes, &[&format!("Net<http://127.0.0.1:{port}>")], web::local()).await;
    let url = |path: &str| format!("http://{}{path}", srv.addr);
    for http in [reqwest::Client::new(), reqwest::Client::builder().http2_prior_knowledge().build().unwrap()] {
        let all = http.get(url("/whole")).send().await.unwrap().text().await.unwrap();
        assert_eq!(all, "a,b\n1,2\n");
        for path in ["/half", "/none", "/passed"] {
            // The status and what came before are there. Whoever reads on learns that there was more.
            let mut r = http.get(url(path)).send().await.unwrap_or_else(|e| panic!("{path}: {e}"));
            assert_eq!(r.status().as_u16(), 200, "{path}");
            if path != "/none" {
                assert_eq!(r.chunk().await.unwrap().unwrap(), "a,b\n", "{path} {:?}", r.version());
            }
            assert!(r.chunk().await.is_err(), "{path} {:?}", r.version());
        }
        // The server goes on.
        assert_eq!(http.get(url("/whole")).send().await.unwrap().text().await.unwrap(), all);
    }
    // As it is on the wire: no last chunk.
    let mut s = TcpStream::connect(srv.addr).await.unwrap();
    s.write_all(b"GET /half HTTP/1.1\r\nhost: x\r\n\r\n").await.unwrap();
    let mut said = String::new();
    s.read_to_string(&mut said).await.unwrap();
    assert!(said.starts_with("HTTP/1.1 200 ") && said.ends_with("\r\n\r\n4\r\na,b\n\r\n"), "{said}");
    srv.stop().await;
}
