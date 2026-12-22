//! `shadow init` writes AGENTS.md, which tells coding agents how to write Shadowlang. What it
//! shows has to be true: its code is saved here, and the functions it lists exist.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

const AGENTS: &str = include_str!("../../data/AGENTS.md");

fn shadow(work: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env_remove("SHADOW_HOME").output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "shadow {}: {said}", args.join(" "));
    said
}

#[test]
fn init_writes_it_once_and_leaves_a_projects_own() {
    let dir = tempfile::tempdir().unwrap();
    let read = |f: &str| std::fs::read_to_string(dir.path().join(f)).unwrap();
    assert!(shadow(dir.path(), &["init", "--no-dev"]).contains("wrote AGENTS.md"));
    assert_eq!((read("AGENTS.md").as_str(), read("CLAUDE.md").as_str()), (AGENTS, "@AGENTS.md\n"));

    for f in ["AGENTS.md", "CLAUDE.md"] {
        std::fs::write(dir.path().join(f), "ours").unwrap();
    }
    assert!(!shadow(dir.path(), &["init"]).contains("AGENTS.md"));
    assert_eq!((read("AGENTS.md").as_str(), read("CLAUDE.md").as_str()), ("ours", "ours"));

    let other = tempfile::tempdir().unwrap();
    shadow(other.path(), &["init", "--no-dev", "--no-agents"]);
    assert!(!other.path().join("AGENTS.md").exists());
}

#[test]
fn its_code_saves_and_promotes() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    shadow(w, &["init"]);
    let blocks: Vec<&str> = AGENTS.split("```shadow\n").skip(1).map(|b| b.split("```").next().unwrap()).collect();
    assert_eq!(blocks.len(), 2, "an app, and a change of a stored type");
    for b in blocks {
        std::fs::write(w.join("app.shd"), b).unwrap();
        let said = shadow(w, &["edit", "app.shd"]);
        assert!(!said.contains("warning"), "{said}");
    }
    let set = AGENTS.lines().find_map(|l| l.strip_prefix("shadow env set ")).unwrap().split('#').next().unwrap();
    let set = set.replace('"', "");
    shadow(w, &[vec!["env", "set"], set.split_whitespace().collect()].concat());
    let said = shadow(w, &["promote"]);
    assert!(said.contains("promoted: dev"), "{said}");
}

#[test]
fn the_functions_it_lists_exist() {
    let dir = tempfile::tempdir().unwrap();
    shadow(dir.path(), &["init", "--no-dev"]);
    let std: BTreeSet<String> = shadow(dir.path(), &["lib", "show", "std"])
        .split(|c: char| !(c.is_alphanumeric() || c == '.'))
        .map(|w| w.trim_start_matches("std.").to_string())
        .collect();
    let list = AGENTS.split("\n## Functions\n").nth(1).unwrap();
    let inside = regex::Regex::new(r"\([^()]*\)").unwrap();
    let mut n = 0;
    for line in list.lines().filter(|l| l.starts_with("- **")) {
        let mut line = line.to_string();
        while inside.is_match(&line) {
            line = inside.replace_all(&line, "").into_owned();
        }
        // `- **List** map filter **Option** map`: names after the module they are in.
        for (i, part) in line.split("**").enumerate().skip(1).step_by(2).map(|(i, m)| (i, m.to_string())).collect::<Vec<_>>() {
            let names = line.split("**").nth(i + 1).unwrap();
            let of = names.split_whitespace().map(|f| format!("{part}.{}", f.trim_end_matches('.'))).filter(|f| !f.ends_with('.'));
            let all: Vec<String> = if part.contains('.') { vec![part.clone()] } else { of.collect() };
            for f in all {
                assert!(shadow_lang::core::builtin(&f).is_some() || std.contains(&f), "AGENTS.md lists `{f}`, which does not exist");
                n += 1;
            }
        }
    }
    assert!(n > 150, "only {n} functions found: the list changed its form");
}
