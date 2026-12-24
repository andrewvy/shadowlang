//! `shadow eval` and `shadow repl`: code that is tried out, and saved only on request.

use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn shadow(work: &Path, args: &[&str], stdin: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shadow"));
    command.args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1");
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into()
}

/// What a command that succeeds prints.
fn says(work: &Path, args: &[&str], stdin: &str) -> String {
    let o = shadow(work, args, stdin);
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), text(&o.stdout), text(&o.stderr));
    text(&o.stdout)
}

/// A project that has `greet`.
fn project() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    says(tmp.path(), &["init", "--no-app", "--no-dev"], "");
    std::fs::write(tmp.path().join("a.shd"), "/// Says hello.\nfn greet(name: Text): Text { \"Hello, ${name}!\" }\n").unwrap();
    says(tmp.path(), &["save"], "");
    tmp
}

#[test]
fn eval_gives_a_value() {
    let tmp = project();
    let work = tmp.path();
    let log = says(work, &["log"], "");
    assert_eq!(says(work, &["eval", "greet(\"Ada\")"], ""), "Hello, Ada!\n");
    assert_eq!(says(work, &["eval", "-"], "let xs = [1, 2];\nList.map(xs, fn(n) => n * 2)\n"), "[2, 4]\n");
    assert_eq!(says(work, &["eval", "-1 + 3"], ""), "2\n");
    assert_eq!(says(work, &["eval", "Html.render(<p>Hi</p>)"], ""), "<p>Hi</p>\n");
    assert_eq!(says(work, &["eval", "Config.get(\"a\")", "--config", "a=b"], ""), "Some(\"b\")\n");
    let v: Value = serde_json::from_str(&says(work, &["eval", "Clock.now() > 5", "--json"], "")).unwrap();
    assert_eq!((&v["value"], &v["type"], &v["performs"]), (&json!(false), &json!("Bool"), &json!(["Clock"])));
    assert_eq!(v["effects"][0]["op"], "Clock.now");
    for (wrong, id) in [("greet(1)", "S0302"), ("gret(\"a\")", "S0201"), ("1 +", "S0100"), ("1 / 0", "S0704"), ("fn f(): Int { 1 }", "S0801"), ("", "S0801")] {
        let o = shadow(work, &["eval", wrong, "--json"], "");
        assert!(!o.status.success() && text(&o.stdout).contains(id), "{wrong}: {}", text(&o.stdout));
    }
    assert_eq!(says(work, &["log"], ""), log, "none of it is in the project");
}

const TYPED: &str = "let who = \"Ada\"
greet(who)
it ++ it
type Point = { x: Int, y: Int }
fn far(p: Point): Bool {
  p.x > 10
}
let p = Point { x: 11, y: 2 }
far(p)
let { x, y } = p
x + y
test far.works { far(Point { x: 1, y: 1 }) }
";

#[test]
fn a_pipe_is_read_as_a_prompt_would() {
    let tmp = project();
    let said = says(tmp.path(), &["repl"], TYPED);
    let lines = [
        "who : Text = \"Ada\"",
        "\"Hello, Ada!\" : Text",
        "\"Hello, Ada!Hello, Ada!\" : Text",
        "✓ Point : { x: Int, y: Int }",
        "✓ far : fn(Point) -> Bool",
        "p : Point = { x: 11, y: 2 }",
        "true : Bool",
        "x : Int = 11",
        "y : Int = 2",
        "13 : Int",
        "✗ far.works fails",
    ];
    assert_eq!(said.lines().collect::<Vec<_>>(), lines);
    assert!(!says(tmp.path(), &["ls"], "").contains("far"));
}

#[test]
fn json_has_a_line_for_each_answer() {
    let tmp = project();
    let o = shadow(tmp.path(), &["repl", "--json"], "let n = 2\nn +\n\nfn f(): Int { 3 }\nn + f()\n");
    let lines: Vec<Value> = text(&o.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!((lines.len(), &lines[0]["name"], &lines[0]["value"]), (4, &json!("n"), &json!(2)));
    assert_eq!(lines[1]["error"]["id"], "S0100");
    assert_eq!(lines[2], json!({ "defined": "f", "is": "fn() -> Int" }));
    assert_eq!(lines[3]["value"], 5);
    assert_eq!(o.status.code(), Some(1), "one of them went wrong");
}

#[test]
fn a_mistake_leaves_the_rest_as_it_was() {
    let tmp = project();
    let o = shadow(tmp.path(), &["repl"], "let n = 1\nlet n = m\nlet e = []\nfn f(): Int { \"a\" }\n:nothing\nn\nf()\n");
    assert_eq!(text(&o.stdout), "n : Int = 1\n1 : Int\n");
    let wrong = text(&o.stderr);
    for id in ["S0201", "S0308", "S0302"] {
        assert!(wrong.contains(id), "{id}: {wrong}");
    }
    assert!(wrong.contains(":nothing"));
    let o = shadow(tmp.path(), &["repl", "a.shd"], "");
    assert!(!o.status.success() && text(&o.stderr).contains("a.shd"));
}

#[test]
fn only_what_is_asked_for_is_saved() {
    let tmp = project();
    let work = tmp.path();
    // `twice` needs `two`, and the `use` line that was typed above it.
    let typed = "use std.List\nfn two(): Int { 2 }\nfn firstTwo(xs: List<Int>): List<Int> { List.take(xs, two()) }\nfn other(): Int { 3 }\n:save firstTwo\nfirstTwo([1, 2, 3])\n:ls\n";
    let said = says(work, &["repl"], typed);
    assert!(said.contains("[1, 2] : List<Int>") && said.contains("Not saved yet\n  other"), "{said}");
    assert_eq!(says(work, &["run", "firstTwo", "[4, 5, 6]"], ""), "[4, 5]\n");
    let all = says(work, &["ls"], "");
    assert!(all.contains("two ") && !all.contains("other"), "{all}");
    let o = shadow(work, &["repl"], "let n = 1\n:save n\n");
    assert!(text(&o.stderr).contains("S0504") && !o.status.success(), "{}", text(&o.stderr));
}

#[test]
fn tables_hold_rows_until_reset_and_only_here() {
    let tmp = project();
    let work = tmp.path();
    let typed = "Db.put(\"a\", \"1\")\nDb.get(\"a\")\n:reset\nDb.get(\"a\")\n";
    let said = says(work, &["repl"], typed);
    assert!(said.contains("Some(\"1\") : Option<Text> / {Db}") && said.ends_with("None : Option<Text> / {Db}\n"), "{said}");
    assert_eq!(says(work, &["eval", "Db.get(\"a\")"], ""), "None\n");
}

/// A function kept from before a table changed uses the table as it was.
#[test]
fn a_table_holds_keys_and_rows_of_one_type() {
    let tmp = project();
    let typed = "table notes: Table<Int, Text>
let before = fn() => List.map(Table.keys(notes), fn(k) => k + 1)
Table.put(notes, 1, \"one\")
before()
table notes: Table<Text, Text>
before()
Table.put(notes, \"k\", \"v\")
Table.keys(notes)
before()
";
    let o = shadow(tmp.path(), &["repl"], typed);
    let (said, wrong) = (text(&o.stdout), text(&o.stderr));
    assert!(said.contains("the keys or rows of a table have another type now, so all tables are empty again"), "{said}");
    let lists: Vec<&str> = said.lines().filter(|l| l.starts_with('[')).filter_map(|l| l.split(" : ").next()).collect();
    assert_eq!(lists, ["[2]", "[]", "[\"k\"]"], "{said}{wrong}");
    assert!(wrong.contains("table notes has Text keys, and this code uses Int keys"), "{wrong}");
}

#[test]
fn docs_and_types_without_running_anything() {
    let tmp = project();
    let said = says(tmp.path(), &["repl"], ":type 1 / 0\n:doc greet\n:doc List.map\n:help\n");
    for part in [": Int\n", "Says hello.", "Each item changed by", ":save"] {
        assert!(said.contains(part), "{part}: {said}");
    }
}

/// Types each text at the prompt once what comes before it is shown, and answers with the last of
/// what was shown.
#[cfg(target_os = "linux")]
fn typed_at_a_terminal(work: &Path, steps: &[(&str, &str)]) -> String {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    let (mut terminal, mut child) = crate::secrets::starts_at_a_terminal(work, &["repl"]);
    let (mut shown, mut from, mut some) = (String::new(), 0, [0u8; 4096]);
    let mut steps = steps.iter();
    let mut next = steps.next();
    loop {
        let mut ready = libc::pollfd { fd: terminal.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: `ready` is one of them, and lives as long as the call.
        let ready = unsafe { libc::poll(&mut ready, 1, 60_000) };
        assert!(ready > 0, "waits for {next:?}: {shown:?}");
        let Ok(n) = terminal.read(&mut some) else { break };
        if n == 0 {
            break;
        }
        let new = text(&some[..n]);
        // A terminal says where its cursor is when it is asked.
        if new.contains("\x1b[6n") {
            terminal.write_all(b"\x1b[5;1R").unwrap();
        }
        shown.push_str(&new);
        while let Some((sees, typed)) = next
            && let Some(at) = shown[from..].find(sees)
        {
            from += at + sees.len();
            terminal.write_all(typed.as_bytes()).unwrap();
            next = steps.next();
        }
    }
    assert!(next.is_none(), "never saw {next:?}: {shown:?}");
    assert!(child.0.take().unwrap().wait().unwrap().success(), "{shown:?}");
    shown.split_off(from)
}

#[cfg(target_os = "linux")]
#[test]
fn at_a_terminal_it_completes_names_and_says_what_is_wrong() {
    let tmp = project();
    // It reads keys from here on.
    const PROMPT: &str = "\x1b[?2004h";
    let steps = [
        (PROMPT, "greet(1)"),
        // Before it is sent, the line has its first mistake below it.
        ("expected `Text`, found `Int`", "\x15gre\t"),
        ("greet", "(\"Ada\")"),
        (": Text", "\r"),
        ("\"Hello, Ada!\"", ""),
        (PROMPT, "fn two(): Int {\r2 }\r"),
        ("two : fn() -> Int", ""),
        (PROMPT, "tw\x12gre"),
        ("greet(\"Ada\")", "\x03"),
        (PROMPT, "\x04"),
    ];
    let left = typed_at_a_terminal(tmp.path(), &steps);
    assert!(left.contains("not saved: two"), "{left:?}");
    let history = tmp.path().join(".shadow/repl-history");
    assert!(std::fs::read_to_string(&history).unwrap().starts_with("greet(\"Ada\")\n"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&history).unwrap().permissions().mode() & 0o777, 0o600);
}
