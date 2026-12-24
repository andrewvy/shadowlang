//! `shadow ls` and `shadow env show` in a large app: names and a count, and the rest when asked.

use std::fmt::Write;
use std::path::Path;
use std::process::Command;

fn ok(work: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env_remove("SHADOW_HOME").output().unwrap();
    assert!(o.status.success(), "shadow {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

/// An app with `n` pages, each a route of its router.
fn save(work: &Path, n: usize) {
    let mut code = String::new();
    for i in 0..n {
        writeln!(code, "fn pages.page{i}(): Response {{ Response.text(200, \"{i}\") }}").unwrap();
    }
    let routes: Vec<String> = (0..n).map(|i| format!("Route.get(\"/page/{i}\", pages.page{i})")).collect();
    writeln!(code, "fn app.router(): Router {{ Router.routes([{}]) }}", routes.join(", ")).unwrap();
    std::fs::write(work.join("app.shd"), code).unwrap();
    ok(work, &["edit", "app.shd", "--promote"]);
}

#[test]
fn many_definitions_and_routes_are_named_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init", "--no-agents"]);
    std::fs::write(w.join("start.shd"), "fn app.router(): Router { Router.routes([]) }").unwrap();
    ok(w, &["edit", "start.shd"]);
    ok(w, &["env", "set", "dev", "--router", "app.router"]);

    save(w, 20);
    assert_eq!(ok(w, &["ls"]), ok(w, &["ls", "--long"]));
    let show = ok(w, &["env", "show", "dev"]);
    assert_eq!(show, ok(w, &["env", "show", "dev", "--routes"]));
    assert!(show.contains("  Routes     from app.router\n             GET /page/0   pages.page0\n"), "{show}");

    save(w, 60);
    let ls = ok(w, &["ls"]);
    assert!(ls.starts_with("app    router\npages  page0, page1, "), "{ls}");
    assert!(ls.contains("\nstd    library shadowlang/std ") && ls.contains("\n\n61 definitions. `shadow ls <text>`"), "{ls}");
    assert!(ls.lines().count() == 5 && !ls.contains('#'), "{ls}");
    let long = ok(w, &["ls", "--long"]);
    let page7 = long.lines().find(|l| l.starts_with("pages.page7 ")).unwrap();
    assert!(long.lines().count() == 62 && page7.contains(" #") && page7.ends_with("  fn() -> Response"), "{long}");
    // By name, or by a type.
    assert_eq!(ok(w, &["ls", "PAGE59"]).lines().count(), 1);
    assert_eq!(ok(w, &["ls", "-> router"]).lines().count(), 1);
    assert_eq!(ok(w, &["ls", "nowhere"]), "no name or type has `nowhere`\n");
    assert_eq!(serde_json::from_str::<Vec<serde_json::Value>>(&ok(w, &["ls", "--json"])).unwrap().len(), 62);

    let show = ok(w, &["env", "show", "dev"]);
    assert!(show.contains("  Routes     60 from app.router, `shadow env show dev --routes` lists them\n") && !show.contains("GET /page"), "{show}");
    assert!(show.contains("\n  Rollback   to ") && show.ends_with("  shadow rollback dev\n"), "{show}");
    assert_eq!(ok(w, &["env", "show", "dev", "--routes"]).matches("GET /page/").count(), 60);

    // A route that the next promote drops is never only counted.
    ok(w, &["env", "set", "dev", "--no-router"]);
    let staged = ok(w, &["env", "show", "dev"]);
    assert!(staged.contains("  Routes     from app.router, until the next promote\n"), "{staged}");
    assert_eq!(staged.matches("  GET /page/").count(), 60, "{staged}");
}
