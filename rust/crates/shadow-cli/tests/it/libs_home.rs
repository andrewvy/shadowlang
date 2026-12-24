//! `shadow lib add shadowlang/db` needs no setting: with no registry set, the project's own libraries
//! come from its public one. Nobody else's do.

use std::path::Path;
use std::process::Command;

/// Runs `shadow` where nothing on a network can be reached.
fn offline(cwd: &Path, registry: Option<&Path>, args: &[&str]) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.env_remove("SHADOW_HUB_URL").env("SHADOW_HUB_SESSION", cwd.join("nobody.json"));
    c.current_dir(cwd).env("SHADOW_HOME", cwd.join(".shadow")).env("NO_COLOR", "1").env_remove("SHADOW_STORE").env_remove("SHADOW_REGISTRY");
    for proxy in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        c.env(proxy, "http://127.0.0.1:1");
    }
    for exempt in ["NO_PROXY", "no_proxy"] {
        c.env_remove(exempt);
    }
    if let Some(r) = registry {
        c.env("SHADOW_REGISTRY", r);
    }
    let o = c.args(args).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

#[test]
fn the_projects_own_libraries_need_no_registry_to_be_set() {
    let dir = tempfile::tempdir().unwrap();
    let (app, registry) = (dir.path().join("app"), dir.path().join("registry"));
    for d in [&app, &registry] {
        std::fs::create_dir(d).unwrap();
    }
    offline(&app, None, &["init", "--no-agents"]);
    for verb in ["add", "show"] {
        let out = offline(&app, None, &["lib", verb, "shadowlang/db"]);
        assert!(out.contains("can't reach shadowlang-hub.fly.dev: ") && !out.contains("no registry"), "{out}");
        let out = offline(&app, None, &["lib", verb, "acme/db"]);
        assert!(out.contains("S0906") && out.contains("no registry to"), "{out}");
        // One that is set is asked, and no other.
        let out = offline(&app, Some(&registry), &["lib", verb, "shadowlang/db"]);
        assert!(out.contains("no library `shadowlang/db` in the registry at") && !out.contains("fly.dev"), "{out}");
    }
    // And that is the Hub to sign in to, unless another is named.
    let out = offline(&app, None, &["hub", "login", "--no-browser"]);
    assert!(out.contains("can't reach shadowlang-hub.fly.dev: "), "{out}");
    // std comes with `shadow`.
    let out = offline(&app, None, &["lib", "add", "shadowlang/std"]);
    assert!(!out.contains("registry"), "{out}");
}
