//! The rules above a table, as the engine and its databases keep them.

use crate::sqlite::{columns, databases, ns, setup_on};
use indexmap::IndexMap;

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
        let refused = fx.tables.prepare(&entries, "v1", &[]).unwrap_err();
        assert!(refused.text.starts_with("the table newer has a rule that this `shadow` doesn't know, `newer`"), "{}", refused.text);
        assert_eq!(columns(&mut fx.peek(), fx.engine(), "plain"), [""; 0], "the version is refused as a whole");
        // Nor is it made for code that no route has.
        assert_eq!(fx.fails(&both), refused.text);
        assert_eq!(columns(&mut fx.peek(), fx.engine(), "newer"), [""; 0]);
    }
}
