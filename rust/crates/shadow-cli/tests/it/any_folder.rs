//! A command in a folder inside a project works on that project, as git does it.

use std::path::Path;
use std::process::Command;

/// A command as somebody with this home folder types it in `work`.
fn shadow(home: &Path, work: &Path, args: &[&str]) -> (bool, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(args).current_dir(work).env("HOME", home).env("NO_COLOR", "1").env_remove("SHADOW_HOME").env_remove("SHADOW_STORE");
    let o = c.output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn a_folder_inside_a_project_is_part_of_it() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let (app, pages) = (home.join("app"), home.join("app/src/pages"));
    std::fs::create_dir_all(&pages).unwrap();
    let ok = |work: &Path, args: &[&str]| {
        let (fine, said) = shadow(home, work, args);
        assert!(fine, "shadow {}: {said}", args.join(" "));
        said
    };
    ok(&app, &["init", "--no-dev"]);
    ok(&app, &["save", "app.shd"]);

    std::fs::write(pages.join("about.shd"), "fn about(): Html { <p>{greet(\"you\")}</p> }\n").unwrap();
    assert!(ok(&pages, &["save", "about.shd"]).contains("+ about"));
    assert!(ok(&app, &["ls", "about"]).starts_with("about  #"));
    assert!(!pages.join(".shadow").exists(), "it made another project");

    // Files are named as this folder names them: what is said of one can be typed.
    let changed = std::fs::read_to_string(app.join("app.shd")).unwrap().replace("\"Hello, ${name}!\"", "\"Hi, ${name}!\"");
    std::fs::write(home.join("theirs.shd"), changed.replace("Hello, Ada", "Hi, Ada")).unwrap();
    ok(&app, &["save", "../theirs.shd"]);
    let up = Path::new("..").join("..").join("app.shd");
    let pulled = ok(&pages, &["pull"]);
    assert!(pulled.contains(up.to_str().unwrap()), "{pulled}");
    assert!(std::fs::read_to_string(app.join("app.shd")).unwrap().contains("Hi, ${name}!"));

    // `init` is about the folder it is typed in.
    let said = ok(&pages, &["init", "--no-dev", "--no-agents"]);
    assert!(said.contains("Made a project in this folder") && said.contains("separate from the project in "), "{said}");
    assert!(pages.join(".shadow").exists() && !ok(&pages, &["ls"]).contains("greet "));
}

#[test]
fn a_home_folder_is_no_project_of_the_folders_in_it() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("ada");
    let code = home.join("code");
    std::fs::create_dir_all(&code).unwrap();
    // One in the home folder, and one above it.
    for folder in [&home, &tmp.path().to_path_buf()] {
        assert!(shadow(&home, folder, &["init", "--no-dev"]).0);
    }
    assert!(shadow(&home, &home, &["ls"]).0);
    let (fine, said) = shadow(&home, &code, &["ls"]);
    assert!(!fine && said.contains("there is no project in this folder or one above it"), "{said}");
    assert!(said.contains("make one here with `shadow init`") && !said.contains("isn't yours"), "{said}");
    assert!(!code.join(".shadow").exists());
}

/// A submodule, or a repository that somebody cloned into the folder: its files are somebody else's.
#[test]
fn another_repository_inside_a_project_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, app) = (tmp.path(), tmp.path().join("app"));
    let (cloned, module) = (app.join("vendor/cloned"), app.join("vendor/module"));
    std::fs::create_dir_all(cloned.join(".git")).unwrap();
    std::fs::create_dir_all(&module).unwrap();
    std::fs::write(module.join(".git"), "gitdir: ../../.git/modules/module\n").unwrap();
    let ok = |args: &[&str]| {
        let (fine, said) = shadow(home, &app, args);
        assert!(fine, "shadow {}: {said}", args.join(" "));
        said
    };
    ok(&["init", "--no-dev"]);
    let theirs = [(cloned.join("a.shd"), "fn theirs.a(): Int { 1 }\n"), (module.join("b.shd"), "fn theirs.b(): Int { 2 }\n")];
    for (file, code) in &theirs {
        std::fs::write(file, code).unwrap();
    }
    let as_they_were = || theirs.iter().all(|(file, code)| std::fs::read_to_string(file).unwrap() == *code);

    ok(&["save"]);
    assert!(!ok(&["ls"]).contains("theirs"));
    ok(&["switch", "louder"]);
    ok(&["switch", "main"]);
    assert!(as_they_were());

    // One that a command names is saved as any other, and stays where it is.
    assert!(ok(&["save", "vendor/cloned/a.shd"]).contains("+ theirs.a"));
    ok(&["switch", "louder"]);
    assert!(as_they_were() && !ok(&["ls"]).contains("theirs"));
    ok(&["switch", "main"]);
    let said = ok(&["save"]);
    assert!(as_they_were() && !said.contains("theirs"), "{said}");
}
