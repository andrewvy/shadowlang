//! Server-sent events are unnamed (Response.events), so a browser's EventSource.onmessage
//! fires; Response.namedEvents names each after its topic.

use crate::web;

use shadow_server::Server;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const APP: &str = r#"
fn feed(room: Text): Response { Response.events(["room." ++ room]) }

fn named(room: Text): Response { Response.namedEvents(["room." ++ room]) }

fn say(room: Text, body: Text): Text / {Events} {
  Events.publish("room." ++ room, body);
  "sent"
}
"#;

const ROUTES: &[(&str, &str)] = &[("GET /feed/:room", "feed"), ("GET /named/:room", "named"), ("POST /say/:room", "say")];

async fn setup() -> (Server, tempfile::TempDir) {
    web::serve_app(APP, ROUTES, web::local()).await
}

/// Open an event stream with a raw HTTP/1.1 request, publish `messages` to the room, and
/// return everything the stream sent (headers and body as they came over the wire).
async fn raw_stream(srv: &Server, path: &str, room: &str, messages: &[&str]) -> String {
    let mut sock = tokio::net::TcpStream::connect(srv.addr).await.unwrap();
    sock.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/event-stream\r\n\r\n").as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    let mut read_until = async |got: &mut Vec<u8>, want: &str| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !String::from_utf8_lossy(got).contains(want) {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0, "the stream ended early: {}", String::from_utf8_lossy(got));
                got.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {want:?} within 5 s in {}", String::from_utf8_lossy(got)));
    };
    read_until(&mut got, ": open\n\n").await;
    let client = reqwest::Client::new();
    for m in messages {
        let r = client.post(format!("http://{}/say/{room}", srv.addr)).body(m.to_string()).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
    }
    let last = format!("id: room.{room}@{}\n", messages.len());
    read_until(&mut got, &last).await;
    read_until(&mut got, &format!("{}\n\n", messages.last().unwrap().lines().last().unwrap())).await;
    String::from_utf8(got).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_are_unnamed_unless_asked() {
    let (srv, _dir) = setup().await;

    // Response.events: only id and data lines, so EventSource.onmessage fires.
    let raw = raw_stream(&srv, "/feed/lobby", "lobby", &["hello", "two\nlines"]).await;
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    assert!(head.to_ascii_lowercase().contains("content-type: text/event-stream; charset=utf-8"), "{head}");
    assert!(body.contains("id: room.lobby@1\ndata: hello\n\n"), "{body:?}");
    assert!(body.contains("id: room.lobby@2\ndata: two\ndata: lines\n\n"), "{body:?}");
    assert!(!body.contains("event:"), "unnamed events carry no event: line: {body:?}");

    // Response.namedEvents: each event named after its topic, as before.
    let raw = raw_stream(&srv, "/named/den", "den", &["hi"]).await;
    let body = raw.split_once("\r\n\r\n").unwrap().1;
    assert!(body.contains("id: room.den@1\nevent: room.den\ndata: hi\n\n"), "{body:?}");
    srv.stop().await;
}
