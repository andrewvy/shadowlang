//! `shadow serve --db`: typed tables in SQLite, served by one server after another. Each
//! migrates what the one before wrote, up through a migration and back down on rollback.

use shadow_deploy::look::Look;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const V1: &str = r#"type Link = { url: Text, hits: Int }
table links: Table<Text, Link>
fn add(code: Text, url: Text): Bool / {Db} { Table.insert(links, code, Link { url: url, hits: 0 }) }
fn get(code: Text): Option<Link> / {Db} { Table.get(links, code) }
"#;

const V2: &str = r#"type Link = { url: Text, hits: Int, title: Text }
fn linkFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: "" } }
fn linkToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: l.hits } }
table links: Table<Text, Link> { from LinkV1 up linkFromV1 down linkToV1 }
fn add(code: Text, url: Text): Bool / {Db} { Table.insert(links, code, Link { url: url, hits: 0, title: "new" }) }
fn get(code: Text): Option<Link> / {Db} { Table.get(links, code) }
"#;

fn run(work: &Path, args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output().unwrap()
}

fn shadow(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

/// A running server and what it has logged.
pub struct Srv {
    child: Child,
    base: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Srv {
    fn start(work: &Path, db: &str) -> Srv {
        Srv::of("dev", work, db)
    }

    pub fn of(env: &str, work: &Path, db: &str) -> Srv {
        Srv::with(env, work, db, &[])
    }

    /// One that is started with more options.
    pub fn with(env: &str, work: &Path, db: &str, more: &[String]) -> Srv {
        let port = crate::ports::free_ports(1).to_string();
        let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
            .args(["serve", env, "--port", &port, "--host", "127.0.0.1", "--db", db])
            .args(more)
            .current_dir(work)
            .env("SHADOW_HOME", work.join(".shadow"))
            .env("NO_COLOR", "1")
            .env_remove("SHADOW_DB")
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let log = Arc::new(Mutex::new(vec![]));
        loop {
            let l = lines.next().expect("the server says where it listens").unwrap();
            let ready = l.starts_with(&format!("serving {env} on "));
            log.lock().unwrap().push(l);
            if ready {
                break;
            }
        }
        // Keep reading its log so it never blocks on a full pipe.
        let l2 = log.clone();
        std::thread::spawn(move || {
            for l in lines.map_while(Result::ok) {
                l2.lock().unwrap().push(l);
            }
        });
        Srv { child, base: format!("http://127.0.0.1:{port}"), log }
    }

    /// The address of a page.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub async fn get(&self, path: &str) -> String {
        reqwest::get(format!("{}{path}", self.base)).await.unwrap().text().await.unwrap()
    }

    /// What it answers once it serves the version the environment just went to. It says what it did
    /// to the tables a moment before that, while its older version still answers.
    async fn soon(&self, path: &str, want: serde_json::Value) {
        for _ in 0..250 {
            if json(&self.get(path).await) == want {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(json(&self.get(path).await), want);
    }

    async fn post(&self, path: &str, body: &str) -> String {
        reqwest::Client::new().post(format!("{}{path}", self.base)).body(body.to_string()).send().await.unwrap().text().await.unwrap()
    }

    pub fn logged(&self, what: &str) -> bool {
        self.log.lock().unwrap().iter().any(|l| l.contains(what))
    }

    pub fn stop(mut self) -> Vec<String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.log.lock().unwrap().clone()
    }
}

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn serves_tables_from_sqlite_and_migrates_them_between_servers() {
    let tmp = tempfile::tempdir().unwrap();
    let db = format!("sqlite:{}", tmp.path().join("app.db").display());
    between_servers(tmp.path(), &db, "sqlite").await;
}

/// A new database in Postgres, when SHADOW_TEST_POSTGRES=host:port names a server with a role
/// `trusty` that signs in without a password and may create databases.
pub fn postgres() -> Option<String> {
    let Ok(addr) = std::env::var("SHADOW_TEST_POSTGRES") else {
        eprintln!("skipped: set SHADOW_TEST_POSTGRES=host:port to run against a Postgres server");
        return None;
    };
    let name = format!("shadow_cli_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros());
    let drivers = [&shadow_db_postgres::DRIVER];
    let admin = shadow_db::open_database(&format!("postgres://trusty@{addr}/trusty?sslmode=disable"), &drivers, None, None).unwrap();
    admin.connect().unwrap().inspect(&format!("CREATE DATABASE {name}")).unwrap();
    admin.close().unwrap();
    Some(format!("postgres://trusty@{addr}/{name}?sslmode=disable"))
}

/// The same on Postgres, through the driver written in Shadowlang.
#[tokio::test(flavor = "multi_thread")]
async fn serves_tables_from_postgres_and_migrates_them_between_servers() {
    let Some(db) = postgres() else { return };
    let tmp = tempfile::tempdir().unwrap();
    between_servers(tmp.path(), &db, "postgres").await;
}

/// The first version, but that no two links may have the same address.
const UNIQUE: &str = r#"type Plan = { rule: Text, paths: List<List<Text>> }
fn unique(path: List<Text>): TableRule<Text, Link> { TableRule { plan: Json.from(Plan { rule: "unique", paths: [path] }), tables: [] } }
#[unique(["url"])]
table links: Table<Text, Link>
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_promote_ends_with_an_error_if_the_server_cannot_change_the_tables() {
    let tmp = tempfile::tempdir().unwrap();
    let (work, db) = (tmp.path(), format!("sqlite:{}", tmp.path().join("app.db").display()));
    std::fs::write(work.join("v1.shd"), V1).unwrap();
    std::fs::write(work.join("unique.shd"), UNIQUE).unwrap();
    shadow(work, &["init"]);
    shadow(work, &["edit", "v1.shd"]);
    shadow(work, &["env", "create", "live", "--grant", "Db", "--route", "POST /l/:code=add", "--route", "GET /l/:code=get"]);
    shadow(work, &["promote", "live"]);
    let version = || json(&shadow(work, &["env", "show", "live", "--json"]))["ns"].as_str().unwrap().to_string();
    let (v1, name) = (version(), |ns: &str| Look::default().version(ns));
    let s = Srv::of("live", work, &db);
    for code in ["x", "y"] {
        assert_eq!(s.post(&format!("/l/{code}"), "https://same").await, "true");
    }

    shadow(work, &["edit", "unique.shd"]);
    let ends = |args: &[&str]| {
        let o = run(work, args);
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let (code, said) = ends(&["promote", "live"]);
    let why = "table links: 2 rows have the same `url` as another row, and the new version says that no two may";
    // The server says itself what becomes of the rule.
    let all = format!(
        "✓ live is now {}\n  + Add Plan and unique, change links\n  ~ POST /l/:code, GET /l/:code run changed code\n  no tests\n  \
         the server stays on {}: {why}\n  Once that is put right, it goes on by itself. To take the change back: shadow rollback live\n",
        name(&version()),
        name(&v1)
    );
    assert_eq!((code, said), (Some(1), all));
    assert_eq!(json(&s.get("/l/x").await), serde_json::json!({ "url": "https://same", "hits": 0 }));

    // The tables never left the version that it goes back to.
    assert_eq!(ends(&["rollback", "live"]), (Some(0), format!("✓ live is back on {}\n  - Add Plan and unique, change links\n", name(&v1))));
    let (code, said) = ends(&["forward", "live", "--json"]);
    assert_eq!((code, &json(&said)["stays"]), (Some(1), &serde_json::json!([{ "on": v1, "why": why }])));
    s.stop();
}

/// The first version, but that the address of a link is the key of an owner.
const OWNED: &str = r#"type Owner = { name: Text }
table owners: Table<Text, Owner>
type Plan = { rule: Text, paths: List<List<Text>> }
fn references<e>(path: List<Text>, to: Table<Text, Owner, {e}>): TableRule<Text, Link> {
  TableRule { plan: Json.from(Plan { rule: "references", paths: [path] }), tables: [Table.ref(to)] }
}
fn join(name: Text): Bool / {Db} { Table.insert(owners, name, Owner { name: name }) }
#[references(["url"], owners)]
table links: Table<Text, Link>
"#;

/// No server has made the tables yet, and the function that is called doesn't use `owners` itself.
#[test]
fn a_call_makes_the_table_that_a_rule_names() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("links.shd"), [V1, OWNED].concat().replacen("table links: Table<Text, Link>\n", "", 1)).unwrap();
    shadow(work, &["init", "--no-std"]);
    shadow(work, &["edit", "links.shd"]);
    shadow(work, &["env", "create", "live", "--grant", "Db", "--route", "GET /l/:code=get"]);
    shadow(work, &["promote", "live"]);
    let call = |args: &[&str]| run(work, &[&["call", "live"], args, &["--grant", "Db"]].concat());
    let refused = call(&["add", "a", "me"]);
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success() && said.contains("the table links can't take a row whose `url` doesn't exist"), "{said}");
    for args in [["join", "me"].as_slice(), &["add", "a", "me"]] {
        assert_eq!(String::from_utf8_lossy(&call(args).stdout).trim(), "true", "{args:?}");
    }
}

/// What a version adds to a row has no place in rows that no server has moved to it yet.
#[test]
fn a_call_waits_for_the_server_that_moves_the_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    let db = format!("sqlite:{}", work.join("app.db").display());
    std::fs::write(work.join("v1.shd"), V1).unwrap();
    std::fs::write(work.join("v2.shd"), V2).unwrap();
    shadow(work, &["init", "--no-std"]);
    shadow(work, &["edit", "v1.shd"]);
    shadow(work, &["env", "create", "live", "--grant", "Db", "--route", "POST /l/:code=add", "--route", "GET /l/:code=get"]);
    shadow(work, &["promote", "live"]);
    let call = |args: &[&str]| run(work, &[&["call", "live"], args, &["--grant", "Db", "--db", &db]].concat());
    assert!(call(&["add", "x", "https://x"]).status.success());
    shadow(work, &["rename", "Link", "LinkV1"]);
    shadow(work, &["edit", "v2.shd"]);
    shadow(work, &["promote", "live"]);
    let o = call(&["add", "y", "https://y"]);
    let said = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && said.contains("the rows of table links are not yet as the version that live serves has them"), "{said}");
    assert!(said.contains("help: a server moves them when it starts: `shadow serve live`"), "{said}");

    Srv::of("live", work, &db).stop();
    assert!(call(&["add", "y", "https://y"]).status.success());
    let titles = ["x", "y"].map(|code| json(&String::from_utf8_lossy(&call(&["get", code]).stdout))["title"].clone());
    assert_eq!(titles, [serde_json::json!(""), serde_json::json!("new")]);
}

async fn between_servers(work: &Path, db: &str, engine: &str) {
    std::fs::write(work.join("v1.shd"), V1).unwrap();
    std::fs::write(work.join("v2.shd"), V2).unwrap();
    shadow(work, &["init"]);
    shadow(work, &["edit", "v1.shd"]);
    shadow(work, &["env", "set", "dev", "--route", "POST /l/:code=add", "--route", "GET /l/:code=get"]);
    shadow(work, &["promote"]);

    // The first server creates the table and writes a row.
    let s = Srv::start(work, db);
    assert_eq!(s.post("/l/x", "https://x").await, "true");
    assert_eq!(s.post("/l/x", "https://again").await, "false");
    assert!(s.logged("table links created as"), "{:?}", s.stop());
    let log = s.stop();
    assert!(log.iter().any(|l| l.starts_with(&format!("tables of dev live in {engine}:"))), "{log:?}");

    // A new row shape with migrations: the next server migrates the table.
    shadow(work, &["rename", "Link", "LinkV1"]);
    shadow(work, &["edit", "v2.shd"]);
    shadow(work, &["promote"]);
    let s = Srv::start(work, db);
    assert_eq!(json(&s.get("/l/x").await), serde_json::json!({ "url": "https://x", "hits": 0, "title": "" }));
    assert_eq!(s.post("/l/y", "https://y").await, "true");
    assert!(s.logged("table links migrated from"), "{:?}", s.stop());
    s.stop();

    // A fresh server reads what was migrated.
    let s = Srv::start(work, db);
    assert_eq!(json(&s.get("/l/y").await), serde_json::json!({ "url": "https://y", "hits": 0, "title": "new" }));

    // Roll back: the table goes back down through `down`, and the title that has no room for is kept.
    let said = shadow(work, &["rollback", "dev"]);
    assert!(said.contains("table links: 2 rows moved back to the earlier Link"), "{said}");
    assert!(said.contains("; 1 had fields it has no room for (title), kept for `shadow forward dev`"), "{said}");
    s.soon("/l/y", serde_json::json!({ "url": "https://y", "hits": 0 })).await;
    assert!(s.logged("(2 rows, 1 with fields kept for the way back)"), "{:?}", s.stop());
    s.stop();
    let s = Srv::start(work, db);
    assert_eq!(json(&s.get("/l/x").await), serde_json::json!({ "url": "https://x", "hits": 0 }));

    // Forward again: the title is back.
    let said = shadow(work, &["forward", "dev"]);
    assert!(said.contains("table links: 2 rows moved to the new Link") && said.contains("; 1 got its kept fields back"), "{said}");
    s.soon("/l/y", serde_json::json!({ "url": "https://y", "hits": 0, "title": "new" })).await;
    s.stop();

    // A database belongs to one environment.
    shadow(work, &["env", "create", "prod", "--grant", "Db", "--route", "GET /l/:code=get"]);
    let o = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--db", db])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("holds the tables of environment dev, not prod"), "{err}");

    // gc reads the rows from the database.
    let gc = shadow(work, &["gc", "dev", "--db", db]);
    assert!(gc.starts_with("dev\n  events: removed 0 old entries"), "{gc}");
}
