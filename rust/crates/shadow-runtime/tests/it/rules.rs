//! The rules above a table when code runs. Tests keep them as a database does.

use crate::regions::{check, check_stops};

/// Rules as a library gives them, on fields and on fields inside records.
const PEOPLE: &str = r#"
type Plan = { rule: Text, paths: List<List<Text>> }
fn rule<k, r>(name: Text, paths: List<List<Text>>): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: name, paths: paths }), tables: [] } }

type Address = { city: Text, code: Option<Int> }
type Person = { name: Text, email: Option<Text>, address: Address, born: Int }
#[
  rule("unique", [["email"]]),
  rule("unique", [["name"], ["address", "city"]]),
  rule("index", [["born"]]),
] table people: Table<Int, Person>
fn person(name: Text, email: Option<Text>, city: Text): Person {
  Person { name: name, email: email, address: Address { city: city, code: None }, born: 1990 }
}
fn ann(): Person { person("Ann", Some("ann@x.example"), "Oslo") }
fn emails(): List<Option<Text>> / {Db} { List.map(Table.rows(people), fn(p: Person) => p.email) }

fn alike(): Unit / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Bob", ann().email, "Rome")) }
fn both(): Unit / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Ann", None, "Oslo")) }
fn oneOfTwo(): Int / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Ann", None, "Rome")); Table.put(people, 3, person("Bob", None, "Oslo")); Table.count(people) }
fn noneIsLikeNoOther(): Int / {Db} { Table.put(people, 1, person("Ann", None, "Oslo")); Table.put(people, 2, person("Bob", None, "Oslo")); Table.count(people) }
fn itself(): List<Option<Text>> / {Db} {
  Table.put(people, 1, ann());
  Table.put(people, 1, Person { born: 1991, ..ann() });
  Table.update(people, 1, fn(p) => p);
  emails()
}
fn freed(): List<Option<Text>> / {Db} {
  Table.put(people, 1, ann());
  Table.put(people, 1, person("Ann", Some("new@x.example"), "Oslo"));
  Table.put(people, 2, person("Bob", ann().email, "Rome"));
  Table.delete(people, 1);
  Table.put(people, 3, person("Ann", Some("new@x.example"), "Oslo"));
  emails()
}
// A row that is there already is not added, whatever else it is like.
fn there(): Bool / {Db} { Table.put(people, 1, ann()); Table.insert(people, 1, ann()) }
fn thereButLikeAnother(): Bool / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Bob", None, "Rome")); Table.insert(people, 2, ann()) }
fn newButLikeAnother(): Bool / {Db} { Table.put(people, 1, ann()); Table.insert(people, 2, ann()) }
fn updated(): Option<Person> / {Db} { Table.put(people, 1, ann()); Table.update(people, 2, fn(was) => Some(ann())) }
fn swapped(): Bool / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Bob", None, "Rome")); Table.swap(people, 2, Some(person("Bob", None, "Rome")), Some(ann())) }
fn notSwapped(): Bool / {Db} { Table.put(people, 1, ann()); Table.swap(people, 2, Some(ann()), Some(ann())) }

// Several writes at once: all or none, each after the one before.
fn atOnce(then: fn() -> Unit / {Db}): Bool / {Db} {
  handle then() with Db(all: List<DbChange> = []) {
    read(t, plan) => resume(Db.read(t, plan)),
    write(changes) => resume(true, List.concat(all, changes)),
    return(_) => Db.write(all),
  }
}
fn noneOfThem(): Result<Bool, Json> / {Db} { Table.put(people, 3, person("Cid", None, "Rome")); Table.attempt(fn() => atOnce(fn() => { Table.delete(people, 3); Table.put(people, 1, ann()); Table.put(people, 2, ann()) })) }
fn noneOfThemThen(): List<Option<Text>> / {Db} { noneOfThem(); emails() }
fn oneAfterTheOther(): Bool / {Db} { Table.put(people, 1, ann()); atOnce(fn() => { Table.delete(people, 1); Table.put(people, 2, ann()) }) }
"#;

#[test]
fn no_two_rows_are_alike_in_a_unique_field() {
    check(
        PEOPLE,
        &[
            ("oneOfTwo", "3"),
            ("noneIsLikeNoOther", "2"),
            ("itself", r#"[Some("ann@x.example")]"#),
            ("freed", r#"[Some("ann@x.example"), Some("new@x.example")]"#),
            ("there", "false"),
            ("thereButLikeAnother", "false"),
            ("notSwapped", "false"),
            ("noneOfThem", r#"Err(Json({"rule":"unique","table":"people","fields":["email"]}))"#),
            ("noneOfThemThen", "[None]"),
            ("oneAfterTheOther", "true"),
        ],
    );
    let email = "the table people already has a row with the same `email`";
    check_stops(
        PEOPLE,
        &[
            ("alike", email),
            ("both", "the table people already has a row with the same `name` and `address.city`"),
            ("newButLikeAnother", email),
            ("updated", email),
            ("swapped", email),
        ],
    );
}

#[test]
fn a_rule_that_can_not_be_kept_says_why() {
    let table = |rule: &str| {
        format!(
            r#"
type Address = {{ city: Text }}
type Row = {{ name: Text, file: Bytes, address: Address, tags: List<Text>, scan: Scan, pin: Text @Secret }}
type Scan = {{ page: Bytes }}
fn plan<k, r>(json: Text): TableRule<k, r> {{ TableRule {{ plan: Option.withDefault(Json.parse(json), Json.from(0)), tables: [] }} }}
#[plan("{}")] table rows: Table<Int, Row>
fn use(): Int / {{Db}} {{ Table.count(rows) }}
"#,
            rule.replace('"', "\\\"")
        )
    };
    let nine = format!(r#"{{"rule":"index","paths":[{}]}}"#, [r#"["name"]"#; 9].join(","));
    for (rule, why) in [
        (r#"{"rule":"unique","paths":[["nme"]]}"#, "can't be kept: the table's rows have no field `nme`"),
        (r#"{"rule":"unique","paths":[["address"]]}"#, "can't be kept: `.address` can't be compared: a table keeps its values as JSON"),
        (r#"{"rule":"index","paths":[["$key"]]}"#, "can't be kept: the key is one of its own"),
        (r#"{"rule":"index","paths":["name"]}"#, "can't be kept: a path is a list of field names"),
        (r#"{"rule":"index","paths":[]}"#, "can't be kept: `index` is on 1 to 8 fields, not 0"),
        (&nine, "can't be kept: `index` is on 1 to 8 fields, not 9"),
        (
            r#"{"rule":"unique","paths":[["name"]],"where":[]}"#,
            "this `shadow` doesn't know, `unique` with `where`: it may take a newer `shadow`, or an older version of the library that the rule comes from",
        ),
        (r#"{"rule":"unique","paths":[["name"]],"refused":"it is Tuesday"}"#, "can't be kept: it is Tuesday"),
        (
            r#"{"rule":"unique","paths":[["name"],["pin"]]}"#,
            "can't be kept: `.pin` holds `@Secret` data, and a write that fails would say that another row has the same: put it on a hash of it, in a field of its own",
        ),
    ] {
        check_stops(&table(rule), &[("use", &format!("the table rows has a rule that {why}"))]);
    }
    for rule in [r#"{"rule":"unique","paths":[["address","city"],["name"]],"where":null}"#, r#"{"rule":"index","paths":[["pin"]]}"#] {
        check(&table(rule), &[("use", "0")]);
    }
}

/// What a library has for rules, and tables with some that no version knows.
const SRC: &str = r#"
type Plan = { rule: Text }
fn rule<k, r>(name: Text): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: name }), tables: [] } }
fn endless<k, r>(n: Int): TableRule<k, r> { endless(n + 1) }

table plain: Table<Int, Text>
#[rule("newer")] table newer: Table<Int, Text>
#[TableRule { plan: Json.from([1]), tables: [] }] table odd: Table<Int, Text>
#[endless(0)] table stuck: Table<Int, Text>

fn put<e>(t: Table<Int, Text, {e}>): Int / {e} { Table.put(t, 1, "a"); Table.count(t) }
fn inPlain(): Int / {Db} { put(plain) }
fn inNewer(): Int / {Db} { put(newer) }
fn inOdd(): Int / {Db} { put(odd) }
fn inStuck(): Int / {Db} { put(stuck) }
fn reads(): Int / {Db} { put(plain) + Table.count(newer) }
"#;

#[test]
fn a_table_is_not_used_without_one_of_its_rules() {
    check(SRC, &[("inPlain", "1")]);
    let newer = "the table newer has a rule that this `shadow` doesn't know, `newer`: it may take a newer `shadow`, or an older version of the library that the rule comes from";
    check_stops(
        SRC,
        &[
            ("inNewer", newer),
            ("reads", newer),
            ("inOdd", &newer.replace("newer has", "odd has").replace("`newer`", "[1]")),
            ("inStuck", "the rules of the table stuck could not be worked out: evaluation ran out of fuel: an endless loop, or too much data for one run"),
        ],
    );
}
