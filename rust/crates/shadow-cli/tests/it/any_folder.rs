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
