//! What `shadow serve` writes to stderr: lines with a time and a level for people, and with
//! `--log json` nothing but JSON, so that whatever collects logs can read all of it. And what
//! `shadow run` shows of what a function logs.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

const APP: &str = r#"type At = { by: Int }
fn share(by: Int): Int { 10 / by }
fn home(at: Path<At>): Response / {Log} {
  Log.info("by ${at.value.by}\nand more");
  Response.ok("${share(at.value.by)}")
}
fn halve(n: Int): Int / {Log} {
  Log.info("a half");
  Log.warnWith("of what?", Json.object(["n", "who"], [Json.from(n), Json.from("Ann Lee")]));
  share(n)
}
"#;

fn shadow(work: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").env_remove("SHADOW_LOG");
    c
}

/// The exit code of a command that ends, and what it said on stderr.
fn ends(mut c: Command) -> (Option<i32>, String) {
    let o = c.output().unwrap();
    (o.status.code(), String::from_utf8(o.stderr).unwrap())
}

fn project(work: &Path) {
    std::fs::write(work.join("app.shd"), APP).unwrap();
    let made = ["init --no-std --no-agents --no-dev", "edit app.shd", "env create live --grant Log --route|GET /:by=home", "promote live"];
    for line in made {
        let (command, route) = line.split_once('|').map_or((line, None), |(c, r)| (c, Some(r)));
        let args: Vec<&str> = command.split(' ').chain(route).collect();
        let (code, said) = ends(shadow(work, &args));
        assert_eq!(code, Some(0), "{line}: {said}");
    }
}

/// What a server says until it has answered two requests, of which the second one fails.
async fn served(work: &Path, more: &[&str]) -> Vec<String> {
    let args = [&["serve", "live", "--port", "0", "--host", "127.0.0.1"], more].concat();
    let mut child = shadow(work, &args).stderr(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines().map(Result::unwrap);
    let mut said = vec![];
    let port = loop {
        said.push(lines.next().unwrap_or_else(|| panic!("it ended: {said:?}")));
        if let Some((_, port)) = said.last().unwrap().split_once("serving live on http://localhost:") {
            break port.trim_end_matches(['"', '}']).to_string();
        }
    };
    for (by, status) in [(2, 200), (0, 500)] {
        let r = reqwest::get(format!("http://127.0.0.1:{port}/{by}")).await.unwrap();
        assert_eq!(r.status().as_u16(), status);
    }
    child.kill().unwrap();
    child.wait().unwrap();
    said.extend(lines);
    said
}

#[tokio::test]
async fn people_read_when_it_was_and_how_bad() {
    let work = tempfile::tempdir().unwrap();
    project(work.path());
    let said = served(work.path(), &[]).await.join("\n");
    // What differs from run to run.
    let mask = |s: &str, what: &str, with: &str| regex::Regex::new(what).unwrap().replace_all(s, with).into_owned();
    let said = mask(&said, r"(?m)^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z ", "TIME ");
    let said = mask(&mask(&said, r"error \d{14}-\w+, #\w+", "error ID, #DEF"), r"(sqlite:|localhost:)\S+", "$1..");
    let want = "tables of live live in sqlite:..
serving live on http://localhost:..
TIME INFO  [live] by 2
  and more
TIME INFO  [live] by 0
  and more
TIME ERROR live: GET /:by failed (error ID, #DEF): division by zero
  in `share`, line 2: `10 / by`
  called from `home`, line 3: `share(at.value.by)`";
    assert_eq!(said, want);
}

#[tokio::test]
async fn programs_read_json_alone() {
    let work = tempfile::tempdir().unwrap();
    project(work.path());
    let said = served(work.path(), &["--log", "json"]).await;
    let lines: Vec<Value> = said.iter().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"))).collect();
    let of = |field: &str| lines.iter().map(|l| l[field].clone()).collect::<Vec<_>>();
    assert_eq!(of("level"), ["info", "info", "info", "info", "error"]);
    assert_eq!(of("by"), ["server", "server", "app", "app", "server"]);
    assert_eq!(of("env"), ["live"; 5]);
    let text = |i: usize, field: &str| lines[i][field].as_str().unwrap_or_default().to_string();
    assert!((0..5).all(|i| text(i, "time").len() == "2026-12-23T18:05:12.345Z".len()), "{said:?}");
    assert!(text(0, "message").starts_with("tables of live live in sqlite:"), "{said:?}");
    assert_eq!(text(2, "message"), "by 2\nand more");
    assert_eq!((text(4, "message"), text(4, "route")), ("GET /:by failed: division by zero".into(), "GET /:by".into()));
    let at = |def: &str, line: i32, col: i32, code: &str| json!({ "def": def, "line": line, "col": col, "code": code });
    assert_eq!(lines[4]["at"], json!([at("share", 2, 3, "10 / by"), at("home", 3, 18, "share(at.value.by)")]));

    // Why it can't start is a line of the log as well.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    for (args, why, help) in [
        (vec!["serve", "live", "--host", "127.0.0.1", "--port", &port], format!("could not listen on port {port}: "), false),
        (vec!["serve", "love"], "no environment love".into(), true),
    ] {
        let mut c = shadow(work.path(), &args);
        c.env("SHADOW_LOG", "json");
        let (code, said) = ends(c);
        let line: Value = serde_json::from_str(&said).unwrap_or_else(|e| panic!("{e}: {said}"));
        assert_eq!((code, &line["level"], &line["by"]), (Some(1), &json!("error"), &json!("server")), "{said}");
        assert!(line["message"].as_str().unwrap().starts_with(&why) && line["help"].is_array() == help, "{said}");
    }
    let (code, said) = ends(shadow(work.path(), &["serve", "live", "--log", "xml"]));
    assert!(code == Some(1) && said.contains("a server doesn't write its log as `xml`"), "{said}");
}

#[test]
fn whoever_runs_a_function_sees_what_it_logs() {
    let work = tempfile::tempdir().unwrap();
    project(work.path());
    let run = |args: &[&str]| {
        let o = shadow(work.path(), &[&["run", "halve"], args].concat()).output().unwrap();
        (String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap())
    };
    let logged = |n: i32| format!("a half\nWARN  of what? n={n} who=\"Ann Lee\"\n");
    assert_eq!(run(&["5"]), ("2\n".into(), logged(5)));
    // Also if it fails.
    let (value, said) = run(&["0"]);
    assert!(value.is_empty() && said.starts_with(&(logged(0) + "error")) && said.contains("division by zero"), "{said}");
    // A program has them among the effects.
    let (json, said) = run(&["5", "--json"]);
    let effects = serde_json::from_str::<Value>(&json).unwrap()["effects"].clone();
    assert_eq!((effects[0]["op"].as_str(), effects[1]["op"].as_str(), said.as_str()), (Some("Log.info"), Some("Log.warnWith"), ""), "{json}");
}
