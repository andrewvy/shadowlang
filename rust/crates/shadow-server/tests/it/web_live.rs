//! Live views that are open while a new version is promoted: a page goes on with its model only
//! where the new functions take it, also when it was made by a helper that takes any model.

use futures::{SinkExt, StreamExt};
use serde_json::json;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const APP: &str = r#"
type Msg = Step
fn button<m>(init: fn() -> m, step: fn(m) -> m, show: fn(m) -> Text): Response {
  Live.app("Button", init, fn(x: m, _msg: Msg) => step(x), fn(x: m) => <button on:click={Step}>{show(x)}</button>)
}
type Cart = { items: Int }
fn cart(): Response {
  button(fn() => Cart { items: 1 }, fn(c) => Cart { items: c.items + 1 }, fn(c) => "cart " ++ Int.toText(c.items))
}
type Count = { n: Int }
fn count(): Response {
  button(fn() => Count { n: 1 }, fn(c) => Count { n: c.n + 1 }, fn(c) => "count " ++ Int.toText(c.n))
}
"#;

async fn edit(envs: &mut Environments, source: &str) -> String {
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    envs.cb.ns_hash_of("main").await.unwrap()
}

/// Wait for a message from the server with this text in it.
async fn hear(ws: &mut Ws, text: &str) {
    let wait = async { while !matches!(ws.next().await.expect("the socket stays open").unwrap(), Message::Text(t) if t.contains(text)) {} };
    tokio::time::timeout(Duration::from_secs(10), wait).await.unwrap_or_else(|_| panic!("nothing with {text}"));
}

/// A browser goes by the policy that a page came with, so one that allows less, or more, takes a new page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_with_another_policy_is_loaded_again() {
    const ROUTER: &str = r#"
fn shown.cart(_req: Request): Response { cart() }
fn shown.count(_req: Request): Response { count() }
fn router(): Router {
  Router.merge(Router.images(Router.routes([Route.get("/cart", shown.cart)]), ["https://a.example"]), Router.routes([Route.get("/count", shown.count)]))
}
"#;
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let (srv, dir) = crate::web::serve_app_in(
        store.clone(),
        &format!("{APP}{ROUTER}"),
        &[("ROUTER", "router")],
        &[],
        ServeOptions { pointer_ms: 100, ..crate::web::local() },
    )
    .await;
    let mut envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let open = async |path: &str| tokio_tungstenite::connect_async(format!("ws://{}/{path}", srv.addr)).await.unwrap().0;
    let (mut cart, mut count) = (open("cart").await, open("count").await);
    hear(&mut cart, "cart 1").await;
    hear(&mut count, "count 1").await;
    let v2 = edit(&mut envs, &ROUTER.replace("a.example", "b.example")).await;
    envs.promote("prod", &v2, "human:morgan", PromoteOptions::default()).await.unwrap();
    hear(&mut cart, r#""t":"reload""#).await;
    hear(&mut count, r#""v":2"#).await;
    count.send(Message::Text(r#"{"t":"ev","v":2,"id":0,"n":1}"#.into())).await.unwrap();
    hear(&mut count, "count 2").await;
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_from_a_generic_helper_keeps_a_model_that_still_fits() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let v1 = edit(&mut envs, APP).await;
    let routes = ["cart", "count"].iter().map(|f| (format!("GET /{f}"), f.to_string())).collect();
    envs.create("prod", Some(routes), Some(vec![]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &v1, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, ..Default::default() };
    let srv = serve(Codebase::new(store), server_envs, "prod", opts, Log::none()).await.unwrap();

    let open = async |path: &str| tokio_tungstenite::connect_async(format!("ws://{}/{path}", srv.addr)).await.unwrap().0;
    let (mut cart, mut count) = (open("cart").await, open("count").await);
    for (ws, name) in [(&mut cart, "cart"), (&mut count, "count")] {
        hear(ws, &format!("{name} 1")).await;
        ws.send(Message::Text(r#"{"t":"ev","v":1,"id":0,"n":1}"#.into())).await.unwrap();
        hear(ws, &format!("{name} 2")).await;
    }

    // The next version names the cart's field another way, and leaves `count` as it was.
    let v2 = edit(&mut envs, &APP.replace("items", "size")).await;
    envs.promote("prod", &v2, "human:morgan", PromoteOptions::default()).await.unwrap();
    hear(&mut cart, r#""t":"reload""#).await;
    hear(&mut count, r#""v":3"#).await;
    count.send(Message::Text(r#"{"t":"ev","v":3,"id":0,"n":2}"#.into())).await.unwrap();
    hear(&mut count, "count 3").await;
    srv.stop().await;
}

/// As much as a request may have, or what the route says. No text goes missing without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_that_is_too_long_is_refused_where_it_was_typed() {
    const NOTES: &str = r#"
type Note = { tags: List<Text>, text: Text }
type Msg = Typed(Text) | Saved(Note)
fn update(_m: Text, msg: Msg): Text {
  match msg {
    Typed(t) => "typed ${Text.length(t)}",
    Saved(n) => "saved ${Text.length(n.text)} and ${List.length(n.tags)}",
  }
}
fn view(m: Text): Html<Msg> { <form on:submit={Saved}><textarea name="text" on:input={Typed}></textarea>{m}</form> }
fn notes(_req: Request): Response { Live.app("Notes", fn() => "nothing", update, view) }
fn router(): Router {
  Router.merge(Router.routes([Route.get("/notes", notes)]), Router.limit(Router.routes([Route.get("/short", notes)]), Limits { body: 10 }))
}
"#;
    let (srv, _dir) = crate::web::serve_app(NOTES, &[("ROUTER", "router")], crate::web::local()).await;
    let open = async |path: &str| {
        let mut ws = tokio_tungstenite::connect_async(format!("ws://{}/{path}", srv.addr)).await.unwrap().0;
        hear(&mut ws, "nothing").await;
        ws
    };
    // The form is the first that hears something, and its field the second.
    let (saves, types) = (0, 1);
    let say = async |ws: &mut Ws, v: u64, id: u64, x: serde_json::Value| {
        let event = json!({ "t": "ev", "v": v, "id": id, "n": 1, "x": x });
        ws.send(Message::Text(event.to_string())).await.unwrap();
    };
    let long = |n: usize| "a".repeat(n);

    let mut ws = open("notes").await;
    let too_long = r#"{"t":"error","text":"too long to be sent: this page takes 1 MiB of text at most"}"#;
    say(&mut ws, 1, types, json!(long(100_000))).await;
    hear(&mut ws, "typed 100000").await;
    say(&mut ws, 2, types, json!(long(1024 * 1024 + 1))).await;
    hear(&mut ws, too_long).await;
    say(&mut ws, 2, saves, json!({ "text": long(700_000), "tags": [long(300_000), "b"] })).await;
    hear(&mut ws, "saved 700000 and 2").await;
    say(&mut ws, 3, saves, json!({ "text": long(700_000), "tags": [long(200_000), long(200_000)] })).await;
    hear(&mut ws, too_long).await;
    say(&mut ws, 3, types, json!("")).await;
    hear(&mut ws, "typed 0").await;

    let mut ws = open("short").await;
    say(&mut ws, 1, types, json!("ééééé")).await;
    hear(&mut ws, "typed 5").await;
    say(&mut ws, 2, types, json!("éééééé")).await;
    hear(&mut ws, "this page takes 10 bytes of text at most").await;
    srv.stop().await;
}
