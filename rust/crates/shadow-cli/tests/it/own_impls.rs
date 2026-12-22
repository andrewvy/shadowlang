//! An app that shows a library's type in its own way goes on when a later release of the library
//! shows it too, and `shadow lib upgrade` says so.

use std::path::Path;
use std::process::Command;

fn shadow(cwd: &Path, args: &[&str]) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.current_dir(cwd).env("SHADOW_HOME", cwd.join(".shadow")).env("SHADOW_REGISTRY", cwd.with_file_name("registry")).env("NO_COLOR", "1");
    let o = c.env_remove("SHADOW_STORE").env_remove("SHADOW_STD_SOURCE").args(args).output().unwrap();
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "shadow {}: {out}", args.join(" "));
    out
}

fn edit(cwd: &Path, src: &str) -> String {
    std::fs::write(cwd.join("a.shd"), src).unwrap();
    shadow(cwd, &["edit", "a.shd"])
}

#[test]
fn an_upgrade_leaves_an_app_with_the_impl_it_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, app) = (dir.path().join("lib"), dir.path().join("app"));
    for d in [&lib, &app, &dir.path().join("registry")] {
        std::fs::create_dir(d).unwrap();
    }
    shadow(&lib, &["init", "--no-agents"]);
    edit(&lib, "pub type Money = { cents: Int }");
    shadow(&lib, &["lib", "publish", "acme/money", "1.0.0"]);
    edit(&lib, "impl Show<Money> { fn show(_m: Money): Text { \"theirs\" } }");
    shadow(&lib, &["lib", "publish", "acme/money", "1.1.0"]);

    shadow(&app, &["init", "--no-agents"]);
    shadow(&app, &["lib", "add", "acme/money", "--version", "1.0.0"]);
    let src = "use money.{Money}\nimpl Show<Money> { fn show(_m: Money): Text { \"mine\" } }\nfn page(): Text { Show.show(Money { cents: 5 }) }";
    assert!(!edit(&app, src).contains("warning"));
    let up = shadow(&app, &["lib", "upgrade", "money"]);
    assert!(up.contains("warning[shadowed_impl]: `Show.Money` takes the place of `money.Show.Money`") && !up.contains("  ↻ "), "{up}");
    assert_eq!(shadow(&app, &["run", "page"]).trim(), "mine");
    // Whoever wants to keep it says so.
    assert!(shadow(&app, &["lint"]).contains("shadowed_impl"));
    shadow(&app, &["lint", "allow", "shadowed_impl", "--in", "Show.Money"]);
    for out in [shadow(&app, &["lint"]), edit(&app, src)] {
        assert!(!out.contains("shadowed_impl"), "{out}");
    }
    shadow(&app, &["delete", "Show.Money"]);
    assert_eq!(shadow(&app, &["run", "page"]).trim(), "theirs");
}
