//! What an answer goes out with, whoever wrote its headers: a page has the policy of a page, and anything else one that loads
//! nothing from other sites. What a browser would run, and that isn't a page made with markup, is a download.

use crate::web;

use reqwest::header::HeaderMap;
use shadow_runtime::html::csp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const APP: &str = r##"
origin other.Site = "http://127.0.0.1:OTHER"

fn app.page(): Html { <p>hello</p> }
fn app.data(): List<Int> { [1, 2] }
fn app.nothing(): Unit { () }
fn app.unchanged(): Response { Response.text(304, "") }
fn app.note(): Response { Response.withHeader(Response.text(200, "a note"), "link", "</a.png>; rel=preload; as=image") }
fn app.list(): Response { Response.stream(200, "application/vnd.apple.mpegurl", fn() => Stream.write("#EXTM3U\n")) }
fn app.ticks(): Response { Response.events(["tick"]) }
fn app.feed(): Response { Response.withHeader(Response.text(200, "<rss/>"), "content-type", "application/rss+xml") }
fn app.drawing(): Response { Response.withHeader(Response.bytes(200, "image/svg+xml", Bytes.fromText("<svg/>")), "content-disposition", "inline; filename=\"a.svg\"") }
fn app.film(): Response { Response.stream(200, "multipart/x-mixed-replace; boundary=b", fn() => Stream.write("--b--")) }
fn app.upload(req: Request): Response / {Db} {
  match List.get(Request.files(req), 0) {
    Some(f) => Response.withHeader(Response.file(Files.save(f), f.contentType), "content-disposition", "inline"),
    None => Response.badRequest("no file"),
  }
}
// What another server answered: read, and given on by the app as its own answer, or passed on as it is.
fn app.read(): Response / {Http<other.Site>} { match Http.read(other.Site, Request.get("/")) { Ok(r) => r, Err(_) => Response.notFound("nothing") } }
fn app.says(): List<Text> / {Http<other.Site>} { match Http.read(other.Site, Request.get("/")) { Ok(r) => List.concat(Response.headerValues(r, "Content-Security-Policy"), Response.headerValues(r, "speculation-rules")), Err(_) => [] } }
fn app.forward(req: Request): Response / {Net<other.Site>} { Http.forward(other.Site, req) }

fn app.router(): Router {
  let plain = Router.routes([Route.get("/page", app.page), Route.get("/data", app.data), Route.get("/nothing", app.nothing), Route.get("/unchanged", app.unchanged), Route.get("/note", app.note),
    Route.get("/list", app.list), Route.get("/ticks", app.ticks), Route.get("/feed", app.feed), Route.get("/drawing", app.drawing), Route.get("/film", app.film), Route.post("/upload", app.upload), Route.get("/read", app.read), Route.get("/says", app.says), Route.get("/forward", app.forward)]);
  let secured = Router.layer(Router.routes([Route.get("/secured", app.data)]), Layer.securityHeaders(SecurityHeaders { hsts: 0, frameAncestors: ["self"], referrerPolicy: "no-referrer" }));
  let shared = Router.cors(Router.routes([Route.get("/shared", app.read)]), Cors { origins: ["https://app.example"], methods: ["GET"], headers: [], credentials: false, maxAge: 0 });
  Router.all([plain, secured, shared])
}
"##;

const PLAIN: &str = "default-src 'self'; style-src 'unsafe-inline'";
const SEALED: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'";

/// Another server, which answers everything with a page and with headers that no app may set. One is the policy of our pages.
async fn other() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let _ = s.read(&mut [0; 8192]).await;
            let body = "<script>1</script>";
            let answer = [
                "HTTP/1.1 200 OK",
                "content-type: text/html",
                "x-content-type-options: off",
                &format!("content-security-policy: {}", csp()),
                "content-security-policy: frame-ancestors *",
                "reporting-endpoints: default=\"https://other.example/reports\"",
                "speculation-rules: \"https://other.example/rules\"",
                "link: <https://other.example>; rel=preconnect",
                "link: </next>; rel=next",
                "access-control-allow-origin: *",
                "x-kept: 1",
                "connection: close",
                &format!("content-length: {}", body.len()),
                "",
                body,
            ];
            let _ = s.write_all(answer.join("\r\n").as_bytes()).await;
        }
    });
    port
}

fn all(h: &HeaderMap, name: &str) -> Vec<String> {
    h.get_all(name).iter().map(|v| v.to_str().unwrap().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_answer_has_a_policy() {
    let port = other().await;
    let site = format!("http://127.0.0.1:{port}");
    let app = APP.replace("OTHER", &port.to_string());
    let grants = ["Db", &format!("Http<{site}>"), &format!("Net<{site}>")].map(String::from);
    let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
    let (srv, _dir) = web::serve_app_granting(&app, &[("ROUTER", "app.router")], &grants, web::local()).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let get = async |path: &str| c.get(format!("{base}{path}")).header("origin", "https://app.example").send().await.unwrap();

    let page = get("/page").await;
    assert_eq!(all(page.headers(), "content-security-policy"), [csp()]);
    for path in ["/data", "/note", "/list", "/ticks"] {
        let r = get(path).await;
        assert_eq!(
            (all(r.headers(), "content-security-policy"), all(r.headers(), "x-content-type-options")),
            (vec![PLAIN.into()], vec!["nosniff".into()]),
            "{path}"
        );
        assert_eq!((r.status().as_u16(), r.headers().get("content-disposition")), (200, None), "{path}");
    }
    assert_eq!(all(get("/note").await.headers(), "link"), ["</a.png>; rel=preload; as=image"]);
    // What code says may frame an answer stands beside it.
    assert_eq!(all(get("/secured").await.headers(), "content-security-policy"), ["frame-ancestors 'self'", PLAIN]);
    // A browser would put the headers of a 304 in place of those that came with the page it has.
    for (path, status) in [("/nothing", 204), ("/unchanged", 304)] {
        let r = get(path).await;
        assert_eq!((r.status().as_u16(), all(r.headers(), "content-security-policy")), (status, vec![]), "{path}");
    }

    // What a browser would run is a download, and may keep the name that code gave it.
    for (path, disposition) in [("/feed", "attachment"), ("/drawing", "attachment; filename=\"a.svg\""), ("/film", "attachment")] {
        let r = get(path).await;
        assert_eq!(
            (all(r.headers(), "content-disposition"), all(r.headers(), "content-security-policy")),
            (vec![disposition.into()], vec![SEALED.into()]),
            "{path}"
        );
    }
    for (kind, inline) in [("text/html", false), ("text/xsl", false), ("image/png", true)] {
        let form = format!(
            "--edge\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a\"\r\nContent-Type: {kind}\r\n\r\n<script>1</script>\r\n--edge--\r\n"
        );
        let r = c.post(format!("{base}/upload")).header("content-type", "multipart/form-data; boundary=edge").body(form).send().await.unwrap();
        let want = if inline { ("inline", PLAIN) } else { ("attachment", SEALED) };
        assert_eq!(
            (all(r.headers(), "content-disposition"), all(r.headers(), "content-security-policy")),
            (vec![want.0.into()], vec![want.1.into()]),
            "{kind}"
        );
    }
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_from_elsewhere_says_no_more_than_code_may() {
    let port = other().await;
    let site = format!("http://127.0.0.1:{port}");
    let app = APP.replace("OTHER", &port.to_string());
    let (srv, _dir) =
        web::serve_app_granting(&app, &[("ROUTER", "app.router")], &["Db", &format!("Http<{site}>"), &format!("Net<{site}>")], web::local()).await;
    let c = reqwest::Client::new();
    let get = async |path: &str| c.get(format!("http://{}{path}", srv.addr)).header("origin", "https://app.example").send().await.unwrap();

    for (path, origins) in [("/read", vec![]), ("/shared", vec!["https://app.example"])] {
        let r = get(path).await;
        let h = r.headers();
        assert_eq!((all(h, "content-type"), all(h, "content-disposition")), (vec!["text/html".to_string()], vec!["attachment".to_string()]), "{path}");
        assert_eq!((all(h, "content-security-policy"), all(h, "x-content-type-options")), (vec![SEALED.to_string()], vec!["nosniff".to_string()]), "{path}");
        assert_eq!((all(h, "link"), all(h, "x-kept")), (vec!["</next>; rel=next".to_string()], vec!["1".to_string()]), "{path}");
        assert_eq!(all(h, "access-control-allow-origin"), origins, "{path}");
        for gone in ["reporting-endpoints", "speculation-rules"] {
            assert_eq!(h.get(gone), None, "{path}: {gone}");
        }
        assert_eq!(r.text().await.unwrap(), "<script>1</script>");
    }
    // Code can read what it doesn't say.
    let read: Vec<String> = serde_json::from_str(&get("/says").await.text().await.unwrap()).unwrap();
    assert_eq!(read, [csp(), "frame-ancestors *", "\"https://other.example/rules\""]);
    // What the app passes on is the other server's page.
    let h = get("/forward").await.headers().clone();
    assert_eq!((h.get("content-disposition"), h["content-type"].to_str().unwrap(), all(&h, "link").len()), (None, "text/html", 2));
    assert_eq!(all(&h, "content-security-policy"), [csp(), "frame-ancestors *"]);
    srv.stop().await;
}
