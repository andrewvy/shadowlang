//! Your own effects: the effects tutorial runs and passes,
//! `resume` may come mid-clause as `let rest = resume(v); ...` and runs at most once, a handler's
//! state may have a written type, `Pair` means std's Pair unless the branch has its own, and a
//! handler may wrap a built-in effect that can be undone without granting or hiding it.

use std::path::Path;
use std::process::{Command, Output};

fn run(work: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output().unwrap()
}

fn ok(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

fn fails(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(!o.status.success(), "shadow {} should fail: {}", args.join(" "), String::from_utf8_lossy(&o.stdout));
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn tutorial(name: &str) -> String {
    std::fs::read_to_string(format!("{}/../../../examples/tutorial/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn workspace() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    ok(tmp.path(), &["init"]);
    tmp
}

fn load(work: &Path, file: &str, src: &str) {
    std::fs::write(work.join(file), src).unwrap();
    ok(work, &["edit", file]);
}

#[test]
fn the_effects_tutorial_passes_its_tests() {
    let tmp = workspace();
    let work = tmp.path();
    load(work, "16-effects.shd", &tutorial("16-effects.shd"));
    let tests = [
        "visitCounts",
        "failing",
        "idsCount",
        "retries",
        "catchesOnlyItsOwn",
        "renameWithFake",
        "renameWithTable",
        "signUpSendsOneWelcome",
        "budgets",
        "cacheAsksOnce",
        "kvWorks",
        "carryOn",
        "allOrNothingWrites",
    ];
    let out = ok(work, &[&["test"], &tests[..]].concat());
    for t in tests {
        assert!(out.contains(&format!("✓ {t}")), "{t} should pass:\n{out}");
    }
    let all = ok(work, &["test"]);
    assert!(all.starts_with("✓ all ") && all.lines().count() == 1, "{all}");
    // The handler is picked from the server's settings.
    assert_eq!(ok(work, &["run", "renameRoute", "1", "Ada", "--config", "users=demo"]).trim(), "Ok({ id: \"1\", name: \"Ada\" })");
    assert_eq!(ok(work, &["run", "renameRoute", "1", "Ada"]).trim(), "Err(\"no user 1\")");
    // And the types tutorial, which defines a Pair of its own, still loads beside it.
    load(work, "09-types.shd", &tutorial("09-types.shd"));
    assert!(!ok(work, &["test"]).contains('✗'));
}

const SPANS: &str = r#"
effect Span { fn enter(name: Text): Unit }

fn work(): Int / {Span} {
  Span.enter("a");
  Span.enter("b");
  42
}

effect Budget { fn spend(c: Int): Unit }

fn plan(xs: List<Int>): Int / {Budget} { List.fold(xs, 0, fn(t, c) => { Budget.spend(c); t + c }) }
"#;

#[test]
fn a_clause_can_carry_on_after_resume() {
    let tmp = workspace();
    let work = tmp.path();
    load(work, "spans.shd", SPANS);
    load(
        work,
        "mid.shd",
        r#"
// Each clause finishes after everything that ran after it, innermost first.
fn traced(): Text {
  handle Int.toText(work()) with Span {
    enter(name) => {
      let rest = resume(());
      "${name}(${rest})"
    },
  }
}

// The rest of a clause also gets the value of a clause that ended the handle, and the
// return clause runs before it.
fn audited(xs: List<Int>): Text {
  handle plan(xs) with Budget(left = 5) {
    spend(c) => if c > left { "over" } else {
      let r = resume((), left - c);
      r ++ "+"
    },
    return(v) => Int.toText(v),
  }
}

// After `resume`, the clause runs where the handle is: Log goes to the environment.
fn logged(): Int / {Log} {
  handle work() with Span {
    enter(name) => if name == "a" {
      let r = resume(());
      Log.info("after " ++ name);
      r + 1
    } else { resume(()) },
  }
}

// A nested handle of the same effect: the inner clause's rest finishes first.
fn nested(): Text {
  handle { let x = handle work() with Span { enter(n) => { let r = resume(()); r + 1 } }; Span.enter("outer"); Int.toText(x) } with Span {
    enter(name) => { let rest = resume(()); name ++ ":" ++ rest },
  }
}
"#,
    );
    assert_eq!(ok(work, &["run", "traced"]).trim(), "a(b(42))");
    assert_eq!(ok(work, &["run", "audited", "[1,2]"]).trim(), "3++");
    assert_eq!(ok(work, &["run", "audited", "[1,2,9]"]).trim(), "over++");
    assert_eq!(ok(work, &["run", "logged"]).trim(), "43");
    assert_eq!(ok(work, &["run", "nested"]).trim(), "outer:44");
    // It prints back as written.
    assert!(ok(work, &["view", "traced"]).contains("let rest = resume(());"));
}

#[test]
fn resume_runs_at_most_once_and_only_where_it_may() {
    let tmp = workspace();
    let work = tmp.path();
    load(work, "spans.shd", SPANS);
    std::fs::write(
        work.join("twice.shd"),
        "fn twice(): Int {\n  handle work() with Span {\n    enter(n) => { let a = resume(()); let b = resume(()); a + b },\n  }\n}\n",
    )
    .unwrap();
    let out = fails(work, &["edit", "twice.shd"]);
    assert!(out.contains("error[S0332]: a clause can resume only once"), "{out}");
    std::fs::write(work.join("inside.shd"), "fn inside(): Int {\n  handle work() with Span {\n    enter(n) => resume(()) + 1,\n  }\n}\n").unwrap();
    let out = fails(work, &["edit", "inside.shd"]);
    assert!(out.contains("`resume` must be a clause's last step, or the value of a `let` on its path"), "{out}");
    assert!(out.contains("write `let rest = resume(v);`"), "{out}");
    let explain = ok(work, &["explain", "S0332"]);
    assert!(explain.contains("let rest = resume(());"), "{explain}");
}

#[test]
fn what_resume_gives_back_keeps_its_labels() {
    let tmp = workspace();
    let work = tmp.path();
    std::fs::write(
        work.join("leak.shd"),
        r#"
type Member = { id: Text, email: Text @Personal }
effect Ask { fn ask(): Unit }
fn leak(m: Member): Text / {Log} {
  handle { Ask.ask(); m.email } with Ask {
    ask() => { let r = resume(()); Log.info(r); "" },
  }
}
"#,
    )
    .unwrap();
    let out = fails(work, &["edit", "leak.shd"]);
    assert!(out.contains("error[S0340]: personal data reaches `Log.info`"), "{out}");
}

#[test]
fn handler_state_can_have_a_written_type() {
    let tmp = workspace();
    let work = tmp.path();
    let src = r#"
type User = { id: Text, name: Text }
effect Users { fn find(id: Text): Option<User> }

fn lookups(): List<Text> {
  handle [Users.find("1"), Users.find("2")] with Users(seen: List<User> = []) {
    find(id) => resume(std.List.find(seen, fn(u) => u.id == id), List.append(seen, User { id, name: "n" ++ id })),
    return(v) => List.map(seen, fn(u) => u.name),
  }
}
"#;
    load(work, "state.shd", src);
    assert_eq!(ok(work, &["run", "lookups"]).trim(), "[\"n1\", \"n2\"]");
    assert!(ok(work, &["view", "lookups"]).contains("with Users(seen: List<User> = [])"));
    // Without the type, the empty list leaves the checker nothing to go on.
    std::fs::write(
        work.join("untyped.shd"),
        src.replace("lookups", "lookups2")
            .replace("seen: List<User> = []", "seen = []")
            .replace("type User = { id: Text, name: Text }\neffect Users { fn find(id: Text): Option<User> }\n", ""),
    )
    .unwrap();
    let out = fails(work, &["edit", "untyped.shd"]);
    assert!(out.contains("S0308"), "{out}");
    // A written type must fit the starting value.
    std::fs::write(
        work.join("wrong.shd"),
        "effect Tick { fn tick(): Int }\nfn wrong(): Int {\n  handle Tick.tick() with Tick(n: Text = 0) { tick() => resume(1) }\n}\n",
    )
    .unwrap();
    let out = fails(work, &["edit", "wrong.shd"]);
    assert!(out.contains("expected `Text`, found `Int`"), "{out}");
}

#[test]
fn pair_means_std_pair_unless_the_branch_has_its_own() {
    let tmp = workspace();
    let work = tmp.path();
    load(
        work,
        "pairs.shd",
        "fn both(): Pair<Int, Text> { Pair.of(1, \"one\") }\nfn lit(): Pair<Int, Int> { Pair { first: 1, second: 2 } }\nfn swapped(): Text { Pair.swap(both()).first }\n",
    );
    assert_eq!(ok(work, &["run", "swapped"]).trim(), "one");
    assert_eq!(ok(work, &["run", "lit"]).trim(), "{ first: 1, second: 2 }");
    // A branch with its own Pair gets its own, and std's functions are not mixed in.
    let tmp2 = workspace();
    let work2 = tmp2.path();
    load(work2, "own.shd", "type Pair<a, b> = { left: a, right: b }\nfn mine(): Pair<Int, Int> { Pair { left: 1, right: 2 } }\n");
    assert_eq!(ok(work2, &["run", "mine"]).trim(), "{ left: 1, right: 2 }");
    std::fs::write(work2.join("of.shd"), "fn mixed(): Pair<Int, Int> { Pair.of(1, 2) }\n").unwrap();
    let out = fails(work2, &["edit", "of.shd"]);
    assert!(out.contains("Pair.of"), "{out}");
}

#[test]
fn a_handler_can_wrap_db_but_not_grant_or_hide_it() {
    let tmp = workspace();
    let work = tmp.path();
    load(
        work,
        "wrap.shd",
        r#"
// A clause that doesn't forward: still performs Db by its type.
fn pretend(): Option<Text> / {Db} {
  handle Db.get("k") with Db { get(_) => resume(Some("made up")) }
}

// Two wrappers: the inner clause's Db.get goes to the outer one, then to the environment.
fn layered(): Text / {Db} {
  Db.put("k", "v");
  handle { let a = handle Db.get("k") with Db { get(k) => resume(Option.map(Db.get(k), fn(t) => t ++ "+inner")) }; Option.withDefault(a, "") } with Db {
    get(k) => resume(Option.map(Db.get(k), fn(t) => t ++ "+outer")),
  }
}
"#,
    );
    assert_eq!(ok(work, &["run", "pretend"]).trim(), "Some(\"made up\")");
    assert_eq!(ok(work, &["run", "layered"]).trim(), "v+outer+inner");
    assert!(ok(work, &["view", "pretend"]).contains("with Db {"));
    // Without Db in the signature, wrapping is no way around declaring it.
    std::fs::write(work.join("hide.shd"), "fn hide(): Option<Text> {\n  handle Db.get(\"k\") with Db { get(_) => resume(None) }\n}\n").unwrap();
    let out = fails(work, &["edit", "hide.shd"]);
    assert!(out.contains("error[S0401]: undeclared effect `Db`"), "{out}");
    // Effects that can't be undone can't be wrapped.
    std::fs::write(
        work.join("mail.shd"),
        "origin hook = \"https://hooks.example\"\nfn quiet(): Response / {Net} {\n  handle Http.send(hook, Request.new(\"POST\", \"/x\", \"hi\")) with Net { send(_, _) => resume(Ok(())) }\n}\n",
    )
    .unwrap();
    let out = fails(work, &["edit", "mail.shd"]);
    assert!(out.contains("`Net` can't be wrapped by a handler"), "{out}");
    // Only operations with fixed types have clauses.
    std::fs::write(work.join("rows.shd"), "fn rows(): Int / {Db} {\n  handle 1 with Db { rows(t) => resume([]) }\n}\n").unwrap();
    let out = fails(work, &["edit", "rows.shd"]);
    assert!(out.contains("has no operation `rows`"), "{out}");
}
