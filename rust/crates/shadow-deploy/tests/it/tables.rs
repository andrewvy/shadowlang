//! What a promotion says of the tables of a version.

use crate::live::Live;

#[tokio::test]
async fn a_version_with_a_rule_that_can_not_be_kept_is_not_promoted() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(
        r#"
type Plan = { rule: Text }
fn rule<k, r>(name: Text): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: name }), tables: [] } }
table notes: Table<Int, Text>
table others: Table<Int, Text>
fn home(req: Request): Text / {Db<notes>} { "${Table.count(notes)}" }
"#,
    )
    .await;
    live.promote().await;

    // A table that no route uses is none of the promotion's business.
    live.edit("#[rule(\"newer\")] table others: Table<Int, Text>").await;
    assert_eq!(live.blocked("live").await, [""; 0]);
    live.edit("#[rule(\"newer\")] table notes: Table<Int, Text>").await;
    let unknown = "the table notes has a rule that this `shadow` doesn't know, `newer`: it may take a newer `shadow`, or an older version of the library that the rule comes from";
    assert_eq!(live.blocked("live").await, [unknown]);
    live.edit("#[rule(\"newer\"), ?second] table notes: Table<Int, Text>").await;
    assert_eq!(live.blocked("live").await, ["the rules of the table notes could not be worked out: reached hole ?second"]);
}
