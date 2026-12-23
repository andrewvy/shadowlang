//! `shadow`, run over scripts of commands in fresh workspaces, must print what the reference
//! printed and exit the same way. The reference output for the same scripts is frozen in
//! rust/corpus/cli/.
//!
//! Output is normalized before comparing: the workspace path, times and durations, and
//! hashes that only one of the two printed (patch hashes include the time; keys are
//! random). Hashes printed by both are compared as they are, so content hashes
//! (definitions, namespaces, trust roots that sign the same keys) must match exactly.
//!
//! The reference was recorded with sh1 hashes. The script runs twice: in sh1, where every
//! content hash must match, and in sh2, where only the hashes differ: each sh2 hash must stand
//! where an sh1 hash stood, consistently (the same renaming throughout), and all else matches.
//!
//! After a change of what commands say, record it with SHADOW_WRITE_REFERENCE=1 and read the
//! difference: only the steps that were to say something else may have moved.

use regex::Regex;
use shadow_deploy::look::Look;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn rs_bin() -> Vec<String> {
    vec![env!("CARGO_BIN_EXE_shadow").to_string()]
}

/// Where the frozen reference output lives; its workspace path was written as `<work>`.
fn reference_work() -> PathBuf {
    PathBuf::from("<work>")
}

/// A frozen reference run: rust/corpus/cli/<name>.json.
fn reference(name: &str) -> Vec<Step> {
    let p = repo().join("rust/corpus/cli").join(format!("{name}.json"));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap();
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| Step { code: s["code"].as_i64().unwrap() as i32, stdout: s["stdout"].as_str().unwrap().into(), stderr: s["stderr"].as_str().unwrap().into() })
        .collect()
}

const APP2: &str = "fn api.hello(name: Text): Text {\n  text.greet(name) ++ \" Welcome back.\"\n}\n";
const LINTY: &str = "fn pick(a: Int, b: Int): Int {\n  let unused = a;\n  if a == a { b } else { b }\n}\n";
const BAD: &str = "fn broken(x: Int): Text {\n  x ++ \"!\"\n}\n";
/// The reference added an `Email.send` here: an effect that can't be undone, which prod must be
/// granted with a person's approval. Email is a library now (on `Http.send`, which needs an
/// origin, a new definition the steps don't expect), so the same steps add `Declassify`, the
/// built-in effect that can't be undone and needs no other definition; the reference's `Email`
/// reads as `Declassify` (see `normalize`).
const EMAIL: &str = "fn api.createUser(id: Text, name: Text): Text / {Db, Log, Declassify} {\n  Db.put(\"user:\" ++ id, name);\n  Log.info(\"created user \" ++ id);\n  declassify(Secret.wrap(id ++ \"@example.com\"), \"send the welcome email\");\n  \"created \" ++ id\n}\n";

fn script() -> Vec<Vec<&'static str>> {
    let routes = [
        "--route",
        "GET /hello/:name=api.hello",
        "--route",
        "POST /users/:id=api.createUser",
        "--route",
        "GET /users/:id=api.getUser",
        "--route",
        "GET /users=api.countUsers",
    ];
    let mut create = vec!["env", "create", "prod", "--grant", "Db,Log"];
    create.extend(routes);
    vec![
        vec!["ls"],
        vec!["init"],
        vec!["init"],
        vec!["edit", "app.shd", "--intent", "users API"],
        vec!["edit", "app.shd"],
        vec!["test"],
        vec!["ls"],
        vec!["ls", "--all", "--long"],
        vec!["view", "api.hello", "greet"],
        vec!["deps", "api.hello"],
        vec!["callers", "greet"],
        vec!["pack", "api.hello"],
        vec!["run", "api.hello", "Ada"],
        vec!["run", "api.createUser", "1", "Grace"],
        vec!["run", "api.countUsers"],
        vec!["run", "greet"],
        create,
        vec!["check", "prod"],
        vec!["promote", "prod"],
        vec!["env", "show", "prod"],
        vec!["env", "ls"],
        vec!["rename", "greet", "text.greet"],
        vec!["view", "api.hello"],
        vec!["fork", "main", "feature"],
        vec!["edit", "app2.shd", "--on", "feature", "--intent", "warmer hello"],
        vec!["diff", "main", "feature"],
        vec!["branches"],
        vec!["merge", "feature"],
        vec!["promote", "prod"],
        vec!["env", "show", "prod"],
        vec!["rollback", "prod"],
        vec!["env", "show", "prod"],
        vec!["env", "set", "prod", "--route", "GET /bye/:name=api.hello"],
        vec!["env", "set", "prod", "--grant", "Db,Log,Clock"],
        vec!["env", "show", "prod"],
        vec!["check", "prod"],
        vec!["edit", "email.shd", "--intent", "welcome email"],
        vec!["check", "prod"],
        vec!["promote", "prod"],
        vec!["log"],
        vec!["log", "--limit", "2"],
        vec!["lint"],
        vec!["lint", "list"],
        vec!["lint", "linty.shd"],
        vec!["lint", "set", "suspicious", "deny"],
        vec!["lint", "linty.shd"],
        vec!["lint", "allow", "unused_variable", "--in", "pick", "--reason", "kept on purpose"],
        vec!["lint", "list"],
        vec!["lint", "reset", "suspicious"],
        vec!["fix", "linty.shd", "--dry-run"],
        vec!["fix", "linty.shd"],
        vec!["edit", "bad.shd"],
        vec!["explain", "S0302"],
        vec!["explain", "unused_variable"],
        vec!["explain", "nope_lint"],
        vec!["frobnicate"],
        vec!["view"],
        vec!["view", "nope"],
        vec!["promote", "prd"],
        vec!["diff", "main", "nobranch"],
        vec!["delete", "pick"],
        vec!["promote"],
        vec!["env", "show", "dev"],
        vec!["requests"],
        vec!["trust", "show"],
        vec!["trust", "init", "--human", "human:morgan", "--dev"],
        vec!["trust", "show"],
        vec!["trust", "pending"],
        vec!["trust", "env", "prod", "--strict", "--min", "1"],
        vec!["trust", "show"],
        vec!["env", "show", "prod"],
        vec!["test"],
        vec!["ls", "--json"],
        vec!["view", "nope", "--json"],
        vec!["env", "show", "prod", "--json"],
        vec!["gc", "prod", "--dry-run"],
        vec!["gc", "prod", "--events", "1d", "--files", "12h"],
        vec!["gc", "prod", "--json"],
        vec!["gc", "nope"],
        vec!["gc", "prod", "--events", "soon"],
    ]
}

struct Step {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_script(work: &Path, bin: &[String], version: &str) -> Vec<Step> {
    setup(work);
    run_steps(work, bin, &script(), &[("SHADOW_HASH_VERSION", version.to_string())])
}

fn setup(work: &Path) {
    std::fs::create_dir_all(work).unwrap();
    std::fs::copy(repo().join("examples/app.shd"), work.join("app.shd")).unwrap();
    for (name, text) in [("app2.shd", APP2), ("linty.shd", LINTY), ("bad.shd", BAD), ("email.shd", EMAIL)] {
        std::fs::write(work.join(name), text).unwrap();
    }
}

/// Run steps in order. "{req}" in an argument is the request id the last pending answer named.
fn run_steps(work: &Path, bin: &[String], steps: &[Vec<&str>], env: &[(&str, String)]) -> Vec<Step> {
    let req_re = Regex::new(r"shadow approve (req_\w+)").unwrap();
    let mut req = String::new();
    let mut out = vec![];
    for args in steps {
        let args: Vec<String> = args.iter().map(|a| a.replace("{req}", &req)).collect();
        let mut cmd = Command::new(&bin[0]);
        // The reference was recorded with sh1 hashes and Ed25519 software keys.
        cmd.env("SHADOW_HASH_VERSION", "sh1").env("SHADOW_KEY_ALG", "ed25519");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let o = cmd
            .args(&bin[1..])
            .args(&args)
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
            .output()
            .unwrap();
        if let Some(c) = req_re.captures(&String::from_utf8_lossy(&o.stdout)) {
            req = c[1].to_string();
        }
        out.push(Step {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into(),
            stderr: String::from_utf8_lossy(&o.stderr).into(),
        });
    }
    out
}

/// The last one is a version as people read it: `keen-meadow 29cf17`.
const HASHES: &str =
    r"req_[0-9a-f]{16}|#[0-9a-f]{10}\b|sh2_[0-9a-f]{64}|sh1_[0-9a-f]{32}|SHA256:[A-Za-z0-9+/]{43}|\b[0-9a-f]{24}\b|\b[a-z]+-[a-z]+ [0-9a-f]{6}\b";

fn tokens(steps: &[Step]) -> HashSet<String> {
    let re = Regex::new(HASHES).unwrap();
    steps.iter().flat_map(|s| re.find_iter(&format!("{}{}", s.stdout, s.stderr)).map(|m| m.as_str().to_string()).collect::<Vec<_>>()).collect()
}

/// Signatures name their algorithm now ("alg" beside "format"); the reference's did not.
fn without_sig_alg(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Object(mut m) => {
            if m.contains_key("format") && m.get("alg").and_then(Value::as_str) == Some("ed25519") {
                m.remove("alg");
            }
            Value::Object(m.into_iter().map(|(k, x)| (k, without_sig_alg(x))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(without_sig_alg).collect()),
        x => x,
    }
}

fn normalize(steps: &[Step], work: &Path, shared: &HashSet<String>) -> Vec<(i32, String, String)> {
    let hashes = Regex::new(HASHES).unwrap();
    let time = Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z").unwrap();
    // Columns are as wide as what is in them.
    let ago = Regex::new(r"(just now|\d+ min ago)( ?)( *)").unwrap();
    let after_a_hash = Regex::new(r"(<h\d+>)  +").unwrap();
    let ms = Regex::new(r"in \d+(\.\d+)? ms").unwrap();
    let port = Regex::new(r"(localhost|127\.0\.0\.1):\d+").unwrap();
    let secret = Regex::new(r"([?#&/=])[A-Za-z0-9_-]{20,}").unwrap();
    let mut names: HashMap<String, String> = HashMap::new();
    let w = work.display().to_string();
    // Paths under the workspace, with `/` (the reference was written on Windows).
    let under = Regex::new(r#"<work>[^\s"']*"#).unwrap();
    // Builtins newer than the reference (Text.substring; the generic store pieces; Text.of, the `${...}` in text) show in type searches.
    let newer_builtins = Regex::new(r#"(\\n|\n)builtin +(Text\.substring : fn\(Text, Int, Int\) -> Text|Text\.of : fn\(a\) -> Text|(Objects|Seal|Secrets|Signing|Sshsig|Trust|Records|Net|Field|Task|Workflows|Durable|Signal|Derived|Derive|Island|Image)\.\w+ :|(Table\.getMany|Table\.ref|Table\.atomic|Db\.read|Db\.write) :|Http\.(fetchAuth|send|sendAuth|read|forward|readStream|sendStream) :|(Origin\.parse|Files\.receive) :|(Auth|Stream|EventDecoder)\.\w+ :|Request\.(get|post|put|patch|delete|head|withBody|withJson|withFormField|withQuery|withBytes|withTimeout|withAuth|bodyBytes|headerNames|queryAll|file|fileBytes|readStream|readForm) :|Response\.(bodyBytes|headerNames|headerValues|isOk|bytes|redirectWith|decode|stream) :|Bytes\.(readInt|readUint|ofInt|ofUint|join|find) :|(Json\.canonical|Json\.without|Hash\.of|Hash\.matches|Secret\.map|Secret\.equals|Secret\.pick) :)[^\\\n"]*"#).unwrap();
    let doc_lints =
        Regex::new(r"\n  ((stale|missing)_docs|deprecated|unused_import|endless_recursion|shadowed_impl|whole_table) +[a-z]+ +[a-z]+\*? +[^\n]*").unwrap();
    let data = Regex::new(r"\n(    |  [!~] [^\n]* now )(reads|writes|sends|answers with|calls) [^\n]*").unwrap();
    let data_reason = Regex::new(r"; now (writes|sends|answers with|calls) [^;\n]*?: (GET|POST) [^;)\n]*").unwrap();
    let email = Regex::new(r"\bEmail\b").unwrap();
    // Email and Payments came out of the runtime after it (libraries on Http.send): type
    // searches listed their builtins, and lists of effects named them.
    // Http.get and Http.fetch became Http.read after it, and Http.forward performs Net now.
    let removed_builtins = Regex::new(r#"(\\n|\n)builtin +(Email\.send|Payments\.charge|Http\.get|Http\.fetch|Http\.forward) :[^\\\n"]*"#).unwrap();
    let rolled_back = Regex::new(r"\n  rolled back from: [^\n]*").unwrap();
    // A failed test only said "returned false".
    let why = Regex::new(r"(FAIL \w+: )`[^\n]*` is false(\n    `[^\n]*` is [^\n]*)*").unwrap();
    let mut fix = |s: &str| -> String {
        let s = s.replace(&w, "<work>");
        let s = removed_builtins.replace_all(&s, "").to_string();
        let s = s.replace("Events, Email, Payments, Declassify", "Events, Declassify");
        // The reference's welcome email is a `Declassify` here (see EMAIL).
        let s = email.replace_all(&s, "Declassify").to_string();
        // Config, RateLimit, CodeStore, Objects, Seal, Secrets and Test (and Net) came after the reference; lists of effects name them.
        let s = s
            .replace("Http, Net, Clock", "Http, Clock")
            .replace("`Http`, `Net`, `Clock`", "`Http`, `Clock`")
            .replace("Log, Config, RateLimit, CodeStore, Objects, Seal, Secrets, Test, Events", "Log, Events")
            .replace("`Log`, `Config`, `RateLimit`, `CodeStore`, `Objects`, `Seal`, `Secrets`, `Test`, `Events`", "`Log`, `Events`");
        // Added after the reference was frozen: the Jobs effect (in effect lists and in the
        // grants of `shadow init`'s dev environment) and its error S0406 in the explain index.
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
            .replace("S0409  an island must be named functions and plain data\\n", "")
            .replace("S0409  an island must be named functions and plain data\n", "")
            .replace("S0406  a job must be a named function\\n", "")
            .replace("S0406  a job must be a named function\n", "");
        // Builtins added after it: Text.substring, Task.*, Table.getMany, ..., which `shadow find` by type can list.
        let s = newer_builtins.replace_all(&s, "").to_string();
        // Docs came after it: the stale_docs and missing_docs lints in `shadow lint list`, and so did
        // imports and their unused_import lint, and the endless_recursion lint.
        let s = doc_lints.replace_all(&s, "").to_string();
        let s = why.replace_all(&s, "${1}returned false").to_string();
        // What a route does with data came after it: in the evidence, on the approval screen, and
        // among the reasons to ask for an approval.
        let s = data.replace_all(&s, "").to_string();
        let s = data_reason.replace_all(&s, "").to_string();
        // Library READMEs came after it: `shadow lib name`, `--notes`, summaries, and the hint
        // a release without a README gets.
        let s = s
            .replace("  shadow lib name <owner/name>              this branch is that library: its docs (README, guides, `///`)\n                                            write its names as users do, `ui.page` for shadowlang/ui\n", "")
            // So did releases that a person signs on a Hub (`propose`, `proposed`, `handover`).
            .replace("\n  shadow lib propose <owner/name> <version> [--notes <changes.md>]\n                                            make the same release for a person to sign: they read what\n                                            it changes on the Hub and approve it with their passkey\n  shadow lib proposed [--withdraw <owner/name> <version>]\n                                            releases waiting for an approval\n  shadow lib handover <owner/name> [--key <its key>]\n                                            the key that signed its releases gives the library to your\n                                            passkeys; needed once, where that key is", "")
            .replace("\n                 [--notes <changes.md>]     sign this branch as a release; the version number must\n                                            match the API change (removed or retyped = major); the\n                                            README's first paragraph is its summary, --notes its release notes\n", "\n                                            sign this branch as a release; the version number must\n                                            match the API change (removed or retyped = major)\n")
            .replace("names and summaries in the registry", "names in the registry")
            // The project's own libraries came to need no registry after it.
            .replace("\n            (shadowlang/* libraries need none: they come from the public one)", "")
            .replace("  no README: a README.md says what the library is for and how to start, on the registry and in `shadow doc` (`shadow save README.md`)\n", "");
        // `shadow init` writes an AGENTS.md since then.
        let s = s
            .replace("wrote AGENTS.md, which tells coding agents how to work here (CLAUDE.md points to it)\n", "")
            .replace("wrote AGENTS.md, which tells coding agents how to work here (CLAUDE.md points to it)\\n", "");
        // Branch rules came after it: a new trust root asks for a person's approval before an
        // agent's changes land on main, and describing the root says so.
        let s = s.replace("  branch main: 1 person approves an agent's changes\n", "").replace("  branch main: 1 person approves an agent's changes\\n", "");
        // Going forward again came after it: `env show` lists the versions a rollback left.
        let s = rolled_back.replace_all(&s, "").to_string();
        let s = under.replace_all(&s, |c: &regex::Captures| c[0].replace('\\', "/")).to_string();
        let s = time.replace_all(&s, "<time>").to_string();
        let s = ago.replace_all(&s, "<ago>$2").to_string();
        let s = ms.replace_all(&s, "in <n> ms").to_string();
        let s = port.replace_all(&s, "$1:<port>").to_string();
        let s = if s.contains("http://") { secret.replace_all(&s, "$1<secret>").to_string() } else { s };
        let s = hashes
            .replace_all(&s, |c: &regex::Captures| {
                let t = c[0].to_string();
                if shared.contains(&t) {
                    return t;
                }
                // Keys count apart from versions: a record has more hashes now than the reference's.
                let kind = if t.starts_with("SHA256:") { "k" } else { "h" };
                let n = names.values().filter(|x| x[1..].starts_with(kind)).count();
                names.entry(t).or_insert_with(|| format!("<{kind}{n}>")).clone()
            })
            .to_string();
        after_a_hash.replace_all(&s, "$1  ").to_string()
    };
    let sig = Regex::new(r#""U1NIU0lH[A-Za-z0-9+/=]*""#).unwrap();
    // --json output: the same values, keys in any order.
    let canon = |s: String| -> String {
        let s = sig.replace_all(&s, "\"<sig>\"").to_string();
        match serde_json::from_str::<serde_json::Value>(&s) {
            Ok(v) => serde_json::to_string_pretty(&sorted(without_newer_keys(without_sig_alg(v)))).unwrap(),
            Err(_) => s,
        }
    };
    steps.iter().map(|s| (s.code, canon(fix(&s.stdout)), fix(&s.stderr))).collect()
}

/// Keys newer than the reference: a release's README summary and notes (left out when empty),
/// and the versions an environment was rolled back from.
fn without_newer_keys(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Object(mut m) => {
            if m.get("summary").and_then(Value::as_str) == Some("") {
                m.remove("summary");
            }
            if m.get("notes") == Some(&Value::Null) {
                m.remove("notes");
            }
            if m.get("readme") == Some(&Value::Bool(false)) {
                m.remove("readme");
            }
            m.remove("rolledBack");
            Value::Object(m.into_iter().map(|(k, x)| (k, without_newer_keys(x))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(without_newer_keys).collect()),
        x => x,
    }
}

fn sorted(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => {
            let mut kv: Vec<_> = m.into_iter().collect();
            kv.sort_by(|a, b| a.0.cmp(&b.0));
            serde_json::Value::Object(kv.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        serde_json::Value::Array(a) => serde_json::Value::Array(a.into_iter().map(sorted).collect()),
        x => x,
    }
}

#[test]
fn same_output_as_the_reference() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let tmp = tempfile::tempdir().unwrap();
    let rs_work = tmp.path().join("rs");
    let rs = run_script(&rs_work, &rs_bin(), "sh1");
    compare_or_record("script", &script(), &rs, &rs_work);
}

/// The same script with sh2 hashes: identical but for a consistent renaming of hashes.
#[test]
fn same_output_as_the_reference_in_sh2() {
    let tmp = tempfile::tempdir().unwrap();
    let rs_work = tmp.path().join("rs");
    let rs = run_script(&rs_work, &rs_bin(), "sh2");
    let full = Regex::new(r"sh2_[0-9a-f]{64}").unwrap();
    let all: String = rs.iter().map(|s| format!("{}{}", s.stdout, s.stderr)).collect();
    assert!(full.is_match(&all), "the sh2 run printed no sh2 hashes");
    assert!(!all.contains("sh1_"), "the sh2 run printed an sh1 hash");
    compare(&script(), &reference("script"), &reference_work(), &rs, &rs_work);
}

/// A workspace made by an sh1 build and carried on by an sh2 one: everything the sh1 build
/// stored (definitions, namespaces, records, the trust log) still loads and checks, and the
/// rest of the script answers as the reference did.
#[test]
fn an_sh1_workspace_carries_on_in_sh2() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("rs");
    setup(&work);
    let steps = script();
    let split = steps.iter().position(|a| a.first() == Some(&"rename")).unwrap();
    let sh2 = [("SHADOW_HASH_VERSION", "sh2".to_string())];
    let mut rs = run_steps(&work, &rs_bin(), &steps[..split], &[("SHADOW_HASH_VERSION", "sh1".to_string())]);
    // The upgrade: one rehash, then the rest of the script as if nothing happened.
    let moved = run_steps(&work, &rs_bin(), &[vec!["store", "rehash"]], &sh2);
    assert_eq!(moved[0].code, 0, "{}{}", moved[0].stdout, moved[0].stderr);
    assert!(moved[0].stdout.starts_with("rehashed to sh2: "), "{}", moved[0].stdout);
    assert!(moved[0].stdout.contains("branch main: ") && moved[0].stdout.contains("env prod: "), "{}", moved[0].stdout);
    let again = run_steps(&work, &rs_bin(), &[vec!["store", "rehash"]], &sh2);
    assert!(again[0].stdout.contains("already in sh2"), "a second rehash has nothing to do: {}", again[0].stdout);
    rs.extend(run_steps(&work, &rs_bin(), &steps[split..], &sh2));
    // Compare as if the whole run had been in sh2: what the sh1 half printed, through the
    // store's rehash map (full hashes and their #short forms).
    let store = shadow_core::FsStore::open(work.join(".shadow/store")).unwrap();
    let mut map: Vec<(String, String)> = vec![];
    for k in store.list("rehash/").unwrap() {
        let v: serde_json::Value = serde_json::from_str(&store.get(&k).unwrap().unwrap().body).unwrap();
        let (old, new) = (k["rehash/".len()..].to_string(), v["to"].as_str().unwrap().to_string());
        map.push((format!("#{}", &old[4..14]), format!("#{}", &new[4..14])));
        map.push((Look::default().version(&old), Look::default().version(&new)));
        map.push((old, new));
    }
    assert!(map.len() > 20, "the rehash map has {} entries", map.len());
    map.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    for st in rs[..split].iter_mut() {
        for (old, new) in &map {
            st.stdout = st.stdout.replace(old, new);
            st.stderr = st.stderr.replace(old, new);
        }
    }
    let later: String = rs[split..].iter().map(|s| format!("{}{}", s.stdout, s.stderr)).collect();
    assert!(later.contains("sh2_"), "the sh2 half wrote no sh2 hashes");
    // Cached test results are keyed by a fingerprint of the test handlers, itself a content
    // hash, so the sh2 build runs each test once more instead of reusing the sh1 result.
    // The rehash itself wrote one more record for each environment.
    let cached = Regex::new(r"\(\d+ run, \d+ cached by hash\)").unwrap();
    let seq = Regex::new(r#"  seq \d+  |"seq": \d+"#).unwrap();
    let blur = |v: Vec<Step>| -> Vec<Step> {
        v.into_iter()
            .map(|s| {
                let out = cached.replace_all(&s.stdout, "(<n> run, <n> cached by hash)");
                Step {
                    code: s.code,
                    stdout: seq
                        .replace_all(&out, |c: &regex::Captures| if c[0].starts_with('"') { "\"seq\": 0".to_string() } else { "  seq <n>  ".to_string() })
                        .into(),
                    stderr: s.stderr,
                }
            })
            .collect()
    };
    compare(&steps, &blur(reference("script")), &reference_work(), &blur(rs), &work);
}

/// New definitions in sh2 over an sh1 namespace make a version only as strong as its sh1
/// links: promote refuses it until `shadow store rehash` moves the store.
#[test]
fn mixed_versions_wait_for_a_rehash() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("rs");
    setup(&work);
    let sh1 = [("SHADOW_HASH_VERSION", "sh1".to_string())];
    let sh2 = [("SHADOW_HASH_VERSION", "sh2".to_string())];
    std::fs::write(work.join("shout.shd"), "fn api.shout(name: Text): Text {\n  greet(name) ++ \"!\"\n}\n").unwrap();
    let first = run_steps(&work, &rs_bin(), &[vec!["init"], vec!["edit", "app.shd"], vec!["promote"]], &sh1);
    assert!(first.iter().all(|s| s.code == 0));
    let r = run_steps(&work, &rs_bin(), &[vec!["edit", "shout.shd"], vec!["promote"]], &sh2);
    assert_eq!(r[0].code, 0, "{}", r[0].stderr);
    assert_ne!(r[1].code, 0, "promote must refuse a mixed version");
    let said = format!("{}{}", r[1].stdout, r[1].stderr);
    assert!(said.contains("mixes hash versions") && said.contains("shadow store rehash"), "{said}");
    let r = run_steps(
        &work,
        &rs_bin(),
        &[vec!["store", "rehash", "--dry-run"], vec!["promote"], vec!["store", "rehash"], vec!["promote"], vec!["run", "api.shout", "Ada"]],
        &sh2,
    );
    assert!(r[0].stdout.starts_with("would rehash to sh2"), "{}", r[0].stdout);
    assert_ne!(r[1].code, 0, "a dry run changes nothing");
    assert_eq!(r[2].code, 0, "{}{}", r[2].stdout, r[2].stderr);
    assert_eq!(r[3].code, 0, "{}{}", r[3].stdout, r[3].stderr);
    assert_eq!(r[4].code, 0, "{}{}", r[4].stdout, r[4].stderr);
    assert!(r[4].stdout.trim().ends_with("!!"), "{}", r[4].stdout);
}

/// A strict environment behind a Hub moves only when a human approves the move, once; the
/// approver is shown the move re-derived from the code, not the requester's word for it.
#[test]
fn a_strict_environment_moves_once_a_human_approves() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = rs_bin();
    let work = tmp.path().join("rs");
    setup(&work);
    let sh1 = [("SHADOW_HASH_VERSION", "sh1".to_string())];
    let before: Vec<Vec<&str>> = vec![
        vec!["init"],
        vec!["edit", "app.shd"],
        vec!["env", "create", "prod", "--grant", "Db,Log", "--route", "GET /hello/:name=api.hello"],
        vec!["promote", "prod"],
        vec!["trust", "init", "--human", "human:morgan", "--dev"],
        vec!["trust", "env", "prod", "--strict"],
    ];
    let first = run_steps(&work, &bin, &before, &sh1);
    assert!(first.iter().all(|s| s.code == 0), "setup failed: {}", first.iter().map(|s| format!("{}{}", s.stdout, s.stderr)).collect::<String>());
    let hub = start_hub_in(&work, &bin, "sh2");
    let env = [("SHADOW_STORE", hub.url.clone()), ("SHADOW_STORE_TOKEN", hub.token.clone()), ("SHADOW_HASH_VERSION", "sh2".to_string())];
    let steps: Vec<Vec<&str>> = vec![
        vec!["store", "rehash"],
        vec!["approve", "{req}", "--env", "prod"],
        vec!["store", "rehash"],
        vec!["store", "rehash"],
        vec!["env", "show", "prod", "--json"],
        vec!["requests"],
    ];
    let r = run_steps(&work, &bin, &steps, &env);
    drop(hub);
    let show = |i: usize| format!("{}{}", r[i].stdout, r[i].stderr);
    assert_eq!(r[0].code, 3, "{}", show(0));
    assert!(r[0].stdout.contains("env prod: waiting for approval"), "{}", show(0));
    assert!(r[0].stdout.contains("branch main: "), "{}", show(0));
    assert_eq!(r[1].code, 0, "{}", show(1));
    assert_eq!(r[2].code, 0, "{}", show(2));
    assert!(r[2].stdout.contains("env prod: "), "{}", show(2));
    assert!(r[3].stdout.contains("already in sh2"), "{}", show(3));
    let rec: serde_json::Value = serde_json::from_str(&r[4].stdout).unwrap_or_else(|e| panic!("{e}: {}", show(4)));
    let ns = rec.pointer("/record/ns").or_else(|| rec.get("ns")).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    assert!(ns.starts_with("sh2_") || r[4].stdout.contains("\"ns\": \"sh2_"), "prod serves sh2 now: {}", show(4));
}

/// This build's run against what is recorded in rust/corpus/cli/<name>.json. With
/// `SHADOW_WRITE_REFERENCE` set, the steps that differ are recorded there first.
fn compare_or_record(name: &str, steps: &[Vec<&str>], rs: &[Step], rs_work: &Path) {
    let mut want = reference(name);
    if std::env::var_os("SHADOW_WRITE_REFERENCE").is_some() {
        let path = rs_work.display().to_string();
        let said = |s: &str| s.replace(&path, "<work>");
        // Where a step that differs names what another step names, by an id made at random, they
        // are all recorded again.
        for only_these in [true, false] {
            let differ = differing(&want, rs, rs_work);
            if differ.is_empty() {
                break;
            }
            for (i, step) in rs.iter().enumerate().filter(|(i, _)| !only_these || differ.contains(i)) {
                want[i] = Step { code: step.code, stdout: said(&step.stdout), stderr: said(&step.stderr) };
            }
        }
        let all: Vec<serde_json::Value> = want.iter().map(|s| serde_json::json!({ "code": s.code, "stdout": s.stdout, "stderr": s.stderr })).collect();
        let to = repo().join("rust/corpus/cli").join(format!("{name}.json"));
        std::fs::write(to, serde_json::to_string_pretty(&all).unwrap() + "\n").unwrap();
    }
    compare(steps, &want, &reference_work(), rs, rs_work);
}

/// The steps of a run that don't say what is recorded for them.
fn differing(want: &[Step], rs: &[Step], rs_work: &Path) -> Vec<usize> {
    let shared: HashSet<String> = tokens(want).intersection(&tokens(rs)).cloned().collect();
    let (was, now) = (normalize(want, &reference_work(), &shared), normalize(rs, rs_work, &shared));
    (0..rs.len()).filter(|i| was[*i] != now[*i]).collect()
}

/// The reference (`want`) against this build's run (`rs`).
fn compare(steps: &[Vec<&str>], want: &[Step], want_work: &Path, rs: &[Step], rs_work: &Path) {
    let (tt, rt) = (tokens(want), tokens(rs));
    let shared: HashSet<String> = tt.intersection(&rt).cloned().collect();
    let tn = normalize(want, want_work, &shared);
    let rn = normalize(rs, rs_work, &shared);
    if let Some(dump) = std::env::var_os("SHADOW_DIFF_DUMP") {
        let text: Vec<String> = steps.iter().zip(&rn).map(|(a, s)| format!("$ shadow {}  (exit {})\n{}{}", a.join(" "), s.0, s.1, s.2)).collect();
        std::fs::write(dump, text.join("\n")).unwrap();
    }
    let mut diffs = vec![];
    for (i, args) in steps.iter().enumerate() {
        let (a, b) = (&tn[i], &rn[i]);
        if a != b {
            diffs.push(format!(
                "step {i}: shadow {}\n--- reference (exit {})\n{}{}\n--- this build (exit {})\n{}{}",
                args.join(" "),
                a.0,
                a.1,
                if a.2.is_empty() { String::new() } else { format!("[stderr]\n{}", a.2) },
                b.0,
                b.1,
                if b.2.is_empty() { String::new() } else { format!("[stderr]\n{}", b.2) }
            ));
        }
    }
    assert!(diffs.is_empty(), "{} of {} steps differ:\n\n{}", diffs.len(), steps.len(), diffs.join("\n\n"));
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

fn start_hub(work: &Path, bin: &[String]) -> Hub {
    start_hub_in(work, bin, "sh1")
}

fn start_hub_in(work: &Path, bin: &[String], version: &str) -> Hub {
    use std::io::{BufRead, BufReader};
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut child = Command::new(&bin[0])
        .env("SHADOW_HASH_VERSION", version)
        .env("SHADOW_KEY_ALG", "ed25519")
        .args(&bin[1..])
        .args(["hub", "serve", "--port", &port.to_string(), "--host", "127.0.0.1"])
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("NO_COLOR", "1")
        .env("SHADOW_STD_SOURCE", concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/std/0.1.0")) // recorded with std 0.1.0
        .stderr(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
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

fn hub_script() -> Vec<Vec<&'static str>> {
    vec![
        vec!["trust", "show"],
        vec!["env", "show", "prod"],
        vec!["edit", "email.shd", "--as", "agent:bot", "--intent", "welcome email"],
        vec!["env", "set", "prod", "--grant", "Db,Log,Declassify", "--as", "agent:bot"],
        vec!["requests", "prod"],
        vec!["approve", "{req}", "--env", "prod"],
        vec!["requests"],
        vec!["env", "set", "prod", "--grant", "Db,Log,Declassify", "--as", "agent:bot"],
        vec!["check", "prod", "--as", "agent:bot"],
        vec!["promote", "prod", "--as", "agent:bot"],
        vec!["approve", "{req}", "--env", "prod"],
        vec!["promote", "prod", "--as", "agent:bot"],
        vec!["env", "show", "prod"],
        vec!["rollback", "prod", "--as", "agent:bot"],
        vec!["env", "show", "prod"],
        vec!["trust", "pending"],
        vec!["approve", "nope", "--env", "prod"],
        vec!["log", "--limit", "3"],
        vec!["test"],
    ]
}

/// A strict environment behind a Hub: the command line asks for approval, approves with a
/// development key, and finishes the change as the reference did.
#[test]
fn same_output_behind_a_hub() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let tmp = tempfile::tempdir().unwrap();
    let bin = rs_bin();
    let create = vec!["env", "create", "prod", "--grant", "Db,Log", "--route", "GET /hello/:name=api.hello", "--route", "POST /users/:id=api.createUser"];
    // A Hub refuses to make a development root, so the root (and the strict rule) are made
    // on the plain store first; the Hub then serves that store.
    let before: Vec<Vec<&str>> = vec![
        vec!["init"],
        vec!["edit", "app.shd"],
        create,
        vec!["promote", "prod"],
        vec!["trust", "init", "--human", "human:morgan", "--dev"],
        vec!["trust", "env", "prod", "--strict"],
    ];
    let work = tmp.path().join("rs-rs");
    setup(&work);
    let first = run_steps(&work, &bin, &before, &[]);
    assert!(first.iter().all(|s| s.code == 0), "setup failed: {}", first.iter().map(|s| format!("{}{}", s.stdout, s.stderr)).collect::<String>());
    // The reference came before branch rules: its agent edits main directly, so drop main's
    // rule (outside the compared steps).
    let off = run_steps(&work, &bin, &[vec!["trust", "branch", "main", "--off"]], &[]);
    assert!(off.iter().all(|s| s.code == 0), "trust branch main --off: {}", off.iter().map(|s| format!("{}{}", s.stdout, s.stderr)).collect::<String>());
    let hub = start_hub(&work, &bin);
    let env = [("SHADOW_STORE", hub.url.clone()), ("SHADOW_STORE_TOKEN", hub.token.clone())];
    let mut steps = first;
    steps.extend(run_steps(&work, &bin, &hub_script(), &env));
    drop(hub);
    let mut all = before.clone();
    all.extend(hub_script());
    // How many tests a run finds cached depends on what ran them first.
    let cache = Regex::new(r"\(\d+ run, \d+ cached by hash\)").unwrap();
    for st in steps.iter_mut() {
        st.stdout = cache.replace_all(&st.stdout, "(<cache>)").to_string();
        // The entry that dropped main's rule.
        st.stdout = st.stdout.replace("  3 entries; threshold", "  2 entries; threshold");
    }
    compare_or_record("hub", &all, &steps, &work);
}

/// A step of the workbench script: a command, or a change to a file between commands.
enum Wb {
    Run(Vec<&'static str>),
    Replace(&'static str, &'static str, &'static str),
    Append(&'static str, &'static str),
}

fn workbench_script() -> Vec<Wb> {
    use Wb::*;
    vec![
        Run(vec!["init"]),
        Run(vec!["edit", "app.shd", "--intent", "users API"]),
        Run(vec!["find", "greet"]),
        Run(vec!["find", "gret"]),
        Run(vec!["find", "Text -> Text"]),
        Run(vec!["find", ": Text -> Text / {}"]),
        Run(vec!["find", "Text, Text -> Text"]),
        Run(vec!["find", "List<a>, fn(a) -> b -> List<b>"]),
        Run(vec!["find", "Option<a>"]),
        Run(vec!["find", "!db"]),
        Run(vec!["find", "!Paymnts"]),
        Run(vec!["find", ": Text -> Notee"]),
        Run(vec!["env", "create", "prod", "--grant", "Db,Log", "--route", "GET /hello/:name=api.hello", "--route", "GET /users/:id=api.getUser"]),
        Run(vec!["promote", "prod"]),
        Run(vec!["env", "set", "prod", "--route", "POST /users/:id=api.createUser", "--route", "GET /hello/:name=greet"]),
        Run(vec!["find", "GET /hello/ada"]),
        Run(vec!["find", "/users/1", "--env", "prod"]),
        Run(vec!["find", "/users/1", "--json"]),
        Run(vec!["find", "/users/1"]),
        Run(vec!["find", "PUT /nothing"]),
        Run(vec!["find", "users", "--json"]),
        Run(vec!["find", "!Db", "--json"]),
        Run(vec!["find", "GET /hello/x", "--json"]),
        Run(vec!["scratch", "greet", "api.hello"]),
        Run(vec!["scratch", "--find", "!Db"]),
        Run(vec!["scratch", "--find", "GET /users/7"]),
        Run(vec!["scratch", "--callers", "greet"]),
        Run(vec!["scratch", "nope"]),
        Run(vec!["scratch", "greet", "api.hello", "--out", "wb.shd"]),
        Run(vec!["save", "wb.shd"]),
        Replace("wb.shd", "  \"Hello, \" ++ name ++ \"!\"\n}", "  // a comment is not a change\n  \"Hello, \" ++ name ++ \"!\"\n}"),
        Run(vec!["save", "wb.shd"]),
        Replace("wb.shd", "fn greet(name: Text)", "fn greet(name Text)"),
        Run(vec!["save", "wb.shd"]),
        Replace("wb.shd", "fn greet(name Text)", "fn greet(name: Text)"),
        Replace("wb.shd", "\"Hello, \" ++ name", "\"Hello, \" ++ 3"),
        Run(vec!["save", "wb.shd"]),
        Run(vec!["save", "wb.shd", "--json"]),
        Replace("wb.shd", "\"Hello, \" ++ 3", "\"Hi, \" ++ name"),
        Run(vec!["save", "wb.shd", "--intent", "warmer"]),
        Run(vec!["log", "--limit", "1"]),
        Run(vec!["save", "wb.shd"]),
        Replace("wb.shd", "fn greet(", "fn greeting("),
        Replace("wb.shd", "greet(name)", "greeting(name)"),
        Run(vec!["save", "wb.shd"]),
        Append("wb.shd", "\nfn greetTwice(n: Text): Text { greeting(n) ++ greeting(n) }\n"),
        Run(vec!["save", "wb.shd"]),
        Run(vec!["ls"]),
        // Someone else changes greetTwice; the workbench's edit to it is refused.
        Run(vec!["edit", "other.shd", "--as", "agent:claude", "--intent", "stub twice"]),
        Replace("wb.shd", "greeting(n) ++ greeting(n)", "greeting(n) ++ \" \" ++ greeting(n)"),
        Run(vec!["save", "wb.shd"]),
        // (save of a missing file.)
        Run(vec!["save"]),
    ]
}

fn run_workbench(work: &Path, bin: &[String]) -> (Vec<Vec<&'static str>>, Vec<Step>) {
    setup(work);
    std::fs::write(work.join("other.shd"), "fn greetTwice(n: Text): Text { \"twice\" }\n").unwrap();
    let mut args = vec![];
    let mut out = vec![];
    for s in workbench_script() {
        match s {
            Wb::Run(a) => {
                out.extend(run_steps(work, bin, std::slice::from_ref(&a), &[]));
                args.push(a);
            }
            Wb::Replace(file, from, to) => {
                let p = work.join(file);
                let text = std::fs::read_to_string(&p).unwrap();
                assert!(text.contains(from), "{file} has no {from:?}:\n{text}");
                std::fs::write(&p, text.replacen(from, to, 1)).unwrap();
            }
            Wb::Append(file, more) => {
                let p = work.join(file);
                let text = std::fs::read_to_string(&p).unwrap();
                std::fs::write(&p, text + more).unwrap();
            }
        }
    }
    (args, out)
}

#[test]
fn find_scratch_and_save_like_the_reference() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let tmp = tempfile::tempdir().unwrap();
    let rs_work = tmp.path().join("rs");
    let (steps, rs) = run_workbench(&rs_work, &rs_bin());
    compare_or_record("workbench", &steps, &rs, &rs_work);
    // The workbench file ends the same.
    let want = std::fs::read_to_string(repo().join("rust/corpus/cli/workbench.shd")).unwrap();
    assert_eq!(std::fs::read_to_string(rs_work.join("wb.shd")).unwrap(), want);
}

/// One step of the library script: a command in the publisher's or the app's workspace, or a file to write.
enum Lib {
    Pub(Vec<&'static str>),
    App(Vec<&'static str>),
    Write(&'static str, &'static str),
}

fn lib_script() -> Vec<Lib> {
    use Lib::*;
    vec![
        Pub(vec!["init", "--no-dev"]),
        Write(
            "text.shd",
            "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }\npub fn ping(t: Text): Unit / {Log} { Log.info(t) }\npub fn twice(t: Text): Text { std.Text.repeat(t, 2) }\nfn internal.pad(t: Text): Text { \" \" ++ t }\ntest shoutWorks { shout(\"hi\") == \"HI!\" }\ntest padFails { internal.pad(\"a\") == \"a\" }\n",
        ),
        Pub(vec!["edit", "../text.shd"]),
        Pub(vec!["lib", "publish", "acme/text"]),
        Pub(vec!["lib", "publish", "Acme/Text", "1.0.0"]),
        Pub(vec!["lib", "publish", "acme/text", "1.0.0"]),
        Pub(vec!["lib", "publish", "acme/text", "1.0.0"]),
        Pub(vec!["lib", "search"]),
        Pub(vec!["lib", "search", "TEXT", "--json"]),
        Pub(vec!["lib", "search", "nope"]),
        App(vec!["init", "--no-dev", "--no-std"]),
        App(vec!["lib", "ls"]),
        App(vec!["lib", "show", "acme/text"]),
        App(vec!["lib", "show", "acme/txt"]),
        App(vec!["lib", "add", "acme/text"]),
        App(vec!["lib", "add", "acme/text", "--allow", "Log"]),
        App(vec!["lib", "add", "acme/text", "--allow", "Log"]),
        App(vec!["lib", "ls"]),
        App(vec!["lib", "ls", "--json"]),
        App(vec!["lib", "show", "text"]),
        Write("hello.shd", "fn hello(n: Text): Text { text.twice(text.shout(n)) }\n"),
        App(vec!["edit", "../hello.shd"]),
        App(vec!["run", "hello", "ada"]),
        App(vec!["lib", "test", "text"]),
        Write("text.shd", "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!!\" }\n"),
        Pub(vec!["edit", "../text.shd"]),
        Pub(vec!["lib", "publish", "acme/text", "1.0.1"]),
        App(vec!["lib", "diff", "text"]),
        App(vec!["lib", "diff", "text", "--json"]),
        App(vec!["lib", "upgrade", "text", "--dry-run"]),
        App(vec!["lib", "upgrade", "text"]),
        App(vec!["lib", "upgrade", "text"]),
        App(vec!["run", "hello", "ada"]),
        App(vec!["lib", "upgrade", "text", "--version", "1.0.0"]),
        App(vec!["lib", "remove", "text"]),
        App(vec!["lib", "verify"]),
        App(vec!["lib", "verify", "--json"]),
        Write("text.shd", "pub fn whisper(t: Text): Text { Text.lower(t) }\n"),
        Pub(vec!["edit", "../text.shd"]),
        Pub(vec!["lib", "publish", "acme/text", "1.0.2"]),
        Pub(vec!["lib", "publish", "acme/text", "1.1.0", "--json"]),
        Pub(vec!["lib", "delete", "ping"]),
        App(vec!["lib", "diff", "text"]),
        App(vec!["lib", "add", "std"]),
        App(vec!["lib", "show", "std"]),
        App(vec!["lib", "ls"]),
        App(vec!["lib", "add"]),
        App(vec!["lib", "frob"]),
        App(vec!["delete", "hello"]),
        App(vec!["lib", "remove", "text"]),
        App(vec!["lib", "ls"]),
    ]
}

/// Run the library script with one command line for the publisher and one for the app.
fn run_lib(work: &Path, publisher: &[String], app: &[String]) -> (Vec<Vec<&'static str>>, Vec<Step>) {
    std::fs::create_dir_all(work.join("pub")).unwrap();
    std::fs::create_dir_all(work.join("app")).unwrap();
    let env = [("SHADOW_REGISTRY", work.join("registry").display().to_string())];
    let (mut args, mut out) = (vec![], vec![]);
    for s in lib_script() {
        let (dir, bin, a) = match s {
            Lib::Pub(a) => ("pub", publisher, a),
            Lib::App(a) => ("app", app, a),
            Lib::Write(file, text) => {
                std::fs::write(work.join(file), text).unwrap();
                continue;
            }
        };
        out.extend(run_steps(&work.join(dir), bin, std::slice::from_ref(&a), &env));
        args.push(a);
    }
    (args, out)
}

#[test]
fn libraries_like_the_reference() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("rs");
    let (steps, rs) = run_lib(&work, &rs_bin(), &rs_bin());
    compare_or_record("libraries", &steps, &rs, &work);
}
