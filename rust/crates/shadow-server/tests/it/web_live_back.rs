//! Live views whose connection was lost: the view goes on for a while, and its browser comes back to it.

use crate::web::{local, serve_app_granting, serve_app_heard, serve_app_in};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::hash::short_hash;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, Server};
use shadow_store::{MemoryStore, ObjectStore};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Error, Message};

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const APP: &str = r#"
type User = { name: Text, plan: Text }
table users: Table<Text, User>

type Msg = Add | Typed(Text) | Heard(Text) | Beat | Loaded(Text)
type Model = { name: Text, n: Int, typed: Text, heard: Text, beats: Int, loaded: Text }

fn update(m: Model, msg: Msg): Model {
  match msg {
    Add => Model { n: m.n + 1, ..m },
    Typed(t) => Model { typed: m.typed ++ t, ..m },
    Heard(t) => Model { heard: m.heard ++ t, ..m },
    Beat => Model { beats: m.beats + 1, ..m },
    Loaded(t) => Model { loaded: t, ..m },
  }
}
fn view(m: Model): Html<Msg> {
  <main>
    <button on:click={Add}>Add</button>
    <input name="typed" on:input={Typed} />
    <p>{"${m.name}: n=${m.n} typed=${m.typed} heard=${m.heard} loaded=${m.loaded}"}</p>
    <p>{if m.beats > 0 { "beating" } else { "still" }}</p>
  </main>
}
fn load(): Text / {Db<users>} { Option.withDefault(Option.map(Table.get(users, "grace"), fn(u) => u.plan), "nothing") }
fn subs(m: Model): List<Sub<Msg>> / {Db<users>} {
  let news = Sub.topic("news", Heard);
  if m.heard == "" { [news] } else { [news, Sub.every(1000, Beat), Sub.task("load", load, Loaded)] }
}
fn page(req: Request): Response / {Db<users>} {
  let name = Option.withDefault(Request.cookie(req, "name"), "guest");
  let user = Option.withDefault(Table.get(users, name), User { name: name, plan: "free" });
  let init = fn() => Model { name: "${user.name} ${user.plan}", n: 0, typed: "", heard: "", beats: 0, loaded: "" };
  Live.appWith("Count", init, update, view, subs)
}
fn tell(req: Request): Response / {Events} {
  Events.publish("news", Option.withDefault(Request.query(req, "text"), ""));
  Response.text(200, "ok")
}
fn pay(_req: Request): Response / {Db<users>} {
  Table.put(users, "ada", User { name: "ada", plan: "paid" });
  Response.text(200, "ok")
}
fn out(_req: Request): Response / {Db<users>} {
  Table.put(users, "ada", User { name: "guest", plan: "free" });
  Response.text(200, "ok")
}
fn echo(_req: Request): Response { Response.socket([], fn(t: Text) => [t]) }
"#;
const ROUTES: &[(&str, &str)] = &[("GET /", "page"), ("GET /tell", "tell"), ("GET /pay", "pay"), ("GET /out", "out"), ("GET /echo", "echo")];
const GRANTS: &[&str] = &["Db", "Events"];
const LONG: Duration = Duration::from_secs(10);

/// What the live script does, without a page.
struct Browser {
    /// Who is signed in.
    name: &'static str,
    ws: Option<Ws>,
    key: String,
    /// The render that it shows.
    v: u64,
    events: u64,
    said: String,
}

/// The server counts a connection until it has heard that it is gone. So while it says that it has too many, this asks again.
async fn connect(at: SocketAddr, path: &str, name: &str) -> Ws {
    let open = async {
        loop {
            let mut req = format!("ws://{at}{path}").into_client_request().unwrap();
            req.headers_mut().insert("cookie", format!("name={name}").parse().unwrap());
            match tokio_tungstenite::connect_async(req).await {
                Err(Error::Http(no)) if no.status() == 503 => sleep(Duration::from_millis(20)).await,
                open => break open.unwrap().0,
            }
        }
    };
    timeout(LONG, open).await.expect("the server has a place for it")
}

/// Reads until the server has closed the connection.
async fn ended(ws: &mut Ws) {
    timeout(LONG, async { while let Some(Ok(_)) = ws.next().await {} }).await.expect("the server closes the connection");
}

impl Browser {
    async fn open(at: SocketAddr, name: &'static str) -> Browser {
        let ws = Some(connect(at, "/", name).await);
        let mut b = Browser { name, ws, key: String::new(), v: 0, events: 0, said: String::new() };
        assert_eq!(b.hear().await["t"], "full");
        b
    }

    fn ws(&mut self) -> &mut Ws {
        self.ws.as_mut().unwrap()
    }

    /// What the server says next.
    async fn hear(&mut self) -> Value {
        let next = async {
            loop {
                match self.ws().next().await {
                    Some(Ok(Message::Text(t))) => break t,
                    Some(Ok(Message::Ping(_))) => {}
                    m => panic!("not a message: {m:?}"),
                }
            }
        };
        self.said = timeout(LONG, next).await.expect("the server says more");
        let said: Value = serde_json::from_str(&self.said).unwrap();
        self.v = said["v"].as_u64().unwrap_or(self.v);
        if let Some(k) = said["k"].as_str() {
            assert!(k.len() == 32 && self.key != k, "each view has a key of its own");
            self.key = k.into();
        }
        said
    }

    /// Reads until something that the server says has this in it.
    async fn sees(&mut self, text: &str) {
        while !self.said.contains(text) {
            self.hear().await;
        }
    }

    /// An event of the element with this number, on the page of the render `v`.
    async fn event(&mut self, v: u64, id: u64, x: &str) {
        self.events += 1;
        let ev = json!({ "t": "ev", "v": v, "id": id, "n": self.events, "x": x });
        self.ws().send(Message::Text(ev.to_string())).await.unwrap();
    }

    async fn click(&mut self) {
        self.event(self.v, 0, "").await;
    }

    async fn typed(&mut self, text: &str) {
        self.event(self.v, 1, text).await;
    }

    /// Its connection ends without a goodbye, as in a tunnel. The server has heard of it after this.
    async fn lose(&mut self) {
        self.ws = None;
        sleep(Duration::from_millis(200)).await;
    }

    /// Opens another connection, and answers what the server says first. The one before is let go of after that.
    async fn back(&mut self, at: SocketAddr) -> Value {
        let _old = self.ws.replace(connect(at, "/?live-back=1", self.name).await);
        let which = json!({ "t": "back", "k": self.key, "v": self.v });
        self.ws().send(Message::Text(which.to_string())).await.unwrap();
        self.hear().await
    }
}

async fn get(at: SocketAddr, path: &str) -> reqwest::Response {
    let r = reqwest::get(format!("http://{at}{path}")).await.unwrap();
    assert_eq!(r.status(), 200);
    r
}

async fn serving(opts: ServeOptions) -> (Server, tempfile::TempDir) {
    serve_app_granting(APP, ROUTES, GRANTS, opts).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_goes_on_after_its_connection_was_lost() {
    let (srv, _dir) = serving(local()).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("ada free: n=1").await;
    b.lose().await;
    // Meanwhile it hears of what it follows, and starts a clock and a task for that.
    get(srv.addr, "/tell?text=one").await;
    sleep(Duration::from_millis(1300)).await;
    assert_eq!(b.back(srv.addr).await, json!({ "t": "back", "ack": 1 }));
    b.hear().await;
    assert!(b.said.contains("ada free: n=1 typed= heard=one loaded=nothing") && b.said.contains("beating"), "{}", b.said);
    b.click().await;
    b.sees("n=2").await;
    get(srv.addr, "/tell?text=,two").await;
    b.sees("heard=one,two").await;
    srv.stop().await;
}

/// Some of what was clicked before the connection broke may have reached the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_event_counts_once() {
    let (srv, _dir) = serving(local()).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    let v = b.v;
    // More than the renders that are kept, and all on the first one.
    for _ in 0..40 {
        b.event(v, 0, "").await;
    }
    b.lose().await;
    let first = b.back(srv.addr).await;
    assert_eq!(first["t"], "back", "{first}");
    b.events = first["ack"].as_u64().unwrap();
    while b.events < 45 {
        b.event(v, 0, "").await;
    }
    b.sees("n=45").await;
    b.typed("a").await;
    b.sees("typed=a").await;
    b.click().await;
    b.sees("n=46").await;
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_ends_with_its_page() {
    let (srv, _dir) = serving(local()).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    // The reader goes to another page, and the browser says so.
    b.ws().close(None).await.unwrap();
    ended(b.ws()).await;
    assert_eq!(b.back(srv.addr).await["t"], "full");
    b.sees("n=0").await;
    srv.stop().await;
}

/// The script lets go of a connection that has been silent for a minute. Its goodbye may arrive after all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_that_comes_back_says_so() {
    let (srv, _dir) = serving(local()).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    b.ws().close(Some(CloseFrame { code: 4000.into(), reason: "".into() })).await.unwrap();
    ended(b.ws()).await;
    assert_eq!(b.back(srv.addr).await, json!({ "t": "back", "ack": 1 }));
    srv.stop().await;
}

/// Whoever signed out meanwhile, or in as somebody else, doesn't get the view from before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn somebody_else_gets_a_view_of_their_own() {
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = {
        let lines = lines.clone();
        Log::new(move |l| lines.lock().unwrap().push(l.said()))
    };
    let (srv, _dir) = serve_app_heard(Arc::new(MemoryStore::new()), APP, ROUTES, GRANTS, local(), log).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    b.lose().await;
    let adas = b.key.clone();
    b.name = "grace";
    assert_eq!(b.back(srv.addr).await["t"], "full");
    b.sees("grace free: n=0").await;
    let anew = |l: &&String| l.contains("GET / live view starts anew: its route gives another view than before the connection was lost");
    assert_eq!(lines.lock().unwrap().iter().filter(anew).count(), 1, "{lines:#?}");
    // The one from before is gone.
    b.name = "ada";
    b.key = adas;
    assert_eq!(b.back(srv.addr).await["t"], "full");
    b.sees("ada free: n=0").await;
    srv.stop().await;
}

/// A session ends on the server, whether its cookie is gone or not. The route gives any browser the view of a guest then, also
/// for the request that opened the view.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_ends_with_the_session_of_its_reader() {
    for then in ["ada", "guest"] {
        let (srv, _dir) = serving(local()).await;
        let mut b = Browser::open(srv.addr, "ada").await;
        b.click().await;
        b.sees("ada free: n=1").await;
        b.lose().await;
        get(srv.addr, "/out").await;
        b.name = then;
        assert_eq!(b.back(srv.addr).await["t"], "full", "{then}");
        b.sees("guest free: n=0").await;
        srv.stop().await;
    }
}

/// The route gives the view a row, which is another one now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_starts_anew_with_what_the_route_reads_now() {
    let (srv, _dir) = serving(local()).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    b.lose().await;
    get(srv.addr, "/pay").await;
    assert_eq!(b.back(srv.addr).await["t"], "full");
    b.sees("ada paid: n=0").await;
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_without_a_connection_moves_to_a_new_version() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let (srv, dir) = serve_app_in(store.clone(), APP, ROUTES, GRANTS, ServeOptions { pointer_ms: 50, ..local() }).await;
    let mut envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let mut promote = async |app: String| {
        let req = EditRequest { source: Some(app), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        envs.cb.edit("main", &req).await.unwrap();
        let v = envs.cb.ns_hash_of("main").await.unwrap();
        envs.promote("prod", &v, "human:morgan", PromoteOptions::default()).await.unwrap();
        while get(srv.addr, "/").await.headers()["x-shadow-ns"] != short_hash(&v) {
            sleep(Duration::from_millis(20)).await;
        }
    };
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    b.lose().await;
    promote(APP.replace("n=${m.n}", "count=${m.n}")).await;
    assert_eq!(b.back(srv.addr).await, json!({ "t": "back", "ack": 1 }));
    b.sees("ada free: count=1").await;
    b.click().await;
    b.sees("count=2").await;

    // Whoever signed out before a promote doesn't get the view from before with the functions of a guest.
    b.lose().await;
    get(srv.addr, "/out").await;
    promote(APP.replace("n=${m.n}", "number=${m.n}")).await;
    assert_eq!(b.back(srv.addr).await["t"], "full");
    b.sees("guest free: number=0").await;

    // The next one has no use for the model.
    b.lose().await;
    promote(APP.replace("typed: Text,", "typed: Text, more: Int,").replace("typed: \"\",", "typed: \"\", more: 1,")).await;
    assert_eq!(b.back(srv.addr).await["t"], "full");
    b.sees("n=0").await;
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_waits_for_some_time_only() {
    let (srv, _dir) = serving(ServeOptions { live_waits: Duration::from_millis(100), ..local() }).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    b.lose().await;
    assert_eq!(b.back(srv.addr).await["t"], "full");
    b.sees("n=0").await;
    srv.stop().await;
}

/// Views that wait take only the places that nobody needs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_that_waits_makes_room() {
    let (srv, _dir) = serving(ServeOptions { max_streams: 2, ..local() }).await;
    let (mut ada, mut grace) = (Browser::open(srv.addr, "ada").await, Browser::open(srv.addr, "grace").await);
    for b in [&mut ada, &mut grace] {
        b.click().await;
        b.sees("n=1").await;
        b.lose().await;
    }
    let mut third = Browser::open(srv.addr, "third").await;
    // Grace's connection was lost after Ada's.
    assert_eq!(grace.back(srv.addr).await, json!({ "t": "back", "ack": 1 }));
    let full = tokio_tungstenite::connect_async(format!("ws://{}/", srv.addr)).await.unwrap_err();
    assert!(full.to_string().contains("503"), "{full}");
    third.ws().close(None).await.unwrap();
    ended(third.ws()).await;
    assert_eq!(ada.back(srv.addr).await["t"], "full");
    srv.stop().await;
}

/// A phone that goes from one network to another is back before the server hears that it was gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_newest_connection_counts() {
    let (srv, _dir) = serving(local()).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    let mut old = Browser { ws: b.ws.take(), said: String::new(), key: b.key.clone(), ..b };
    assert_eq!(b.back(srv.addr).await, json!({ "t": "back", "ack": 1 }));
    ended(old.ws()).await;
    b.click().await;
    b.sees("n=2").await;
    srv.stop().await;
}

/// The page went on changing while its browser was silent. What was clicked on the page that it shows still counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_browser_falls_behind_only_so_far() {
    let (srv, _dir) = serving(local()).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    let v = b.v;
    for _ in 0..30 {
        get(srv.addr, "/tell?text=a").await;
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(b.back(srv.addr).await, json!({ "t": "back", "ack": 0 }));
    b.event(v, 0, "").await;
    b.sees("n=1").await;
    assert!(b.said.contains(&format!("heard={} ", "a".repeat(30))) && b.v < v + 20, "{}", b.said);
    // One that listens gets everything.
    for _ in 0..30 {
        get(srv.addr, "/tell?text=b").await;
    }
    b.sees(&"b".repeat(30)).await;
    srv.stop().await;
}

/// A connection can be gone without anybody telling the server. It asks for a sign of life now and then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_gives_no_sign_of_life_is_lost() {
    let (srv, _dir) = serving(ServeOptions { socket_beat: Duration::from_millis(100), ..local() }).await;
    let mut b = Browser::open(srv.addr, "ada").await;
    b.click().await;
    b.sees("n=1").await;
    let mut echo = connect(srv.addr, "/echo", "ada").await;
    // Whoever listens answers. The page's script hears of no pings, so it is told that the server is there.
    let listen = async {
        loop {
            assert_eq!(b.hear().await, json!({ "t": "beat" }));
        }
    };
    let echoes = async { while let Some(Ok(Message::Ping(_))) = echo.next().await {} };
    assert!(timeout(Duration::from_secs(1), async { tokio::join!(listen, echoes) }).await.is_err());
    b.click().await;
    b.sees("n=2").await;
    // Nobody does now.
    sleep(Duration::from_secs(1)).await;
    ended(b.ws()).await;
    ended(&mut echo).await;
    assert_eq!(b.back(srv.addr).await, json!({ "t": "back", "ack": 2 }));
    srv.stop().await;
}
