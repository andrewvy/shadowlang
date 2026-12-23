//! The rules above a table when code runs. Tests keep them as a database does.

use crate::regions::{check, check_stops};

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
