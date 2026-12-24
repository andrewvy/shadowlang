//! Code that an edit left behind uses a table as it was before. In a test, or run on its own, it
//! never gets the rows of the table as it is now, nor the other way around.

use crate::regions::{run, saved_in_turn};

const BEFORE: &str = r#"
type Refer = { rule: Text, paths: List<List<Text>>, onDelete: Text }
fn clears<k, r>(field: Text): TableRule<k, r> { TableRule { plan: Json.from(Refer { rule: "references", paths: [[field]], onDelete: "clear" }), tables: [Table.ref(people)] } }

table people: Table<Int, Text>
table notes: Table<Int, Text>

type Score = { n: Int }
table scores: Table<Int, Score>

type Visit = { by: Option<Int>, place: Text }
#[clears("by")] table visits: Table<Int, Visit>

fn wasKeys(): List<Int> / {Db} { List.map(Table.keys(notes), fn(k) => k + 1) }
fn wasPut(): Unit / {Db} { Table.put(notes, 1, "one") }
fn wasInsert(): Bool / {Db} { Table.insert(notes, 1, "one") }
fn wasDelete(): Unit / {Db} { Table.delete(notes, 1) }
fn wasGet(): Option<Text> / {Db} { Table.get(notes, 1) }
fn wasSwap(): Bool / {Db} { Table.swap(notes, 1, None, Some("one")) }

fn wasSum(): Int / {Db} { List.sum(List.map(Table.rows(scores), fn(s) => s.n)) }
fn wasScore(): Unit / {Db} { Table.put(scores, 1, Score { n: 5 }) }
fn wasVisit(): Option<Int> / {Db} { Table.put(visits, 1, Visit { by: None, place: "Oslo" }); let v = Table.get(visits, 1); Table.delete(visits, 1); Option.andThen(v, fn(v) => v.by) }
"#;

const NOW: &str = r#"
table notes: Table<Text, Text>
type Score = { n: Text }
type Visit = { by: Int, place: Text }
table visits: Table<Int, Visit>

fn note(): Unit / {Db} { Table.put(notes, "k", "v") }
fn score(): Unit / {Db} { Table.put(scores, 1, Score { n: "x" }) }

fn keys(): List<Int> / {Db} { note(); wasKeys() }
fn put(): Unit / {Db} { note(); wasPut() }
fn insert(): Bool / {Db} { note(); wasInsert() }
fn delete(): Unit / {Db} { note(); wasDelete() }
fn get(): Option<Text> / {Db} { note(); wasGet() }
fn swap(): Bool / {Db} { note(); wasSwap() }
fn theOtherWay(): List<Text> / {Db} { wasPut(); Table.keys(notes) }
fn sum(): Int / {Db} { score(); wasSum() }
fn sumOfOne(): Int / {Db} { wasScore(); Table.count(scores) }

// With no rows it is a table of either.
fn none(): Text / {Db} { let before = wasKeys(); note(); Text.join(Table.keys(notes), " ") ++ Int.toText(List.length(before)) }
fn emptied(): List<Text> / {Db} { wasPut(); wasDelete(); note(); Table.keys(notes) }
fn undone(): List<Int> / {Db} {
  wasPut();
  let _ = catch(fn() => Table.atomic(fn() => { wasDelete(); note(); Fail.fail("no") }));
  wasKeys()
}

fn atOnce(then: fn() -> Unit / {Db}): Bool / {Db} {
  handle then() with Db(all: List<DbChange> = []) {
    read(t, plan) => resume(Db.read(t, plan)),
    write(changes) => resume(true, List.concat(all, changes)),
    return(_) => Db.write(all),
  }
}
fn bothAtOnce(): Bool / {Db} { atOnce(fn() => { note(); wasPut() }) }

// What a reference of the table before did to its rows, it doesn't do to those of the one now.
fn visited(): List<Int> / {Db} {
  wasVisit();
  Table.put(people, 1, "Ann");
  Table.put(visits, 1, Visit { by: 1, place: "Rome" });
  Table.delete(people, 1);
  List.map(Table.rows(visits), fn(v) => v.by)
}
"#;

#[test]
fn a_table_has_rows_of_one_version() {
    let (defs, ns) = saved_in_turn(&[BEFORE, NOW], false);
    let keys =
        |has: &str, uses: &str| format!("table notes has {has} keys, and this code uses {uses} keys: one of the two is on an older version of the table");
    let refused = keys("Text", "Int");
    let mut want: Vec<(&str, String)> = ["keys", "put", "insert", "delete", "get", "swap", "bothAtOnce"].map(|f| (f, refused.clone())).into();
    want.push(("theOtherWay", keys("Int", "Text")));
    want.extend([("none", r#""k0""#), ("emptied", r#"["k"]"#), ("undone", "[2]"), ("visited", "[1]")].map(|(f, v)| (f, v.to_string())));
    for compiled in [true, false] {
        let run = |f: &str| run(&defs, &ns[f], 10_000_000, compiled).0;
        for (f, want) in &want {
            assert_eq!(run(f), *want, "{f}, compiled: {compiled}");
        }
        for f in ["sum", "sumOfOne"] {
            let e = run(f);
            assert!(e.starts_with("table scores has rows as #") && e.contains(", and this code uses rows as #"), "{f}: {e}");
        }
    }
}

/// A table that only has other rules, or another migration, has the same rows.
#[test]
fn what_leaves_its_rows_alone_makes_no_difference() {
    let before = r#"
type Note = { text: Text }
table notes: Table<Int, Note>
fn first(): Int { 1 }
fn was(): Int / {Db} { Table.put(notes, first(), Note { text: "one" }); Table.count(notes) }
"#;
    let now = r#"
type Plan = { rule: Text, paths: List<List<Text>> }
fn indexed<k, r>(field: Text): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: "index", paths: [[field]] }), tables: [] } }
#[indexed("text")] table notes: Table<Int, Note>
fn first(): Text { "" }
fn both(): Int / {Db} { was(); Table.put(notes, 2, Note { text: "two" }); Table.count(notes) + was() }
"#;
    let (defs, ns) = saved_in_turn(&[before, now], false);
    assert_eq!(run(&defs, &ns["both"], 10_000_000, true).0, "4");
}
