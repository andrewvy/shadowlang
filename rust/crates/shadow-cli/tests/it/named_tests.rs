//! `shadow test <name>` runs the tests that have the name in theirs, and those that use the
//! definition with that name.

use crate::edit_files::{fails, ok, workspace};

const APP: &str = r#"type Item = { price: Int, count: Int }
type Cart = { items: List<Item> }
table carts: Table<Int, Cart>

fn cost(i: Item): Int { i.price * i.count }
fn total(c: Cart): Int { List.fold(c.items, 0, fn(sum, i) => sum + cost(i)) }
fn cup(): Item { Item { price: 5, count: 2 } }
fn saved(id: Int): Int / {Db} { Option.withDefault(Option.map(Table.get(carts, id), total), 0) }
fn alone(): Int { 1 }

test cost.multiplies { cost(cup()) == 10 }
test addsUp { total(Cart { items: [cup(), cup()] }) == 20 }
test emptyIsFree { total(Cart { items: [] }) == 0 }
test unknownIsFree { saved(1) == 0 }
test sumsWork { 1 + 1 == 2 }
"#;

#[test]
fn only_the_tests_of_a_definition_run() {
    let w = workspace(&[("app.shd", APP)]);
    let w = w.path();
    ok(w, &["save", "app.shd"]);
    let listed = |names: &[&str]| -> Vec<String> {
        let said = ok(w, &[&["test"], names].concat());
        said.lines().take_while(|l| !l.is_empty()).map(|l| l.trim_start_matches("✓ ").trim_end_matches("  (cached)").to_string()).collect()
    };
    // `cost` is used by `total`, and that by `saved`.
    assert_eq!(listed(&["cost"]), ["addsUp", "cost.multiplies", "emptyIsFree", "unknownIsFree"]);
    assert_eq!(listed(&["cup"]), ["addsUp", "cost.multiplies"]);
    // A table, and types: `Item` is in `Cart`.
    assert_eq!(listed(&["carts"]), ["unknownIsFree"]);
    assert_eq!(listed(&["Cart"]), ["addsUp", "emptyIsFree", "unknownIsFree"]);
    assert_eq!(listed(&["Item"]), ["addsUp", "cost.multiplies", "emptyIsFree", "unknownIsFree"]);
    // By a part of their own name, however that is written.
    assert_eq!(listed(&["isfree", "sums"]), ["emptyIsFree", "sumsWork", "unknownIsFree"]);
    assert_eq!(ok(w, &["test", "sumsWork"]), "✓ sumsWork  (cached)\n");
    assert_eq!(ok(w, &["test"]), "✓ all 5 tests pass (cached)\n");

    let said = fails(w, &["test", "cost", "nope"]);
    assert!(said.contains("no test has `nope` in its name, and no definition is called that") && !said.contains('✓'), "{said}");
    assert!(fails(w, &["test", "totals"]).contains("there is `total`"));
    assert!(fails(w, &["test", "alone"]).contains("no test uses `alone` yet"));
}

#[test]
fn a_project_without_tests_is_told_what_one_looks_like() {
    let w = workspace(&[]);
    assert_eq!(ok(w.path(), &["test"]), "No tests yet. One looks like this: test adds { 1 + 2 == 3 }\n");
    std::fs::write(w.path().join("app.shd"), "/// Twice `n`.\n///\n/// ```\n/// twice(2) == 4\n/// ```\nfn twice(n: Int): Int { n * 2 }\n").unwrap();
    ok(w.path(), &["save", "app.shd"]);
    assert_eq!(ok(w.path(), &["test"]), "✓ 1 example in docs passes\n");
    assert_eq!(ok(w.path(), &["test", "twice"]), "✓ doc twice  (cached)\n");
}
