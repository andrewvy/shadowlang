//! `shadow trust env <env> --strict`: what a rule for an environment can ask for.

use std::path::Path;
use std::process::Command;

fn shadow(work: &Path, args: &[&str]) -> (bool, String) {
    let o =
        Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn ok(work: &Path, args: &[&str]) -> String {
    let (ok, out) = shadow(work, args);
    assert!(ok, "shadow {}: {out}", args.join(" "));
    out
}

#[test]
fn a_rule_names_tables_that_exist_by_what_they_were_made_with() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    let app = "type Row = { n: Int }\ntable payments: Table<Text, Row>\ntable notes: Table<Text, Row>\nfn total(_req: Request): Int / {Db<payments>} { Table.count(payments) }";
    std::fs::write(work.join("app.shd"), app).unwrap();
    ok(work, &["init"]);
    ok(work, &["edit", "app.shd"]);
    ok(work, &["env", "create", "prod", "--grant", "Db", "--route", "GET /total=total"]);
    ok(work, &["promote", "prod"]);
    ok(work, &["rename", "payments", "charges"]);
    ok(work, &["trust", "init", "--human", "human:morgan", "--dev"]);

    let rule = |more: &[&str]| shadow(work, &[&["trust", "env", "prod", "--strict"], more].concat());
    let widening = |more: &[&str]| rule(&[&["--approve", "widening"], more].concat());
    for ((done, out), says) in [
        (rule(&["--writes", "charges"]), "--writes goes with --approve widening"),
        (rule(&["--approve", "widenin"]), "--approve is always or widening, not widenin"),
        (widening(&["--rollback", "nobody"]), "--rollback is anyone or human, not nobody"),
        (widening(&["--min", "two"]), "--min takes a number, not two"),
        (widening(&["--writes", "chrages"]), "a table with a similar name exists: `charges`"),
        (widening(&["--writes", "charges,somethingElse"]), "tables: charges, notes"),
    ] {
        assert!(!done && out.contains(says), "{says}: {out}");
    }

    // The version served now still calls it payments. Both names are the same table.
    let (done, out) = widening(&["--writes", "charges,notes", "--writes", "payments"]);
    assert!(done && out.contains("The table charges was made as payments"), "{out}");
    let log = ok(work, &["trust", "show"]);
    assert!(log.contains("prod: approve widening and changes to the code that writes payments or notes, 1 person"), "{log}");
    let env = ok(work, &["env", "show", "prod"]);
    assert!(env.contains("strict: approve widening and changes to the code that writes payments or notes, 1 person"), "{env}");
}

#[test]
fn people_who_approve_what_is_served_say_where_its_routes_come_from() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    ok(work, &["env", "create", "prod"]);
    ok(work, &["trust", "init", "--human", "human:morgan", "--dev"]);
    ok(work, &["trust", "env", "prod", "--strict"]);
    ok(work, &["save", "app.shd"]);
    assert!(ok(work, &["check", "dev"]).contains("+ GET /\n"));
    let prod = ok(work, &["check", "prod"]);
    assert!(prod.contains(" can go to prod with an approval") && !prod.contains("GET /"), "{prod}");
    assert!(
        prod.ends_with("\n\n  ! prod has no routes yet: nobody said that it takes those of `router`\n    help: `shadow env set prod --router router`\n"),
        "{prod}"
    );
}

#[test]
fn what_an_agent_changed_stays_when_its_key_is_revoked() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    ok(work, &["save", "app.shd"]);
    ok(work, &["env", "create", "live", "--router", "router"]);
    ok(work, &["trust", "init", "--human", "human:morgan", "--dev"]);
    ok(work, &["agent", "enroll", "agent:claude"]);
    ok(work, &["promote", "live", "--as", "agent:claude"]);
    let env = ok(work, &["env", "show", "live"]);
    assert!(env.contains("last changed by agent:claude") && !env.contains("revoked"), "{env}");

    let log = ok(work, &["trust", "show"]);
    let key = log.lines().find(|l| l.contains("agent:claude")).and_then(|l| l.split("  ").find(|w| w.starts_with("SHA256:"))).unwrap().trim();
    ok(work, &["trust", "revoke", key, "--reason", "its laptop\nis gone"]);
    let env = ok(work, &["env", "show", "live"]);
    assert!(env.contains("last changed by agent:claude\n  the key of agent:claude was revoked since: its laptop\\nis gone\n"), "{env}");
    let (done, out) = shadow(work, &["env", "set", "live", "--grant", "Log", "--as", "agent:claude"]);
    assert!(!done && out.contains("was revoked"), "{out}");

    // It gets a new key, and goes on with that.
    ok(work, &["agent", "enroll", "agent:claude"]);
    ok(work, &["env", "set", "live", "--grant", "Log", "--as", "agent:claude"]);
    assert!(!ok(work, &["env", "show", "live"]).contains("revoked"));
}
