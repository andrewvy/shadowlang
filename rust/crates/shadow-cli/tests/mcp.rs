//! `shadow mcp`, sent JSON-RPC requests over a workspace, must answer the lines the reference
//! answered for the same requests over the same workspace state, frozen in
//! rust/corpus/cli/mcp-session*.json.
//!
//! Replies are normalized as reference.rs does: the workspace path, times, and hashes that only
//! one side printed (patch hashes include the time; keys and request ids are random). Hashes
//! both printed are compared as they are. Lines are compared as text, so key order counts too.
//! (The MCP tools' own tests, in memory, are in shadow-mcp/tests/tools.rs.)

use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "it/ports.rs"]
mod ports;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// A frozen reference session: rust/corpus/cli/<name>.json, its workspace path written as `<work>`.
fn reference(name: &str) -> Vec<String> {
    let p = repo().join("rust/corpus/cli").join(format!("{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

const LINKS: &str = r#"fn links.search(req: Request): Response {
  let q = Option.withDefault(Request.query(req, "q"), "");
  let lang = Option.withDefault(Request.header(req, "Accept-Language"), "en");
  Response.withHeader(Response.ok(q ++ "/" ++ lang), "Cache-Control", "no-store")
}
"#;

fn base_cmd(work: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_shadow"));
    cmd.env("SHADOW_HASH_VERSION", "sh1");
    cmd.args(args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("NO_COLOR", "1")
        .env("SHADOW_STD_SOURCE", concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/std/0.1.0")) // recorded with std 0.1.0
        .env("HOME", work)
        .env_remove("SHADOW_AS")
        .env_remove("SHADOW_TRUST_ROOT")
        .env_remove("SHADOW_HUB_KEY")
        .env_remove("SHADOW_NOTIFY")
        .env_remove("SHADOW_DB")
        .env_remove("SHADOW_STORE")
        .env_remove("SHADOW_REGISTRY");
    cmd
}

/// Run commands in a workspace, failing on a non-zero exit.
fn cli(work: &Path, steps: &[&[&str]]) {
    for args in steps {
        let o = base_cmd(work, args).output().unwrap();
        assert!(o.status.success(), "shadow {} failed:\n{}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
}

fn setup(work: &Path) {
    std::fs::create_dir_all(work).unwrap();
    std::fs::copy(repo().join("examples/app.shd"), work.join("app.shd")).unwrap();
    std::fs::write(work.join("links.shd"), LINKS).unwrap();
    cli(
        work,
        &[
            &["init"],
            &["edit", "app.shd", "--intent", "users API"],
            &["edit", "links.shd", "--intent", "search"],
            &[
                "env",
                "create",
                "prod",
                "--grant",
                "Db,Log",
                "--route",
                "GET /hello/:name=api.hello",
                "--route",
                "POST /users/:id=api.createUser",
                "--route",
                "GET /users/:id=api.getUser",
                "--route",
                "GET /users=api.countUsers",
            ],
            &["promote", "prod"],
        ],
    );
}

/// One line sent to the server; `reply` when an answer is expected.
struct Req {
    line: String,
    reply: bool,
}

fn rpc(id: i64, method: &str, params: Value) -> Req {
    Req { line: json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string(), reply: true }
}

fn tool(id: i64, name: &str, args: Value) -> Req {
    rpc(id, "tools/call", json!({ "name": name, "arguments": args }))
}

fn session1() -> Vec<Req> {
    let mut v = vec![
        rpc(1, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } })),
        Req { line: json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(), reply: false },
        Req { line: "   ".into(), reply: false },
        rpc(2, "ping", json!({})),
        rpc(3, "tools/list", json!({})),
        Req { line: "{nope".into(), reply: true },
        Req { line: json!({ "jsonrpc": "2.0", "id": "x", "method": "resources/list" }).to_string(), reply: true },
        rpc(4, "tools/call", json!({ "name": "shadow_nope", "arguments": {} })),
        Req { line: json!({ "jsonrpc": "2.0", "id": 5, "method": "initialize" }).to_string(), reply: true },
    ];
    let calls: Vec<(&str, Value)> = vec![
        ("shadow_ls", json!({})),
        ("shadow_ls", json!({ "all": true })),
        ("shadow_view", json!({ "names": ["api.hello", "greet"] })),
        ("shadow_view", json!({ "names": ["nope"] })),
        ("shadow_query", json!({ "kind": "callers", "name": "greet" })),
        ("shadow_query", json!({ "kind": "deps", "name": "api.hello" })),
        ("shadow_query", json!({ "kind": "deps", "name": "greet" })),
        ("shadow_query", json!({ "kind": "signature", "name": "api.getUser" })),
        ("shadow_query", json!({ "kind": "pack", "name": "api.getUser", "budget": 300 })),
        ("shadow_query", json!({ "kind": "pack", "name": "api.hello" })),
        ("shadow_query", json!({ "kind": "callers", "name": "nope" })),
        ("shadow_find", json!({ "query": "greet" })),
        ("shadow_find", json!({ "query": ": Text -> Text" })),
        ("shadow_find", json!({ "query": "!Db" })),
        ("shadow_find", json!({ "query": "!Nope" })),
        ("shadow_find", json!({ "query": "GET /hello/Ada" })),
        ("shadow_find", json!({ "query": "GET /nowhere/at/all", "env": "prod" })),
        ("shadow_find", json!({ "query": "zzzqqq" })),
        ("shadow_edit", json!({ "source": "fn m1(a: Int, b: Int): Int { a }", "intent": "t" })),
        ("shadow_edit", json!({ "source": "fn q(n: Int): Text { \"a\" ++ n }", "intent": "x" })),
        ("shadow_edit", json!({ "source": "fn m1(a: Int, b: Int): Int { a }", "intent": "again" })),
        ("shadow_edit", json!({ "renames": [["greet", "text.greet"]], "intent": "rename" })),
        ("shadow_edit", json!({ "deletes": ["m1"], "intent": "drop m1" })),
        (
            "shadow_edit",
            json!({ "source": "fn api.bye(name: Text): Text { \"Bye, \" ++ name }", "intent": "bye", "base": "sh1_00000000000000000000000000000000" }),
        ),
        ("shadow_fix", json!({ "source": "fn m2(a: Int, b: Int): Int { a }" })),
        ("shadow_fix", json!({ "source": "fn m4(x: Int): Text { x ++ \"!\" }\nfn m5(ok: Bool): Bool { ok == true }" })),
        ("shadow_fix", json!({ "source": "fn m6(x: Int): Text { ?todo }", "holes": true, "maybe": true })),
        ("shadow_lint", json!({ "source": "fn m3(ok: Bool): Bool { ok == true }" })),
        ("shadow_lint", json!({ "source": "fn m7(x: Int): Int { x }" })),
        ("shadow_lint", json!({ "source": "fn m8(x: Int): Text { x }" })),
        ("shadow_lint", json!({})),
        ("shadow_lib", json!({ "action": "ls" })),
        ("shadow_lib", json!({ "action": "verify" })),
        ("shadow_lib", json!({ "action": "show", "name": "std" })),
        ("shadow_lib", json!({ "action": "search" })),
        ("shadow_lib", json!({ "action": "add", "name": "acme/text" })),
        ("shadow_lib", json!({ "action": "remove", "name": "nope" })),
        ("shadow_lib", json!({ "action": "diff" })),
        ("shadow_lib", json!({ "action": "frob" })),
        ("shadow_run", json!({ "name": "api.hello", "args": ["Ada"] })),
        ("shadow_run", json!({ "name": "api.createUser", "args": ["1", "Grace"] })),
        ("shadow_run", json!({ "name": "api.countUsers" })),
        ("shadow_run", json!({ "name": "links.search", "args": ["GET /search?q=owls"] })),
        ("shadow_run", json!({ "name": "links.search", "args": [{ "path": "/s?q=x", "headers": { "Accept-Language": "nl" } }] })),
        ("shadow_run", json!({ "name": "links.search", "args": ["nonsense"] })),
        ("shadow_run", json!({ "name": "nope" })),
        ("shadow_test", json!({})),
        ("shadow_test", json!({ "branch": "nope" })),
        ("shadow_fork", json!({ "from": "main", "to": "feature" })),
        ("shadow_ls", json!({ "branch": "feature" })),
        ("shadow_check", json!({ "env": "prod" })),
        ("shadow_check", json!({ "env": "nope" })),
        ("shadow_requests", json!({})),
        ("shadow_explain", json!({ "code": "S0302" })),
        ("shadow_explain", json!({ "code": "unused_variable" })),
        ("shadow_explain", json!({ "code": "nope" })),
        ("shadow_explain", json!({})),
        ("shadow_request_promotion", json!({ "env": "prod" })),
        ("shadow_request_promotion", json!({ "env": "nope" })),
        ("shadow_edit", json!({ "source": "fn api.hello(name: Text): Text { ?greeting }", "intent": "wip" })),
        ("shadow_check", json!({ "env": "prod" })),
        ("shadow_request_promotion", json!({ "env": "prod" })),
        ("shadow_edit", json!({ "source": "fn api.hello(name: Text): Text { text.greet(name) }", "intent": "back" })),
    ];
    for (i, (name, args)) in calls.into_iter().enumerate() {
        v.push(tool(100 + i as i64, name, args));
    }
    v
}

/// After the environment is made strict: an agent's promotion stops at a human (HP-8).
fn session2() -> Vec<Req> {
    vec![
        tool(1, "shadow_edit", json!({ "source": "fn api.bye(name: Text): Text { \"Bye, \" ++ name }", "intent": "bye" })),
        tool(2, "shadow_request_promotion", json!({ "env": "prod" })),
        tool(3, "shadow_requests", json!({})),
        tool(4, "shadow_requests", json!({ "env": "prod" })),
        tool(5, "shadow_check", json!({ "env": "prod" })),
    ]
}

/// `shadow mcp`: one request at a time, reading each answer before the next.
fn run(work: &Path, reqs: &[Req], env: &[(&str, String)]) -> Vec<String> {
    let mut cmd = base_cmd(work, &["mcp"]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.env("SHADOW_AS", "agent:t").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut err = child.stderr.take().unwrap();
    let errs = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let mut out = vec![];
    for r in reqs {
        stdin.write_all(format!("{}\n", r.line).as_bytes()).unwrap();
        stdin.flush().unwrap();
        if r.reply {
            let mut line = String::new();
            if stdout.read_line(&mut line).unwrap() == 0 {
                let _ = child.kill();
                panic!("the server stopped after {}:\n{}", r.line, errs.join().unwrap_or_default());
            }
            out.push(line.trim_end_matches(['\n', '\r']).to_string());
        }
    }
    drop(stdin);
    let _ = child.wait();
    out
}

const HASHES: &str = r"req_[0-9a-f]{16}|#[0-9a-f]{10}\b|sh1_[0-9a-f]{32}|SHA256:[A-Za-z0-9+/]{43}|\b[0-9a-f]{24}\b";

fn tokens(lines: &[String]) -> HashSet<String> {
    let re = Regex::new(HASHES).unwrap();
    lines.iter().flat_map(|s| re.find_iter(s).map(|m| m.as_str().to_string()).collect::<Vec<_>>()).collect()
}

fn normalize(lines: &[String], work: &Path, shared: &HashSet<String>) -> Vec<String> {
    let hashes = Regex::new(HASHES).unwrap();
    let time = Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z").unwrap();
    let port = Regex::new(r"(localhost|127\.0\.0\.1):\d+").unwrap();
    let secret = Regex::new(r"([?#&/=])[A-Za-z0-9_-]{20,}").unwrap();
    let mut names: HashMap<String, String> = HashMap::new();
    let w = work.display().to_string();
    // The path as it appears inside a JSON string, too.
    let wj = serde_json::to_string(&w).unwrap();
    let wj = wj.trim_matches('"').to_string();
    // Paths under the workspace, with `/` (the reference was written on Windows, inside JSON).
    let under = Regex::new(r#"<work>(?:[^\s"\\]|\\\\)*"#).unwrap();
    // This build caches test results apart from the reference's (its Int is i64; see
    // shadow_deploy::testruns::test_handlers_id), so whether a result was cached is not compared.
    let cached = Regex::new(r" \(cached\)|\(\d+ run, \d+ cached by hash\)").unwrap();
    // Known difference: the reference's lint spans on a binary operator carry the operator's own
    // span as `op` (an AST field that leaks into the warning) in the "warnings as JSON" tail of
    // shadow_lint and shadow_edit; this build's do not there.
    // Builtins newer than the reference (Text.substring; the generic store pieces; Text.of, the `${...}` in text) show in type searches.
    let newer_builtins = Regex::new(r#"(\\n|\n)builtin +(Text\.substring : fn\(Text, Int, Int\) -> Text|Text\.of : fn\(a\) -> Text|(Objects|Seal|Secrets|Signing|Sshsig|Trust|Records|Net|Field|Task|Workflows|Durable|Signal|Derived|Derive|Image)\.\w+ :|(Table\.getMany|Table\.ref|Db\.read|Db\.write) :|Http\.(fetchAuth|send|sendAuth|read|forward|readStream|sendStream) :|(Origin\.parse|Files\.receive) :|(Auth|Stream|EventDecoder)\.\w+ :|Request\.(get|post|put|patch|delete|head|withBody|withJson|withFormField|withQuery|withBytes|withTimeout|withAuth|bodyBytes|headerNames|queryAll|formAll|file|fileBytes|readStream|readForm) :|Response\.(bodyBytes|headerNames|headerValues|isOk|bytes|redirectWith|decode|stream) :|Bytes\.(readInt|readUint|ofInt|ofUint|join|find) :|(Json\.canonical|Json\.without|Hash\.of|Hash\.matches|Secret\.map|Secret\.equals|Secret\.pick) :)[^\\\n"]*"#).unwrap();
    let newer_codes = Regex::new(
        r#"(\\n|\n)(S0109  |S011[2-4]  |S0206  |S0315  |S0328  |S033[3-7]  |S034[4-8]  |S040[89]  |S0507  |S0612  |S091[1-8]  |unused_import +|endless_recursion +|constructor_as_name +|division_as_comment +|name_in_text +|unused_result +|shadowed_impl +|whole_table +)[^\\\n"]*"#,
    )
    .unwrap();
    let doc_tool = Regex::new(r#"\{"name":"shadow_doc",.*?\{"name":"shadow_query""#).unwrap();
    let doc_explain = Regex::new(r#"(\\n|\n)(S100[123]  [^\\\n"]*|((stale|missing)_docs|deprecated) +[^\\\n"]*)"#).unwrap();
    // Email and Payments came out of the runtime after it (they are libraries on Http.send): its
    // type searches list their builtins, and its lists of effects name them.
    // Http.get and Http.fetch became Http.read after it, and Http.forward performs Net now.
    let removed_builtins = Regex::new(r#"(\\n|\n)builtin +(Email\.send|Payments\.charge|Http\.get|Http\.fetch|Http\.forward) :[^\\\n"]*"#).unwrap();
    // A project's folder is on a branch since then, which is the one that a tool takes by itself.
    let default_branch = Regex::new(r#""branch":\{"type":"string","description":"[^"]*"\}"#).unwrap();
    let op = Regex::new(r#",\\"op\\":\{\\"start\\":\{[^}]*\},\\"end\\":\{[^}]*\}\}"#).unwrap();
    lines
        .iter()
        .map(|s| {
            let s = s.replace(&wj, "<work>").replace(&w, "<work>");
            let s = under.replace_all(&s, |c: &regex::Captures| c[0].replace("\\\\", "/")).to_string();
            let s = time.replace_all(&s, "<time>").to_string();
            let s = port.replace_all(&s, "$1:<port>").to_string();
            let s = if s.contains("http://") { secret.replace_all(&s, "$1<secret>").to_string() } else { s };
            let s = cached.replace_all(&s, "").to_string();
            // Config, RateLimit, CodeStore, Objects, Seal, Secrets and Test (and Net) came after the reference; lists of effects name them.
            let s = s
                .replace("Http, Net, Clock", "Http, Clock")
                .replace("`Http`, `Net`, `Clock`", "`Http`, `Clock`")
                .replace("Log, Config, RateLimit, CodeStore, Objects, Seal, Secrets, Test, Events", "Log, Events");
            let s = op.replace_all(&s, "").to_string();
            let s = default_branch.replace_all(&s, r#""branch":{"type":"string"}"#).replace("namespace is now", "main is now");
            // Added after the reference was frozen: the Jobs effect (in effect lists and in the
            // grants of `shadow init`'s dev environment), its error S0406 in the explain index, and
            // S0108 (a bad `\\u` escape in text).
            let s = s
                .replace(", Workflows, Durable", "")
                .replace("`Workflows`, `Durable`, ", "")
                .replace(", Jobs", "")
                .replace("`Jobs`, ", "")
                .replace(", Derive", "")
                .replace(", Declassify, Stream, Receive", ", Declassify")
                .replace("`Derive`, ", "")
                .replace("S0407  a recipe must be named and plain data\\n", "")
                .replace("S0407  a recipe must be named and plain data\n", "")
                .replace("S0406  a job must be a named function\\n", "")
                .replace("S0406  a job must be a named function\n", "")
                .replace("S0108  invalid escape in text\\n", "")
                .replace("S0108  invalid escape in text\n", "");
            // Imports and `pub` came after it too: S0911-S0918 and the unused_import lint in the explain
            // index; and so did the limits on nesting, numbers and types, S0109, S0112 and S0315, characters that nobody sees, S0113, conflicts in a file, S0114, names that mean something else, S0206, the rules on which
            // handler an effect goes to, S0333-S0337, labels on types that need or can't have one, S0344 and
            // S0345, secrets that would leave the server, S0346, rows without a label, S0347, what a secret decides, S0348, code that calls a test, S0408, islands, S0409, new code
            // that uses an old version, S0507, what a newer version made, S0612,
            // and the endless_recursion, constructor_as_name, division_as_comment, name_in_text and unused_result lints.
            let s = newer_codes.replace_all(&s, "").to_string();
            // Builtins added after it: Text.substring, which `shadow find` by type can list.
            let s = newer_builtins.replace_all(&s, "").to_string();
            let s = removed_builtins.replace_all(&s, "").to_string();
            let s = s
                .replace("Events, Email, Payments, Declassify", "Events, Declassify")
                .replace("(\\\"!Payments\\\": who performs it", "(\\\"!Net\\\": who performs it")
                .replace("simulated Email and Payments)", "Http.send answering what it would have sent)");
            // The project's own libraries came to need no registry after it.
            let s = s.replace(r"\n            (shadowlang/* libraries need none: they come from the public one)", "");
            // So did an upgrade of several libraries at once, and `css@0.3.0`.
            let s = [
                ("<owner/name[@version]|std> [--as", "<owner/name|std> [--version 1.2.0] [--as"),
                ("diff <alias>[@version]..  ", "diff <alias> [--version v]"),
                ("upgrade <alias>[@version].. [", "upgrade <alias> [--version v] ["),
                (r";\n                                            libraries that share a type move together (css ui)", ""),
                ("diff <alias>.. (", "diff <alias> ("),
                ("upgrade <alias>.. (", "upgrade <alias> ("),
                (r#"for what breaks; name several, as in \"css ui\", where they share a type)"#, "for what breaks)"),
                (" it is pinned under; for a version other than the latest, css@0.3.0", " it is pinned under"),
            ]
            .iter()
            .fold(s, |s, (now, then)| s.replace(now, then));
            // S0501 says in its title what happened.
            let s = s.replace("S0501  changed in the meantime", "S0501  stale base");
            // Docs came after it: the shadow_doc tool, its mention in the instructions, and the
            // S1001/S1002 errors and stale_docs/missing_docs lints in the explain index.
            let s = s.replace(" and docs with shadow_doc", "");
            // So did names of std without `std.`.
            let s = s.replace(
                "List.take, Map.insert, Text.slug, Result.collect, Validate.email and the rest work with or without the std. prefix",
                "use std.List.take, std.Map.insert, std.Text.slug, std.Result.collect, std.Validate.email and the rest by those full names",
            );
            let s = doc_tool.replace_all(&s, r#"{"name":"shadow_query""#).to_string();
            let s = doc_explain.replace_all(&s, "").to_string();
            hashes
                .replace_all(&s, |c: &regex::Captures| {
                    let t = c[0].to_string();
                    if shared.contains(&t) {
                        return t;
                    }
                    let n = names.len();
                    names.entry(t).or_insert_with(|| format!("<h{n}>")).clone()
                })
                .to_string()
        })
        .collect()
}

fn compare(what: &str, reqs: &[Req], want: &[String], want_work: &Path, rs: &[String], rs_work: &Path) {
    assert_eq!(want.len(), rs.len(), "{what}: as many replies");
    let shared: HashSet<String> = tokens(want).intersection(&tokens(rs)).cloned().collect();
    let tn = normalize(want, want_work, &shared);
    let rn = normalize(rs, rs_work, &shared);
    let sent: Vec<&Req> = reqs.iter().filter(|r| r.reply).collect();
    let mut diffs = vec![];
    for i in 0..tn.len() {
        if tn[i] != rn[i] {
            let pretty = |s: &str| serde_json::from_str::<Value>(s).ok().map(|v| pretty_text(&v)).unwrap_or_else(|| s.to_string());
            diffs.push(format!("{what} reply {i} to {}\n--- reference\n{}\n--- this build\n{}", sent[i].line, pretty(&tn[i]), pretty(&rn[i])));
        }
    }
    if let Some(dump) = std::env::var_os("SHADOW_MCP_DIFF_DUMP") {
        let mut p = PathBuf::from(dump);
        p.set_extension(format!("{what}.txt"));
        let text: Vec<String> = sent.iter().zip(&rn).map(|(r, l)| format!("> {}\n< {l}", r.line)).collect();
        std::fs::write(p, text.join("\n")).unwrap();
    }
    assert!(diffs.is_empty(), "{} of {} replies differ:\n\n{}", diffs.len(), tn.len(), diffs.join("\n\n"));
}

/// A reply with its text content shown as lines, for reading a difference.
fn pretty_text(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap();
    if let Some(t) = v.pointer("/result/content/0/text").and_then(Value::as_str) {
        s.push_str("\n[text]\n");
        s.push_str(t);
    }
    s
}

#[test]
fn same_replies_as_the_reference() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("rs");
    let reference_work = PathBuf::from("<work>");
    setup(&work);

    let s1 = session1();
    let rs1 = run(&work, &s1, &[]);
    compare("session1", &s1, &reference("mcp-session1"), &reference_work, &rs1, &work);

    // Make prod strict under a development trust root (a Hub refuses to make one, so on the
    // plain store first), then serve the store with a Hub and ask again as the agent. The
    // reference came before branch rules, so main's rule is dropped.
    cli(
        &work,
        &[&["trust", "init", "--human", "human:morgan", "--dev"], &["trust", "env", "prod", "--strict", "--min", "1"], &["trust", "branch", "main", "--off"]],
    );
    let hub = start_hub(&work);
    let s2 = session2();
    let rs2 = run(&work, &s2, &[("SHADOW_STORE", hub.url.clone()), ("SHADOW_STORE_TOKEN", hub.token.clone())]);
    drop(hub);
    compare("session2", &s2, &reference("mcp-session2"), &reference_work, &rs2, &work);

    // HP-8: the agent is told to wait for a human and gets no command that approves.
    let reply: Value = serde_json::from_str(&rs2[1]).unwrap();
    let text = reply.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(text.starts_with("Waiting for a human."), "{text}");
    assert!(Regex::new(r"req_[0-9a-f]{16}").unwrap().is_match(text), "{text}");
    assert!(text.contains(" needs their approval at http://localhost:"), "{text}");
    assert!(!Regex::new(r"approve-as|--as human").unwrap().is_match(text), "{text}");
    let listed: Value = serde_json::from_str(&rs2[2]).unwrap();
    assert!(
        listed.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("  Promote prod: bye\n    by agent:t: needs 1 approval\n"),
        "{listed}"
    );
}

/// A Hub, serving a workspace's own store. Killed on drop.
struct Hub {
    child: std::process::Child,
    url: String,
    token: String,
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_hub(work: &Path) -> Hub {
    let port = ports::free_ports(1);
    let mut child =
        base_cmd(work, &["hub", "serve", "--port", &port.to_string(), "--host", "127.0.0.1"]).stderr(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let tok = Regex::new(r"admin token \(shown once\): (shd_\S+)").unwrap();
    let token = loop {
        let l = lines.next().expect("the hub prints its admin token").unwrap();
        if let Some(c) = tok.captures(&l) {
            break c[1].to_string();
        }
    };
    // Keep reading its log so it never blocks on a full pipe.
    std::thread::spawn(move || for _ in lines {});
    Hub { child, url: format!("http://localhost:{port}"), token }
}
