//! The rules above a table, as the engine and its databases keep them.

use crate::common;
use crate::kept::words;
use crate::races::{at_once, call};
use crate::sqlite::{Fx, columns, databases, edit, ns, pg_plan, rows, setup_in, setup_on};
use indexmap::IndexMap;
use serde_json::json;
use shadow_codebase::NsMap;
use shadow_core::ast::Def;
use shadow_db::SqlTables;
use shadow_db::columns::{TypeEnv, layout_of};
use shadow_db::driver::SqlValue;
use shadow_db::query::select;
use shadow_runtime::eval::{Defs, EffectHandler};
use shadow_runtime::handlers::TestHandler;
use shadow_runtime::plan;
use shadow_runtime::rules::BROKEN;
use shadow_runtime::tables::block_on;
use shadow_runtime::value::{Value, show_value};
use std::sync::Arc;

/// An app that pins std and shadowlang/db.
pub fn app((url, dir): (String, Option<tempfile::TempDir>), src: &str) -> Fx {
    setup_in(url, dir, src, false, |cb| {
        block_on(shadow_libs::add_std(cb, "main", "human:a")).unwrap();
        common::pin_db(cb);
    })
}

const PEOPLE: &str = r#"
use std.{Date, Dec}

opaque type Email = { raw: Text } for email, raw, Eq.Email, Order.Email, Column.Email
fn email(raw: Text): Email { Email { raw: raw } }
fn raw(e: Email): Text { e.raw }
impl Eq<Email> { fn eq(a: Email, b: Email): Bool { a.raw == b.raw } }
impl Order<Email> { fn compare(a: Email, b: Email): Ordering { Order.compare(a.raw, b.raw) } }
impl Column<Email> {}

type Mood = Calm | Loud
type Home = { city: Text, door: Option<Int> }
type Person = { email: Email, nick: Option<Text>, home: Home, paid: Dec, since: Date, mood: Mood, vip: Bool }

#[db.unique(.email)]
#[db.unique(.nick)]
#[db.unique(.home.city) |> db.then(.home.door)]
#[db.unique(.paid) |> db.then(.since) |> db.then(.mood) |> db.then(.vip)]
#[db.index(.since) |> db.then(.home.city)]
table people: Table<Int, Person>

// Unlike all others, but for its number of days.
fn person(who: Text, days: Int): Person {
  Person { email: email("${who}@x.org"), nick: None, home: Home { city: "Oslo", door: None }, paid: Dec.fromInt(1), since: Date.fromDays(days), mood: Calm, vip: false }
}
fn tried<e>(f: fn() -> Bool / {e}): Text / {e} {
  match db.attempt(f) { Ok(did) => "${did}", Err(no) => "${no.rule} ${no.table}: ${Text.join(no.fields, ", ")}" }
}
fn put(k: Int, p: Person): Bool / {Db} { Table.put(people, k, p); true }
fn all(): Text / {Db} {
  Text.join(List.map(db.rows(db.from(people)), fn(p) => "${p.key} ${raw(p.value.email)} ${Option.withDefault(p.value.nick, "-")}"), ", ")
}
"#;

/// Make the app's tables, as a command does that runs code of it before a server has.
pub fn make(fx: &Fx) {
    let is_table = |h: &String| fx.defs.get(h).is_ok_and(|d| matches!(*d, Def::Table(_)));
    let tables: Vec<String> = ns(&fx.defs).values().filter(|h| is_table(h)).cloned().collect();
    fx.tables.make_missing(&tables).unwrap_or_else(|e| panic!("{}", e.message()));
}

/// The same code gives the same in memory, which is how tests keep their tables, and in each database.
pub fn the_same_everywhere(src: &str, f: &str, gives: &[&str]) {
    for db in databases() {
        let fx = app(db, src);
        let h = ns(&fx.defs)[f].clone();
        make(&fx);
        let in_memory: Arc<dyn EffectHandler> = Arc::new(TestHandler::new(Some(fx.defs.clone())));
        for (what, handler) in [("in memory", in_memory), (fx.engine(), fx.tables.clone())] {
            let got = call(&fx, handler, &h, vec![]).unwrap_or_else(|e| panic!("{what}: {}", e.message()));
            let got: Vec<&str> = got.as_list().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
            assert_eq!(got, gives, "{what}");
        }
    }
}

#[test]
fn no_two_rows_are_alike_in_a_unique_field() {
    let src = r#"
fn story(): List<Text> / {Db} {
  let ada = person("ada", 1);
  let bob = person("bob", 2);
  let at = fn(city: Text, door: Option<Int>, p: Person) => Person { home: Home { city, door }, ..p };
  let paid = fn(n: Int, places: Int, p: Person) => Person { paid: Dec.of(n, places), ..p };
  let insert = fn(k: Int, p: Person) => tried(fn() => Table.insert(people, k, p));
  let change = fn(k: Int, f: fn(Person) -> Person) => tried(fn() => Table.update(people, k, fn(p) => Option.map(p, f)) != None);
  [
    insert(1, ada),
    // With a key that is there the row isn't looked at.
    insert(1, ada),
    insert(1, bob),
    insert(2, Person { since: Date.fromDays(2), ..ada }),
    insert(2, bob),
    // A row is not like itself.
    change(2, fn(p) => p),
    change(2, fn(p) => Person { email: ada.email, ..p }),
    change(2, fn(p) => Person { nick: Some("b"), ..p }),
    insert(3, Person { nick: Some("b"), ..person("cy", 3) }),
    insert(3, Person { nick: Some("B"), ..person("cy", 3) }),
    // Two fields in a record, one of them None or not.
    insert(4, at("Bergen", Some(1), person("di", 4))),
    insert(5, at("Bergen", Some(2), person("ed", 5))),
    insert(6, at("Bergen", None, person("flo", 6))),
    insert(7, at("Bergen", None, person("gus", 7))),
    change(5, fn(p) => at("Bergen", Some(1), p)),
    // Decimals are alike by what they are.
    insert(8, paid(350, 2, person("hal", 8))),
    insert(9, paid(35, 1, person("ivy", 9))),
    insert(10, paid(35, 1, person("ida", 8))),
    insert(10, Person { vip: true, ..paid(35, 1, person("ida", 8)) }),
    insert(11, Person { mood: Loud, ..paid(35, 1, person("joe", 8)) }),
    // What a row had is free once it has something else, or is gone.
    change(1, fn(p) => Person { email: email("ada@y.org"), ..p }),
    insert(12, Person { since: Date.fromDays(12), ..ada }),
    tried(fn() => { Table.delete(people, 2); Table.insert(people, 13, Person { since: Date.fromDays(13), nick: Some("b"), ..bob }) }),
    all(),
  ]
}
"#;
    let email = "unique people: email";
    let home = "unique people: home.city, home.door";
    let paid = "unique people: paid, since, mood, vip";
    let gives = [
        "true",
        "false",
        "false",
        email,
        "true", // 1, 2
        "true",
        email,
        "true", // of 2
        "unique people: nick",
        "true", // 3
        "true",
        "true",
        "true",
        "true",
        home, // 4 to 7
        "true",
        "true",
        paid,
        "true",
        "true", // 8 to 11
        "true",
        "true",
        "true", // 1, 12, 13
        "1 ada@y.org -, 3 cy@x.org B, 4 di@x.org -, 5 ed@x.org -, 6 flo@x.org -, 7 gus@x.org -, 8 hal@x.org -, 9 ivy@x.org -, 10 ida@x.org -, 11 joe@x.org -, 12 ada@x.org -, 13 bob@x.org b",
    ];
    the_same_everywhere(&format!("{PEOPLE}{src}"), "story", &gives);
}

/// An attempt takes back what it did itself, wherever it stands and however late a database says
/// that a write broke a rule.
#[test]
fn an_attempt_is_a_part_of_the_transaction_around_it() {
    let src = r#"
fn story(): List<Text> / {Db, Fail<Text>} {
  let ada = person("ada", 1);
  let taken = fn(k: Int) => put(k, Person { since: Date.fromDays(k), ..ada });
  let inside = db.atomic(fn() => {
    put(1, ada);
    let refused = tried(fn() => { put(2, person("bob", 2)); put(1, Person { nick: Some("a"), ..ada }); taken(3) });
    let left = all();
    // One in another: the outer one goes on.
    let nested = tried(fn() => {
      put(4, person("di", 4));
      let inner = tried(fn() => { put(5, person("ed", 5)); taken(6) });
      put(7, person(inner, 7))
    });
    // The outer one is refused for what it did before the inner one, or after it.
    let before = tried(fn() => { taken(8); let _ = tried(fn() => put(9, person("ivy", 9))); true });
    let after = tried(fn() => { let _ = tried(fn() => put(9, person("ivy", 9))); taken(8) });
    // In a transaction of its own, a part that fails by itself says so and nothing else.
    let failed = catch(fn() => db.atomic(fn() => { put(9, person("ivy", 9)); Fail.fail("enough") }));
    [refused, left, nested, before, after, match failed { Ok(_) => "went in", Err(why) => why }, all()]
  });
  List.append(inside, all())
}
"#;
    let email = "unique people: email";
    let left = "1 ada@x.org -, 4 di@x.org -, 7 unique people: email@x.org -";
    the_same_everywhere(&format!("{PEOPLE}{src}"), "story", &[email, "1 ada@x.org -", "true", email, email, "enough", left, left]);
}

/// Without an attempt, a write that breaks a rule fails the transaction that it is in.
#[test]
fn a_transaction_that_breaks_a_rule_does_not_go_in() {
    let src = r#"
fn seed(): Unit / {Db} { put(1, person("ada", 1)); () }
fn again(k: Int, days: Int): Unit / {Db} { put(k, person("ada", days)); () }
fn alone(): Unit / {Db} { again(2, 2) }
fn inserted(): Unit / {Db} { let _ = Table.insert(people, 2, person("ada", 2)); () }
fn updated(): Unit / {Db} { put(2, person("bob", 2)); let _ = Table.update(people, 2, fn(_p) => Some(person("ada", 2))); () }
fn last(): Unit / {Db, Fail<Text>} { db.atomic(fn() => { put(3, person("cy", 3)); again(4, 4) }) }
fn first(): Unit / {Db, Fail<Text>} { db.atomic(fn() => { again(4, 4); put(3, person("cy", 3)); () }) }
// Even if code goes on to fail by itself, or catches what a part of it fails with.
fn failing(): Unit / {Db, Fail<Text>} { db.atomic(fn() => { again(4, 4); Fail.fail("by itself") }) }
fn caught(): Unit / {Db} { let _ = catch(fn() => db.atomic(fn() => { db.atomic(fn() => again(4, 4)); () })); () }
"#;
    let src = format!("{PEOPLE}\n{src}");
    for db in databases() {
        let fx = app(db, &src);
        let ns = ns(&fx.defs);
        let in_memory: Arc<dyn EffectHandler> = Arc::new(TestHandler::new(Some(fx.defs.clone())));
        for (what, handler) in [("in memory", in_memory), (fx.engine(), fx.tables.clone())] {
            let run = |f: &str| call(&fx, handler.clone(), &ns[f], vec![]);
            run("seed").unwrap_or_else(|e| panic!("{what}: {}", e.message()));
            for f in ["alone", "inserted", "updated", "last", "first", "failing", "caught"] {
                let e = run(f).unwrap_err();
                assert_eq!((e.code.as_str(), e.message().as_str()), (BROKEN, "the table people already has a row with the same `email`"), "{what}: {f}");
                assert_eq!(json!(e.detail), json!({ "rule": "unique", "table": "people", "fields": ["email"] }), "{what}: {f}");
            }
            assert_eq!(show_value(&run("all").unwrap()), "\"1 ada@x.org -, 2 bob@x.org -\"", "{what}");
        }
    }
}

/// Postgres cuts a name after 63 bytes.
#[test]
fn rules_of_a_table_with_long_names() {
    let (table, field) = (format!("{}s", "table_".repeat(12)), "_field".repeat(12));
    let src = format!(
        r#"
type Row = {{ a{field}: Text, b{field}: Text }}
#[db.unique(.a{field})] #[db.unique(.b{field})] #[db.index(.a{field})] #[db.index(.b{field})]
table {table}: Table<Int, Row>
fn add(k: Int, a: Text, b: Text): Text / {{Db}} {{
  match db.attempt(fn() => Table.insert({table}, k, Row {{ a{field}: a, b{field}: b }})) {{ Ok(did) => "${{did}}", Err(no) => "${{no.table}}: ${{Text.join(no.fields, ", ")}}" }}
}}
fn story(): List<Text> / {{Db}} {{ [add(1, "a", "a"), add(2, "a", "b"), add(2, "b", "a"), add(2, "b", "b")] }}"#
    );
    the_same_everywhere(&src, "story", &["true", &format!("{table}: a{field}"), &format!("{table}: b{field}"), "true"]);
    for db in databases() {
        let fx = app(db, &src);
        let v = IndexMap::from([("POST /add".to_string(), ns(&fx.defs)["add"].clone())]);
        let of = |says: &str| format!("{says} index on `a{field}` is new, {says} index on `b{field}` is new");
        assert_eq!(serve(&fx.tables, ("v1", &v), &[], &[]).unwrap().join(", "), format!("{}, {}", of("a unique"), of("an")));
        assert_eq!(serve(&fx.tables, ("v2", &v), &["v1"], &[]), Ok(vec![]), "{} finds them again", fx.engine());
    }
}

/// The indexes that rules of tables are kept with.
fn indexes(fx: &Fx) -> Vec<String> {
    let sql = match fx.engine() {
        "postgres" => "SELECT indexname::text AS name FROM pg_indexes WHERE schemaname = current_schema() ORDER BY indexname::text COLLATE \"C\"",
        _ => "SELECT name FROM sqlite_schema WHERE type = 'index' ORDER BY name",
    };
    let text = |r: Vec<SqlValue>| if let Some(SqlValue::Text(t)) = r.into_iter().next() { t } else { panic!() };
    rows(&mut fx.peek(), sql).into_iter().map(text).filter(|n| !n.contains("_pkey") && !n.starts_with("sqlite_")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_with_a_rule_that_is_not_known_is_not_made() {
    let src = r#"
type Plan = { rule: Text }
fn rule<k, r>(name: Text): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: name }), tables: [] } }
table plain: Table<Int, Text>
#[rule("newer")] table newer: Table<Int, Text>
fn both(): Int / {Db} { Table.count(plain) + Table.count(newer) }
"#;
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, src, false);
        let both = ns(&fx.defs)["both"].clone();
        let entries = IndexMap::from([("GET /".to_string(), both.clone())]);
        let refused = fx.tables.prepare(&entries, "v1", &[], &[]).unwrap_err();
        assert!(refused.text.starts_with("the table newer has a rule that this `shadow` doesn't know, `newer`"), "{}", refused.text);
        assert_eq!(columns(&mut fx.peek(), fx.engine(), "plain"), [""; 0], "the version is refused as a whole");
        // Nor is it made for code that no route has.
        assert_eq!(fx.fails(&both), refused.text);
        assert_eq!(columns(&mut fx.peek(), fx.engine(), "newer"), [""; 0]);
    }
}

const V1: &str = r#"
type Person = { email: Text, town: Text }
table people: Table<Int, Person>
fn add(k: Int, email: Text): Unit / {Db} { Table.put(people, k, Person { email, town: "Oslo" }) }
"#;

/// The version of the app that this edit makes, by what each route calls.
fn version(fx: &Fx, src: &str) -> IndexMap<String, String> {
    edit(&fx.defs, src, vec![]);
    entries(&ns(&fx.defs))
}

fn entries(ns: &NsMap) -> IndexMap<String, String> {
    IndexMap::from([("POST /add".to_string(), ns["add"].clone())])
}

/// What a server does with a database when it goes to a version: what became of rules, or why not.
pub fn serve(tables: &SqlTables, to: (&str, &IndexMap<String, String>), before: &[&str], after: &[&str]) -> Result<Vec<String>, String> {
    let all = |v: &[&str]| v.iter().map(|v| v.to_string()).collect::<Vec<_>>();
    let steps = tables.prepare(to.1, to.0, &all(before), &all(after)).map_err(|e| e.message().to_string())?;
    // The end of an index's name says which one it is, the rest is for people.
    let short = |t: String| t.split(' ').map(|w| w.rsplit_once('_').filter(|(_, id)| id.len() == 10).map_or(w, |(name, _)| name)).collect::<Vec<_>>().join(" ");
    Ok(steps.into_iter().filter_map(|s| s.says).map(short).collect())
}

fn add(fx: &Fx, v: &IndexMap<String, String>, k: i64, email: &str) -> Result<(), String> {
    call(fx, fx.tables.clone(), &v["POST /add"], vec![Value::Int(k), Value::text(email)]).map(|_| ()).map_err(|e| e.message().to_string())
}

/// A version whose rule some rows break is refused, unless the environment comes back to it.
#[test]
fn rows_that_break_a_new_rule_keep_the_version_out() {
    for db in databases() {
        let mut fx = app(db, V1);
        let v1 = entries(&ns(&fx.defs));
        let v2 = version(&fx, "#[db.unique(.email)] table people: Table<Int, Person>");
        let v3 = version(&fx, "#[db.unique(.email)] #[db.index(.town) |> db.then(.email)] table people: Table<Int, Person>");
        let ok = |says: &[&str]| Ok(says.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let taken = "the table people already has a row with the same `email`";
        let engine = fx.engine();

        assert_eq!(serve(&fx.tables, ("v1", &v1), &[], &[]), ok(&[]));
        for (k, email) in [(1, "a"), (2, "b"), (3, "a"), (4, "a"), (5, "b"), (6, "c")] {
            add(&fx, &v1, k, email).unwrap();
        }
        let refused = Err("table people: 5 rows have the same `email` as another row, and the new version says that no two may".to_string());
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &[]), refused, "{engine}");
        assert_eq!(indexes(&fx), [""; 0], "{engine}: nothing has changed");
        add(&fx, &v1, 7, "c").unwrap();

        for (k, email) in [(3, "d"), (4, "e"), (5, "f"), (7, "g")] {
            add(&fx, &v1, k, email).unwrap();
        }
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &[]), ok(&["a unique index on `email` is new"]), "{engine}");
        assert_eq!(add(&fx, &v2, 8, "a"), Err(taken.into()), "{engine}");
        // Another server that is still on the version before, and learns only from the database.
        let other = SqlTables::open(fx.open(), fx.defs.clone(), "prod", None).unwrap_or_else(|e| panic!("{}", e.message()));
        let late = call(&fx, Arc::new(other), &v1["POST /add"], vec![Value::Int(8), Value::text("a")]).unwrap_err();
        assert_eq!((late.code.as_str(), late.message().as_str()), (BROKEN, taken), "{engine}");

        // An index is made and goes with its rule. One that somebody made by hand is theirs.
        fx.peek().inspect("CREATE INDEX by_hand ON people (town)").unwrap();
        let both = ok(&["an index on `town` and `email` is new"]);
        assert_eq!(serve(&fx.tables, ("v3", &v3), &["v1", "v2"], &[]), both, "{engine}");
        assert_eq!(serve(&fx.tables, ("v3", &v3), &["v1", "v2"], &[]), ok(&[]), "{engine}");
        assert_eq!(indexes(&fx).len(), 3, "{engine}: {:?}", indexes(&fx));
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &["v3"]), ok(&["the index people_town_email_index is gone"]), "{engine}");
        assert_eq!(serve(&fx.tables, ("v1", &v1), &[], &["v2", "v3"]), ok(&["the index people_email_unique is gone"]), "{engine}");
        assert_eq!(indexes(&fx), ["by_hand"], "{engine}");

        // Forward again: rows of the time between are held to the rule.
        add(&fx, &v1, 8, "a").unwrap();
        let refused = Err("table people: 2 rows have the same `email` as another row, and the new version says that no two may".to_string());
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &["v3"]), refused, "{engine}");
        add(&fx, &v1, 8, "h").unwrap();
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &["v3"]), ok(&["a unique index on `email` is new"]), "{engine}");

        // A rollback waits for nobody, and nor does a server that starts again after it.
        assert_eq!(serve(&fx.tables, ("v4", &v1), &["v1", "v2"], &[]), ok(&["the index people_email_unique is gone"]), "{engine}");
        add(&fx, &v1, 9, "a").unwrap();
        let without = ok(&["it goes without a unique index on `email`, because 2 rows have the same `email` as another row"]);
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &["v4"]), without, "{engine}");
        add(&fx, &v2, 10, "a").unwrap();
        fx.restart();
        let without = ok(&["it goes without a unique index on `email`, because 3 rows have the same `email` as another row"]);
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &["v4"]), without, "{engine}");
        add(&fx, &v2, 9, "i").unwrap();
        add(&fx, &v2, 10, "j").unwrap();
        fx.restart();
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &["v4"]), ok(&["a unique index on `email` is new"]), "{engine}");
        assert_eq!(add(&fx, &v2, 11, "a"), Err(taken.into()), "{engine}");
        // The version after that is held to its rules like any other.
        assert_eq!(serve(&fx.tables, ("v5", &v1), &["v1", "v2"], &[]), ok(&["the index people_email_unique is gone"]), "{engine}");
        add(&fx, &v1, 11, "a").unwrap();
        assert!(serve(&fx.tables, ("v6", &v2), &["v1", "v2", "v5"], &[]).is_err(), "{engine}");
    }
}

/// What is new is held to its rules, whichever way the environment came to it. Only a version that
/// the tables were at can be come back to.
#[test]
fn a_rollback_lets_in_no_version_that_never_ran() {
    for db in databases() {
        let fx = app(db, V1);
        let v1 = entries(&ns(&fx.defs));
        let v2 = version(&fx, "#[db.unique(.email)] table people: Table<Int, Person>");
        let engine = fx.engine();
        let ok = |says: &[&str]| Ok(says.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let refused = Err("table people: 2 rows have the same `email` as another row, and the new version says that no two may".to_string());
        assert_eq!(serve(&fx.tables, ("v1", &v1), &[], &[]), ok(&[]));
        add(&fx, &v1, 1, "a").unwrap();
        assert_eq!(serve(&fx.tables, ("ruled", &v2), &["v1"], &[]), ok(&["a unique index on `email` is new"]), "{engine}");
        let gone = ok(&["the index people_email_unique is gone"]);
        assert_eq!(serve(&fx.tables, ("without", &v1), &["v1", "ruled"], &[]), gone, "{engine}");
        add(&fx, &v1, 2, "a").unwrap();

        // Rolled back from there, and on to a new version, before the server looked.
        assert_eq!(serve(&fx.tables, ("next", &v2), &["v1", "ruled"], &["without"]), refused, "{engine}");
        // Back to one that was refused when it was new.
        assert_eq!(serve(&fx.tables, ("refused", &v2), &["v1", "ruled", "without"], &[]), refused, "{engine}");
        assert_eq!(serve(&fx.tables, ("last", &v1), &["v1", "ruled", "without", "refused"], &[]), ok(&[]), "{engine}");
        assert_eq!(serve(&fx.tables, ("refused", &v2), &["v1", "ruled", "without"], &["last"]), refused, "{engine}");
        // Back to one that ran.
        let without = ok(&["it goes without a unique index on `email`, because 2 rows have the same `email` as another row"]);
        assert_eq!(serve(&fx.tables, ("ruled", &v2), &["v1"], &["without", "refused", "last"]), without, "{engine}");
    }
}

/// A migration that writes every row again puts another table in the old one's place.
#[test]
fn a_table_has_its_indexes_after_a_migration() {
    for db in databases() {
        let fx = app(db, V1);
        let v1 = version(&fx, "#[db.unique(.email)] #[db.index(.town)] table people: Table<Int, Person>");
        serve(&fx.tables, ("v1", &v1), &[], &[]).unwrap();
        add(&fx, &v1, 1, "a").unwrap();
        let had = indexes(&fx);
        assert_eq!(had.len(), 2, "{had:?}");
        edit(&fx.defs, "", vec![("Person".into(), "PersonV1".into())]);
        let v2 = version(
            &fx,
            r#"
type Person = { address: Text, town: Text }
fn up(p: PersonV1): Person { Person { address: p.email, town: p.town } }
fn down(p: Person): PersonV1 { PersonV1 { email: p.address, town: p.town } }
#[db.unique(.address)] #[db.index(.town)]
table people: Table<Int, Person> { from PersonV1 up up down down }
fn add(k: Int, email: Text): Unit / {Db} { Table.put(people, k, Person { address: email, town: "Oslo" }) }
"#,
        );
        let made = serve(&fx.tables, ("v2", &v2), &["v1"], &[]).unwrap();
        assert_eq!(made, ["a unique index on `address` is new", "an index on `town` is new"], "{}", fx.engine());
        assert_eq!(add(&fx, &v2, 2, "a"), Err("the table people already has a row with the same `address`".into()));
        // The version before goes on until its server has changed too, and gets the rule of this one.
        assert_eq!(add(&fx, &v1, 2, "a"), Err("the table people already has a row with the same `address`".into()));
        serve(&fx.tables, ("v1", &v1), &[], &["v2"]).unwrap();
        assert_eq!(indexes(&fx), had, "{}", fx.engine());
    }
}

/// It moves no row, so the table keeps its indexes. The way back does, and makes them again.
#[test]
fn a_new_value_sorts_where_its_type_has_it() {
    let src = r#"
type State = Open | Done
type Job = { state: State }
#[db.index(.state)] table jobs: Table<Int, Job>
fn add(k: Int, state: State): Unit / {Db} { Table.put(jobs, k, Job { state }) }
fn all(): Text / {Db} { Json.encode(db.all(db.from(jobs) |> db.orderBy(db.asc(.state))) |> List.map(fn(j) => j.state)) }
"#;
    for db in databases() {
        let fx = app(db, src);
        let engine = fx.engine();
        let all = |fns: &NsMap| words(&call(&fx, fx.tables.clone(), &fns["all"], vec![]).unwrap()).to_string();
        let add = |fns: &NsMap, k, state: &str| call(&fx, fx.tables.clone(), &fns["add"], vec![Value::Int(k), Value::ctor(state, vec![])]).unwrap();
        let made = Ok(vec!["an index on `state` is new".to_string()]);
        let first = ns(&fx.defs);
        assert_eq!(serve(&fx.tables, ("v1", &entries(&first)), &[], &[]), made, "{engine}");
        let had = indexes(&fx);
        add(&first, 1, "Done");
        add(&first, 2, "Open");

        edit(&fx.defs, r#"type State = Open | #[was("Open")] Late | Done"#, vec![]);
        let second = ns(&fx.defs);
        assert_eq!(serve(&fx.tables, ("v2", &entries(&second)), &["v1"], &[]), Ok(vec![]), "{engine}");
        assert_eq!(indexes(&fx), had, "{engine}");
        add(&second, 3, "Late");
        assert_eq!((all(&first).as_str(), all(&second).as_str()), (r#"["Open","Open","Done"]"#, r#"["Open","Late","Done"]"#), "{engine}");
        assert_eq!(serve(&fx.tables, ("v1", &entries(&first)), &[], &["v2"]), made, "{engine}");
        assert_eq!((all(&first).as_str(), indexes(&fx)), (r#"["Open","Open","Done"]"#, had), "{engine}");
    }
}

/// Whoever is first has it, however many ask at once.
#[test]
fn a_unique_field_is_given_once() {
    let src = format!(
        "{PEOPLE}\nfn join(k: Int): Text / {{Db}} {{ tried(fn() => put(k, person(\"ada\", k))) }}\nfn seen(k: Int): Text / {{Db}} {{ tried(fn() => !db.exists(db.from(people) |> db.where(db.eq(.email, email(\"bob@x.org\")))) && put(k, person(\"bob\", k))) }}"
    );
    for db in databases() {
        let fx = app(db, &src);
        let ns = ns(&fx.defs);
        for (f, first, no) in [("join", 1, "unique people: email"), ("seen", 21, "false")] {
            let got = at_once(12, |i| call(&fx, fx.tables.clone(), &ns[f], vec![Value::Int(first + i as i64)]).unwrap_or_else(|e| panic!("{}", e.message())));
            let mut got: Vec<_> = got.iter().map(|v| v.as_str().unwrap().to_string()).collect();
            got.sort();
            let mut want = vec![no.to_string(); 11];
            want.push("true".into());
            want.sort();
            assert_eq!(got, want, "{}", fx.engine());
        }
    }
}

const FOUND: &str = r#"
use std.{Date, Dec}
type Home = { city: Text, door: Option<Int> }
type Person = { email: Text, nick: Option<Text>, home: Home, paid: Dec, since: Date }
#[db.unique(.email)]
#[db.index(.nick)]
#[db.index(.home.city) |> db.then(.home.door)]
#[db.index(.paid)]
#[db.index(.since)]
table people: Table<Int, Person>
fn put(): Unit / {Db} { Table.put(people, 1, Person { email: "a", nick: None, home: Home { city: "Oslo", door: None }, paid: Dec.fromInt(1), since: Date.fromDays(1) }) }
"#;

/// An index serves a query only if it is on what the query's SQL says, to the letter. This is how
/// each database would run some, once it would rather not read a whole table as small as this one.
#[test]
fn queries_go_through_the_indexes() {
    let queries = [
        ("email_unique", r#"db.where(db.eq(.email, "a"))"#),
        ("email_unique", r#"db.where(db.isIn(.email, ["a", "b"]))"#),
        ("email_unique", r#"db.where(db.startsWith(.email, "a"))"#),
        ("nick_index", r#"db.whereSome(.nick, Some(Some("a")))"#),
        ("nick_index", "db.where(db.eq(.nick, None)) |> db.orderBy(db.asc(.nick))"),
        ("nick_index", "db.orderBy(db.asc(.nick)) |> db.limit(3)"),
        ("home_city_home_door_index", r#"db.where(db.eq(.home.city, "Oslo"))"#),
        ("home_city_home_door_index", r#"db.where(db.isIn(.home.city, ["Oslo", "Bergen"]))"#),
        ("home_city_home_door_index", r#"db.where(db.startsWith(.home.city, "Os")) |> db.orderBy(db.asc(.home.city)) |> db.orderBy(db.asc(.home.door))"#),
        ("home_city_home_door_index", r#"db.where(db.eq(.home.city, "Oslo")) |> db.orderBy(db.asc(.home.door))"#),
        ("home_city_home_door_index", r#"db.where(db.eq(.home.city, "Oslo")) |> db.where(db.gt(.home.door, Some(3)))"#),
        ("paid_index", "db.where(db.eq(.paid, Dec.of(350, 2)))"),
        ("paid_index", "db.where(db.gt(.paid, Dec.of(350, 2))) |> db.orderBy(db.asc(.paid))"),
        ("since_index", "db.where(db.ge(.since, Date.fromDays(1))) |> db.where(db.lt(.since, Date.fromDays(8))) |> db.orderBy(db.asc(.since))"),
    ];
    let plans: Vec<String> = queries.iter().map(|(_, q)| format!("db.plan(db.from(people) |> {q})")).collect();
    let src = format!("{FOUND}fn plans(): List<Json> {{ [{}] }}\n", plans.join(", "));
    // The next page of a list that is in order of one of them.
    let next = |by: &'static str, desc: bool, at: &str| {
        let after = json!({ "values": [at], "key": 1 });
        (by, json!({ "order": [{ "path": [by.trim_end_matches("_index")], "desc": desc }], "after": after, "limit": 3 }))
    };
    let pages = [next("since_index", false, "2026-11-30"), next("paid_index", false, "3.50"), next("paid_index", true, "3.50")];
    for db in databases() {
        let fx = app(db, &src);
        let ns = ns(&fx.defs);
        let run = |f: &str| call(&fx, fx.tables.clone(), &ns[f], vec![]).unwrap_or_else(|e| panic!("{}", e.message()));
        run("put");
        let def = fx.defs.get(&ns["people"]).unwrap();
        let Def::Table(table) = &*def else { panic!("people is a table") };
        let types = TypeEnv::new(fx.defs.clone());
        types.load(&table.row).unwrap();
        let layout = layout_of(&types, &table.key, &table.row).unwrap();
        let mut conn = fx.peek();
        let postgres = fx.engine() == "postgres";
        if postgres {
            conn.inspect("SET enable_bitmapscan = off").unwrap();
        }
        let plans = run("plans");
        let plans = plans.as_list().unwrap().iter().map(|p| if let Value::Json(j) = p { (**j).clone() } else { panic!("{p:?}") });
        for (by, plan) in queries.iter().map(|(by, _)| *by).zip(plans).chain(pages.clone()) {
            let query = plan::check(&plan, &*fx.defs, table).unwrap_or_else(|e| panic!("{plan}: {}", e.message()));
            let read = select(&layout, "people", layout.names(), &query, false).unwrap_or_else(|e| panic!("{}", e.message()));
            let ordered = query.order.len() > 1; // The key is always the last.
            let how = if postgres {
                conn.inspect(&format!("SET enable_sort = {}", if ordered { "off" } else { "on" })).unwrap();
                pg_plan(&mut conn, &read)
            } else {
                sqlite_plan(&mut conn, &read)
            };
            let what = format!("{}: {plan}\n{how}", fx.engine());
            assert!(how.contains(&format!("people_{by}_")), "{what}");
            // It starts where the rows are, but for all of them.
            let starts = how.contains(if postgres { "Index Cond:" } else { "SEARCH people" });
            assert_eq!(starts, !matches!(query.cond, plan::Cond::All), "{what}");
            // If an order was asked for, the index has them in that order.
            let sorts = how.lines().any(|l| l.trim_start_matches([' ', '-', '>']) == "Sort" || l == "USE TEMP B-TREE FOR ORDER BY");
            assert!(!(ordered && sorts), "{what}");
        }
    }
}

fn sqlite_plan(db: &mut Box<dyn shadow_db::SqlDriver>, s: &shadow_db::driver::Stmt) -> String {
    let (text, params) = shadow_db::sql::render(&shadow_db_sqlite::DIALECT, s).remove(0);
    let said = |v: &SqlValue| match v {
        SqlValue::Int(n) => n.to_string(),
        SqlValue::Text(t) => format!("'{t}'"),
        other => panic!("{other:?}"),
    };
    let sql = params.iter().fold(text, |sql, p| sql.replacen('?', &said(p), 1));
    let steps = rows(db, &format!("EXPLAIN QUERY PLAN {sql}"));
    steps.iter().map(|r| if let Some(SqlValue::Text(t)) = r.last() { t.as_str() } else { panic!("{r:?}") }).collect::<Vec<_>>().join("\n")
}
