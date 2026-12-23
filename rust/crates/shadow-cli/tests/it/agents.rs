//! `shadow init` writes AGENTS.md, which tells coding agents how to write Shadowlang. What it
//! shows has to be true: its code is saved here, and the functions it lists exist.

use shadow_core::ast::Type;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const AGENTS: &str = include_str!("../../data/AGENTS.md");

pub fn shadow(work: &Path, args: &[&str]) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(args).current_dir(work).env_remove("SHADOW_HOME").env("SHADOW_REGISTRY", work.with_file_name("registry"));
    let o = c.output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "shadow {}: {said}", args.join(" "));
    said
}

/// A new project in `dir`, with a registry beside it that has this repository's `shadowlang/db`:
/// AGENTS.md and the guide ask tables with it.
pub fn project(dir: &Path) -> PathBuf {
    let (lib, app) = (dir.join("lib"), dir.join("app"));
    for d in [&lib, &app, &dir.join("registry")] {
        std::fs::create_dir(d).unwrap();
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-libs/db.shd");
    shadow(&lib, &["init", "--no-agents"]);
    shadow(&lib, &["lib", "name", "shadowlang/db"]);
    shadow(&lib, &["edit", source.to_str().unwrap()]);
    shadow(&lib, &["lib", "publish", "shadowlang/db", "0.1.0"]);
    shadow(&app, &["init"]);
    app
}

/// Runs the command of AGENTS.md that begins with `start`.
fn run(work: &Path, start: &str) {
    let line = AGENTS.lines().find(|l| l.starts_with(start)).unwrap().split('#').next().unwrap().replace('"', "");
    shadow(work, &line.split_whitespace().skip(1).collect::<Vec<_>>());
}

#[test]
fn init_writes_it_once_and_leaves_a_projects_own() {
    let dir = tempfile::tempdir().unwrap();
    let read = |f: &str| std::fs::read_to_string(dir.path().join(f)).unwrap();
    assert!(shadow(dir.path(), &["init", "--no-dev"]).contains("\n  AGENTS.md   tells coding agents"));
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
    let w = &project(dir.path());
    run(w, "shadow lib add ");
    let blocks: Vec<&str> = AGENTS.split("```shadow\n").skip(1).map(|b| b.split("```").next().unwrap()).collect();
    assert_eq!(blocks.len(), 3, "an app, and two ways to change a stored type");
    for b in blocks {
        std::fs::write(w.join("app.shd"), b).unwrap();
        let said = shadow(w, &["edit", "app.shd"]);
        assert!(!said.contains("warning"), "{said}");
    }
    run(w, "shadow env set ");
    let said = shadow(w, &["promote"]);
    assert!(said.contains("✓ dev is now "), "{said}");
}

#[test]
fn the_functions_it_lists_exist() {
    let dir = tempfile::tempdir().unwrap();
    let w = &project(dir.path());
    // Each function of the libraries, and whether it gives an `Option`.
    let mut exports: BTreeMap<String, bool> = BTreeMap::new();
    for (lib, prefix) in [("std", ""), ("shadowlang/db", "db.")] {
        for (name, of) in shadow(w, &["lib", "show", lib]).lines().filter_map(|l| l.split_once(" : ")) {
            let option = of.rsplit_once(" -> ").is_some_and(|(_, ret)| ret.starts_with("Option<"));
            exports.insert(format!("{prefix}{}", name.trim().trim_start_matches("std.")), option);
        }
    }
    let gives_option = |f: &str| match shadow_lang::core::builtin(f) {
        Some(b) => Some(matches!(&b.sig, Type::Fn { ret, .. } if matches!(**ret, Type::Option { .. }))),
        None => exports.get(f).copied(),
    };
    let list = AGENTS.split("\n## Functions\n").nth(1).unwrap();
    let inside = regex::Regex::new(r"\([^()]*\)").unwrap();
    let (mut n, mut wrong) = (0, vec![]);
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
                let name = f.trim_end_matches('?');
                let Some(option) = gives_option(name) else { panic!("AGENTS.md lists `{name}`, which does not exist") };
                if part != "Option" && option != f.ends_with('?') {
                    wrong.push(f.clone());
                }
                n += 1;
            }
        }
    }
    assert!(wrong.is_empty(), "a `?` after a name says that it gives an `Option`; not so for {wrong:?}");
    assert!(n > 150, "only {n} functions found: the list changed its form");
}
