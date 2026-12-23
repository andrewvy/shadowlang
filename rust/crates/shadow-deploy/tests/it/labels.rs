//! Data that loses its label with a version, wherever its rows go on: who reviews it is told, and
//! a rule for widening changes asks.

use crate::live::{Live, shown};
use crate::rules::{reasons, widening};
use shadow_deploy::records::Lowered;

const APP: &str = r#"
type Contact = { email: Text @Personal, phone: Text }
type Member = { name: Text, email: Text @Personal, home: Contact, work: Option<Contact>, more: List<Contact> }
table members: Table<Int, Member>
fn count(req: Request): Int / {Db<members>} { Table.count(members) }
"#;

/// `APP`, promoted.
async fn promoted() -> Live {
    let mut live = Live::new(&[("GET /count", "count")]).await;
    live.edit(APP).await;
    live.promote().await;
    live
}

/// What a promote says of labels: in the evidence, on the page that people read, and as why it asks.
async fn told(live: &mut Live) -> Vec<String> {
    let why = reasons(live, &widening(&[])).await;
    let e = live.evidence("live").await;
    let text = shown(&e);
    let lines: Vec<String> = text.lines().filter_map(|l| Some(l.strip_prefix("  ! ")?.to_string())).filter(|l| l.contains(" is no longer ")).collect();
    let asked: Vec<&String> = why.iter().filter(|r| r.contains(" is no longer ")).collect();
    assert_eq!(asked, lines.iter().collect::<Vec<_>>(), "it asks about what it says");
    assert_eq!(e.lowered.len(), lines.len());
    lines
}

const NOTHING: [&str; 0] = [];

#[tokio::test]
async fn a_field_with_another_name_keeps_its_label_or_it_is_told() {
    let mut live = promoted().await;
    live.edit(r#"type Member = { name: Text, #[was("email")] contact: Text @Personal, home: Contact, work: Option<Contact>, more: List<Contact> }"#).await;
    assert_eq!(told(&mut live).await, NOTHING);
    live.edit(r#"type Member = { name: Text, #[was("email")] contact: Text, home: Contact, work: Option<Contact>, more: List<Contact> }"#).await;
    assert_eq!(told(&mut live).await, ["Member.contact, which was email, is no longer personal"]);
    let e = live.promote().await;
    let lost = Lowered { what: "Member.contact".into(), before: Some("email".into()), was: shadow_core::ast::Label::Personal, now: None };
    assert_eq!(e.lowered, [lost]);

    // Once is enough. And going back, the rows are what they were.
    live.edit("fn count(req: Request): Int / {Db<members>} { Table.count(members) + 0 }").await;
    assert_eq!(told(&mut live).await, NOTHING);
    assert_eq!(live.roll_back().await.lowered, []);
}

#[tokio::test]
async fn a_rollback_to_less_of_a_label_tells_it() {
    let mut live = Live::new(&[("GET /count", "count")]).await;
    live.edit(&APP.replace("email: Text @Personal", "email: Text")).await;
    live.promote().await;
    live.edit(&APP.replace("email: Text @Personal, home", r#"#[was("email")] contact: Text @Personal, home"#)).await;
    assert_eq!(live.promote().await.lowered, []);
    let e = live.roll_back().await;
    let text = shown(&e);
    for l in ["  ! Member.email, which was contact, is no longer personal", "  ! Contact.email is no longer personal"] {
        assert!(text.lines().any(|t| t == l), "{text}");
    }
    assert_eq!(e.lowered.len(), 2);
}

/// A type that is made again under the name of one that was renamed is another type. The rows go on
/// in it as in the old one.
#[tokio::test]
async fn a_type_that_was_made_again_is_the_old_one_to_its_rows() {
    let again = "type Contact = { email: Text, phone: Text }\n";
    for (renames, source, says) in [
        (
            vec![("Member", "Before")],
            "type Member = { name: Text, email: Text, home: Contact, work: Option<Contact>, more: List<Contact> }\ntable members: Table<Int, Member>",
            "Member.email is no longer personal",
        ),
        (
            vec![("Contact", "Before")],
            &format!(
                "{again}type Member = {{ name: Text, email: Text @Personal, home: Contact, work: Option<Contact>, more: List<Contact> }}\ntable members: Table<Int, Member>"
            ),
            "Contact.email is no longer personal",
        ),
    ] {
        let mut live = promoted().await;
        live.rename(&renames).await;
        assert_eq!(told(&mut live).await, NOTHING);
        live.edit(source).await;
        assert_eq!(live.blocked("live").await, NOTHING, "the rows need no migration");
        assert_eq!(told(&mut live).await, [says]);
    }
}

#[tokio::test]
async fn a_type_is_found_wherever_rows_have_it() {
    for (at, value) in [
        ("Option<Contact>", "None"),
        ("List<Contact>", "[]"),
        ("Box<Contact>", "Box { it: Contact { email: \"a@b.c\", phone: \"1\" } }"),
        ("Card", "Paper(Contact { email: \"a@b.c\", phone: \"1\" })"),
    ] {
        let mut live = Live::new(&[("GET /count", "count")]).await;
        let app = |email: &str| {
            format!(
                "type Contact = {{ email: {email}, phone: Text }}\ntype Card = Paper(Contact) | Lost\ntype Box<a> = {{ it: a }}\ntype Member = {{ at: {at} }}\ntable members: Table<Int, Member>
                 fn count(req: Request): Int / {{Db<members>}} {{ Table.insert(members, 1, Member {{ at: {value} }}); Table.count(members) }}"
            )
        };
        live.edit(&app("Text @Personal")).await;
        live.promote().await;
        live.rename(&[("Contact", "Before")]).await;
        live.edit(&app("Text")).await;
        assert_eq!(live.blocked("live").await, NOTHING, "{at}");
        assert_eq!(told(&mut live).await, ["Contact.email is no longer personal"], "{at}");
    }
}

/// What holds a field can have the label, and what is in it.
#[tokio::test]
async fn a_label_counts_for_all_that_is_in_a_field() {
    let mut live = promoted().await;
    // The contact is personal as a whole, and then only its email is.
    let labelled = APP.replace("home: Contact", "home: Contact @Personal");
    live.edit(&labelled).await;
    assert_eq!(live.promote().await.lowered, []);
    live.edit(APP).await;
    assert_eq!(told(&mut live).await, ["Member.home is no longer personal"], "the phone number was personal");
    live.edit(&APP.replace("phone: Text", "phone: Text @Personal")).await;
    assert_eq!(told(&mut live).await, NOTHING, "all that is in it says so by itself");
    // And the other way round: the label goes from the field to all that holds it.
    live.promote().await;
    live.rename(&[("Contact", "Before")]).await;
    let whole = APP.replace("email: Text @Personal, phone", "email: Text, phone").replace(": Contact,", ": Contact @Personal,");
    live.edit(&whole.replace("Option<Contact>", "Option<Contact> @Personal").replace("List<Contact>", "List<Contact> @Personal")).await;
    assert_eq!(told(&mut live).await, NOTHING);
}

/// A database keeps what a version has no room for, and gives it to one that has it again.
#[tokio::test]
async fn a_field_that_comes_back_is_compared_with_what_it_was() {
    let without =
        "type Contact = { email: Text @Personal, phone: Text }\ntype Member = { name: Text }\ntable members: Table<Int, Member> { from Before up up down down }
         fn up(b: Before): Member { Member { name: b.name } }
         fn down(m: Member): Before { Before { name: m.name, email: None } }";
    let with = |email: &str| format!("type Member = {{ name: Text, email: {email} }}\ntable members: Table<Int, Member>");
    let start = async |email: &str| {
        let mut live = Live::new(&[("GET /count", "count")]).await;
        live.edit(&format!("{}\nfn count(req: Request): Int / {{Db<members>}} {{ Table.count(members) }}", with(email))).await;
        live.promote().await;
        live
    };
    let mut live = start("Option<Text> @Personal").await;
    live.rename(&[("Member", "Before")]).await;
    live.edit(without).await;
    assert_eq!(live.promote().await.lowered, []);
    live.edit(&with("Option<Text> @Personal")).await;
    assert_eq!(told(&mut live).await, NOTHING);
    live.edit(&with("Option<Text>")).await;
    assert_eq!(told(&mut live).await, ["Member.email is no longer personal"]);

    // The same after a rollback from the version that had it.
    let mut live = Live::new(&[("GET /count", "count")]).await;
    live.edit("type Member = { name: Text }\ntable members: Table<Int, Member>\nfn count(req: Request): Int / {Db<members>} { Table.count(members) }").await;
    live.promote().await;
    live.edit(&with("Option<Text> @Personal")).await;
    live.promote().await;
    live.roll_back().await;
    live.edit(&with("Option<Text>")).await;
    assert_eq!(told(&mut live).await, ["Member.email is no longer personal"]);
}

#[tokio::test]
async fn a_table_that_comes_back_is_compared_with_what_it_was() {
    let mut live = promoted().await;
    live.edit("fn count(req: Request): Int { 0 }").await;
    assert_eq!(live.promote().await.lowered, []);
    live.edit(&APP.replace("name: Text, email: Text @Personal", "name: Text, email: Text")).await;
    assert_eq!(told(&mut live).await, ["Member.email is no longer personal"]);
}

/// What a migration gives is code, which the checker has looked at.
#[tokio::test]
async fn a_migration_that_somebody_wrote_loses_nothing() {
    let mut live = promoted().await;
    live.rename(&[("Member", "Before")]).await;
    live.edit(
        r#"type Member = { called: Text, reached: Bool }
fn up(b: Before): Member { Member { called: b.name, reached: false } }
fn down(m: Member): Before { Before { name: m.called, email: "", home: Contact { email: "", phone: "" }, work: None, more: [] } }
table members: Table<Int, Member> { from Before up up down down }"#,
    )
    .await;
    assert_eq!(live.blocked("live").await, NOTHING);
    assert_eq!(told(&mut live).await, NOTHING);
}
