//! The MCP tools and the JSON-RPC loop: the core tools (M3), the lint tools, shadow_run with a
//! Request, and error replies. The strict approval test (HP-8) is in shadow-cli/tests/mcp.rs,
//! which builds the strict environment with the command line and serves it with a Hub.

use regex::Regex;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_mcp::{Workspace, call_tool, handle_line, serve, tools};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const APP: &str = include_str!("../../../../examples/app.shd");

const LINKS: &str = r#"fn links.search(req: Request): Response {
  let q = Option.withDefault(Request.query(req, "q"), "");
  let lang = Option.withDefault(Request.header(req, "Accept-Language"), "en");
  Response.withHeader(Response.ok(q ++ "/" ++ lang), "Cache-Control", "no-store")
}
"#;

struct World {
    ws: Workspace,
    _dir: tempfile::TempDir,
}

/// A fresh codebase in memory with nothing on main.
async fn fresh(identity: &str) -> World {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let keys = Keyring::new(dir.path().join("keys"), store).unwrap();
    let envs = Environments::new(cb, keys, EnvOptions::default());
    let ws = Workspace { root: dir.path().to_path_buf(), envs, identity: identity.into(), hub: None, config: Map::new(), hub_token: None };
    World { ws, _dir: dir }
}

/// The users API on main, promoted to a relaxed `prod`.
async fn deployed(identity: &str, extra: &str) -> World {
    let mut w = fresh(identity).await;
    let envs = &mut w.ws.envs;
    let req = EditRequest { source: Some(format!("{APP}\n{extra}")), author: "agent:a".into(), intent: "load".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    envs.keys.ensure("human:morgan").await.unwrap();
    let mut routes = shadow_deploy::records::Entries::new();
    for (k, v) in
        [("GET /hello/:name", "api.hello"), ("POST /users/:id", "api.createUser"), ("GET /users/:id", "api.getUser"), ("GET /users", "api.countUsers")]
    {
        routes.insert(k.into(), v.into());
    }
    envs.create("prod", Some(routes), Some(vec!["Db".into(), "Log".into()]), None, "human:morgan").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &ns, "human:morgan", PromoteOptions::default()).await.unwrap();
    w
}

async fn call(ws: &mut Workspace, name: &str, args: Value) -> String {
    let a = args.as_object().cloned().unwrap_or_default();
    match call_tool(ws, name, &a).await.expect("a tool by that name") {
        Ok(t) => t,
        Err(e) => panic!("{name} failed: {e}"),
    }
}

fn matches(re: &str, text: &str) -> bool {
    Regex::new(re).unwrap().is_match(text)
}

#[tokio::test(flavor = "multi_thread")]
async fn m3_tools_let_an_agent_read_patch_test_and_request_promotion() {
    let mut w = deployed("agent:mcp", "").await;
    let ws = &mut w.ws;
    let ls = call(ws, "shadow_ls", json!({})).await;
    let base = ls.lines().next().unwrap().replace("namespace ", "");
    assert!(matches(r"api\.hello : fn\(Text\) -> Text", &ls), "{ls}");
    let callers = call(ws, "shadow_query", json!({ "kind": "callers", "name": "greet" })).await;
    assert!(matches(r"api\.getUser\napi\.hello", &callers), "{callers}");
    let pack = call(ws, "shadow_query", json!({ "kind": "pack", "name": "api.getUser" })).await;
    assert!(matches(r"fn greet", &pack), "{pack}");
    let edited = call(ws, "shadow_edit", json!({ "source": "fn api.bye(name: Text): Text { \"Bye, \" ++ name }", "intent": "add bye", "base": base })).await;
    assert!(matches(r"\+ api\.bye", &edited), "{edited}");
    let ran = call(ws, "shadow_run", json!({ "name": "api.bye", "args": ["Ada"] })).await;
    assert!(matches(r#""Bye, Ada""#, &ran), "{ran}");
    assert!(ran.ends_with("\neffects: none"), "{ran}");
    let tested = call(ws, "shadow_test", json!({})).await;
    assert_eq!(tested, "✓ both tests pass (cached)");
    let named = call(ws, "shadow_test", json!({ "names": ["greet"] })).await;
    assert!(named.contains("✓ greetsByName  (cached)\n"), "{named}");
    let promoted = call(ws, "shadow_request_promotion", json!({ "env": "prod" })).await;
    assert!(matches(r"^✓ prod is now [a-z]+-[a-z]+ [0-9a-f]{6}\n  \+ add bye\n  both tests pass$", &promoted), "{promoted}");
}

/// The signature of a name that isn't there used to end the server.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_about_a_name_that_is_not_there_is_answered() {
    let mut w = deployed("agent:mcp", "").await;
    for kind in ["signature", "callers", "deps", "pack"] {
        let args = json!({ "kind": kind, "name": "great" });
        let e = call_tool(&mut w.ws, "shadow_query", args.as_object().unwrap()).await.expect("a tool by that name").expect_err(kind);
        assert!(e.to_string().contains("no definition named 'great'"), "{kind}: {e}");
    }
    let greet = call(&mut w.ws, "shadow_query", json!({ "kind": "signature", "name": "greet" })).await;
    assert_eq!(greet, "greet : fn(Text) -> Text");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_test_says_what_was_false() {
    let mut w = deployed("agent:mcp", "").await;
    let ws = &mut w.ws;
    call(ws, "shadow_edit", json!({ "source": "test greetsLoudly { greet(\"Ada\") == \"HELLO, ADA\" }", "intent": "loud" })).await;
    let tested = call(ws, "shadow_test", json!({})).await;
    let why = "`greet(\"Ada\") == \"HELLO, ADA\"` is false\n    `greet(\"Ada\")` is \"Hello, Ada!\"";
    assert!(tested.contains(&format!("✗ greetsLoudly\n  {why}\n\n1 of ")), "{tested}");
    let why = format!("greetsLoudly: {why}");
    // It blocks a promotion, which says it too.
    for (tool, mark) in [("shadow_check", "  "), ("shadow_request_promotion", "✗ ")] {
        let said = call(ws, tool, json!({ "env": "prod" })).await + "\n";
        assert!(said.contains(&format!("\n    {mark}{}\n", why.replace('\n', "\n    "))), "{said}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_that_a_branch_holds_is_not_promoted() {
    let mut w = deployed("agent:mcp", "").await;
    let ws = &mut w.ws;
    call(ws, "shadow_fork", json!({ "from": "main", "to": "other" })).await;
    for (branch, text) in [("main", "Good day"), ("other", "Hey")] {
        let source = format!("fn greet(name: Text): Text {{ \"{text}, \" ++ name }}");
        call(ws, "shadow_edit", json!({ "source": source, "intent": "greet", "branch": branch })).await;
    }
    ws.envs.cb.merge("other", "main", "agent:mcp").await.unwrap();
    for tool in ["shadow_check", "shadow_request_promotion"] {
        let said = call(ws, tool, json!({ "env": "prod" })).await;
        assert!(said.contains("`greet` has two versions, of the changes "), "{said}");
    }
}

/// An agent in a folder that is on a branch works on that one, but where it names another. What it
/// asks for on `prod` is main.
#[tokio::test(flavor = "multi_thread")]
async fn the_branch_of_the_folder_is_the_default() {
    let mut w = deployed("agent:mcp", "").await;
    let ws = &mut w.ws;
    let args = json!({ "from": "main", "to": "../formal" });
    let e = call_tool(ws, "shadow_fork", args.as_object().unwrap()).await.unwrap().unwrap_err();
    assert!(e.to_string().contains("a branch can't be called `../formal`"), "{e}");
    call(ws, "shadow_fork", json!({ "from": "main", "to": "formal" })).await;
    std::fs::write(ws.root.join("config.json"), r#"{ "branch": "formal" }"#).unwrap();
    let formal = json!({ "source": "fn greet(name: Text): Text { \"Good day, \" ++ name }", "intent": "formal" });
    assert!(call(ws, "shadow_edit", formal).await.contains("\nformal is now sh"));
    let greet = |branch: &str| json!({ "names": ["greet"], "branch": branch });
    let here = call(ws, "shadow_view", json!({ "names": ["greet"] })).await;
    assert!(here.contains("Good day, ") && here == call(ws, "shadow_view", greet("formal")).await, "{here}");
    assert!(!call(ws, "shadow_view", greet("main")).await.contains("Good day, "));
    let said = call(ws, "shadow_check", json!({ "env": "prod" })).await;
    assert!(!said.contains("greet"), "{said}");
    let said = call(ws, "shadow_check", json!({ "env": "prod", "branch": "formal" })).await;
    assert!(said.contains("greet"), "{said}");
    // Somebody may switch while the agent works.
    std::fs::write(ws.root.join("config.json"), "{}").unwrap();
    assert!(!call(ws, "shadow_view", json!({ "names": ["greet"] })).await.contains("Good day, "));
}

/// What an environment may do is for people to say: by approving it, or by hand where nobody
/// approves changes.
#[tokio::test(flavor = "multi_thread")]
async fn grants_are_for_a_person_to_give() {
    let mut w = deployed("agent:mcp", "").await;
    let ws = &mut w.ws;
    call(ws, "shadow_edit", json!({ "source": "fn api.hello(name: Text): Text / {Clock} { \"${name} at ${Clock.now()}\" }", "intent": "say when" })).await;
    let said = call(ws, "shadow_request_promotion", json!({ "env": "prod" })).await;
    let by_hand = "prod takes changes without an approval, so a person grants that: shadow promote prod --grant 'Clock'";
    assert!(said.contains("needs Clock, which prod does not grant") && said.ends_with(by_hand), "{said}");
    let args = json!({ "env": "prod", "grant": ["Clock"] });
    let refused = call_tool(ws, "shadow_request_promotion", args.as_object().unwrap()).await.unwrap().unwrap_err();
    assert_eq!(refused.to_string(), by_hand);
    let (prod, _) = ws.envs.get("prod").await.unwrap().unwrap();
    assert_eq!((prod.seq, prod.config.grants), (1, vec!["Db".to_string(), "Log".into()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_edit_reports_warnings_fix_returns_fixed_source_lint_lints_a_source() {
    let mut w = fresh("agent:test").await;
    let ws = &mut w.ws;
    let edited = call(ws, "shadow_edit", json!({ "source": "fn m1(a: Int, b: Int): Int { a }", "intent": "t" })).await;
    assert!(matches(r"warning\[unused_variable\]", &edited), "{edited}");
    assert!(matches(r#""applicability":"machine""#, &edited), "{edited}");
    let fixed = call(ws, "shadow_fix", json!({ "source": "fn m2(a: Int, b: Int): Int { a }" })).await;
    assert!(matches(r"fixed source:\nfn m2\(a: Int, _b: Int\): Int \{ a \}", &fixed), "{fixed}");
    let linted = call(ws, "shadow_lint", json!({ "source": "fn m3(ok: Bool): Bool { ok == true }" })).await;
    assert!(matches(r"bool_comparison", &linted), "{linted}");
    let explained = call(ws, "shadow_explain", json!({ "code": "unused_effect" })).await;
    assert!(matches(r"^unused_effect: ", &explained), "{explained}");
}

#[tokio::test(flavor = "multi_thread")]
async fn shadow_run_takes_a_request_as_text_or_an_object() {
    let mut w = deployed("agent:claude", LINKS).await;
    let ws = &mut w.ws;
    let a = call(ws, "shadow_run", json!({ "name": "links.search", "args": ["GET /search?q=owls"] })).await;
    assert!(matches(r"owls/en", &a), "{a}");
    let b = call(ws, "shadow_run", json!({ "name": "links.search", "args": [{ "path": "/s?q=x", "headers": { "Accept-Language": "nl" } }] })).await;
    assert!(matches(r"x/nl", &b), "{b}");
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_carry_the_rendered_text_a_next_step_and_structured_fields() {
    let mut w = fresh("agent:t").await;
    let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "shadow_edit", "arguments": { "intent": "x", "source": "fn q(n: Int): Text { \"a\" ++ n }" } } }).to_string() + "\n";
    let mut out: Vec<u8> = vec![];
    serve(&mut w.ws, line.as_bytes(), &mut out).await.unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.matches('\n').count(), 1, "one reply, one line: {text}");
    let r: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(r["result"]["isError"], json!(true));
    let t = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(matches(r"^error\[S0302\]: mismatched types\n --> source:1:29", t), "{t}");
    assert!(matches(r#"1 \| fn q\(n: Int\): Text \{ "a" \+\+ Int\.toText\(n\) \}"#, t), "{t}");
    assert!(matches(r"\nnext: ", t), "{t}");
    let e = &r["result"]["structuredContent"]["error"];
    assert_eq!(e["errors"][0]["help"][0]["edits"].as_array().map(Vec::len), Some(2), "{e}");
    assert!(e.get("rendered").is_none() && e.get("next").is_some(), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn json_rpc_framing() {
    let mut w = fresh("human:local").await;
    let ws = &mut w.ws;
    // Blank lines and notifications get no answer.
    assert_eq!(handle_line(ws, "   ").await, None);
    assert_eq!(handle_line(ws, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await, None);
    assert_eq!(handle_line(ws, "{nope").await, Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } })));
    let init = handle_line(ws, r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#).await.unwrap();
    assert_eq!(init["result"]["protocolVersion"], json!("2024-11-05"));
    assert_eq!(init["result"]["serverInfo"], json!({ "name": "shadowlang", "version": "0.1.0" }));
    assert!(init["result"]["instructions"].as_str().unwrap().contains("You act as agent:mcp, an agent"));
    let init = handle_line(ws, r#"{"jsonrpc":"2.0","id":"a","method":"initialize"}"#).await.unwrap();
    assert_eq!(init["result"]["protocolVersion"], json!("2025-06-18"));
    assert_eq!(handle_line(ws, r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#).await, Some(json!({ "jsonrpc": "2.0", "id": 2, "result": {} })));
    let list = handle_line(ws, r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).await.unwrap();
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, tools().iter().map(|t| t.name).collect::<Vec<_>>());
    assert_eq!(names.len(), 17);
    let keys: Vec<&String> = list["result"]["tools"][0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["name", "description", "inputSchema"]);
    assert_eq!(
        handle_line(ws, r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"nope"}}"#).await,
        Some(json!({ "jsonrpc": "2.0", "id": 4, "error": { "code": -32602, "message": "unknown tool nope" } }))
    );
    assert_eq!(
        handle_line(ws, r#"{"jsonrpc":"2.0","id":5,"method":"resources/list"}"#).await,
        Some(json!({ "jsonrpc": "2.0", "id": 5, "error": { "code": -32601, "message": "unknown method resources/list" } }))
    );
    // A tool that fails with a ShadowError: isError, with the fields as structured content.
    let r = handle_line(ws, r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"shadow_view","arguments":{"names":["nope"]}}}"#).await.unwrap();
    assert_eq!(r["result"]["isError"], json!(true));
    assert!(r["result"]["structuredContent"]["error"]["code"].is_string(), "{r}");
    // Several requests on one stream, answered in order.
    let input =
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\r\n\n{\"jsonrpc\":\"2.0\",\"method\":\"x\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}";
    let mut out: Vec<u8> = vec![];
    serve(ws, input.as_bytes(), &mut out).await.unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n");
}
