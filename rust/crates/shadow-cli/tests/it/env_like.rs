//! `shadow env create <env> --like <other>`: an environment for the same code as another.

use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn run(work: &Path, args: &[&str], stdin: &str) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let o = child.wait_with_output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn ok(work: &Path, args: &[&str]) -> String {
    let (done, out) = run(work, args, "");
    assert!(done, "shadow {}: {out}", args.join(" "));
    out
}

fn config(work: &Path, env: &str) -> Value {
    serde_json::from_str::<Value>(&ok(work, &["env", "show", env, "--json"])).unwrap()["config"].clone()
}

#[test]
fn an_environment_starts_with_what_another_serves() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    let app = "fn hello(name: Text): Text { \"hi \" ++ name }\nfn tick(): Unit / {Log} { Log.info(\"tick\") }\n";
    std::fs::write(work.join("app.shd"), app).unwrap();
    ok(work, &["init"]);
    ok(work, &["edit", "app.shd", "--intent", "hello"]);
    ok(work, &["env", "set", "dev", "--grant", "Clock,Log", "--route", "GET /hello/:name=hello", "--schedule", "nightly=daily at 03:00 UTC=tick"]);
    ok(work, &["promote"]);

    // The routes and schedules, and the one grant that its code uses.
    let out = ok(work, &["env", "create", "prod", "--like", "dev"]);
    assert!(out.starts_with("created prod: grants {Log}, 1 route, 1 schedule\n"), "{out}");
    assert_eq!(config(work, "prod")["routes"], config(work, "dev")["routes"]);
    ok(work, &["promote", "prod"]);

    // --route and --grant come on top; without a + the grants are those named.
    let out = ok(work, &["env", "create", "beta", "--like", "dev", "--route", "GET /hi/:name=hello", "--grant", "+Random"]);
    assert_eq!(out, "created beta: grants {Log, Random}, 2 routes, 1 schedule\n");
    ok(work, &["env", "create", "gamma", "--like", "dev", "--grant", "Random"]);
    assert_eq!(config(work, "gamma")["grants"], json!(["Random"]));

    // Its secrets are sealed to it, so the new one needs its own.
    ok(work, &["secret", "keygen", "prod"]);
    let (done, out) = run(work, &["secret", "set", "prod", "stripeKey", "--for", "https://api.stripe.com", "--for", "signing"], "sk_1");
    assert!(done, "{out}");
    let out = ok(work, &["env", "create", "staging", "--like", "prod"]);
    let says = "created staging: grants {Log}, 1 route, 1 schedule
prod's secrets stay with prod. For staging:
  shadow secret keygen staging
  shadow secret set staging stripeKey --for https://api.stripe.com --for signing
";
    assert_eq!(out, says);

    let (done, out) = run(work, &["env", "create", "more", "--like", "prd"], "");
    assert!(!done && out.contains("no environment prd") && out.contains("an environment with a similar name exists: `prod`"), "{out}");
    // One that isn't there is quickest made like the one a project starts with.
    let (done, out) = run(work, &["promote", "live"], "");
    assert!(!done && out.contains("create it with `shadow env create live --like dev`"), "{out}");
}
