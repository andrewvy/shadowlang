//! Clients that take what they are sent slowly, or not at all. What waits for one of them has a bound, one that listens
//! again has missed nothing, and one that never does is let go.

use crate::web;

use futures::{SinkExt, StreamExt};
use shadow_server::{ServeOptions, Server};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

const APP: &str = r#"
fn numbered(n: Int): Text { Int.toText(n) ++ Text.join(List.map(List.range(0, 1000), fn(i: Int) => "xxxxxxxxxxxxxxxxxxxx"), "") }

fn echo(): Response { Response.socket([], fn(m: Text) => [m]) }

fn many(): Response { Response.socketWith([], fn() => List.map(List.range(1, 1001), numbered), fn(m: Text) => []) }

fn news(): Response { Response.socket(["news"], fn(m: Text) => []) }

fn feed(): Response { Response.events(["news"]) }

fn publish(body: Text): Int / {Events} {
  List.length(List.map(List.range(1, 1001), fn(n: Int) => Events.publish("news", numbered(n))))
}
"#;

const ROUTES: &[(&str, &str)] = &[("GET /echo", "echo"), ("GET /many", "many"), ("GET /news", "news"), ("GET /feed", "feed"), ("POST /publish", "publish")];

async fn setup(more: ServeOptions) -> (Server, tempfile::TempDir) {
    web::serve_app(APP, ROUTES, more).await
}

/// A connection that holds little of what the client hasn't read yet.
async fn connect(srv: &Server) -> TcpStream {
    let s = TcpSocket::new_v4().unwrap();
    s.set_recv_buffer_size(64 * 1024).unwrap();
    s.set_send_buffer_size(64 * 1024).unwrap();
    s.connect(srv.addr).await.unwrap()
}

async fn open(srv: &Server, path: &str) -> Option<WebSocketStream<TcpStream>> {
    let ws = tokio_tungstenite::client_async(format!("ws://{}{path}", srv.addr), connect(srv).await).await;
    ws.ok().map(|(ws, _)| ws)
}

fn numbered(n: usize) -> String {
    format!("{n}{}", "x".repeat(20_000))
}

async fn next(ws: &mut (impl StreamExt<Item = tokio_tungstenite::tungstenite::Result<Message>> + Unpin)) -> String {
    loop {
        match timeout(Duration::from_secs(5), ws.next()).await.expect("a message within 5 s") {
            Some(Ok(Message::Text(t))) => return t,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            other => panic!("not a text: {other:?}"),
        }
    }
}

/// Says one thing after the other and hears nothing, until the server takes no more.
async fn talk(say: &mut (impl SinkExt<Message> + Unpin)) -> usize {
    let mut said = 0;
    while timeout(Duration::from_millis(700), say.send(Message::Text(numbered(said)))).await.is_ok_and(|sent| sent.is_ok()) {
        said += 1;
        assert!(said < 3000, "it took 60 MB from a client that hears nothing");
    }
    said
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_never_listens_gets_no_more_answers() {
    let (srv, _dir) = setup(web::local()).await;
    let (mut say, mut hear) = open(&srv, "/echo").await.unwrap().split();
    let said = talk(&mut say).await;
    let hears = async {
        for n in 0..=said {
            assert!(next(&mut hear).await == numbered(n), "{n}");
        }
    };
    let (_, rest) = tokio::join!(hears, say.flush());
    rest.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_never_listens_is_let_go() {
    let (srv, _dir) = setup(ServeOptions { max_streams: 1, socket_beat: Duration::from_millis(100), ..web::local() }).await;
    let (mut say, _hear) = open(&srv, "/echo").await.unwrap().split();
    talk(&mut say).await;
    for _ in 0..50 {
        if open(&srv, "/echo").await.is_some() {
            return;
        }
        sleep(Duration::from_millis(50)).await;
    }
    panic!("the place is still taken");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_listens_slowly_is_not_let_go() {
    let (srv, _dir) = setup(ServeOptions { socket_beat: Duration::from_millis(200), ..web::local() }).await;
    let mut ws = open(&srv, "/many").await.unwrap();
    for n in 1..=1000 {
        // The system holds some megabytes that count as taken. The question whether it is there waits behind them.
        if n < 700 {
            sleep(Duration::from_millis(2)).await;
        }
        assert!(next(&mut ws).await == numbered(n), "{n}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_topic_goes_on_where_a_slow_client_is() {
    let (srv, _dir) = setup(web::local()).await;
    let mut ws = open(&srv, "/news").await.unwrap();
    let mut feed = BufReader::new(connect(&srv).await);
    feed.write_all(b"GET /feed HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await.unwrap();
    let mut lines = feed.lines();
    while lines.next_line().await.unwrap().unwrap() != ": open" {}
    sleep(Duration::from_millis(200)).await;
    let r = reqwest::Client::new().post(format!("http://{}/publish", srv.addr)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let socket = async {
        for n in 1..=1000 {
            assert!(next(&mut ws).await == numbered(n), "{n}");
        }
    };
    let feed = async {
        for n in 1..=1000 {
            for want in [format!("id: news@{n}"), format!("data: {}", numbered(n))] {
                let line = async {
                    loop {
                        let line = lines.next_line().await.unwrap().unwrap();
                        // Between them are empty lines, and those with the size of a part.
                        if line.contains(": ") && !line.starts_with(':') {
                            return line;
                        }
                    }
                };
                assert!(timeout(Duration::from_secs(5), line).await.unwrap() == want, "{n}");
            }
        }
    };
    tokio::join!(socket, feed);
}
