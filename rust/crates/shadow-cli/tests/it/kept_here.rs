//! What a server keeps for its app when the code comes from a Hub: on its own machine, and never
//! read from or written to the Hub.

use crate::common::{client, tmp};
use serde_json::json;
use shadow_codebase::Codebase;
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::hash::hash_of;
use shadow_core::log::Log;
use shadow_store::ObjectStore;
use shadow_store::http::HttpStore;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const APP: &str = r#"
fn said(): Text / {Db} { Db.get("said") |> Option.withDefault("nothing") }
fn say(n: Int): Unit / {Db} { Db.put("said", said() ++ ", job " ++ Int.toText(n)) }
fn wait(n: Int): Unit / {Db, Durable} {
  Db.put("waits", Int.toText(n));
  Durable.sleep(3600000)
}

fn home(): Text / {Db} { said() }
fn start(_body: Text): Text / {Db, Jobs, Workflows} {
  Jobs.enqueue(say, 1);
  Workflows.start(wait, 2)
}
fn keep(req: Request): Response / {Db} {
  let Some(file) = Request.file(req, "file") else { Response.badRequest("no file") };
  Files.save(file);
  Response.ok(file.sha256)
}
"#;

/// A Hub, a folder that works on its code and one that a server of `prod` runs in.
struct World {
    svc: Served,
    tokens: Vec<(&'static str, String)>,
    base: PathBuf,
}

struct Server {
    child: Child,
    said: String,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl World {
    async fn new() -> World {
        let dir = tmp();
        let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap();
        let people = [("human:morgan", "admin"), ("agent:claude", "write"), ("runtime:web", "runtime")];
        let tokens = people.map(|(who, scope)| (who, add_token(&dir, who, &[scope.into()], None).unwrap())).to_vec();
        let base = tmp();
        ["human:morgan", "runtime:web"].iter().for_each(|who| std::fs::create_dir(base.join(&who[who.find(':').unwrap() + 1..])).unwrap());
        World { svc, tokens, base }
    }

    fn token(&self, who: &str) -> &str {
        &self.tokens.iter().find(|(w, _)| *w == who).unwrap().1
    }

    fn folder(&self, who: &str) -> PathBuf {
        self.base.join(who.split_once(':').unwrap().1)
    }

    fn shadow(&self, who: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
        let folder = self.folder(who);
        c.args(args).current_dir(&folder).stdin(Stdio::null()).env("SHADOW_HOME", folder.join(".shadow"));
        c.env("SHADOW_STORE", &self.svc.url).env("SHADOW_STORE_TOKEN", self.token(who)).env("SHADOW_AS", who).env("NO_COLOR", "1");
        c
    }

    fn run(&self, who: &str, args: &[&str]) -> String {
        let o = self.shadow(who, args).output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "{args:?}: {out}{}", String::from_utf8_lossy(&o.stderr));
        out.into()
    }

    /// `shadow serve prod` with a server's token.
    fn serve(&self, more: &[&str]) -> Server {
        let args = [&["serve", "prod", "--port", "0", "--host", "127.0.0.1"], more].concat();
        let mut child = self.shadow("runtime:web", &args).stderr(Stdio::piped()).spawn().unwrap();
        let (mut said, mut lines) = (String::new(), BufReader::new(child.stderr.take().unwrap()).lines());
        while let Some(Ok(l)) = lines.next() {
            if let Some(port) = l.strip_prefix("serving prod on http://localhost:") {
                let url = format!("http://127.0.0.1:{}", port.trim());
                std::thread::spawn(move || lines.map_while(Result::ok).for_each(drop));
                return Server { child, said, url };
            }
            said += &format!("{l}\n");
        }
        let how = child.wait().unwrap();
        panic!("it ended ({how}): {said}");
    }

    /// The Hub, for someone who may write code.
    fn hub(&self) -> Arc<HttpStore> {
        Arc::new(HttpStore::new(&self.svc.url, Some(self.token("agent:claude").into()), true).unwrap())
    }
}

async fn get(url: String) -> (u16, String) {
    let r = client().get(url).send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

async fn save(s: &Server, text: &str) -> String {
    let form = format!("--x\r\ncontent-disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\n\r\n{text}\r\n--x--\r\n");
    let to = client().post(format!("{}/keep", s.url)).header("content-type", "multipart/form-data; boundary=x");
    let r = to.body(form).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    r.text().await.unwrap()
}

/// Every file under a folder, by its path in it.
fn files(folder: &Path) -> Vec<String> {
    let (mut out, mut dirs) = (vec![], vec![folder.to_path_buf()]);
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() { dirs.push(path) } else { out.push(path.strip_prefix(folder).unwrap().to_string_lossy().replace('\\', "/")) }
        }
    }
    out
}

/// A server that isn't told where its app's data goes keeps it beside the database. What someone
/// put under the same keys of the Hub is not run or answered with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_an_app_keeps_stays_with_its_server() {
    let w = World::new().await;
    std::fs::write(w.folder("human:morgan").join("app.shd"), APP).unwrap();
    w.run("human:morgan", &["init"]);
    w.run("human:morgan", &["edit", "app.shd"]);
    let routes = ["GET /=home", "POST /start=start", "POST /keep=keep"].map(|r| ["--route", r]).concat();
    w.run("human:morgan", &[&["env", "create", "prod", "--grant", "Db,Jobs,Workflows"], &routes[..]].concat());
    w.run("human:morgan", &["promote", "prod"]);
    let seen = w.run("human:morgan", &["call", "prod", "home", "--grant", "Db"]);
    assert!(seen.contains("nothing"), "{seen}");

    // A run, a job, a recipe and a row that no server of prod wrote.
    let hub = w.hub();
    let mut code = Codebase::new(hub.clone());
    let main = code.ns_hash_of("main").await.unwrap();
    let main = code.get_ns(&main).await.unwrap();
    let (_, say) = code.lookup(&main, "say").await.unwrap();
    let recipe = hash_of(&json!({ "derive": say, "input": 79 })).trim_start_matches("sh2_").to_string();
    let runs = "data/prod/workflows";
    let planted = [
        (format!("{runs}/runs/wf_planted/start"), json!({ "f": say, "arg": 77, "started": 1, "nests": true })),
        (format!("{runs}/runs/wf_planted/state"), json!({ "state": "ready", "attempt": 0, "started": 1 })),
        (format!("{runs}/active/wf_planted"), json!({ "started": 1 })),
        ("data/prod/jobs/q/1".into(), json!({ "f": say, "arg": 78, "at": 1, "enqueued": 1 })),
        ("data/prod/jobs/head".into(), json!({ "seq": 1 })),
        (format!("data/prod/recipes/{recipe}"), json!({ "work": say, "input": 79 })),
        ("data/prod/kv/said".into(), json!("planted")),
    ];
    for (key, body) in &planted {
        assert!(hub.put_if_absent(key, &body.to_string()).await.unwrap(), "{key}");
    }

    let s = w.serve(&[]);
    assert!(s.said.contains("the Hub has 7 files and records under data/prod/"), "{}", s.said);
    assert_eq!(get(format!("{}/_shadow/d/{recipe}", s.url)).await.0, 404);
    let sha = save(&s, "hello").await;
    let id = client().post(format!("{}/start", s.url)).send().await.unwrap().text().await.unwrap();
    // Its own job has run, and none of those: they were there first.
    let mut now = String::new();
    for _ in 0..300 {
        now = get(format!("{}/", s.url)).await.1;
        if now != "nothing" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(now, "nothing, job 1");

    // It is all here, and nothing new is there but what the tables hold.
    let here = files(&w.folder("runtime:web").join(".shadow/data/prod/files"));
    for part in [format!("blobs/{sha}"), format!("workflows/active/{id}"), "jobs/q/1".into(), "kv/said".into()] {
        assert!(here.contains(&part), "{part} in {here:?}");
    }
    let there = hub.list("data/prod/").await.unwrap();
    let new: Vec<&String> = there.iter().filter(|k| !planted.iter().any(|(p, _)| p == *k)).collect();
    assert_eq!(new, ["data/prod/sql/state"]);

    // The commands look here too, and so does the server when it starts again.
    drop(s);
    assert!(w.run("runtime:web", &["workflows", "prod"]).contains(&id));
    let gone = w.run("runtime:web", &["gc", "prod", "--files", "0"]);
    assert!(gone.contains("removed 1"), "{gone}");
    let keep = w.base.join("versions");
    let s = w.serve(&["--keep", keep.to_str().unwrap()]);
    assert!(!s.said.contains("the Hub has"), "{}", s.said);
    assert_eq!(get(format!("{}/", s.url)).await.1, "nothing, job 1");
    assert!(files(&keep).iter().all(|f| !f.starts_with("data/")));

    // With the versions kept, it needs the Hub for nothing.
    w.svc.close().await;
    save(&s, "while it is down").await;
    assert_eq!(get(format!("{}/", s.url)).await.1, "nothing, job 1");
}
