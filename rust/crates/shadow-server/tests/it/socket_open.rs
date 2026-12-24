//! Response.socketWith / binarySocketWith: onOpen runs once right after the upgrade, on the
//! version that accepted the socket, and what it returns is sent before any reply or topic event.

use futures::{SinkExt, StreamExt};
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const APP: &str = r#"
fn hello(name: Text): Response {
  Response.socketWith([], fn() => ["hello " ++ name], fn(m: Text) => ["echo " ++ m])
}

fn many(name: Text): Response {
  Response.socketWith([], fn() => ["one", "two", "three"], fn(m: Text) => [m])
}

fn quiet(name: Text): Response {
  Response.socketWith([], fn() => [], fn(m: Text) => ["echo " ++ m])
}

// More than a list holds.
fn broken(name: Text): Response {
  Response.socketWith([], fn() => List.map(List.range(0, 1000000000), Int.toText), fn(m: Text) => [m])
}

fn room(name: Text): Response / {Events} {
  Response.socketWith(["room." ++ name], fn() => {
    Events.publish("room." ++ name, "joined");
    ["welcome to " ++ name]
  }, fn(m: Text) => {
    Events.publish("room." ++ name, m);
    []
  })
}

fn pipe(name: Text): Response {
  Response.binarySocketWith([], fn() => [TextMessage("hi " ++ name), BinaryMessage(Bytes.fromText("raw"))], fn(m: SocketMessage) => [m])
}

fn plain(name: Text): Response {
  Response.socket([], fn(m: Text) => ["echo " ++ m])
}
"#;

fn routes(extra: &[(&str, &str)]) -> IndexMap<String, String> {
    [
        ("GET /hello/:name", "hello"),
        ("GET /many/:name", "many"),
        ("GET /quiet/:name", "quiet"),
        ("GET /broken/:name", "broken"),
        ("GET /room/:name", "room"),
        ("GET /pipe/:name", "pipe"),
        ("GET /plain/:name", "plain"),
    ]
    .iter()
    .chain(extra)
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

async fn edit(envs: &mut Environments, source: &str) -> String {
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    envs.cb.ns_hash_of("main").await.unwrap()
}

type Logs = Arc<Mutex<Vec<String>>>;

async fn setup() -> (Server, Logs, Environments, tempfile::TempDir) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let h = edit(&mut envs, APP).await;
    envs.create("prod", Some(routes(&[])), Some(vec!["Events".into()]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let logs: Logs = Arc::new(Mutex::new(vec![]));
    let l2 = logs.clone();
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, ..Default::default() };
    let srv = serve(Codebase::new(store), server_envs, "prod", opts, Log::new(move |line| l2.lock().unwrap().push(line.said()))).await.unwrap();
    (srv, logs, envs, dir)
}

type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn open(srv: &Server, path: &str) -> Client {
    tokio_tungstenite::connect_async(format!("ws://{}{path}", srv.addr)).await.unwrap().0
}

/// The next data or close frame, within 5 s.
async fn next(ws: &mut Client) -> Message {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                Some(Ok(m @ (Message::Text(_) | Message::Binary(_) | Message::Close(_)))) => return m,
                Some(Ok(_)) => continue,
                other => panic!("socket ended: {other:?}"),
            }
        }
    })
    .await
    .expect("a message within 5 s")
}

async fn text(ws: &mut Client) -> String {
    match next(ws).await {
        Message::Text(t) => t.to_string(),
        other => panic!("expected text, got {other:?}"),
    }
}

/// Nothing arrives for a moment.
async fn silent(ws: &mut Client) {
    let r = tokio::time::timeout(Duration::from_millis(300), ws.next()).await;
    assert!(r.is_err(), "expected nothing, got {r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_open_sends_first() {
    let (srv, logs, _envs, _dir) = setup().await;

    // A message sent on open arrives before the reply to the client's first message.
    let mut ws = open(&srv, "/hello/ada").await;
    ws.send(Message::Text("x".into())).await.unwrap();
    assert_eq!(text(&mut ws).await, "hello ada");
    assert_eq!(text(&mut ws).await, "echo x");

    // A list of messages, in order.
    let mut ws = open(&srv, "/many/a").await;
    for want in ["one", "two", "three"] {
        assert_eq!(text(&mut ws).await, want);
    }

    // An empty list sends nothing; the socket still answers.
    let mut ws = open(&srv, "/quiet/a").await;
    silent(&mut ws).await;
    ws.send(Message::Text("y".into())).await.unwrap();
    assert_eq!(text(&mut ws).await, "echo y");

    // Without onOpen nothing changes.
    let mut ws = open(&srv, "/plain/a").await;
    silent(&mut ws).await;
    ws.send(Message::Text("z".into())).await.unwrap();
    assert_eq!(text(&mut ws).await, "echo z");

    // Binary sockets: text and binary messages both.
    let mut ws = open(&srv, "/pipe/bo").await;
    assert_eq!(text(&mut ws).await, "hi bo");
    match next(&mut ws).await {
        Message::Binary(b) => assert_eq!(&b[..], b"raw"),
        other => panic!("expected binary, got {other:?}"),
    }

    // Granted effects work in onOpen, and its result goes out before the topic event it published.
    let mut ws = open(&srv, "/room/lobby").await;
    assert_eq!(text(&mut ws).await, "welcome to lobby");
    assert_eq!(text(&mut ws).await, "joined");
    ws.send(Message::Text("hi all".into())).await.unwrap();
    assert_eq!(text(&mut ws).await, "hi all");

    // A failing onOpen closes the socket with 1011 and an error id that the log has too.
    let mut ws = open(&srv, "/broken/a").await;
    let Message::Close(Some(f)) = next(&mut ws).await else { panic!("expected a close frame") };
    assert_eq!(f.code, CloseCode::Error);
    let id = regex::Regex::new(r"error ([0-9a-z]+)").unwrap().captures(&f.reason).unwrap_or_else(|| panic!("no error id in {:?}", f.reason))[1].to_string();
    let l = logs.lock().unwrap().clone();
    assert!(l.iter().any(|x| x.contains("/broken/:name socket open failed") && x.contains(&format!("error {id}"))), "{l:?}");
    srv.stop().await;
}

/// Whoever sends it learns why the socket is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_that_is_too_large_closes_the_socket_with_the_reason() {
    let (srv, _logs, _envs, _dir) = setup().await;
    let most = 16 * 1024 * 1024;
    let mut ws = open(&srv, "/pipe/bo").await;
    ws.send(Message::Binary(vec![0; most])).await.unwrap();
    while !matches!(next(&mut ws).await, Message::Binary(b) if b.len() == most) {}
    for (path, large) in [("/plain/a", Message::Text("a".repeat(most + 1))), ("/pipe/bo", Message::Binary(vec![0; most + 1]))] {
        let mut ws = open(&srv, path).await;
        // The server may hang up before it has all of it.
        let _ = ws.send(large).await;
        let closed = loop {
            if let Message::Close(why) = next(&mut ws).await {
                break why.unwrap();
            }
        };
        assert_eq!((closed.code, &*closed.reason), (CloseCode::Size, "a message may have up to 16 MiB"));
    }
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_open_effects_count_like_on_message() {
    let (srv, _logs, mut envs, _dir) = setup().await;
    srv.stop().await;
    // Clock is not granted to prod: promote refuses it in onOpen as it does in onMessage.
    let src = format!(
        "{APP}\n{}",
        r#"
fn clockOpen(name: Text): Response / {Clock} {
  Response.socketWith([], fn() => [Int.toText(Clock.now())], fn(m: Text) => [m])
}

fn clockMessage(name: Text): Response / {Clock} {
  Response.socketWith([], fn() => [], fn(m: Text) => [Int.toText(Clock.now())])
}
"#
    );
    let h = edit(&mut envs, &src).await;
    for (route, f) in [("GET /open/:name", "clockOpen"), ("GET /message/:name", "clockMessage")] {
        envs.configure("prod", Some(routes(&[(route, f)])), None, None, "human:morgan", None).await.unwrap();
        let (evidence, ..) = envs.evaluate("prod", &h, &PromoteOptions::default()).await.unwrap();
        let want = format!("{route} needs Clock, which prod does not grant");
        assert!(evidence.blocked.contains(&want), "{route}: {:?}", evidence.blocked);
        assert!(envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.is_err(), "{route} promoted");
    }
}
