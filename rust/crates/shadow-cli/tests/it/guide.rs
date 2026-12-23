//! `shadow guide` answers from the language's guide a topic at a time, and `shadow doc` turns to
//! it for what has no definition to show.

use crate::agents;
use std::path::Path;
use std::process::Command;

fn shadow(work: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output();
    let o = o.unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn the_guide_answers_by_topic() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    // It needs no workspace.
    let (ok, all) = shadow(work, &["guide"]);
    assert!(ok && all.contains("Changing the row type"), "{all}");
    let (ok, one) = shadow(work, &["guide", "change", "a", "row", "type"]);
    assert!(ok && one.contains("**Changing the row type.**") && one.len() < 12_000, "{one}");
    let (ok, none) = shadow(work, &["guide", "zebras"]);
    assert!(!ok && none.contains("`shadow guide` lists its topics"), "{none}");

    assert!(shadow(work, &["init"]).0);
    let (ok, doc) = shadow(work, &["doc", "origin"]);
    assert!(ok && doc.starts_with("From the guide") && doc.contains("origin Stripe"), "{doc}");
    // What is built in has a page, which says where the guide has more.
    let (ok, doc) = shadow(work, &["doc", "FormBody"]);
    assert!(ok && doc.starts_with("type FormBody<a> = {") && doc.ends_with("More in the guide: shadow guide FormBody\n"), "{doc}");
    assert!(shadow(work, &["guide", "FormBody"]).1.contains("Reading JSON bodies"));
    // A definition's own docs come first, and a name nobody has is still an error.
    assert!(shadow(work, &["doc", "std.List.take"]).1.starts_with("std.List.take"));
    let (ok, typo) = shadow(work, &["doc", "Lisst.take"]);
    assert!(!ok && typo.contains("S0504"), "{typo}");
}

const SEARCH: &str = r#"test searchFindsSome {
  List.map(["water plants", "call mom", "call dad", "call Ann"], fn(title) => todos.add(title, title));
  todos.finish("call mom");
  let found = todos.search(Query { value: Search { q: Some("call") } });
  List.map(found, fn(t) => t.title) == ["call Ann", "call dad"] && List.length(todos.search(Query { value: Search { q: None } })) == 3
}"#;

/// The query that the guide shows for some of a table's rows, beside the table it asks.
#[test]
fn its_query_finds_some_of_the_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let app = &agents::project(tmp.path());
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    let guide = std::fs::read_to_string(format!("{root}/docs/getting-started.md")).unwrap();
    let part = guide.split("**Some of the rows.**").nth(1).unwrap();
    let query = part.split("```").find_map(|b| b.strip_prefix("shadow\n")).unwrap();
    std::fs::write(app.join("search.shd"), format!("{query}\n{SEARCH}")).unwrap();

    agents::shadow(app, &["lib", "add", "shadowlang/db"]);
    // What the guide had before loads the whole table, and is told so now that there is another way.
    let before = agents::shadow(app, &["edit", &format!("{root}/examples/tutorial/07-tables.shd")]);
    assert!(before.contains("warning[whole_table]: this reads every row of `todos` and uses only some"), "{before}");
    let after = agents::shadow(app, &["edit", "search.shd"]);
    assert!(!after.contains("warning"), "{after}");
    let tests = agents::shadow(app, &["test", "searchFindsSome"]);
    assert!(tests.contains("✓ searchFindsSome"), "{tests}");
}
