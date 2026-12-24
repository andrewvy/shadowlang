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
    assert!(out.starts_with("✓ Created prod, like dev\n"), "{out}");
    let has = "  Grants     Log\n  Routes     GET /hello/:name  hello\n  Schedules  nightly  daily at 03:00 UTC  tick\n\nNext: shadow promote prod\n";
    assert!(out.ends_with(has), "{out}");
    assert_eq!(config(work, "prod")["routes"], config(work, "dev")["routes"]);
    ok(work, &["promote", "prod"]);

    // --route and --grant come on top; without a + the grants are those named.
    let out = ok(work, &["env", "create", "beta", "--like", "dev", "--route", "GET /hi/:name=hello", "--grant", "+Random"]);
    let has = "
  Approvals  None
  Grants     Log, Random
  Routes     GET /hello/:name  hello
             GET /hi/:name     hello
  Schedules  nightly  daily at 03:00 UTC  tick

Next: shadow promote beta
";
    assert_eq!(out, format!("✓ Created beta, like dev\n{has}"));
    ok(work, &["env", "create", "gamma", "--like", "dev", "--grant", "Random"]);
    assert_eq!(config(work, "gamma")["grants"], json!(["Random"]));

    // Its secrets are sealed to it, so the new one needs its own.
    let (done, out) = run(work, &["secret", "set", "prod", "stripeKey", "--for", "https://api.stripe.com", "--for", "signing"], "sk_1");
    assert!(done, "{out}");
    let out = ok(work, &["env", "create", "staging", "--like", "prod"]);
    let says = "
  Secrets    None: those of prod stay with prod. The same for staging:
             shadow secret set staging stripeKey --for https://api.stripe.com --for signing
";
    assert!(out.starts_with("✓ Created staging, like prod\n") && out.contains(says), "{out}");

    let (done, out) = run(work, &["env", "create", "more", "--like", "prd"], "");
    assert!(!done && out.contains("no environment prd") && out.contains("an environment with a similar name exists: `prod`"), "{out}");
    // One that isn't there is quickest made like the one a project starts with.
    let (done, out) = run(work, &["promote", "live"], "");
    assert!(!done && out.contains("create it with `shadow env create live --like dev`"), "{out}");
}

#[test]
fn an_environment_says_how_much_a_run_may_compute() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    let out = ok(work, &["env", "create", "live", "--like", "dev", "--request-steps", "50_000_000"]);
    assert!(out.contains("\n  Limits     a request may take 50,000,000 steps\n"), "{out}");
    let out = ok(work, &["env", "set", "live", "--job-steps", "2000000000"]);
    assert!(out.starts_with("✓ Changed live\n  ~ a job may take 2,000,000,000 steps (was 1,000,000,000, the default)\n"), "{out}");
    let shows = |env: &str, says: &str| {
        let out = ok(work, &["env", "show", env]);
        assert!(out.contains(&format!("\n  Limits     {says}\n")), "{says}: {out}");
    };
    shows("live", "a request may take 50,000,000 steps, a job 2,000,000,000");
    assert_eq!(config(work, "live")["limits"], json!({ "requestSteps": 50_000_000, "jobSteps": 2_000_000_000 }));

    // Another environment like it has the same ones, but for what is said here.
    ok(work, &["env", "create", "beta", "--like", "live", "--job-steps", "default"]);
    shows("beta", "a request may take 50,000,000 steps");
    assert_eq!(config(work, "beta")["limits"], json!({ "requestSteps": 50_000_000 }));

    // Other settings leave them alone, and nothing is written where nothing changes.
    ok(work, &["env", "set", "live", "--grant", "+Random"]);
    let out = ok(work, &["env", "set", "live", "--request-steps", "50000000"]);
    assert!(out.starts_with("live is like that already\n"), "{out}");
    let out = ok(work, &["env", "set", "live", "--request-steps", "default", "--job-steps", "default"]);
    assert!(
        out.contains(
            "\n  ~ a request may take 20,000,000 steps, the default (was 50,000,000)\n  ~ a job may take 1,000,000,000 steps, the default (was 2,000,000,000)\n"
        ),
        "{out}"
    );
    assert_eq!(config(work, "live").get("limits"), None);

    let (done, out) = run(work, &["env", "set", "live", "--request-steps", "20k"], "");
    assert!(!done && out.contains("--request-steps takes a number of steps from 1,000,000 to 1,000,000,000,000, or `default`"), "{out}");
}

#[test]
fn an_environment_is_told_what_its_code_brings_and_an_origin_is_granted_by_its_name() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    let app = r#"origin Mail = "https://mail.example"

fn router(): Router { Router.routes([Route.get("/", home)]) }

fn home(): Html { Html.page("Shelf", <p>books</p>) }

fn greet(): Unit / {Net<Mail>} { Http.send(Mail, Request.post("/")); }
"#;
    std::fs::write(work.join("app.shd"), app).unwrap();
    ok(work, &["save"]);

    // What `dev` serves is from before the code was there.
    let shown = ok(work, &["env", "show", "dev"]);
    assert!(shown.contains("  Routes     None yet: the next promote takes those of `router`\n"), "{shown}");
    let set = ok(work, &["env", "set", "dev", "--grant", "+Net<Mail>"]);
    assert_eq!(set, "✓ Changed dev\n  + may use Net<https://mail.example>\n");
    assert_eq!(ok(work, &["env", "set", "dev", "--grant", "+Net<Mail>"]), "dev is like that already\n");
    let (done, says) = run(work, &["env", "set", "dev", "--grant", "+Net<Mial>"], "");
    assert!(!done && says.contains("`Net<Mial>` is not a grant\nhelp: `Net<https://api.example.com>` is one address\n"), "{says}");

    ok(work, &["promote"]);
    let shown = ok(work, &["env", "show", "dev"]);
    assert!(shown.contains("  Routes     from router\n             GET /  home\n"), "{shown}");
}
