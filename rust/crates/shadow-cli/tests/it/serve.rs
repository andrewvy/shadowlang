//! `shadow serve` from the Rust command line: load the example app, promote it, serve it,
//! and send it the demo's requests.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

fn shadow(work: &Path, args: &[&str]) -> String {
    let o =
        Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output().unwrap();
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

#[tokio::test]
async fn serves_the_example_app() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/app.shd"), work.join("app.shd")).unwrap();
    shadow(work, &["init"]);
    shadow(work, &["edit", "app.shd"]);
    shadow(
        work,
        &[
            "env",
            "create",
            "prod",
            "--grant",
            "Db,Log",
            "--route",
            "POST /users/:id=api.createUser",
            "--route",
            "GET /users/:id=api.getUser",
            "--route",
            "GET /users=api.countUsers",
        ],
    );
    shadow(work, &["promote", "prod"]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1"])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let base = format!("http://127.0.0.1:{port}");
    let c = reqwest::Client::new();
    assert_eq!(c.post(format!("{base}/users/1")).body("Grace").send().await.unwrap().text().await.unwrap(), "created 1");
    assert_eq!(c.post(format!("{base}/users/2")).body("Ada").send().await.unwrap().text().await.unwrap(), "created 2");
    let r = c.get(format!("{base}/users/1")).send().await.unwrap();
    assert!(r.headers().contains_key("x-shadow-ns"));
    assert_eq!(r.text().await.unwrap(), "Hello, Grace!");
    assert_eq!(c.get(format!("{base}/users")).send().await.unwrap().text().await.unwrap(), "2 users");
    // A rename moves no hashes: after a promote the same code serves on.
    shadow(work, &["rename", "greet", "text.greet"]);
    shadow(work, &["promote", "prod", "--notify", &base]);
    assert_eq!(c.get(format!("{base}/users/2")).send().await.unwrap().text().await.unwrap(), "Hello, Ada!");
    let _ = child.kill();
    let _ = child.wait();
}

#[tokio::test]
async fn keeps_versions_and_rows_in_the_apps_own_store() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/app.shd"), work.join("app.shd")).unwrap();
    shadow(work, &["init"]);
    shadow(work, &["edit", "app.shd"]);
    shadow(work, &["env", "create", "prod", "--grant", "Db,Log", "--route", "POST /users/:id=api.createUser", "--route", "GET /users/:id=api.getUser"]);
    shadow(work, &["promote", "prod"]);
    let data = work.join("app-data");
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1", "--data", data.to_str().unwrap()])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let base = format!("http://127.0.0.1:{port}");
    let c = reqwest::Client::new();
    assert_eq!(c.post(format!("{base}/users/1")).body("Grace").send().await.unwrap().text().await.unwrap(), "created 1");
    assert_eq!(c.get(format!("{base}/users/1")).send().await.unwrap().text().await.unwrap(), "Hello, Grace!");
    let h = c.get(format!("{base}/.well-known/shadow/health")).send().await.unwrap().text().await.unwrap();
    assert!(h.contains("\"reachable\":true") && h.contains("serving #"), "{h}");
    let _ = child.kill();
    let _ = child.wait();
    // Rows went to the app's store, not the code store; the verified record was kept there.
    let files = |dir: &Path| -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                if e.path().is_dir() { stack.push(e.path()) } else { out.push(e.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/")) }
            }
        }
        out
    };
    let kept = files(&data);
    assert!(kept.iter().any(|f| f.starts_with("data/")), "{kept:?}");
    assert!(kept.iter().any(|f| f.contains("kept/refs/env/prod") || f.contains("kept%2Frefs")), "{kept:?}");
    let code = files(&work.join(".shadow/store"));
    assert!(!code.iter().any(|f| f.starts_with("data/")), "{code:?}");
}

/// `shadow <args>` in `work` with SHADOW_DATA set or not: (exit code, stdout and stderr).
fn shadow_status(work: &Path, args: &[&str], data_env: Option<&Path>) -> (i32, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").env_remove("SHADOW_DATA").env_remove("SHADOW_STORE");
    if let Some(d) = data_env {
        c.env("SHADOW_DATA", d);
    }
    let o = c.output().unwrap();
    (o.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

const TODOS_V1: &str = "type Todo = { title: Text, done: Bool }\ntable todos: Table<Text, Todo>\nfn todos.add(id: Text, title: Text): Text / {Db} {\n  if Table.insert(todos, id, Todo { title: title, done: false }) { \"added \" ++ id } else { \"taken\" }\n}\n";
/// TODOS_V1 that also notes the last id in the data store (tables live in SQLite, not there).
const TODOS_KV: &str = "type Todo = { title: Text, done: Bool }\ntable todos: Table<Text, Todo>\nfn todos.add(id: Text, title: Text): Text / {Db} {\n  Db.put(\"last\", id);\n  if Table.insert(todos, id, Todo { title: title, done: false }) { \"added \" ++ id } else { \"taken\" }\n}\n";
const TODOS_V2: &str = "type Todo = { title: Text, done: Bool, due: Text }\ntable todos: Table<Text, Todo>\nfn todos.add(id: Text, title: Text): Text / {Db} {\n  if Table.insert(todos, id, Todo { title: title, done: false, due: \"\" }) { \"added \" ++ id } else { \"taken\" }\n}\n";

/// A server keeps its rows in its own store (--data), and a machine with no volume makes its
/// workspace afresh at each start (as Shadow Hub does): promote, check and
/// rollback read the rows there with --data or SHADOW_DATA, so a row type change with no
/// migration is blocked before it is served, and the same code promotes again as before.
#[tokio::test]
async fn promote_checks_the_rows_a_server_keeps_in_its_own_store() {
    let tmp = tempfile::tempdir().unwrap();
    let (work, data) = (tmp.path().join("first"), tmp.path().join("app-data"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("todos.shd"), TODOS_V1).unwrap();
    shadow(&work, &["init"]);
    shadow(&work, &["edit", "todos.shd"]);
    shadow(&work, &["env", "create", "prod", "--grant", "Db", "--route", "POST /todos/:id=todos.add"]);
    shadow(&work, &["promote", "prod"]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1", "--data", data.to_str().unwrap()])
        .current_dir(&work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let c = reqwest::Client::new();
    assert_eq!(c.post(format!("http://127.0.0.1:{port}/todos/1")).body("water plants").send().await.unwrap().text().await.unwrap(), "added 1");
    let _ = child.kill();
    let _ = child.wait();

    // A new machine: a fresh workspace, the same code, the rows in the app's store.
    let machine = |name: &str, code: &str| {
        let w = tmp.path().join(name);
        std::fs::create_dir_all(&w).unwrap();
        std::fs::write(w.join("todos.shd"), code).unwrap();
        shadow(&w, &["init"]);
        shadow(&w, &["edit", "todos.shd"]);
        shadow(&w, &["env", "create", "prod", "--grant", "Db", "--route", "POST /todos/:id=todos.add"]);
        w
    };
    let again = machine("second", TODOS_V1);
    let (code, out) = shadow_status(&again, &["promote", "prod", "--data", data.to_str().unwrap()], None);
    assert_eq!(code, 0, "the same code promotes over its own rows: {out}");
    // A new machine with the row type changed and no migration: without the rows in view
    // nothing stops it; with them, it is blocked.
    let changed = machine("third", TODOS_V2);
    let (code, out) = shadow_status(&changed, &["check", "prod"], None);
    assert_eq!(code, 0, "{out}");
    let (code, out) = shadow_status(&changed, &["check", "prod", "--data", data.to_str().unwrap()], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("table todos: prod holds rows written as #b7faa7078c, and no migration leads from them"), "{out}");
    let (code, out) = shadow_status(&changed, &["promote", "prod"], Some(&data));
    assert_eq!(code, 2, "blocked: {out}");
    assert!(out.contains("no migration leads from them"), "{out}");
    // Where the old type's code is, a new optional field needs none.
    let optional = TODOS_V2.replace("due: Text", "due: Option<Text>").replace("due: \"\"", "due: None");
    std::fs::write(work.join("todos.shd"), &optional).unwrap();
    shadow(&work, &["edit", "todos.shd"]);
    let (code, out) = shadow_status(&work, &["promote", "prod"], Some(&data));
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("one-way"), "{out}");
    // A field with another name needs only its old one, and what is blocked without it says so.
    let named = optional.replace("title: title", "name: title").replace("title: Text, done", "name: Text, done");
    std::fs::write(work.join("todos.shd"), &named).unwrap();
    shadow(&work, &["edit", "todos.shd"]);
    let (code, out) = shadow_status(&work, &["promote", "prod"], Some(&data));
    assert_eq!(code, 2, "{out}");
    let hint =
        r#"if `name` in `Todo` is what `title` was, write `#[was("title")] name`, and the rows move without a migration; otherwise name the earlier type"#;
    assert!(out.contains(hint), "{out}");
    std::fs::write(work.join("todos.shd"), named.replace("name: Text, done", "#[was(\"title\")] name: Text, done")).unwrap();
    shadow(&work, &["edit", "todos.shd"]);
    let (code, out) = shadow_status(&work, &["promote", "prod"], Some(&data));
    assert_eq!(code, 0, "{out}");
    let moves = "table todos: its rows move to the new Todo when a server serves this version; title is now name\n";
    assert!(out.contains(moves) && !out.contains("no rollback"), "{out}");
}

/// How many of the two tests ran for this promote, by its `--json`. The others' results were kept.
fn run_again(promoted: &str) -> usize {
    let v: serde_json::Value = serde_json::from_str(promoted).unwrap();
    let tests = v["evidence"]["tests"].as_array().unwrap();
    assert!(tests.len() == 2 && tests.iter().all(|t| t["pass"] == true), "{promoted}");
    tests.iter().filter(|t| t["cached"] != true).count()
}

const LABEL_V1: &str = "fn todos.label(t: Todo): Text { t.title }\ntest labelIsTitle { todos.label(Todo { title: \"a\", done: false }) == \"a\" }\ntest doneStartsFalse { Todo { title: \"a\", done: false }.done == false }\n";
const LABEL_V2: &str = "fn todos.label(t: Todo): Text { if t.done { \"done: \" ++ t.title } else { t.title } }\n";

/// A fast start (as in a container image): the workspace is prepared once, with every test
/// run then, and each start promotes it again over the rows in the server's own store. That
/// promote takes each test's result cached for exactly its hash, so it runs none; a changed
/// definition gives the tests that reach it new hashes, and only those run again; and the rows
/// are checked every time, so a row type that no longer fits blocks it, cached tests or not.
#[tokio::test]
async fn a_prepared_workspace_reuses_test_results_by_hash_and_still_checks_the_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let (work, data) = (tmp.path().join("image"), tmp.path().join("app-data"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("todos.shd"), TODOS_V1).unwrap();
    std::fs::write(work.join("label.shd"), LABEL_V1).unwrap();
    shadow(&work, &["init"]);
    shadow(&work, &["edit", "todos.shd"]);
    shadow(&work, &["edit", "label.shd"]);
    shadow(&work, &["env", "create", "prod", "--grant", "Db", "--route", "POST /todos/:id=todos.add"]);
    // The build: every test runs.
    let out = shadow(&work, &["promote", "prod", "--json"]);
    assert_eq!(run_again(&out), 2, "{out}");
    // Rows written by what was served.
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1", "--data", data.to_str().unwrap()])
        .current_dir(&work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let c = reqwest::Client::new();
    assert_eq!(c.post(format!("http://127.0.0.1:{port}/todos/1")).body("water plants").send().await.unwrap().text().await.unwrap(), "added 1");
    let _ = child.kill();
    let _ = child.wait();

    // A start: the same code over the rows, with no test run.
    let out = shadow(&work, &["promote", "prod", "--data", data.to_str().unwrap(), "--json"]);
    assert_eq!(run_again(&out), 0, "{out}");
    // A changed definition: the test that reaches it runs again, the other stays cached.
    std::fs::write(work.join("label.shd"), LABEL_V2).unwrap();
    shadow(&work, &["edit", "label.shd"]);
    let out = shadow(&work, &["promote", "prod", "--data", data.to_str().unwrap(), "--json"]);
    assert_eq!(run_again(&out), 1, "{out}");
    // A new image whose row type the kept rows no longer fit: its build passes (no rows there),
    // and its start is blocked by the rows, though every test result is cached.
    let image2 = tmp.path().join("image2");
    std::fs::create_dir_all(&image2).unwrap();
    std::fs::write(image2.join("todos.shd"), TODOS_V2).unwrap();
    std::fs::write(image2.join("label.shd"), LABEL_V1.replace("done: false }", "done: false, due: \"\" }")).unwrap();
    shadow(&image2, &["init"]);
    shadow(&image2, &["edit", "todos.shd"]);
    shadow(&image2, &["edit", "label.shd"]);
    shadow(&image2, &["env", "create", "prod", "--grant", "Db", "--route", "POST /todos/:id=todos.add"]);
    let out = shadow(&image2, &["promote", "prod", "--json"]);
    assert_eq!(run_again(&out), 2, "{out}");
    let (code, out) = shadow_status(&image2, &["promote", "prod", "--data", data.to_str().unwrap(), "--json"], None);
    assert_eq!(code, 2, "blocked: {out}");
    assert!(run_again(&out) == 0 && out.contains("no migration leads from them"), "{out}");
}

/// --keep (or SHADOW_KEEP): only the kept copy goes to the app's store; rows stay where they
/// were (here the code store, as behind a Hub). --data and --keep together are refused.
#[tokio::test]
async fn keep_only_leaves_the_rows_where_they_were() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples/app.shd"), work.join("app.shd")).unwrap();
    shadow(work, &["init"]);
    shadow(work, &["edit", "app.shd"]);
    shadow(work, &["env", "create", "prod", "--grant", "Db,Log", "--route", "POST /users/:id=api.createUser", "--route", "GET /users/:id=api.getUser"]);
    shadow(work, &["promote", "prod"]);
    let keep = work.join("app-keep");
    let other = work.join("d");
    let both = ["serve", "prod", "--port", "0", "--data", other.to_str().unwrap(), "--keep", keep.to_str().unwrap()];
    let (code, out) = shadow_status(work, &both, None);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("not both"), "{out}");
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1"])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env_remove("SHADOW_DATA")
        .env("SHADOW_KEEP", &keep)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let base = format!("http://127.0.0.1:{port}");
    let c = reqwest::Client::new();
    assert_eq!(c.post(format!("{base}/users/1")).body("Grace").send().await.unwrap().text().await.unwrap(), "created 1");
    assert_eq!(c.get(format!("{base}/users/1")).send().await.unwrap().text().await.unwrap(), "Hello, Grace!");
    let h = c.get(format!("{base}/.well-known/shadow/health")).send().await.unwrap().text().await.unwrap();
    assert!(h.contains("\"reachable\":true"), "{h}");
    let _ = child.kill();
    let _ = child.wait();
    let files = |dir: &Path| -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                if e.path().is_dir() { stack.push(e.path()) } else { out.push(e.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/")) }
            }
        }
        out
    };
    let kept = files(&keep);
    assert!(kept.iter().any(|f| f.contains("kept/refs/env/prod") || f.contains("kept%2Frefs")), "{kept:?}");
    assert!(!kept.iter().any(|f| f.starts_with("data/")), "{kept:?}");
    assert!(files(&work.join(".shadow/store")).iter().any(|f| f.starts_with("data/")));
}

/// `--data-lease`: the server holds a lease on its data store and answers reads from memory, so
/// nothing else may write there while it runs (a `shadow call --data-lease` is refused), and it
/// gives the lease up when it stops, so the next writer needn't wait for it to run out.
#[cfg(unix)]
#[tokio::test]
async fn a_server_with_a_data_lease_is_its_stores_only_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let (work, data) = (tmp.path().join("app"), tmp.path().join("app-data"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("todos.shd"), TODOS_KV).unwrap();
    shadow(&work, &["init"]);
    shadow(&work, &["edit", "todos.shd"]);
    shadow(&work, &["env", "create", "prod", "--grant", "Db", "--route", "POST /todos/:id=todos.add"]);
    shadow(&work, &["promote", "prod"]);
    let (code, out) = shadow_status(&work, &["serve", "prod", "--data-lease"], None);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("--data-lease goes with --data"), "{out}");
    let d = data.to_str().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1", "--data", d, "--data-lease"])
        .current_dir(&work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let c = reqwest::Client::new();
    let add = |id: &str| c.post(format!("http://127.0.0.1:{port}/todos/{id}")).body("water plants").send();
    assert_eq!(add("1").await.unwrap().text().await.unwrap(), "added 1");
    assert!(data.join("hub/lease").exists());
    // Another writer is refused while the server holds the lease; the server writes on.
    let (code, out) = shadow_status(&work, &["call", "prod", "todos.add", "2", "x", "--grant", "Db", "--data", d, "--data-lease"], None);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("lease"), "{out}");
    assert_eq!(add("2").await.unwrap().text().await.unwrap(), "added 2");
    // Stopped, it gives the lease up: the next writer goes ahead at once.
    let _ = Command::new("kill").args(["-TERM", &child.id().to_string()]).status();
    let _ = child.wait();
    let (code, out) = shadow_status(&work, &["call", "prod", "todos.add", "3", "x", "--grant", "Db", "--data", d, "--data-lease"], None);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("added 3"), "{out}");
    let (_, out) = shadow_status(&work, &["call", "prod", "todos.add", "2", "x", "--grant", "Db", "--data", d], None);
    assert!(out.contains("taken"), "the server's write landed in the store: {out}");
}

/// `--request-memory` bounds what a request holds, not what passes through it: an upload several
/// times that size is saved in the data folder and sent back, and read in parts by a program.
#[tokio::test]
async fn an_upload_may_be_larger_than_a_requests_memory() {
    const APP: &str = r#"
fn up.save(req: Request): Result<Text, HttpError> / {Db, Receive} {
  let sent = Files.receive(req)?;
  Ok(Text.join(List.map(Request.files(sent), fn(f: Upload) => "${f.filename} ${f.size} ${f.sha256}"), "\n"))
}
fn up.size(req: Request): Result<Int, HttpError> / {Receive} { Request.readStream(req, 0, fn(n: Int, part: Bytes) => Continue(n + Bytes.size(part))) }
fn up.file(req: Request): Response { Response.file(Option.withDefault(Request.param(req, "h"), ""), "video/mp4") }
fn up.router(): Router {
  Router.all([
    Router.limit(Router.routes([Route.post("/save", up.save), Route.post("/size", up.size)]), Limits { body: 1073741824 }),
    Router.routes([Route.get("/files/:h", up.file)]),
  ])
}
"#;
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("app.shd"), APP).unwrap();
    shadow(work, &["init"]);
    shadow(work, &["edit", "app.shd"]);
    shadow(work, &["env", "create", "prod", "--grant", "Db", "--router", "up.router"]);
    shadow(work, &["promote", "prod"]);
    let data = work.join("app-data");
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1", "--request-memory", "16", "--data", data.to_str().unwrap()])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let log = std::thread::spawn(move || lines.map_while(Result::ok).collect::<Vec<_>>().join("\n"));
    let base = format!("http://127.0.0.1:{port}");
    let c = reqwest::Client::new();

    // One large file, then several that are each kept as one object.
    let files: Vec<Vec<u8>> = [50, 3, 3, 3, 3, 3, 3].iter().enumerate().map(|(i, mib)| vec![i as u8 + 1; mib * 1024 * 1024]).collect();
    let mut form = vec![];
    for (i, f) in files.iter().enumerate() {
        form.extend(format!("--edge\r\nContent-Disposition: form-data; name=\"f\"; filename=\"{i}\"\r\n\r\n").into_bytes());
        form.extend_from_slice(f);
        form.extend_from_slice(b"\r\n");
    }
    form.extend_from_slice(b"--edge--\r\n");
    let r = c.post(format!("{base}/save")).header("content-type", "multipart/form-data; boundary=edge").body(form).send().await.unwrap();
    let saved = (r.status().as_u16(), r.text().await.unwrap());
    let sent = c.post(format!("{base}/size")).body(files[0].clone()).send().await.unwrap().text().await.unwrap();
    let want: Vec<String> = files.iter().enumerate().map(|(i, f)| format!("{i} {} {}", f.len(), shadow_core::asset::sha256_hex(f))).collect();
    let mut back = vec![];
    for line in &want {
        let sha = line.rsplit(' ').next().unwrap();
        back.push(c.get(format!("{base}/files/{sha}")).send().await.unwrap().bytes().await.unwrap());
    }
    let _ = child.kill();
    let _ = child.wait();
    let log = log.join().unwrap();
    assert_eq!(saved, (200, want.join("\n")), "{log}");
    assert_eq!(sent, files[0].len().to_string(), "{log}");
    assert!(back.iter().zip(&files).all(|(a, b)| a == b), "{log}");
}

/// What a request took goes back to the system soon after it, also when nobody asks for anything
/// more. And a server takes no huge pages, of which it would seldom use all.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_quiet_server_gives_its_memory_back() {
    const APP: &str = r#"
fn long(_i: Int): Text { Text.repeat(Text.repeat("x", 1000), 10000) }
fn hold(id: Text): Text { "${List.length(List.map(List.range(0, Option.withDefault(Text.toInt(id), 0)), long))}" }
"#;
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("app.shd"), APP).unwrap();
    shadow(work, &["init"]);
    shadow(work, &["edit", "app.shd"]);
    shadow(work, &["env", "create", "prod", "--route", "GET /:id=hold"]);
    shadow(work, &["promote", "prod"]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1"])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix("serving prod on http://localhost:") {
            break p.trim().to_string();
        }
    };
    let (c, status) = (reqwest::Client::new(), format!("/proc/{}/status", child.id()));
    // Resident memory now, and the most there was, in MB.
    let mb = |what: &str| -> u64 {
        let all = std::fs::read_to_string(&status).unwrap();
        let line = all.lines().find_map(|l| l.strip_prefix(what)).unwrap();
        line.trim().trim_end_matches(" kB").parse::<u64>().unwrap() / 1024
    };
    // A request that holds so many texts of 10 MB.
    let hold = async |texts: u32| c.get(format!("http://127.0.0.1:{port}/{texts}")).send().await.unwrap().text().await.unwrap();
    assert_eq!(hold(0).await, "0");
    let before = mb("VmRSS:");
    assert_eq!(hold(8).await, "8");
    let most = mb("VmHWM:");
    let mut after = mb("VmRSS:");
    for _ in 0..100 {
        if after < before + 20 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        after = mb("VmRSS:");
    }
    let process = std::fs::read_to_string(&status).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(process.contains("THP_enabled:\t0"), "{process}");
    assert!(most > before + 60, "the request took no memory: {before} MB before it, at most {most}");
    assert!(after < before + 20, "{before} MB before the request, {after} MB ten seconds after it");
}
