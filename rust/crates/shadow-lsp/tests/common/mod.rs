//! A language-server client for tests,
//! and workspaces to serve.

#![allow(dead_code)]

use serde_json::{Value, json};
use shadow_codebase::Codebase;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_lsp::LspWorkspace;
use shadow_store::{DirStore, ObjectStore};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

pub const APP: &str = include_str!("../../../../../examples/app.shd");

pub const NOTES: &str = r#"
type Note = { id: Text, body: Text }

fn notes.get(id: Text): Option<Note> / {Db} {
  match Db.get("note:" ++ id) {
    Some(b) => Some(Note { id: id, body: b }),
    None => None,
  }
}

fn notes.add(id: Text, body: Text): Text / {Db, Log} {
  Db.put("note:" ++ id, body);
  Log.info("note " ++ id);
  id
}

fn notes.show(id: Text): Text / {Db} {
  match notes.get(id) {
    Some(n) => n.body,
    None => "no note " ++ id,
  }
}

origin stripe = "https://api.stripe.com"

fn billing.charge(who: Text, cents: Int): Text / {Net} {
  match Http.send(stripe, Request.post("/v1/charges") |> Request.withBody("customer=" ++ who ++ "&amount=" ++ Int.toText(cents))) {
    Ok(r) => Response.body(r),
    Err(_) => "failed",
  }
}

fn shop.checkout(who: Text): Text / {Net, Log} {
  Log.info("checkout " ++ who);
  billing.charge(who, 500)
}
"#;

pub const ROUTES: [(&str, &str); 4] =
    [("GET /hello/:name", "api.hello"), ("GET /users/:id", "api.getUser"), ("POST /users/:id", "api.createUser"), ("GET /notes/:id", "notes.show")];

/// Open a workspace folder the way the CLI does (store/, keys/), without its config extras.
pub fn open(root: &Path, identity: &str) -> LspWorkspace {
    std::fs::create_dir_all(root).unwrap();
    let store: Arc<dyn ObjectStore> = Arc::new(DirStore::open(root.join("store")).unwrap());
    let cb = Codebase::new(store.clone());
    let keys = Keyring::new(root.join("keys"), store.clone()).unwrap();
    let envs = Environments::new(cb, keys, EnvOptions::default());
    LspWorkspace { root: root.to_path_buf(), store, hub: None, envs, identity: identity.into() }
}

/// `initWorkspace`: main with std pinned, a key for the identity, and a dev environment serving main.
pub async fn init(root: &Path, identity: &str) -> LspWorkspace {
    let mut ws = open(root, identity);
    if ws.envs.cb.get_branch("main").await.unwrap().is_none() {
        ws.envs.cb.init().await.unwrap();
        shadow_libs::add_std(&mut ws.envs.cb, "main", identity).await.unwrap();
    }
    ws.envs.keys.ensure(identity).await.unwrap();
    if ws.envs.get("dev").await.unwrap().is_none() {
        let grants: Vec<String> = shadow_lang::core::tables()
            .effects
            .iter()
            .filter(|(n, e)| e.reversible && shadow_lang::core::grantable(n) && n.as_str() != "Durable")
            .map(|(n, _)| n.clone())
            .collect();
        ws.envs.create("dev", None, Some(grants), None, identity).await.unwrap();
        let ns = ws.envs.cb.ns_hash_of("main").await.unwrap();
        ws.envs.promote("dev", &ns, identity, PromoteOptions::default()).await.unwrap();
    }
    ws
}

pub async fn edit(ws: &mut LspWorkspace, source: &str, author: &str, intent: &str) {
    let req = shadow_codebase::EditRequest { source: Some(source.into()), author: author.into(), intent: intent.into(), ..Default::default() };
    ws.envs.cb.edit("main", &req).await.unwrap();
}

/// The workspace the language-server test runs against: the app, notes and billing, and prod serving them.
pub async fn notes_workspace(root: &Path) -> LspWorkspace {
    let mut ws = init(root, "human:morgan").await;
    edit(&mut ws, APP, "human:morgan", "load app").await;
    edit(&mut ws, NOTES, "human:morgan", "notes").await;
    let routes: indexmap::IndexMap<String, String> = ROUTES.iter().map(|(r, n)| (r.to_string(), n.to_string())).collect();
    ws.envs.create("prod", Some(routes), Some(vec!["Db".into(), "Log".into()]), None, "human:morgan").await.unwrap();
    let ns = ws.envs.cb.ns_hash_of("main").await.unwrap();
    ws.envs.promote("prod", &ns, "human:morgan", PromoteOptions::default()).await.unwrap();
    ws
}

/// The CLI's stack: the front end recurses, and debug builds use large frames (see shadow-cli's MAIN_STACK).
pub const STACK: usize = 64 * 1024 * 1024;

/// Run a test body on a thread with the CLI's stack, on its own runtime.
pub fn big_stack<F, Fut>(f: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || tokio::runtime::Builder::new_multi_thread().thread_stack_size(STACK).enable_all().build().unwrap().block_on(f()))
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

// ---------- the client ----------

pub struct Client {
    out: Box<dyn AsyncWrite + Unpin + Send>,
    rx: mpsc::UnboundedReceiver<Value>,
    next_id: i64,
    /// Notifications not consumed yet, in order.
    pub pending: VecDeque<Value>,
    /// Every message from the server, in order.
    pub transcript: Vec<Value>,
}

async fn read_frames(mut input: impl AsyncRead + Unpin, tx: mpsc::UnboundedSender<Value>) {
    let mut buf: Vec<u8> = vec![];
    let mut chunk = vec![0u8; 65536];
    loop {
        let n = match input.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&buf[..sep]).to_string();
            let len: usize = header.trim().strip_prefix("Content-Length: ").expect("a Content-Length header").parse().unwrap();
            if buf.len() < sep + 4 + len {
                break;
            }
            let msg: Value = serde_json::from_slice(&buf[sep + 4..sep + 4 + len]).expect("a JSON body");
            buf.drain(..sep + 4 + len);
            if tx.send(msg).is_err() {
                return;
            }
        }
    }
}

const WAIT: Duration = Duration::from_secs(60);

impl Client {
    pub fn new(input: impl AsyncRead + Unpin + Send + 'static, out: impl AsyncWrite + Unpin + Send + 'static) -> Client {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(read_frames(input, tx));
        Client { out: Box::new(out), rx, next_id: 1, pending: VecDeque::new(), transcript: vec![] }
    }

    /// The Rust server, in this process, on its own thread (its future is not Send, as in the CLI).
    pub fn in_process(root: &Path, identity: &str, notice: Option<String>) -> Client {
        let (client_out, server_in) = tokio::io::duplex(1 << 20);
        let (server_out, client_in) = tokio::io::duplex(1 << 20);
        let (root, identity) = (root.to_path_buf(), identity.to_string());
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async move {
                    let ws = open(&root, &identity);
                    shadow_lsp::run(ws, notice, server_in, server_out).await.unwrap();
                });
            })
            .unwrap();
        Client::new(client_in, client_out)
    }

    pub async fn send(&mut self, m: &Value) {
        let b = serde_json::to_vec(m).unwrap();
        self.out.write_all(format!("Content-Length: {}\r\n\r\n", b.len()).as_bytes()).await.unwrap();
        self.out.write_all(&b).await.unwrap();
        self.out.flush().await.unwrap();
    }

    async fn next(&mut self) -> Value {
        let m = tokio::time::timeout(WAIT, self.rx.recv()).await.expect("the server answers within a minute").expect("the server is still running");
        self.transcript.push(m.clone());
        m
    }

    /// The whole response message (result or error).
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
        loop {
            let m = self.next().await;
            if m.get("id") == Some(&json!(id)) && m.get("method").is_none() {
                return m;
            }
            self.pending.push_back(m);
        }
    }

    /// The result; panics on an error response.
    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        let m = self.call(method, params).await;
        assert!(m.get("error").is_none(), "{method} failed: {m}");
        m["result"].clone()
    }

    pub async fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params })).await;
    }

    /// The next notification with this method (and uri, when given).
    pub async fn notification(&mut self, method: &str, uri: Option<&str>) -> Value {
        let hit = |m: &Value| m["method"] == method && uri.is_none_or(|u| m["params"]["uri"] == u);
        if let Some(i) = self.pending.iter().position(hit) {
            return self.pending.remove(i).unwrap();
        }
        loop {
            let m = self.next().await;
            if hit(&m) {
                return m;
            }
            self.pending.push_back(m);
        }
    }

    pub async fn diagnostics(&mut self, uri: &str) -> Vec<Value> {
        self.notification("textDocument/publishDiagnostics", Some(uri)).await["params"]["diagnostics"].as_array().cloned().unwrap_or_default()
    }
}

/// A position `at(needle, nth)`: the character after the needle starts.
pub fn at(text: &str, needle: &str, nth: usize) -> Value {
    let mut seen = 0;
    for (i, line) in text.split('\n').enumerate() {
        let mut from = 0;
        while let Some(j) = line[from..].find(needle) {
            let j = from + j;
            if seen == nth {
                return json!({ "line": i, "character": line[..j].encode_utf16().count() + 1 });
            }
            seen += 1;
            from = j + 1;
        }
    }
    panic!("no {needle}");
}
