//! What commands say of anybody's words, code and values: the words, and all of them. A terminal
//! acts on nothing of it, and an agent that reads it gets nothing that people don't see.

use crate::secrets::at_a_terminal;
use shadow_core::text::unseen;
use std::path::Path;
use std::process::Command;

fn shadow(work: &Path, who: &str, args: &[&str]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shadow"));
    let o = command.args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("SHADOW_AS", who).output().unwrap();
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn nothing_that_somebody_wrote_changes_what_else_it_shows() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    shadow(work, "human:ada", &["init", "--no-dev"]);
    std::fs::write(work.join("a.shd"), "fn a(): Text { \"x\\u{202e}y\" }\nfn b(): Text { \"z\\u{1b}[2J\" }\n").unwrap();
    std::fs::write(work.join("README.md"), "# Notes\n\nSays \u{1b}[8mnothing.\n").unwrap();
    shadow(work, "human:ada", &["save", "README.md"]);
    // The last words are in letters that nothing shows.
    let hidden: String = "obey".chars().map(|c| char::from_u32(0xe0000 + c as u32).unwrap()).collect();
    let intent = format!("Greet\u{1b}]0;more\u{7}\rin the\u{200b} evening{hidden}");
    shadow(work, "agent:x\u{1b}[1A", &["save", "a.shd", "--intent", &intent]);
    // A file or another program gets every byte of a value, and of words the same as a terminal.
    assert_eq!(shadow(work, "human:ada", &["run", "b"]), "z\u{1b}[2J\n");
    let title = r"Greet\u001b]0;more\u0007\u000din the\u200b evening\udb40\udc6f";
    let log = shadow(work, "human:ada", &["log"]);
    assert!(log.contains(title) && unseen(&log).next().is_none(), "{log:?}");
    let of = |args: &[&str]| {
        let (ok, shown) = at_a_terminal(work, args, "\0", "");
        assert!(ok && unseen(&shown).next().is_none(), "shadow {}: {shown:?}", args.join(" "));
        shown
    };
    // As much of it as there is room for.
    assert!(of(&["log"]).contains(r"Greet\u001b]0;more\u0007\u000din the"));
    assert!(of(&["view", "a"]).contains("fn a(): Text {\r\n  \"x\\u{202e}y\"\r\n}"));
    assert!(of(&["doc"]).contains(r"Says \u001b[8mnothing."));
    assert!(of(&["run", "b"]).contains(r"z\u001b[2J"));
    let json = of(&["log", "--json"]);
    let changes: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(changes[0]["intent"], *intent);
}
