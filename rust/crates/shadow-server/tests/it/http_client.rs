//! `Http.read` and `Http.send` from a served route to a real origin: what goes onto the wire
//! (query, headers, a JSON body, credentials), bytes and big answers, and the failures that come
//! back as values (`TimedOut`, `TooLarge`, `Unreachable`, `Blocked`) instead of failing the request.

use crate::web;

use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// An origin that answers `/echo` with the request it got, `/sleep` after two seconds, `/big`
/// with more than a mebibyte and `/png` with bytes that are not text.
async fn echo_origin() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = vec![];
                let mut chunk = vec![0u8; 8192];
                // Read the head, then as much body as content-length says.
                loop {
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len: usize = text[..end]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (ctype, body): (&str, Vec<u8>) = if path.starts_with("/sleep") {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    ("text/plain", b"slept".to_vec())
                } else if path.starts_with("/big") {
                    ("text/plain", vec![b'x'; 1024 * 1024 + 10])
                } else if path.starts_with("/png") {
                    ("image/png", vec![0x89, b'P', b'N', b'G', 0xff, 0xfe, 0, 1])
                } else {
                    ("text/plain", req.to_lowercase().into_bytes())
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nset-cookie: a=1\r\nset-cookie: b=2\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(&[head.as_bytes(), &body].concat()).await;
            });
        }
    });
    port
}

fn app(port: u16, closed: u16) -> String {
    format!(
        r#"
origin up.Site = "http://127.0.0.1:{port}"
origin up.Closed = "http://127.0.0.1:{closed}"
type up.Note = {{ text: Text }}

fn up.shown(r: Result<Response, HttpFailure>): Text {{
  match r {{
    Ok(res) => Int.toText(Response.status(res)) ++ " " ++ Response.body(res),
    Err(TimedOut) => "timed out",
    Err(TooLarge(n)) => "too large " ++ Int.toText(n),
    Err(Unreachable(_)) => "unreachable",
    Err(Blocked(_)) => "blocked",
    Err(_) => "failed",
  }}
}}
fn up.read(req: Request): Text / {{Http<up.Site>}} {{
  up.shown(Http.read(up.Site, Request.get("/echo") |> Request.withQuery("q", "a b") |> Request.withHeader("x-a", "1")))
}}
fn up.query(req: Request): Text / {{Http<up.Site>}} {{
  let asked = Request.get("/echo?id=1&id=2&wsdl&at=10:30&x=%E9&to=b%20c");
  up.shown(Http.read(up.Site, asked)) ++ up.shown(Http.read(up.Site, Request.withQuery(asked, "id", "a b")))
}}
fn up.send(req: Request): Text / {{Net<up.Site>}} {{
  up.shown(Http.send(up.Site, Request.post("/echo") |> Request.withJson(up.Note {{ text: "hi" }})))
}}
fn up.auth(req: Request): Text / {{Http<up.Site>, Secrets}} {{
  let basic = Http.read(up.Site, Request.get("/echo") |> Request.withAuth(Auth.basic("u", Secret.wrap("pw"))));
  let header = Http.read(up.Site, Request.get("/echo") |> Request.withAuth(Auth.header("X-Api-Key", Secret.wrap("k1"))));
  let query = Http.read(up.Site, Request.get("/echo") |> Request.withAuth(Auth.query("key", Secret.wrap("k2"))));
  up.shown(basic) ++ up.shown(header) ++ up.shown(query)
}}
fn up.slow(req: Request): Text / {{Http<up.Site>}} {{ up.shown(Http.read(up.Site, Request.get("/sleep") |> Request.withTimeout(200))) }}
fn up.big(req: Request): Text / {{Http<up.Site>}} {{ up.shown(Http.read(up.Site, Request.get("/big") |> Request.withTimeout(600000))) }}
fn up.png(req: Request): Text / {{Http<up.Site>}} {{
  match Http.read(up.Site, Request.get("/png")) {{
    Ok(r) => {{
      let note: Result<up.Note, HttpError> = Response.decode(r);
      let read = match note {{ Ok(n) => n.text, Err(e) => e.message }};
      Text.join([Int.toText(Bytes.size(Response.bodyBytes(r))), Text.join(Response.headerValues(r, "set-cookie"), ","), read], " ")
    }},
    Err(_) => "failed",
  }}
}}
fn up.closed(req: Request): Text / {{Http<up.Closed>}} {{ up.shown(Http.read(up.Closed, Request.get("/"))) }}
fn up.hook(req: Request): Text / {{Http<public>}} {{
  match Origin.parse("http://localhost/echo") {{
    Ok(o) => up.shown(Http.read(o, Request.get("/echo"))),
    Err(m) => m,
  }}
}}
fn up.given(req: Request): Text / {{Http<public>}} {{
  match Origin.parse(Option.withDefault(Request.query(req, "to"), "")) {{
    Ok(o) => up.shown(Http.read(o, Request.get("/echo"))),
    Err(m) => m,
  }}
}}
fn up.metadata(req: Request): Text / {{Http<public>}} {{
  match Origin.parse("http://169.254.169.254") {{
    Ok(o) => up.shown(Http.read(o, Request.get("/latest/meta-data/"))),
    Err(m) => m,
  }}
}}
fn up.bytes(req: Request): Response {{ Response.bytes(200, "application/octet-stream", Request.bodyBytes(req)) }}
"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_and_send_reach_an_origin_and_failures_come_back_as_values() {
    let port = echo_origin().await;
    let (closed, _held) = web::refusing_port();
    let routes = [
        ("GET /read", "up.read"),
        ("GET /query", "up.query"),
        ("GET /send", "up.send"),
        ("GET /auth", "up.auth"),
        ("GET /slow", "up.slow"),
        ("GET /big", "up.big"),
        ("GET /png", "up.png"),
        ("GET /closed", "up.closed"),
        ("GET /hook", "up.hook"),
        ("GET /given", "up.given"),
        ("GET /metadata", "up.metadata"),
        ("POST /bytes", "up.bytes"),
    ];
    let site = format!("http://127.0.0.1:{port}");
    let grants = [format!("Http<{site}>"), format!("Net<{site}>"), format!("Http<http://127.0.0.1:{closed}>"), "Http<public>".into(), "Secrets".into()];
    let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
    let (srv, _dir) = web::serve_app_granting(&app(port, closed), &routes, &grants, web::local()).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let get = |p: &str| {
        let (c, url) = (c.clone(), format!("{base}{p}"));
        async move {
            let r = c.get(url).send().await.unwrap();
            assert_eq!(r.status().as_u16(), 200);
            r.text().await.unwrap()
        }
    };

    let read = get("/read").await;
    assert!(read.starts_with("200 get /echo?q=a%20b http/1.1"), "{read}");
    assert!(read.contains("\r\nx-a: 1\r\n"), "{read}");

    // A query goes as the program wrote it, with all that it has under one name.
    let query = get("/query").await;
    assert!(query.contains("get /echo?id=1&id=2&wsdl&at=10:30&x=%e9&to=b%20c http/1.1"), "{query}");
    assert!(query.contains("get /echo?id=a%20b&wsdl&at=10:30&x=%e9&to=b%20c http/1.1"), "{query}");

    let send = get("/send").await;
    assert!(send.starts_with("200 post /echo http/1.1"), "{send}");
    assert!(send.contains("content-type: application/json") && send.ends_with("{\"text\":\"hi\"}"), "{send}");

    // Credentials: Basic, a header of their own, a query parameter.
    let auth = get("/auth").await;
    assert!(auth.contains("authorization: basic dtpwdw=="), "{auth}");
    assert!(auth.contains("x-api-key: k1"), "{auth}");
    assert!(auth.contains("get /echo?key=k2 "), "{auth}");

    assert_eq!(get("/slow").await, "timed out");
    assert_eq!(get("/big").await, "too large 1048576");
    // Bytes that aren't text arrive whole; a header sent twice gives both values.
    assert_eq!(get("/png").await, "8 a=1,b=2 the answer is not UTF-8 text");
    assert_eq!(get("/closed").await, "unreachable");
    // Through Http<public>, no private address is reached, whatever the program was given: not even one that a grant
    // names, for other code.
    assert_eq!(get("/hook").await, "blocked");
    assert_eq!(get(&format!("/given?to={site}")).await, "blocked");
    assert_eq!(get("/metadata").await, "blocked");

    // A body's bytes as they came, and bytes as an answer.
    let r = c.post(format!("{base}/bytes")).body(vec![0u8, 0xff, 7]).send().await.unwrap();
    assert_eq!(r.headers()["content-type"], "application/octet-stream");
    assert_eq!(r.bytes().await.unwrap().to_vec(), vec![0u8, 0xff, 7]);
}

/// An origin that answers in parts, with pauses between them (chunked): `/drip` sends `a`, `b`
/// and `c`; `/events` two server-sent events; `/forever` a part every 50 ms and never ends.
async fn drip_origin() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let ctype = if path == "/events" { "text/event-stream" } else { "text/plain" };
                let head = format!("HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n");
                if s.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                let parts: Vec<String> = match path.as_str() {
                    "/drip" => vec!["a".into(), "b".into(), "c".into()],
                    // An event split across parts, as a real stream may split it.
                    "/events" => vec!["data: one\n\nevent: x\nda".into(), "ta: two\n\n".into()],
                    _ => (0..10_000).map(|i| format!("{i};")).collect(),
                };
                for p in parts {
                    let chunk = format!("{:x}\r\n{p}\r\n", p.len());
                    if s.write_all(chunk.as_bytes()).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let _ = s.write_all(b"0\r\n\r\n").await;
            });
        }
    });
    port
}

fn stream_app(port: u16) -> String {
    format!(
        r#"
origin st.Site = "http://127.0.0.1:{port}"

fn st.shown(r: Result<Text, HttpFailure>): Text {{
  match r {{ Ok(t) => t, Err(_) => "failed" }}
}}
fn st.parts(req: Request): Text / {{Http<st.Site>}} {{
  st.shown(Http.readStream(st.Site, Request.get("/drip"),
    fn(res: Response) => Continue(Int.toText(Response.status(res)) ++ ":"),
    fn(t: Text, part: Bytes) => Continue(t ++ Option.withDefault(Bytes.toText(part), "?"))))
}}
fn st.stopEarly(req: Request): Text / {{Http<st.Site>}} {{
  st.shown(Http.readStream(st.Site, Request.get("/forever"), fn(res: Response) => Continue(""), fn(t: Text, part: Bytes) => Stop(Option.withDefault(Bytes.toText(part), "?"))))
}}
fn st.events(req: Request): Text / {{Net<st.Site>}} {{
  let r = Http.sendStream(st.Site, Request.post("/events") |> Request.withBody("go"),
    fn(res: Response) => Continue(st.Acc {{ decoder: EventDecoder.new(), seen: "" }}),
    fn(a: st.Acc, part: Bytes) => {{
      let d = EventDecoder.feed(a.decoder, part);
      Continue(st.Acc {{ decoder: d.decoder, seen: a.seen ++ Text.join(List.map(d.events, fn(e: ServerEvent) => e.event ++ "=" ++ e.data), ",") ++ ";" }})
    }});
  match r {{ Ok(a) => a.seen, Err(_) => "failed" }}
}}
type st.Acc = {{ decoder: EventDecoder, seen: Text }}
fn st.ticks(req: Request): Response / {{Http<st.Site>}} {{
  Response.stream(200, "text/plain", fn() => {{
    Stream.write("first\n");
    let _ = Http.readStream(st.Site, Request.get("/drip"), fn(res: Response) => Continue(0), fn(n: Int, p: Bytes) => Continue(n + 1));
    Stream.write("second\n")
  }})
}}
fn st.proxy(req: Request): Response / {{Net<st.Site>}} {{
  Response.stream(200, "text/event-stream", fn() => {{
    let _ = Http.sendStream(st.Site, Request.post("/events"), fn(res: Response) => Continue(EventDecoder.new()), fn(d: EventDecoder, part: Bytes) => {{
      let got = EventDecoder.feed(d, part);
      let _ = List.map(got.events, fn(e: ServerEvent) => Stream.event(e.event, Text.upper(e.data)));
      Continue(got.decoder)
    }});
    ()
  }})
}}
fn st.forever(req: Request): Response / {{Http<st.Site>}} {{
  Response.stream(200, "text/plain", fn() => {{
    let _ = Http.readStream(st.Site, Request.get("/forever"), fn(res: Response) => Continue(0), fn(n: Int, p: Bytes) => {{ Stream.writeBytes(p); Continue(n + 1) }});
    ()
  }})
}}
"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_stream_both_ways() {
    let port = drip_origin().await;
    let routes = [
        ("GET /parts", "st.parts"),
        ("GET /stop", "st.stopEarly"),
        ("GET /events", "st.events"),
        ("GET /ticks", "st.ticks"),
        ("GET /proxy", "st.proxy"),
        ("GET /forever", "st.forever"),
    ];
    let site = format!("http://127.0.0.1:{port}");
    let grants = [format!("Http<{site}>"), format!("Net<{site}>")];
    let grants: Vec<&str> = grants.iter().map(String::as_str).collect();
    let (srv, _dir) = web::serve_app_granting(&stream_app(port), &routes, &grants, web::local()).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let get = |p: &str| {
        let (c, url) = (c.clone(), format!("{base}{p}"));
        async move { c.get(url).send().await.unwrap().text().await.unwrap() }
    };

    // Reading: every part, in order; stopping early closes an answer that never ends.
    assert_eq!(get("/parts").await, "200:abc");
    let t0 = std::time::Instant::now();
    assert_eq!(get("/stop").await, "0;");
    assert!(t0.elapsed() < Duration::from_secs(5));
    // Server-sent events split across parts come out whole.
    assert_eq!(get("/events").await, "=one;x=two;");

    // Writing: the first part arrives before the body has finished.
    let t0 = std::time::Instant::now();
    let mut r = c.get(format!("{base}/ticks")).send().await.unwrap();
    assert_eq!(r.headers()["content-type"], "text/plain");
    assert_eq!(r.chunk().await.unwrap().unwrap(), "first\n");
    let first = t0.elapsed();
    let mut rest = Vec::new();
    while let Some(c) = r.chunk().await.unwrap() {
        rest.extend_from_slice(&c);
    }
    assert_eq!(rest, b"second\n");
    assert!(t0.elapsed() > first + Duration::from_millis(100), "the body waited on the origin after its first part");

    // Passing a stream on, event by event.
    let r = c.get(format!("{base}/proxy")).send().await.unwrap();
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    assert_eq!(r.text().await.unwrap(), "data: ONE\n\nevent: x\ndata: TWO\n\n");

    // A client that goes away stops the body: the server goes on answering.
    let mut r = c.get(format!("{base}/forever")).send().await.unwrap();
    assert!(r.chunk().await.unwrap().is_some());
    drop(r);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(get("/parts").await, "200:abc");
}
