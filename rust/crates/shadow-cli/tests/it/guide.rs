//! `shadow guide` answers from the language's guide a topic at a time, and `shadow doc` turns to
//! it for what has no definition to show.

use crate::agents;
use crate::edit_files::ok;
use crate::switch::{project, write};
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
    assert!(ok && one.contains("### Changing the row type\n") && one.len() < 12_000, "{one}");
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

/// The guide shows what code says that stops with an error, for a command that it gives.
#[test]
fn its_error_is_the_one_that_the_code_stops_with() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    assert!(shadow(work, &["init", "--no-std", "--no-agents", "--no-dev", "--no-app"]).0);
    assert!(shadow(work, &["edit", &format!("{ROOT}/examples/tutorial/02-basics.shd")]).0);
    let guide = std::fs::read_to_string(format!("{ROOT}/docs/getting-started.md")).unwrap();
    let part = guide.split("**When code stops with an error**").nth(1).unwrap();
    let blocks: Vec<&str> = part.split("```").collect();
    assert_eq!(blocks[1], "sh\nshadow run sumOfSquares \"[3, 5000000000]\"\n");
    assert_eq!(shadow(work, &["run", "sumOfSquares", "[3, 5000000000]"]), (false, blocks[3].trim_start().to_string()));
}

/// The guide shows how a request reads that somebody wants changed.
#[test]
fn its_review_is_what_the_command_prints() {
    let shout = |end: &str| format!("fn shout(t: Text): Text {{\n  if Text.length(t) == 0 {{ \"\" }} else {{ Text.upper(t) ++ \"{end}\" }}\n}}\n");
    let six: String = (1..=6).map(|n| format!("test t{n} {{ {n} == {n} }}\n")).collect();
    let dir = project(&[("shout.shd", &shout("!")), ("tests.shd", &six)]);
    let w = dir.path();
    ok(w, &["switch", "louder"]);
    write(w, "shout.shd", &shout("!!!"));
    ok(w, &["save", "--intent", "Shout louder"]);
    ok(w, &["request", "open"]);
    ok(w, &["request", "ask", "1", "Two are enough", "--about", "shout:2", "--as", "human:ada"]);
    let guide = std::fs::read_to_string(format!("{ROOT}/docs/getting-started.md")).unwrap();
    let part = guide.split("### Having somebody look first\n").nth(1).unwrap();
    let shown = ok(w, &["request", "show"]).replace("by you just now", "by you 5 min ago");
    assert_eq!(part.split("```").nth(1).unwrap().trim_start(), shown);
}

const SEARCH: &str = r#"test searchFindsSome {
  List.map(["water plants", "call mom", "call dad", "call Ann"], fn(title) => todos.add(title, title));
  todos.finish("call mom");
  let found = todos.search(Query { value: Search { q: Some("call") } });
  List.map(found, fn(t) => t.title) == ["call Ann", "call dad"] && List.length(todos.search(Query { value: Search { q: None } })) == 3
}"#;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// The first `n` pieces of code that the guide shows after `heading`.
fn code_after(heading: &str, n: usize) -> String {
    let guide = std::fs::read_to_string(format!("{ROOT}/docs/getting-started.md")).unwrap();
    let part = guide.split(heading).nth(1).unwrap();
    let code: Vec<&str> = part.split("```").filter_map(|b| b.strip_prefix("shadow\n")).take(n).collect();
    code.join("\n")
}

/// The types that the guide shows for changes that need no functions.
#[test]
fn its_types_say_what_rows_become() {
    let tmp = tempfile::tempdir().unwrap();
    let app = &agents::project(tmp.path());
    for heading in ["### Changing the row type\n", "**Renaming a field.**", "**A new field with a default.**", "**New values.**"] {
        std::fs::write(app.join("row.shd"), code_after(heading, 1)).unwrap();
        assert!(!agents::shadow(app, &["edit", "row.shd"]).contains("warning"), "{heading}");
    }
}

/// The query that the guide shows for some of a table's rows, beside the table it asks.
#[test]
fn its_query_finds_some_of_the_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let app = &agents::project(tmp.path());
    std::fs::write(app.join("search.shd"), format!("{}\n{SEARCH}", code_after("**Some of the rows.**", 1))).unwrap();

    agents::shadow(app, &["lib", "add", "shadowlang/db"]);
    // What the guide had before loads the whole table, and is told so now that there is another way.
    let before = agents::shadow(app, &["edit", &format!("{ROOT}/examples/tutorial/07-tables.shd")]);
    assert!(before.contains("warning[whole_table]: this reads every row of `todos` and uses only some"), "{before}");
    let after = agents::shadow(app, &["edit", "search.shd"]);
    assert!(!after.contains("warning"), "{after}");
    let tests = agents::shadow(app, &["test", "searchFindsSome"]);
    assert!(tests.contains("✓ searchFindsSome"), "{tests}");
}

const RULES: &str = r#"fn joins(id: Int): Response / {Db} { customers.join(id, Customer { name: "Ann", email: "ann@example.com" }) }
fn put(id: Int, number: Text, customer: Int, due: Text): Result<Bool, db.Refused> / {Db} {
  db.attempt(fn() => Table.insert(invoices, id, Invoice { number, customer, status: "open", due }))
}

test noTwoHaveTheSameAddress {
  let first = joins(1);
  let second = joins(2);
  Response.status(first) == 201 && Response.status(second) == 409 && Text.contains(Response.body(second), "somebody else has this email")
}
test anInvoiceBelongsToACustomerWhoExists {
  joins(1);
  let wrong = put(1, "A-1", 2, "2027-01-31");
  let right = put(1, "A-1", 1, "2027-01-31");
  let gone = db.attempt(fn() => Table.delete(customers, 1));
  Result.isOk(right) && !Result.isOk(wrong) && !Result.isOk(gone) && Table.count(customers) == 1
}
test openInvoicesComeWithTheirCustomers {
  joins(1);
  put(1, "A-1", 1, "2027-02-28");
  put(2, "A-2", 1, "2027-01-31");
  List.map(invoices.open(), fn(i) => (i.row.number ++ Option.withDefault(Option.map(i.other, fn(c) => c.name), "?"))) == ["A-2Ann", "A-1Ann"]
}"#;

/// The rules that the guide shows above two tables, what it says of a write that breaks one, and
/// its way to read rows together with those that they refer to.
#[test]
fn its_rules_are_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let app = &agents::project(tmp.path());
    std::fs::write(app.join("rules.shd"), format!("{}\n{RULES}", code_after("**Rules that every row keeps.**", 3))).unwrap();
    agents::shadow(app, &["lib", "add", "shadowlang/db"]);
    let saved = agents::shadow(app, &["edit", "rules.shd"]);
    assert!(!saved.contains("warning"), "{saved}");
    agents::shadow(app, &["test"]);
}
