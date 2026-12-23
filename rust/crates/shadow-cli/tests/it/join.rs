//! `shadow hub join`: a machine becomes a server of an environment, with a token that a Hub takes
//! once. The Hub here knows its one project, that one's servers and its store service, no more.

use crate::common::{client, tmp};
use serde_json::{Value, json};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::hash::sha256_hex;
use shadow_core::log::Log;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

pub struct World {
    pub svc: Served,
    /// Where the Hub is, and what it knows.
    pub url: String,
    pub hub: Arc<Mutex<Hub>>,
    /// Morgan's folder, and the one that the machine keeps its servers in.
    pub work: PathBuf,
    pub base: PathBuf,
}

/// Of `ada/web`, the one project.
pub struct Hub {
    store: String,
    /// The store service's folder, which has its tokens.
    dir: PathBuf,
    morgan: String,
    /// The join tokens it still takes, each with its environment.
    pub open: Vec<(String, String)>,
    /// The servers' tokens, as `GET ../tokens` has them, with the secret of each.
    pub tokens: Vec<(Value, String)>,
}

/// What Morgan's terminal is signed in to this Hub with.
const SESSION: &str = "shs_morgan";

/// A server that runs, until it is dropped.
struct Runs {
    child: Child,
    said: String,
    port: String,
}

impl Drop for Runs {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Hub {
    /// For as long as the test runs.
    fn start(store: &str, dir: &Path) -> (String, Arc<Mutex<Hub>>) {
        let morgan = add_token(dir, "human:morgan", &["admin".into()], None).unwrap();
        let hub = Arc::new(Mutex::new(Hub { store: store.into(), dir: dir.into(), morgan, open: vec![], tokens: vec![] }));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (url, its) = (format!("http://{}", l.local_addr().unwrap()), hub.clone());
        let here = url.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (here, its) = (here.clone(), its.clone());
                std::thread::spawn(move || answer(c, &here, &its));
            }
        });
        (url, hub)
    }

    /// A join token for `env`, as the environment's page makes them.
    fn invite(&mut self, env: &str) -> String {
        let token = format!("sj_{env}{}", self.open.len() + self.tokens.len());
        self.open.push((token.clone(), env.into()));
        token
    }

    fn call(&mut self, here: &str, method: &str, path: &str, asks: &Value) -> (&'static str, Value) {
        let no = |status, message: &str| (status, json!({ "error": { "message": message } }));
        let project = path.strip_prefix("/v1/hub/orgs/ada/projects/web/").unwrap_or_default();
        match (method, project.split('/').collect::<Vec<_>>()[..].as_ref()) {
            ("POST", _) if path == "/v1/hub/join" => {
                let Some(at) = self.open.iter().position(|(t, _)| asks["token"] == json!(t)) else {
                    return no("401 Unauthorized", "this join token is unknown, used or expired");
                };
                let env = self.open.remove(at).1;
                // A second machine of that name gets another one.
                let had = |secret: &str| asks["had"].as_array().unwrap().contains(&json!(sha256_hex(secret)));
                let named = |p: &str| self.tokens.iter().any(|(shown, secret)| shown["principal"] == json!(p) && !had(secret));
                let name = format!("runtime:{}", asks["name"].as_str().unwrap());
                let principal = if named(&name) { format!("{name}-2") } else { name };
                let secret = add_token(&self.dir, &principal, &["runtime".into()], Some(vec![env.clone()])).unwrap();
                let id = format!("t{}", self.tokens.len());
                self.tokens.push((json!({ "id": id, "principal": principal, "envs": [env], "lastUsed": null }), secret.clone()));
                ("200 OK", json!({ "store": format!("{here}/p/ada/web"), "token": secret, "project": "ada/web", "env": env, "principal": principal }))
            }
            ("POST", ["envs", env, "join"]) => {
                let token = self.invite(env);
                ("200 OK", json!({ "token": token, "env": env, "install": format!("curl -fsSL {here}/install.sh | sh -s -- join {token}"), "expires": "soon" }))
            }
            ("GET", _) if path == "/v1/hub/me" => ("200 OK", json!({ "handle": "morgan", "orgs": [{ "slug": "ada", "projects": ["web"] }] })),
            ("GET", ["tokens"]) => ("200 OK", self.tokens.iter().map(|(shown, _)| shown.clone()).collect()),
            ("DELETE", ["tokens", id]) => {
                self.tokens.retain(|(shown, _)| shown["id"] != json!(id));
                ("200 OK", json!({}))
            }
            _ => no("404 Not Found", path),
        }
    }
}

/// One request: the Hub's own calls, and `/p/ada/web/..`, which is the store service's.
fn answer(mut c: TcpStream, here: &str, hub: &Mutex<Hub>) {
    let mut r = BufReader::new(c.try_clone().unwrap());
    let (mut head, mut length) = (vec![], 0);
    loop {
        let mut line = String::new();
        if !r.read_line(&mut line).is_ok_and(|n| n > 2) {
            break;
        }
        length = line.to_lowercase().strip_prefix("content-length:").map_or(length, |n| n.trim().parse().unwrap());
        head.push(line.trim_end().to_string());
    }
    let mut body = vec![0; length];
    r.read_exact(&mut body).unwrap();
    let Some((method, rest)) = head.first().and_then(|l| l.split_once(' ')) else { return };
    let path = rest.split(' ').next().unwrap_or_default().to_string();
    let bearer = |l: &&String| l.to_lowercase().starts_with("authorization:");
    let token = head.iter().find(bearer).and_then(|l| l.split(' ').next_back()).unwrap_or_default().to_string();
    let Some(inside) = path.strip_prefix("/p/ada/web") else {
        let mut hub = hub.lock().unwrap();
        let (status, answer) = if path == "/v1/hub/join" || token == SESSION {
            hub.call(here, method, &path, &serde_json::from_slice(&body).unwrap_or_default())
        } else if path == "/v1/hub/leave" {
            hub.tokens.retain(|(_, secret)| *secret != token);
            ("200 OK", json!({}))
        } else {
            ("401 Unauthorized", json!({ "error": { "message": "sign in" } }))
        };
        let answer = answer.to_string();
        let _ = write!(c, "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len());
        return;
    };
    let (store, token) = {
        let mut hub = hub.lock().unwrap();
        for (shown, secret) in &mut hub.tokens {
            if *secret == token {
                shown["lastUsed"] = json!("2026-12-22T10:00:00.000Z");
            }
        }
        (hub.store.clone(), if token == SESSION { hub.morgan.clone() } else { token })
    };
    let mut to = TcpStream::connect(store.trim_start_matches("http://")).unwrap();
    let mut ask = format!("{method} {inside} HTTP/1.1\r\nconnection: close\r\nauthorization: Bearer {token}\r\n");
    for l in head[1..].iter().filter(|l| !bearer(l) && !l.to_lowercase().starts_with("connection:")) {
        ask += &format!("{l}\r\n");
    }
    to.write_all(&[ask.as_bytes(), b"\r\n", &body].concat()).unwrap();
    let _ = std::io::copy(&mut to, &mut c);
}

impl World {
    /// With a project that has nothing yet.
    pub async fn empty() -> World {
        let dir = tmp();
        let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap();
        let (url, hub) = Hub::start(&svc.url, &dir);
        let w = World { svc, url, hub, work: tmp(), base: tmp().join("servers") };
        let session = json!({ "url": w.url, "token": SESSION, "vault": "file" }).to_string();
        std::fs::write(w.work.join("session.json"), session).unwrap();
        w
    }

    /// With an app in `prod` and in `staging`, each saying where it is.
    pub async fn new() -> World {
        let w = World::empty().await;
        std::fs::create_dir(w.work.join(".shadow")).unwrap();
        std::fs::write(w.work.join(".shadow/config.json"), json!({ "store": format!("{}/p/ada/web", w.url) }).to_string()).unwrap();
        w.morgan(&["init"]);
        for env in ["prod", "staging"] {
            std::fs::write(w.work.join("app.shd"), format!("fn home(): Text {{ \"{env}\" }}\n")).unwrap();
            w.morgan(&["edit", "app.shd"]);
            w.morgan(&["env", "create", env, "--route", "GET /=home"]);
            w.morgan(&["promote", env]);
        }
        w
    }

    /// `shadow` in Morgan's folder, signed in to the Hub.
    pub fn shadow(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
        c.args(args).current_dir(&self.work).env("SHADOW_HOME", self.work.join(".shadow"));
        c.env("SHADOW_HUB_SESSION", self.work.join("session.json")).env("SHADOW_AS", "human:morgan").env("NO_COLOR", "1").stdin(Stdio::null());
        c
    }

    pub fn morgan(&self, args: &[&str]) -> String {
        self.morgan_types(args, Stdio::null())
    }

    pub fn morgan_types(&self, args: &[&str], what: Stdio) -> String {
        let o = self.shadow(args).stdin(what).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into()
    }

    fn token(&self, env: &str) -> String {
        self.hub.lock().unwrap().invite(env)
    }

    fn join(&self, token: &str, more: &[&str]) -> Child {
        let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
        c.args(["hub", "join", token, "--hub", &self.url, "--dir", self.base.to_str().unwrap(), "--name", "web1", "--no-service"]).args(more);
        c.current_dir(&self.work).env("NO_COLOR", "1").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap()
    }

    fn runs(&self, token: &str, more: &[&str]) -> Runs {
        let mut s = Runs { child: self.join(token, more), said: String::new(), port: String::new() };
        let mut lines = BufReader::new(s.child.stderr.take().unwrap()).lines();
        while let Some(Ok(l)) = lines.next() {
            if let Some((_, port)) = l.split_once(" on http://localhost:") {
                s.port = port.trim().into();
                return s;
            }
            s.said += &format!("{l}\n");
        }
        panic!("it ended: {}", s.said);
    }

    /// What it says when it doesn't get that far.
    fn refused(&self, token: &str, more: &[&str]) -> String {
        let o = self.join(token, more).wait_with_output().unwrap();
        assert!(!o.status.success());
        String::from_utf8_lossy(&o.stderr).into()
    }
}

/// One that is free, and that no server picks by itself.
pub fn port() -> String {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port().to_string()
}

async fn get(s: &Runs, path: &str) -> String {
    client().get(format!("http://127.0.0.1:{}{path}", s.port)).send().await.unwrap().text().await.unwrap()
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machine_serves_each_environment_that_it_joined() {
    let w = World::new().await;
    let one = w.token("prod");
    let prod = w.runs(&one, &["--config", "greeting=hi you", "--client-ip-header", "x-real-ip"]);
    assert!(prod.said.starts_with("✓ Joined ada/web as web1, a server of prod\n"), "{}", prod.said);
    assert_eq!(get(&prod, "/").await, "prod");
    let home = w.base.join("ada/web/prod");
    let env = read(&home.join("env"));
    let set = |name: &str| env.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).unwrap_or_else(|| panic!("{name} in {env}")).to_string();
    assert_eq!((set("SHADOW_PORT"), set("SHADOW_DATA")), (prod.port.clone(), home.join("data").display().to_string()));
    assert_eq!((set("SHADOW_CONFIG_greeting"), set("SHADOW_CLIENT_IP_HEADER")), ("hi you".into(), "x-real-ip".into()));
    assert!(home.join("data/sqlite/prod.db").is_file());
    #[cfg(unix)]
    for private in ["env", "store-token"] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(home.join(private)).unwrap().permissions().mode() & 0o777, 0o600, "{private}");
    }

    // Another environment is another server beside it, on a port that is free.
    let staging = w.runs(&w.token("staging"), &[]);
    assert_eq!((get(&staging, "/").await, get(&prod, "/").await), ("staging".into(), "prod".into()));
    assert_ne!(staging.port, prod.port);

    // A machine that starts again runs the same line. Its token isn't spent again, and people's
    // changes to the options count.
    let port = prod.port.clone();
    drop(prod);
    std::fs::write(home.join("env"), format!("# ours\n{env}")).unwrap();
    let again = w.runs(&one, &["--config", "greeting=hello"]);
    assert_eq!((get(&again, "/").await, &again.port), ("prod".into(), &port));
    assert_eq!(read(&home.join("env")), format!("# ours\n{env}").replace("hi you", "hello"));

    // A join with a new token takes the server over as it is, and doesn't leave its rows behind.
    // The token from before goes.
    drop(again);
    let known = || w.hub.lock().unwrap().tokens.iter().map(|(t, _)| (t["principal"].clone(), t["envs"][0].clone())).collect::<Vec<_>>();
    let web1 = |env: &str| (json!("runtime:web1"), json!(env));
    assert_eq!(w.runs(&w.token("prod"), &[]).port, port);
    assert_eq!(known(), [web1("staging"), web1("prod")]);
    let apart = w.refused(&w.token("prod"), &["--db", "sqlite:elsewhere.db"]);
    assert!(apart.contains(&format!("the rows of prod are in {}, and", home.join("data/sqlite/prod.db").display())), "{apart}");
    assert_eq!(w.runs(&w.token("prod"), &[]).port, port);
    assert_eq!(known(), [web1("staging"), web1("prod")]);
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_wrong_on_the_machine_is_said_before_the_token_is_spent() {
    let w = World::new().await;
    let token = w.token("prod");
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port().to_string();
    assert!(w.refused(&token, &["--port", &port]).contains(&format!("port {port} is taken on this machine")));
    assert!(w.refused(&token, &["--port", "http"]).contains("a port is a number up to 65535"));
    assert!(w.refused(&token, &["--data", "s3://acme-data/prod"]).contains("name one with --db"));
    assert!(w.refused(&token, &["--env-key-file", "nowhere.key"]).contains("--env-key-file nowhere.key: "));
    assert_eq!(w.hub.lock().unwrap().open.len(), 1);

    // One that an older shadow set up has its data in the folder that has all of them now.
    std::fs::write(w.base.join("config.json"), "{}").unwrap();
    assert!(w.refused(&token, &[]).contains("has a server that an older shadow set up"));
    std::fs::remove_file(w.base.join("config.json")).unwrap();
    assert_eq!(w.hub.lock().unwrap().open.len(), 1);

    let prod = w.runs(&token, &["--port", &self::port()]);
    let taken = w.refused(&w.token("staging"), &["--port", &prod.port]);
    assert!(taken.contains(&format!("port {} is for prod of ada/web on this machine", prod.port)), "{taken}");
    assert!(w.refused("sj_other", &[]).contains("this join token is unknown, used or expired"));
    w.svc.close().await;
}
