//! The language server: shadow:// URIs,
//! the server as an editor drives it, a server on an empty store, and the controls.
//! The server runs in this process over an in-memory pipe, speaking the same framing.

mod common;

use common::*;
use regex::Regex;
use serde_json::{Value, json};
use shadow_lsp::{ShadowUri, def_uri, parse_shadow_uri};

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

#[test]
fn shadow_uris_round_trip_names_and_branches() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let u = def_uri("sandbox/agent-1", "notes.add");
    assert_eq!(u, "shadow://sandbox%2Fagent-1/notes/add.shd");
    assert_eq!(parse_shadow_uri(&u), Some(ShadowUri { branch: Some("sandbox/agent-1".into()), name: Some("notes.add".into()), ..Default::default() }));
    assert_eq!(
        parse_shadow_uri("shadow://main/notes/"),
        Some(ShadowUri { branch: Some("main".into()), dir: Some(vec!["notes".into()]), ..Default::default() })
    );
    assert_eq!(
        parse_shadow_uri("shadow://~ns/sh1_ab/notes/Note.shd"),
        Some(ShadowUri { ns: Some("sh1_ab".into()), name: Some("notes.Note".into()), ..Default::default() })
    );
    assert_eq!(parse_shadow_uri("file:///tmp/x.shd"), None);
}

#[test]
fn language_server_definition_references_hover_search_diagnostics_and_guarded_save() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    big_stack(language_server_definition_references_hover_search_diagnostics_and_guarded_save_body);
}

async fn language_server_definition_references_hover_search_diagnostics_and_guarded_save_body() {
    let home = tempfile::tempdir().unwrap();
    let mut ws = notes_workspace(home.path()).await;
    let mut c = Client::in_process(home.path(), "human:morgan", None);
    let init = c.request("initialize", json!({ "capabilities": {} })).await;
    assert_eq!(init["capabilities"]["definitionProvider"], true);
    c.notify("initialized", json!({})).await;

    // A virtual document for one definition.
    let show_uri = "shadow://main/notes/show.shd";
    let show = c.request("shadow/read", json!({ "uri": show_uri })).await["text"].as_str().unwrap().to_string();
    assert!(re(r"^//@ notes\.show sh1_\w+\nfn notes\.show\(id: Text\): Text / \{Db\} \{").is_match(&show), "{show}");
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": show_uri, "languageId": "shadowlang", "version": 1, "text": show } })).await;
    assert_eq!(c.diagnostics(show_uri).await, Vec::<Value>::new());

    // Go to definition: exact, by hash, into another virtual document.
    let def = c.request("textDocument/definition", json!({ "textDocument": { "uri": show_uri }, "position": at(&show, "notes.get(", 0) })).await;
    assert_eq!(def["uri"], "shadow://main/notes/get.shd");
    assert_eq!(def["range"]["start"], json!({ "line": 1, "character": 3 }));

    // Hover: signature, hash, callers and where it is live.
    let hover = c.request("textDocument/hover", json!({ "textDocument": { "uri": show_uri }, "position": at(&show, "notes.get(", 0) })).await;
    let v = hover["contents"]["value"].as_str().unwrap();
    assert!(v.contains("notes.get : fn(Text) -> Option<Note> / {Db}"), "{v}");
    assert!(v.contains("1 caller: notes.show"), "{v}");
    assert!(v.contains("live in prod (GET /notes/:id)"), "{v}");
    let get_text = c.request("shadow/read", json!({ "uri": "shadow://main/notes/get.shd" })).await["text"].as_str().unwrap().to_string();
    let get_lines: Vec<&str> = get_text.split('\n').collect();
    let db_line = get_lines.iter().position(|l| l.contains("Db.get")).unwrap();
    let bhover = c
        .request("textDocument/hover", json!({ "textDocument": { "uri": "shadow://main/notes/get.shd" }, "position": { "line": db_line, "character": get_lines[db_line].find("Db.get").unwrap() + 1 } }))
        .await;
    assert!(bhover["contents"]["value"].as_str().unwrap().contains("effect **Db**"), "{bhover}");

    // A local variable that shares a name with nothing is not a reference; `n.body` is a field.
    assert_eq!(c.request("textDocument/definition", json!({ "textDocument": { "uri": show_uri }, "position": at(&show, "n.body", 0) })).await, Value::Null);

    // Find references from the declaration of greet: exact sites in the callers' documents.
    let greet_uri = "shadow://main/greet.shd";
    let greet = c.request("shadow/read", json!({ "uri": greet_uri })).await["text"].as_str().unwrap().to_string();
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": greet_uri, "languageId": "shadowlang", "version": 1, "text": greet } })).await;
    let refs = c
        .request(
            "textDocument/references",
            json!({ "textDocument": { "uri": greet_uri }, "position": { "line": 1, "character": 4 }, "context": { "includeDeclaration": false } }),
        )
        .await;
    let mut uris: Vec<String> = refs.as_array().unwrap().iter().map(|r| r["uri"].as_str().unwrap().to_string()).collect();
    uris.sort();
    assert_eq!(uris, ["shadow://main/api/getUser.shd", "shadow://main/api/hello.shd", "shadow://main/greetsByName.shd"]);
    let hello = c.request("shadow/read", json!({ "uri": "shadow://main/api/hello.shd" })).await["text"].as_str().unwrap().to_string();
    let site = &refs.as_array().unwrap().iter().find(|r| r["uri"].as_str().unwrap().ends_with("hello.shd")).unwrap()["range"];
    let hl: Vec<&str> = hello.split('\n').collect();
    let line = hl[site["start"]["line"].as_u64().unwrap() as usize];
    assert_eq!(&line[site["start"]["character"].as_u64().unwrap() as usize..site["end"]["character"].as_u64().unwrap() as usize], "greet");

    // Workspace symbols: the same one search box.
    let by_type = c.request("workspace/symbol", json!({ "query": ": Text -> Option<Note>" })).await;
    assert_eq!(by_type[0]["name"], "notes.get");
    let by_effect = c.request("workspace/symbol", json!({ "query": "!Net" })).await;
    assert_eq!(by_effect.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect::<Vec<_>>(), ["billing.charge", "shop.checkout"]);
    let by_route = c.request("shadow/find", json!({ "query": "GET /notes/1" })).await;
    assert_eq!(by_route["items"][0]["name"], "notes.show");
    assert_eq!(strs(&by_route["items"][0]["reaches"]), ["notes.get", "notes.show"]);

    // Code lens: callers and where it is live. Code and tests are kept apart.
    let lenses = c.request("textDocument/codeLens", json!({ "textDocument": { "uri": greet_uri } })).await;
    let titles: Vec<&str> = lenses.as_array().unwrap().iter().take(3).map(|l| l["command"]["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["2 callers", "2 tests", "live: prod GET /hello/:name, GET /users/:id"]);
    assert_eq!(lenses[1]["command"]["arguments"][0], "greet");
    assert_eq!(strs(&lenses[1]["command"]["arguments"][1]), ["createThenGet", "greetsByName"]);
    let test_uri = "shadow://main/greetsByName.shd";
    let ttext = c.request("shadow/read", json!({ "uri": test_uri })).await["text"].clone();
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": test_uri, "languageId": "shadowlang", "version": 1, "text": ttext } })).await;
    let tlens = c.request("textDocument/codeLens", json!({ "textDocument": { "uri": test_uri } })).await;
    let titles: Vec<&str> = tlens.as_array().unwrap().iter().take(2).map(|l| l["command"]["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["✓ passes", "tests greet"]);
    // The tree lists code and tests separately.
    let code_top = c.request("shadow/list", json!({ "uri": "shadow://main/", "filter": "code" })).await;
    let test_top = c.request("shadow/list", json!({ "uri": "shadow://main/", "filter": "tests" })).await;
    let names = |v: &Value| v.as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(names(&code_top).contains(&"greet.shd".into()) && !names(&code_top).contains(&"greetsByName.shd".into()));
    assert_eq!(names(&test_top), ["createThenGet.shd", "greetsByName.shd"]);
    let ghover = c.request("textDocument/hover", json!({ "textDocument": { "uri": greet_uri }, "position": { "line": 1, "character": 4 } })).await;
    assert!(ghover["contents"]["value"].as_str().unwrap().contains("2 callers: api.getUser, api.hello · tested by 2: createThenGet, greetsByName"), "{ghover}");

    // Diagnostics while typing are a dry run.
    let typo = show.replace("\"no note \" ++ id", "\"no note \" ++ idd");
    c.notify("textDocument/didChange", json!({ "textDocument": { "uri": show_uri, "version": 2 }, "contentChanges": [{ "text": typo }] })).await;
    let diags = c.diagnostics(show_uri).await;
    let msg = diags[0]["message"].as_str().unwrap();
    assert!(msg.contains("unknown name `idd`"), "{msg}");
    assert!(msg.contains("similar name exists: `id`"), "{msg}");
    assert_eq!(diags[0]["range"]["start"]["line"], json!(typo.split('\n').position(|l| l.contains("idd")).unwrap()));
    // The fix in the error is offered as a quick fix that edits exactly the misspelled name.
    let fix_actions = c
        .request("textDocument/codeAction", json!({ "textDocument": { "uri": show_uri }, "range": diags[0]["range"], "context": { "diagnostics": diags } }))
        .await;
    let fix = fix_actions
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"].as_str().unwrap().contains("similar name exists"))
        .unwrap_or_else(|| panic!("{fix_actions}"));
    let edit = &fix["edit"]["changes"][show_uri][0];
    assert_eq!(edit["newText"], "id");
    assert_eq!(edit["range"], diags[0]["range"]);

    // An agent changes notes.show; the open document is now stale.
    edit_on(&mut ws, "fn notes.show(id: Text): Text / {Db} { \"?\" }", "agent:claude", "stub show").await;
    let fixed = show.replace("\"no note \" ++ id", "\"nothing for \" ++ id");
    c.notify("textDocument/didChange", json!({ "textDocument": { "uri": show_uri, "version": 3 }, "contentChanges": [{ "text": fixed }] })).await;
    let stale = c.diagnostics(show_uri).await;
    assert_eq!(stale[0]["code"], "moved");
    assert!(re(r#"notes\.show moved under you.*agent:claude \("stub show"\)"#).is_match(stale[0]["message"].as_str().unwrap()), "{}", stale[0]);
    let actions = c
        .request("textDocument/codeAction", json!({ "textDocument": { "uri": show_uri }, "range": stale[0]["range"], "context": { "diagnostics": stale } }))
        .await;
    let heads: Vec<&str> = actions.as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap().split(':').next().unwrap()).collect();
    assert_eq!(heads, ["Take theirs", "Keep mine", "Compare"]);
    let refused = c.request("shadow/save", json!({ "uri": show_uri, "text": fixed })).await;
    assert_eq!(refused["status"], "conflict");

    // Keep mine: rebase the marker, then the save goes through as one guarded patch.
    let keep = &actions[1]["edit"]["changes"][show_uri][0];
    let kl = keep["range"]["start"]["line"].as_u64().unwrap() as usize;
    let rebased = fixed.split('\n').enumerate().map(|(i, l)| if i == kl { keep["newText"].as_str().unwrap() } else { l }).collect::<Vec<_>>().join("\n");
    let saved = c.request("shadow/save", json!({ "uri": show_uri, "text": rebased })).await;
    assert_eq!(saved["status"], "saved", "{saved}");
    let h = ws.envs.cb.ns_hash_of("main").await.unwrap();
    let ns = ws.envs.cb.get_ns(&h).await.unwrap();
    assert!(ws.envs.cb.view(&ns, "notes.show").await.unwrap().contains("\"nothing for \" ++ id"));
    assert_eq!(ws.envs.cb.log("main", 1).await.unwrap()[0].patch.author, "human:morgan");

    // A workbench from a query, ready to edit.
    let wb = c.request("shadow/workbench", json!({ "query": "!Net" })).await;
    assert!(re(r"// calls Http\.send\n//@ billing\.charge sh1_").is_match(wb["text"].as_str().unwrap()), "{wb}");
    assert_eq!(wb["suggestedName"], "Net.shd");

    // A workbench file on disk saves through the same path, and its markers move.
    let file_uri = "file:///tmp/work/greet.shd";
    let fwb = c.request("shadow/workbench", json!({ "names": ["greet"] })).await["text"].as_str().unwrap().to_string();
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": file_uri, "languageId": "shadowlang", "version": 1, "text": fwb } })).await;
    assert_eq!(c.diagnostics(file_uri).await, Vec::<Value>::new());
    let edited = fwb.replace("\"Hello, \" ++ name ++ \"!\"", "\"Hello there, \" ++ name");
    let fsaved = c.request("shadow/save", json!({ "uri": file_uri, "text": edited })).await;
    assert_eq!(fsaved["status"], "saved", "{fsaved}");
    let h = ws.envs.cb.ns_hash_of("main").await.unwrap();
    let new_greet = ws.envs.cb.get_ns(&h).await.unwrap()["greet"].clone();
    let marker_line = fwb.split('\n').position(|l| l.starts_with("//@ greet")).unwrap();
    assert_eq!(fsaved["markers"], json!([{ "line": marker_line, "text": format!("//@ greet {new_greet}") }]));

    // Routes are their own section: each live route, its pinned handler and what it reaches.
    let rts = c.request("shadow/routes", json!({ "branch": "main", "env": "prod" })).await;
    let notes_route = rts.as_array().unwrap().iter().find(|r| r["route"] == "GET /notes/:id").unwrap();
    assert_eq!(notes_route["name"], "notes.show");
    assert!(notes_route["live"] == true && strs(&notes_route["reaches"]).contains(&"notes.get".into()));
    assert_eq!(c.request("shadow/routes", json!({ "branch": "main", "env": "nope" })).await, json!([]));
    // Handler files carry their routes in the code listing.
    let notes_dir = c.request("shadow/list", json!({ "uri": "shadow://main/notes/", "filter": "code" })).await;
    assert_eq!(notes_dir.as_array().unwrap().iter().find(|e| e["name"] == "show.shd").unwrap()["routes"], json!(["prod GET /notes/:id"]));
    // Controls go through the same connection.
    assert!(c.request("shadow/branches", json!({})).await.as_array().unwrap().iter().any(|b| b["name"] == "main"));
    // Unknown methods and errors answer as JSON-RPC errors.
    let unknown = c.call("shadow/nope", json!({})).await;
    assert_eq!(unknown["error"], json!({ "code": -32601, "message": "unknown method shadow/nope" }));
    let missing = c.call("shadow/read", json!({ "uri": "shadow://main/nope.shd" })).await;
    assert_eq!(missing["error"]["code"], -32603);
    assert_eq!(missing["error"]["data"]["code"], "missing");
    c.request("shutdown", Value::Null).await;
}

async fn edit_on(ws: &mut shadow_lsp::LspWorkspace, source: &str, author: &str, intent: &str) {
    edit(ws, source, author, intent).await;
}

#[test]
fn language_server_on_an_empty_store_says_what_it_did() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    big_stack(language_server_on_an_empty_store_says_what_it_did_body);
}

async fn language_server_on_an_empty_store_says_what_it_did_body() {
    // The CLI creates the empty store and passes the notice; the server shows it once the editor has connected.
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".shadow");
    drop(init(&root, "human:local").await);
    let notice = format!("Created an empty Shadowlang store at {}, with the standard library pinned as std.", root.display());
    let mut c = Client::in_process(&root, "human:local", Some(notice));
    let init = c.request("initialize", json!({ "capabilities": {} })).await;
    assert_eq!(init["capabilities"]["hoverProvider"], true);
    c.notify("initialized", json!({})).await;
    let log = c.notification("window/logMessage", None).await;
    assert_eq!(log["params"], json!({ "type": 3, "message": format!("store: {}, saving as human:local", root.display()) }));
    let shown = c.notification("window/showMessage", None).await;
    assert!(shown["params"]["message"].as_str().unwrap().contains("Created an empty Shadowlang store"));
    assert!(root.join("store").exists());
    // A new store starts with the standard library pinned, and nothing else.
    let top = c.request("shadow/list", json!({ "uri": "shadow://main/" })).await;
    assert_eq!(top.as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect::<Vec<_>>(), ["std", "std.shd"]);
    assert_eq!(c.request("workspace/symbol", json!({ "query": "zzz" })).await, json!([]));
    c.request("shutdown", Value::Null).await;
    // `exit` ends the server.
    c.notify("exit", Value::Null).await;
}

#[test]
fn controls_branches_environments_promotion_rollback_tests_and_runs() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    big_stack(controls_branches_environments_promotion_rollback_tests_and_runs_body);
}

async fn controls_branches_environments_promotion_rollback_tests_and_runs_body() {
    use shadow_lsp::control::control;
    let home = tempfile::tempdir().unwrap();
    let mut ws = init(home.path(), "human:morgan").await;
    edit(&mut ws, APP, "human:morgan", "load app").await;
    edit(&mut ws, NOTES, "human:morgan", "notes").await;
    macro_rules! call {
        ($m:expr) => {
            control(&mut ws, $m, &json!({})).await
        };
        ($m:expr, $p:expr) => {
            control(&mut ws, $m, &$p).await
        };
    }

    // Branches: fork, change on the fork, diff, history, merge back.
    let e = call!("shadow/fork", json!({ "from": "main", "to": "sandbox//tweak" })).unwrap_err();
    assert_eq!(e.text, "a branch can't be called `sandbox//tweak`");
    call!("shadow/fork", json!({ "from": "main", "to": "sandbox/tweak" })).unwrap();
    let names: Vec<String> = call!("shadow/branches").unwrap().as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap().to_string()).collect();
    assert!(names.contains(&"main".into()) && names.contains(&"sandbox/tweak".into()));
    call!("shadow/rename", json!({ "from": "notes.show", "to": "notes.view", "branch": "sandbox/tweak" })).unwrap();
    let rows = call!("shadow/diff", json!({ "a": "main", "b": "sandbox/tweak" })).unwrap();
    let ops: Vec<String> = rows.as_array().unwrap().iter().map(|r| format!("{} {}", r["op"].as_str().unwrap(), r["name"].as_str().unwrap())).collect();
    assert_eq!(ops, ["- notes.show", "+ notes.view"]);
    let log = call!("shadow/log", json!({ "branch": "sandbox/tweak" })).unwrap();
    assert!(log[0]["ops"][0].as_str().unwrap().contains("notes.show renamed to notes.view"));
    let merged = call!("shadow/merge", json!({ "from": "sandbox/tweak", "into": "main" })).unwrap();
    assert!(merged["message"].as_str().unwrap().contains("merged"));
    assert_eq!(call!("shadow/diff", json!({ "a": "main", "b": "sandbox/tweak" })).unwrap(), json!([]));

    // Environments: create, add and remove routes, change grants.
    call!("shadow/env/create", json!({ "env": "staging", "grants": "Db, Log" })).unwrap();
    call!("shadow/env/set", json!({ "env": "staging", "routes": { "GET /notes/:id": "notes.view", "GET /hello/:name": "api.hello" } })).unwrap();
    call!("shadow/env/set", json!({ "env": "staging", "removeRoutes": ["GET /hello/:name"] })).unwrap();
    let envs = call!("shadow/envs").unwrap();
    assert_eq!(envs.as_array().unwrap().iter().map(|e| e["env"].as_str().unwrap()).collect::<Vec<_>>(), ["dev", "staging"]);
    let st = envs.as_array().unwrap().iter().find(|e| e["env"] == "staging").unwrap().clone();
    assert_eq!(st["routes"].as_object().unwrap().keys().collect::<Vec<_>>(), ["GET /notes/:id"]);
    assert_eq!(st["grants"], json!(["Db", "Log"]));
    assert_eq!(st["ns"], Value::Null);

    // Check, then promote, then a change.
    let ev = call!("shadow/check", json!({ "env": "staging", "from": "main" })).unwrap();
    assert_eq!(ev["blocked"], json!([]));
    assert_eq!(call!("shadow/promote", json!({ "env": "staging", "from": "main" })).unwrap()["status"], "promoted");
    let staging_ns = |v: &Value| v.as_array().unwrap().iter().find(|e| e["env"] == "staging").unwrap()["ns"].clone();
    let first = staging_ns(&call!("shadow/envs").unwrap());
    call!("shadow/env/create", json!({ "env": "prod", "grants": ["Db", "Log", "Net"], "routes": { "GET /notes/:id": "notes.view" } })).unwrap();
    assert_eq!(call!("shadow/promote", json!({ "env": "prod", "from": "main" })).unwrap()["status"], "promoted");
    edit(&mut ws, "fn notes.view(id: Text): Text / {Db, Log} {\n  Log.info(\"view \" ++ id);\n  match notes.get(id) {\n    Some(n) => n.body,\n    None => \"no note \" ++ id,\n  }\n}", "agent:bot", "log note views").await;
    let e = call!("shadow/promote", json!({ "env": "prod", "from": "main", "approve": true })).unwrap_err();
    assert!(e.message().contains("cannot approve"));
    assert_eq!(call!("shadow/promote", json!({ "env": "prod", "from": "main" })).unwrap()["status"], "promoted");

    // Rollback moves the pointer back.
    call!("shadow/promote", json!({ "env": "staging", "from": "main" })).unwrap();
    assert_ne!(staging_ns(&call!("shadow/envs").unwrap()), first);
    call!("shadow/rollback", json!({ "env": "staging" })).unwrap();
    assert_eq!(staging_ns(&call!("shadow/envs").unwrap()), first);

    // Route changes are staged: the envs listing and the routes view say so until a promote.
    let set = call!("shadow/env/set", json!({ "env": "prod", "routes": { "GET /hi/:name": "api.hello" } })).unwrap();
    assert!(set["message"].as_str().unwrap().contains("1 route change staged, live at the next promote"), "{set}");
    let envs = call!("shadow/envs").unwrap();
    let prod = envs.as_array().unwrap().iter().find(|e| e["env"] == "prod").unwrap();
    assert_eq!(prod["staged"]["added"], json!(["GET /hi/:name"]));
    assert!(prod["entries"].get("GET /hi/:name").is_none());
    let routes = shadow_lsp::navx::routes(&mut ws.envs, "main").await.unwrap();
    let hi = routes.iter().find(|r| r["env"] == "prod" && r["route"] == "GET /hi/:name").unwrap();
    assert_eq!(hi["staged"], "added");
    assert_eq!(hi["live"], false);
    let live = call!("shadow/promote", json!({ "env": "prod", "from": "main" })).unwrap();
    assert!(live["text"].as_str().unwrap().contains("\n  + GET /hi/:name\n"), "{live}");

    // Tests and runs, with test handlers; an agent cannot approve.
    let t = call!("shadow/test", json!({ "branch": "main" })).unwrap();
    assert!(!t["results"].as_array().unwrap().is_empty() && t["results"].as_array().unwrap().iter().all(|r| r["pass"] == true), "{}", t["message"]);
    let run = call!("shadow/run", json!({ "name": "notes.add", "args": ["n1", "hi"] })).unwrap();
    assert_eq!(run["value"], "n1");
    assert_eq!(run["effects"], json!(["Db.put", "Log.info"]));
    assert!(call!("shadow/run", json!({ "name": "notes.add", "args": ["n1"] })).unwrap_err().message().contains("takes 2 argument"));
    let refused = call!("shadow/delete", json!({ "name": "billing.charge", "branch": "sandbox/tweak" }));
    let msg = refused.expect_err("deleting a definition that is still used should be refused").message();
    assert!(re("use|depend|still").is_match(&msg), "{msg}");
    ws.identity = "agent:bot".into();
    assert!(call!("shadow/promote", json!({ "env": "prod", "from": "main", "approve": true })).unwrap_err().message().contains("cannot approve"));
}

#[test]
fn files_are_looked_at_beside_the_branch_that_the_folder_is_on() {
    big_stack(files_are_looked_at_beside_the_branch_that_the_folder_is_on_body);
}

async fn files_are_looked_at_beside_the_branch_that_the_folder_is_on_body() {
    let home = tempfile::tempdir().unwrap();
    let mut ws = init(home.path(), "human:morgan").await;
    edit(&mut ws, "fn price(): Int { 5 }", "human:morgan", "price").await;
    ws.envs.cb.fork("main", "cart").await.unwrap();
    let on = |branch: &str| std::fs::write(home.path().join("config.json"), json!({ "branch": branch }).to_string()).unwrap();
    on("cart");
    let mut c = Client::in_process(home.path(), "human:morgan", None);
    c.request("initialize", json!({ "capabilities": {} })).await;
    c.notify("initialized", json!({})).await;

    let (count, total) = ("file:///work/count.shd", "file:///work/total.shd");
    let saved = c.request("shadow/save", json!({ "uri": count, "text": "fn count(): Int { 2 }\n" })).await;
    assert!(saved["message"].as_str().unwrap().starts_with("patched count on cart "), "{saved}");
    let text = "fn total(): Int { price() * count() }\n";
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": total, "languageId": "shadowlang", "version": 1, "text": text } })).await;
    assert_eq!(c.diagnostics(total).await, Vec::<Value>::new());

    // `count` isn't on main. The file is looked at again as soon as anything is asked for.
    on("main");
    c.request("workspace/symbol", json!({ "query": "price" })).await;
    let said = c.diagnostics(total).await;
    assert!(said[0]["message"].as_str().unwrap().contains("unknown name `count`"), "{said:?}");
    // A file that says which branch it is from stays with that one.
    let of_cart = format!("// Shadowlang workbench · branch cart\n\n{text}");
    c.notify("textDocument/didChange", json!({ "textDocument": { "uri": total, "version": 2 }, "contentChanges": [{ "text": of_cart }] })).await;
    assert_eq!(c.diagnostics(total).await, Vec::<Value>::new());

    // An editor that browses a branch of its own stays there.
    let mut c = Client::in_process(home.path(), "human:morgan", None);
    c.request("initialize", json!({ "capabilities": {}, "initializationOptions": { "branch": "cart" } })).await;
    c.notify("initialized", json!({})).await;
    let found = c.request("workspace/symbol", json!({ "query": "count" })).await;
    assert!(found.as_array().unwrap().iter().any(|s| s["name"] == "count"), "{found}");
}

#[test]
fn a_failed_test_says_what_was_false() {
    big_stack(a_failed_test_says_what_was_false_body);
}

async fn a_failed_test_says_what_was_false_body() {
    let home = tempfile::tempdir().unwrap();
    let mut ws = init(home.path(), "human:morgan").await;
    edit(&mut ws, "fn two(): Int { 2 }\n\ntest isThree { two() == 3 }", "human:morgan", "two").await;
    let all = shadow_lsp::control::control(&mut ws, "shadow/test", &json!({ "branch": "main" })).await.unwrap();
    let failed = all["results"].as_array().unwrap().iter().find(|r| r["name"] == "isThree").unwrap();
    assert_eq!(failed["error"], "`two() == 3` is false\n`two()` is 2");

    // Above the test there is room for the first line.
    let mut c = Client::in_process(home.path(), "human:morgan", None);
    c.request("initialize", json!({ "capabilities": {} })).await;
    c.notify("initialized", json!({})).await;
    let uri = "shadow://main/isThree.shd";
    let text = c.request("shadow/read", json!({ "uri": uri })).await["text"].clone();
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "shadowlang", "version": 1, "text": text } })).await;
    let lens = c.request("textDocument/codeLens", json!({ "textDocument": { "uri": uri } })).await;
    assert_eq!(lens[0]["command"]["title"], "✗ fails: `two() == 3` is false");
}

#[test]
fn imported_names_hover_go_to_definition_and_complete() {
    big_stack(imported_names_hover_go_to_definition_and_complete_body);
}

async fn imported_names_hover_go_to_definition_and_complete_body() {
    let home = tempfile::tempdir().unwrap();
    let mut ws = init(home.path(), "human:morgan").await;
    edit(&mut ws, "fn firstTwo(xs: List<Int>): List<Int> { std.List.take(xs, 2) }", "human:morgan", "first two").await;
    let mut c = Client::in_process(home.path(), "human:morgan", None);
    c.request("initialize", json!({ "capabilities": {} })).await;
    c.notify("initialized", json!({})).await;
    let uri = "shadow://main/firstTwo.shd";
    let stored = c.request("shadow/read", json!({ "uri": uri })).await["text"].as_str().unwrap().to_string();
    // The same definition written short, under a `use` line.
    let text = format!("use std.List\n\n{}", stored.replace("std.List.take", "List.take"));
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "shadowlang", "version": 1, "text": text } })).await;
    assert_eq!(c.diagnostics(uri).await, Vec::<Value>::new());
    let hover = c.request("textDocument/hover", json!({ "textDocument": { "uri": uri }, "position": at(&text, "List.take(", 0) })).await;
    let v = hover["contents"]["value"].as_str().unwrap_or_default();
    assert!(v.contains("std.List.take"), "{hover}");
    let def = c.request("textDocument/definition", json!({ "textDocument": { "uri": uri }, "position": at(&text, "List.take(", 0) })).await;
    assert!(def["uri"].as_str().is_some_and(|u| u.contains("take")), "{def}");
    // Completion offers the short form the `use` line makes.
    let line = text.split('\n').position(|l| l.contains("List.take(")).unwrap();
    let col = text.split('\n').nth(line).unwrap().find("List.take(").unwrap() + "List.ta".len();
    let items = c.request("textDocument/completion", json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": col } })).await;
    let labels: Vec<&str> = items["items"].as_array().unwrap().iter().filter_map(|i| i["label"].as_str()).collect();
    assert!(labels.contains(&"List.take"), "{labels:?}");
    // A buffer that holds a stored definition again isn't new.
    let plain = "file:///scratch.shd";
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": plain, "languageId": "shadowlang", "version": 1, "text": text } })).await;
    for (name, new) in [("firstTwo", false), ("firstTen", true)] {
        let text = format!("fn {name}(xs: List<Int>): List<Int> {{ std.List.take(xs, 2) }}");
        c.notify("textDocument/didChange", json!({ "textDocument": { "uri": plain, "version": 2 }, "contentChanges": [{ "text": text }] })).await;
        let hover = c.request("textDocument/hover", json!({ "textDocument": { "uri": plain }, "position": at(&text, name, 0) })).await;
        let v = hover["contents"]["value"].as_str().unwrap_or_default();
        assert_eq!(v.contains("new in this workbench"), new, "{name}: {hover}");
    }
    // What is built in goes by the name that code writes, types included.
    let items = c.request("textDocument/completion", json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": 0 } })).await;
    let labels: Vec<&str> = items["items"].as_array().unwrap().iter().filter_map(|i| i["label"].as_str()).collect();
    for name in ["Image.encode", "HttpFailure", "Json"] {
        assert!(labels.contains(&name), "{name}: {labels:?}");
    }
    assert!(!labels.iter().any(|l| l.contains('@')), "{labels:?}");
    // What a save would do is worked out with the `use` lines too.
    edit(&mut ws, "fn more.three(): Int { 3 }", "human:morgan", "three").await;
    let changed = format!("use more.{{three}}\n\n{}", stored.replace("(xs, 2)", "(xs, three())"));
    c.notify("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": changed }] })).await;
    assert_eq!(c.diagnostics(uri).await, Vec::<Value>::new());
}

#[test]
fn names_with_the_same_code_are_told_apart() {
    big_stack(names_with_the_same_code_are_told_apart_body);
}

/// Two names for one body: every feature follows the name in the text.
async fn names_with_the_same_code_are_told_apart_body() {
    let home = tempfile::tempdir().unwrap();
    let mut ws = init(home.path(), "human:morgan").await;
    let src = "fn maxTags(): Int { 20 }\nfn pageSize(): Int { 20 }\nfn rows(): Int { pageSize() + 1 }\nfn tags(): Int { maxTags() + 1 }\ntest pages { pageSize() > 1 }";
    edit(&mut ws, src, "human:morgan", "limits").await;
    let mut c = Client::in_process(home.path(), "human:morgan", None);
    c.request("initialize", json!({ "capabilities": {} })).await;
    c.notify("initialized", json!({})).await;
    // How `rows` reads, and where its call leads.
    let uri = "shadow://main/rows.shd";
    let rows = c.request("shadow/read", json!({ "uri": uri })).await["text"].as_str().unwrap().to_string();
    assert!(rows.contains("  pageSize() + 1\n"), "{rows}");
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "shadowlang", "version": 1, "text": rows } })).await;
    assert_eq!(c.diagnostics(uri).await, Vec::<Value>::new());
    let call = json!({ "textDocument": { "uri": uri }, "position": at(&rows, "pageSize(", 0) });
    assert_eq!(c.request("textDocument/definition", call.clone()).await["uri"], "shadow://main/pageSize.shd");
    let hover = c.request("textDocument/hover", call).await;
    let v = hover["contents"]["value"].as_str().unwrap();
    assert!(v.contains("pageSize : fn() -> Int") && v.contains("1 caller: rows"), "{v}");
    // Who refers to each.
    for (name, users) in [("maxTags", vec!["tags"]), ("pageSize", vec!["pages", "rows"])] {
        let uri = format!("shadow://main/{name}.shd");
        let text = c.request("shadow/read", json!({ "uri": uri })).await["text"].as_str().unwrap().to_string();
        c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "shadowlang", "version": 1, "text": text } })).await;
        let at = json!({ "textDocument": { "uri": uri }, "position": at(&text, name, 1), "context": { "includeDeclaration": false } });
        let refs = c.request("textDocument/references", at).await;
        let mut uris: Vec<&str> = refs.as_array().unwrap().iter().map(|r| r["uri"].as_str().unwrap()).collect();
        uris.sort();
        assert_eq!(uris, users.iter().map(|u| format!("shadow://main/{u}.shd")).collect::<Vec<_>>());
        let lenses = c.request("textDocument/codeLens", json!({ "textDocument": { "uri": uri } })).await;
        assert_eq!(lenses[0]["command"]["title"], "1 caller", "{lenses}");
    }
}

#[test]
fn the_rules_above_a_table_are_code_like_any_other() {
    big_stack(the_rules_above_a_table_are_code_like_any_other_body);
}

async fn the_rules_above_a_table_are_code_like_any_other_body() {
    let home = tempfile::tempdir().unwrap();
    let mut ws = init(home.path(), "human:morgan").await;
    let points = "fn points<k, r, l, o, e>(f: Field<r, l>, t: Table<l, o, {e}>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [Table.ref(t)] } }";
    let tables = "type Customer = { name: Text }\ntype Invoice = { customer: Int }\ntable customers: Table<Int, Customer>\n#[points(.customer, customers)]\ntable invoices: Table<Int, Invoice>";
    edit(&mut ws, &format!("{points}\n{tables}"), "human:morgan", "invoices").await;
    let mut c = Client::in_process(home.path(), "human:morgan", None);
    c.request("initialize", json!({ "capabilities": {} })).await;
    c.notify("initialized", json!({})).await;
    let uri = "shadow://main/invoices.shd";
    let text = c.request("shadow/read", json!({ "uri": uri })).await["text"].as_str().unwrap().to_string();
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "shadowlang", "version": 1, "text": text } })).await;
    assert_eq!(c.diagnostics(uri).await, Vec::<Value>::new());
    for name in ["points", "customers"] {
        let r = c.request("textDocument/definition", json!({ "textDocument": { "uri": uri }, "position": at(&text, name, 0) })).await;
        assert_eq!(r["uri"], format!("shadow://main/{name}.shd"), "{text}");
    }
    let of = "shadow://main/customers.shd";
    let customers = c.request("shadow/read", json!({ "uri": of })).await["text"].as_str().unwrap().to_string();
    c.notify("textDocument/didOpen", json!({ "textDocument": { "uri": of, "languageId": "shadowlang", "version": 1, "text": customers } })).await;
    let ask = json!({ "textDocument": { "uri": of }, "position": at(&customers, "customers", 1), "context": { "includeDeclaration": false } });
    let refs = c.request("textDocument/references", ask).await;
    assert_eq!((refs[0]["uri"].as_str(), refs[1].as_object()), (Some(uri), None), "{refs}");
    // The definition begins with its rules, and is named by the line below.
    let line = |s: &str| text.lines().position(|l| l.starts_with(s)).unwrap();
    let symbols = c.request("textDocument/documentSymbol", json!({ "textDocument": { "uri": uri } })).await;
    assert_eq!(symbols[0]["range"]["start"]["line"], line("#["), "{symbols}");
    assert_eq!(symbols[0]["selectionRange"]["start"], json!({ "line": line("table"), "character": 6 }), "{symbols}");
    // What is wrong with one is said where it is.
    let wrong = text.replace(".customer,", ".client,");
    c.notify("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": wrong }] })).await;
    let found = c.diagnostics(uri).await;
    assert!(found.len() == 1 && found[0]["message"].as_str().is_some_and(|m| m.contains("`Invoice` has no field `client`")), "{found:?}");
    assert_eq!(found[0]["range"]["start"], json!({ "line": line("#["), "character": 9 }), "{found:?}");
}
