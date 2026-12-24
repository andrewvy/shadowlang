//! `shadow trust env <env> --approvals 1`: what a rule for an environment can ask for.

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

    let rule = |more: &[&str]| shadow(work, &[&["trust", "env", "prod"], more].concat());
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
    let words = "1 approval when a change may do more than before, or changes the code that writes payments or notes\n";
    assert!(log.contains(&format!("  prod         {words}")), "{log}");
    let env = ok(work, &["env", "show", "prod"]);
    assert!(env.contains(&format!("  Approvals  {words}")), "{env}");
}

#[test]
fn people_who_approve_what_is_served_say_where_its_routes_come_from() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    ok(work, &["env", "create", "prod"]);
    ok(work, &["trust", "init", "--human", "human:morgan", "--dev"]);
    ok(work, &["trust", "env", "prod", "--approvals", "1"]);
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

    ok(work, &["trust", "revoke", "claude", "--reason", "its laptop\nis gone"]);
    let env = ok(work, &["env", "show", "live"]);
    assert!(env.contains("last changed by agent:claude\n  the key of agent:claude was revoked since: its laptop\\nis gone\n"), "{env}");
    let (done, out) = shadow(work, &["env", "set", "live", "--grant", "Log", "--as", "agent:claude"]);
    assert!(!done && out.contains("was revoked"), "{out}");

    // It gets a new key, and goes on with that.
    ok(work, &["agent", "enroll", "agent:claude"]);
    ok(work, &["env", "set", "live", "--grant", "Log", "--as", "agent:claude"]);
    assert!(!ok(work, &["env", "show", "live"]).contains("revoked"));
}

#[test]
fn approvals_are_asked_for_and_taken_off_with_one_option() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    ok(work, &["save", "app.shd"]);
    ok(work, &["env", "create", "prod"]);
    ok(work, &["trust", "init", "--human", "morgan", "--dev"]);
    let set = |more: &[&str]| shadow(work, &[&["env", "set", "prod"], more].concat());
    // Without an option it only says what there is.
    let needs = |says: &str| assert_eq!(ok(work, &["trust", "env", "prod"]), format!("prod needs {says}\n"));
    needs("no approvals");
    assert_eq!(set(&["--approvals", "1"]), (true, "✓ prod needs 1 approval for every change\n".into()));
    needs("1 approval for every change");
    let show = ok(work, &["env", "show", "prod"]);
    assert!(show.contains("\n  Approvals  1 approval for every change\n"), "{show}");
    assert_eq!(set(&["--approvals", "1"]), (true, "✓ Nothing changed: prod needs 1 approval for every change\n".into()));

    for ((done, out), says) in [
        (
            set(&["--approvals", "2"]),
            "that takes 2 people who can approve, and only 1 can here: nothing could change prod any more\nhelp: `shadow trust add-key",
        ),
        (set(&["--approvals", "1", "--not-initiator"]), "that takes 2 people who can approve"),
        (set(&["--approvals", "0", "--grant", "+Clock"]), "these are two changes"),
        (set(&[]), "say what to change on prod"),
        (shadow(work, &["trust", "env", "nope"]), "no environment nope"),
    ] {
        assert!(!done && out.contains(says), "{says}: {out}");
    }
    needs("1 approval for every change");
    assert_eq!(set(&["--approvals", "0"]), (true, "✓ prod needs no approvals\n".into()));
    needs("no approvals");
    // Said like this before.
    set(&["--strict", "--min", "1"]);
    needs("1 approval for every change");
    set(&["--relaxed"]);
    needs("no approvals");

    // It can be said before the environment is there, and for a branch.
    let said = ok(work, &["trust", "env", "beta", "--approvals", "1"]);
    assert_eq!(said, "✓ beta needs 1 approval for every change\n  There is no beta yet: shadow env create beta\n");
    assert_eq!(ok(work, &["trust", "branch", "main"]), "branch main needs 1 approval for an agent's changes\n");
    assert_eq!(ok(work, &["trust", "branch", "main", "--always"]), "✓ branch main needs 1 approval for every change\n");
    assert_eq!(ok(work, &["trust", "branch", "main", "--off"]), "✓ branch main needs no approvals\n");
}

#[test]
fn the_trust_log_says_who_can_approve_and_what_needs_that() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    let (done, out) = shadow(work, &["trust"]);
    assert!(!done && out.contains("shadow hub"), "{out}");
    ok(work, &["trust", "init", "--human", "morgan", "--dev"]);
    ok(work, &["trust", "env", "dev", "--approvals", "1", "--rollback", "human"]);
    ok(work, &["agent", "enroll", "claude", "--scopes", "env:staging,rollback:prod"]);
    let log: serde_json::Value = serde_json::from_str(&ok(work, &["trust", "--json"])).unwrap();
    let key = |i: usize| log["keys"][i]["keyId"].as_str().unwrap();
    let ends = log["keys"][1]["expires"].as_str().unwrap();
    let says = format!(
        "  Approvers  you  key in a file  {}…
  Agents     agent:claude  may change staging and roll back prod, until {} {}…
  Approvals  dev          1 approval for every change, for a rollback too
             branch main  1 approval for an agent's changes
             trust log    1 approval for every change
  Trust log  3 changes, the last one just now
             root {}
             Only to try it out: with a key in a file, nobody has to be there to approve
",
        &key(0)[..20],
        shadow_deploy::util::day(shadow_deploy::util::parse_iso(ends).unwrap()),
        &key(1)[..20],
        log["root"].as_str().unwrap()
    );
    assert_eq!(ok(work, &["trust"]), says);

    // A key is taken off by whose it is, or as it is shown here.
    let (done, out) = shadow(work, &["trust", "revoke", "ada"]);
    assert!(!done && out.contains("no key here is ada"), "{out}");
    let (done, out) = shadow(work, &["trust", "revoke", "morgan"]);
    assert!(!done && out.contains("without this key nobody could approve a change to the trust log") && out.contains("shadow trust add-key"), "{out}");
    let shown = format!("{}…", &key(1)[..20]);
    assert_eq!(ok(work, &["trust", "revoke", &shown, "--reason", "its laptop is gone"]), format!("✓ the key {shown} of agent:claude no longer counts\n"));
    let log = ok(work, &["trust"]);
    assert!(!log.contains("Agents") && log.contains(&format!("\n  Revoked    agent:claude  {shown}  its laptop is gone\n")), "{log}");
}
