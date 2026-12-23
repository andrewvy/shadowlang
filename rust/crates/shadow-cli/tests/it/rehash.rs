//! `shadow store rehash` on a served app: rows written by an sh1 build are read by the
//! same app after the store moves to sh2, in the workspace's store and in an app's own one.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

const NOTES: &str = r#"type Note = { text: Text }

table notes: Table<Text, Note>

fn notes.put(id: Text, text: Text): Text / {Db} {
  if Table.insert(notes, id, Note { text: text }) { "added " ++ id } else { "taken" }
}

fn notes.read(id: Text): Text / {Db} {
  Option.withDefault(Option.map(Table.get(notes, id), fn(n: Note) => n.text), "none")
}
"#;

fn shadow(work: &Path, version: &str, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("SHADOW_HASH_VERSION", version)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

fn serve(work: &Path, version: &str, data: &Path) -> (Child, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["serve", "prod", "--port", "0", "--host", "127.0.0.1", "--data", data.to_str().unwrap()])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("SHADOW_HASH_VERSION", version)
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
    std::thread::spawn(move || for _ in lines {});
    (child, format!("http://127.0.0.1:{port}"))
}

#[tokio::test]
async fn rows_written_before_a_rehash_read_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("notes.shd"), NOTES).unwrap();
    shadow(work, "sh1", &["init"]);
    shadow(work, "sh1", &["edit", "notes.shd"]);
    shadow(work, "sh1", &["env", "create", "prod", "--grant", "Db", "--route", "POST /notes/:id=notes.put", "--route", "GET /notes/:id=notes.read"]);
    shadow(work, "sh1", &["promote", "prod"]);
    let old_put = shadow(work, "sh1", &["ls"]).lines().find(|l| l.starts_with("notes.put ")).and_then(|l| l.split_whitespace().nth(1)).unwrap().to_string();
    assert!(old_put.starts_with('#'), "{old_put}");
    let data = work.join("app-data");
    let c = reqwest::Client::new();

    let (mut child, base) = serve(work, "sh1", &data);
    assert_eq!(c.post(format!("{base}/notes/1")).body("water plants").send().await.unwrap().text().await.unwrap(), "added 1");
    let _ = child.kill();
    let _ = child.wait();

    let moved = shadow(work, "sh2", &["store", "rehash"]);
    assert!(moved.contains("env prod: "), "{moved}");
    let show = shadow(work, "sh2", &["env", "show", "prod", "--json"]);
    assert!(show.contains("\"ns\": \"sh2_"), "{show}");
    // The table's row type has a new hash; the new definition says the old tag is the same shape.
    // Read as the workspace does: a new workspace keeps its code in packs.
    let store = shadow_store::packed::packed(std::sync::Arc::new(shadow_store::DirStore::open(work.join(".shadow/store")).unwrap()));
    let mut aliased = false;
    for k in store.list("defs/sh2_").await.unwrap() {
        aliased |= store.get(&k).await.unwrap().unwrap().body.contains("\"aliases\":{\"sh1_");
    }
    assert!(aliased, "the rehashed table names its old row tag");

    let (mut child, base) = serve(work, "sh2", &data);
    let r = c.get(format!("{base}/notes/1")).send().await.unwrap();
    let ns = r.headers().get("x-shadow-ns").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    assert_eq!(r.text().await.unwrap(), "water plants", "the sh1 row reads after the rehash");
    assert!(ns.starts_with("sh2_") || ns.starts_with('#'), "{ns}");
    assert_eq!(c.post(format!("{base}/notes/2")).body("call home").send().await.unwrap().text().await.unwrap(), "added 2");
    assert_eq!(c.post(format!("{base}/notes/1")).body("again").send().await.unwrap().text().await.unwrap(), "taken");
    assert_eq!(c.get(format!("{base}/notes/2")).send().await.unwrap().text().await.unwrap(), "call home");
    let _ = child.kill();
    let _ = child.wait();

    // Old #hashes still name the code they named.
    let viewed = shadow(work, "sh2", &["view", &old_put]);
    assert!(viewed.contains("fn notes.put"), "{viewed}");
}

/// No rehash at all: the same source loaded fresh in sh2 (a new workspace, as the Hub's image
/// makes on every start) over rows an sh1 load of it wrote. The row type's hash differs between
/// the two loads, and a list of it (`List<Note>`) carries that hash inside its own; both name the
/// same shape. Before 2026-12-20 the promote refused the rows ("no migration leads from them").
#[tokio::test]
async fn rows_an_sh1_load_wrote_read_in_a_fresh_sh2_load_of_the_same_code() {
    const LOG: &str = r#"
table notes.log: Table<Text, List<Note>>

fn notes.append(id: Text, text: Text): Text / {Db} {
  let was = Option.withDefault(Table.get(notes.log, id), []);
  Table.put(notes.log, id, List.concat(was, [Note { text: text }]));
  Int.toText(List.length(was) + 1)
}
"#;
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("app-data");
    let c = reqwest::Client::new();
    let load = |name: &str, version: &str| {
        let work = tmp.path().join(name);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("notes.shd"), format!("{NOTES}{LOG}")).unwrap();
        shadow(&work, version, &["init"]);
        shadow(&work, version, &["edit", "notes.shd"]);
        let routes = ["--route", "POST /notes/:id=notes.put", "--route", "GET /notes/:id=notes.read", "--route", "POST /log/:id=notes.append"];
        shadow(&work, version, &[&["env", "create", "prod", "--grant", "Db"][..], &routes[..]].concat());
        work
    };
    let promote = |work: &Path, version: &str| {
        let o = Command::new(env!("CARGO_BIN_EXE_shadow"))
            .args(["promote", "prod", "--data", data.to_str().unwrap()])
            .current_dir(work)
            .env("SHADOW_HOME", work.join(".shadow"))
            .env("SHADOW_HASH_VERSION", version)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };

    let old = load("old", "sh1");
    assert!(promote(&old, "sh1").0);
    let (mut child, base) = serve(&old, "sh1", &data);
    assert_eq!(c.post(format!("{base}/notes/1")).body("water plants").send().await.unwrap().text().await.unwrap(), "added 1");
    assert_eq!(c.post(format!("{base}/log/a")).body("one").send().await.unwrap().text().await.unwrap(), "1");
    let _ = child.kill();
    let _ = child.wait();

    let new = load("new", "sh2");
    let (ok, out) = promote(&new, "sh2");
    assert!(ok && !out.contains("no migration leads"), "an sh2 load of the same code promotes over sh1 rows:\n{out}");
    let (mut child, base) = serve(&new, "sh2", &data);
    assert_eq!(c.get(format!("{base}/notes/1")).send().await.unwrap().text().await.unwrap(), "water plants");
    assert_eq!(c.post(format!("{base}/notes/1")).body("again").send().await.unwrap().text().await.unwrap(), "taken");
    assert_eq!(
        c.post(format!("{base}/log/a")).body("two").send().await.unwrap().text().await.unwrap(),
        "2",
        "the sh1 List<Note> row reads, and is written back in sh2"
    );
    let _ = child.kill();
    let _ = child.wait();

    // And back: the sh1 load (this build) reads what the sh2 one wrote.
    let (ok, out) = promote(&old, "sh1");
    assert!(ok, "{out}");
    let (mut child, base) = serve(&old, "sh1", &data);
    assert_eq!(c.post(format!("{base}/log/a")).body("three").send().await.unwrap().text().await.unwrap(), "3");
    let _ = child.kill();
    let _ = child.wait();

    // A different shape under the same name is still refused: only identical content passes.
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("notes.shd"),
        format!("{NOTES}{LOG}").replace("{ text: Text }", "{ text: Text, done: Bool }").replace("Note { text: text }", "Note { text: text, done: false }"),
    )
    .unwrap();
    shadow(&other, "sh2", &["init"]);
    shadow(&other, "sh2", &["edit", "notes.shd"]);
    shadow(&other, "sh2", &["env", "create", "prod", "--grant", "Db", "--route", "GET /notes/:id=notes.read"]);
    let (ok, out) = promote(&other, "sh2");
    assert!(!ok && out.contains("no migration leads"), "{out}");
}
