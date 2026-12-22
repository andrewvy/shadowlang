//! Which changes a rule for an environment has approved, and why.

use crate::live::Live;
use serde_json::json;
use shadow_deploy::env::{NextView, PromoteOptions, approval_needed_for};
use shadow_deploy::records::EnvConfig;
use shadow_deploy::review::format_evidence;
use shadow_deploy::trust::{EnvRule, Trust, TrustPolicy};

fn widening(writes: &[&str]) -> EnvRule {
    EnvRule { approve: "widening".into(), writes: writes.iter().map(|t| t.to_string()).collect(), ..EnvRule::default() }
}

/// Why this rule would have a promotion of `main` approved. Empty: it would not.
async fn reasons(live: &mut Live, rule: &EnvRule) -> Vec<String> {
    let trust = Trust {
        root: String::new(),
        head: String::new(),
        seq: 0,
        dev: true,
        policy: TrustPolicy::default(),
        keys: Default::default(),
        revoked: Default::default(),
        envs: Default::default(),
        branches: Default::default(),
        hub_key: None,
        log: vec![],
    };
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let (_, entries, cur, _) = live.envs.evaluate("live", &ns, &PromoteOptions::default()).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    let config: EnvConfig = cur.config.clone();
    let history: Vec<String> = cur.history.iter().chain(&cur.ns).cloned().collect();
    let next = NextView { ns: Some(&ns), entries: &entries, config: &config, history: &history };
    let need = approval_needed_for(&mut live.envs.cb, &trust, rule, &cur, &next).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    assert_eq!(need.needed, !need.reasons.is_empty());
    need.reasons
}

const APP: &str = r#"
type Member = { name: Text, email: Text @Personal }
type Payment = { member: Text, cents: Int }
table members: Table<Text, Member>
table payments: Table<Text, Payment>
origin mail = "https://mail.example"

fn charge(member: Text, cents: Int): Unit / {Db<payments>} { Table.put(payments, member, Payment { member: member, cents: cents }) }
fn owed(member: Text): Int / {Db<payments>} { match Table.get(payments, member) { Some(p) => p.cents, None => 0 } }

fn pay(req: Request): Text / {Db<payments>} { charge("a", 5); "paid" }
fn total(req: Request): Text / {Db<payments>} { "owed: ${owed("a")}" }
fn join(req: Request): Text / {Db<members>, Net<mail>} {
  match Table.get(members, "a") { Some(m) => m.name, None => "nobody" }
}
"#;

const ROUTES: &[(&str, &str)] = &[("POST /pay", "pay"), ("GET /total", "total"), ("POST /join", "join")];

#[tokio::test]
async fn a_route_that_writes_or_sends_more_widens() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    assert_eq!(reasons(&mut live, &widening(&[])).await[0], "first promotion");
    live.promote().await;

    // Other code that does the same, and a table that is read now, ask for nothing.
    live.edit(r#"fn total(req: Request): Text / {Db<payments>} { "you owe ${owed("a")} of ${Table.count(payments)}" }"#).await;
    assert_eq!(reasons(&mut live, &widening(&[])).await, Vec::<String>::new());
    assert_eq!(reasons(&mut live, &EnvRule::default()).await, ["live approves every change to what it serves"]);

    // The effects of these two stay as they are.
    live.edit(
        r#"
fn total(req: Request): Text / {Db<payments>} { Table.delete(payments, "a"); "none" }
fn join(req: Request): Text / {Db<members>, Net<mail>} {
  match Table.get(members, "a") {
    Some(m) => { let _ = Http.send(mail, Request.new("POST", "/", m.email)); Table.delete(members, "a"); m.name },
    None => "nobody"
  }
}"#,
    )
    .await;
    let news = ["now writes members: POST /join", "now writes payments: GET /total", "now sends Member.email (personal) to https://mail.example: POST /join"];
    assert_eq!(reasons(&mut live, &widening(&[])).await, news);
    // A rule that asks for every change says the same.
    assert_eq!(reasons(&mut live, &EnvRule::default()).await, news);
}

#[tokio::test]
async fn a_rule_for_a_table_asks_for_every_change_to_what_writes_it() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    live.promote().await;
    let rule = widening(&["payments"]);

    // What only reads it doesn't matter, and neither does what writes another table.
    live.edit(r#"fn owed(member: Text): Int / {Db<payments>} { Table.count(payments) }"#).await;
    live.edit(r#"fn join(req: Request): Text / {Db<members>, Net<mail>} { Table.put(members, "b", Member { name: "b", email: "b" }); "b" }"#).await;
    assert_eq!(reasons(&mut live, &rule).await, ["now writes members: POST /join"]);
    live.promote().await;

    // The route is as it was: what it calls is not.
    live.edit(r#"fn charge(member: Text, cents: Int): Unit / {Db<payments>} { Table.put(payments, member, Payment { member: member, cents: cents * 100 }) }"#)
        .await;
    assert_eq!(reasons(&mut live, &widening(&["members"])).await, Vec::<String>::new());
    assert_eq!(reasons(&mut live, &rule).await, ["the code that writes payments changes: POST /pay"]);
    live.promote().await;

    // The rule has the name that the table was made with, and says what it is called now. Code
    // that writes any table writes this one too.
    live.rename(&[("payments", "charges")]).await;
    assert_eq!(reasons(&mut live, &rule).await, Vec::<String>::new());
    live.edit(
        r#"
fn wipe(t: Table<Text, Payment>): Unit / {Db} { Table.delete(t, "a") }
fn total(req: Request): Text / {Db} { wipe(charges); "none" }"#,
    )
    .await;
    assert_eq!(
        reasons(&mut live, &rule).await,
        ["effects widen: GET /total +{Db}", "now writes any table: GET /total", "the code that writes charges changes: GET /total"]
    );
    live.promote().await;

    // Code that doesn't write it any more did before, and a migration writes all of its rows.
    live.edit(r#"fn total(req: Request): Text / {Db} { "none" }"#).await;
    assert_eq!(reasons(&mut live, &rule).await, ["the code that writes charges changes: GET /total"]);
    live.edit("type Payment = { member: Text, cents: Int, note: Option<Text> }").await;
    live.edit(
        r#"fn charge(member: Text, cents: Int): Unit / {Db<charges>} { Table.put(charges, member, Payment { member: member, cents: cents, note: None }) }"#,
    )
    .await;
    assert_eq!(reasons(&mut live, &rule).await, ["the code that writes charges changes: POST /pay, GET /total", "the rows of charges change"]);
    live.promote().await;
    let routes = ROUTES[1..].iter().map(|(r, f)| (r.to_string(), f.to_string())).collect();
    live.envs.configure("live", Some(routes), None, None, "agent:a", None).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    assert_eq!(reasons(&mut live, &rule).await, ["the code that writes charges changes: POST /pay"]);
}

const LABELS: &str = r#"
type Member = { name: Text, email: Text @Personal, key: Text @Secret, codes: List<Text @Secret> }
type Unused = { key: Text @Secret }
effect Vault { fn open(name: Text): Text @Secret }
fn token(req: Request): Text @Secret { Option.withDefault(Request.header(req, "authorization"), "") }
fn keyOf(m: Member): Text @Secret { m.key }
fn member(): Member { Member { name: "a", email: "a@b.c", key: "k", codes: [] } }
fn opened(): Text @Secret { handle Vault.open("a") with Vault { open(name) => resume("x") } }
fn me(req: Request): Text { if token(req) == keyOf(member()) { member().name } else { "who?" } }
fn size(req: Request): Int { Text.length(opened()) + List.length(member().codes) }
"#;

/// An app with labels, promoted, then changed like this.
async fn relabelled(changes: &[(&str, &str)]) -> Live {
    let mut live = Live::new(&[("GET /me", "me"), ("GET /size", "size")]).await;
    live.edit(LABELS).await;
    live.promote().await;
    let mut app = LABELS.to_string();
    for (from, to) in changes {
        assert!(app.contains(from), "{from}");
        app = app.replace(from, to);
    }
    live.edit(&app).await;
    live
}

#[tokio::test]
async fn a_label_that_data_loses_is_told_and_asks() {
    let changes = [("codes: List<Text @Secret>", "codes: List<Text>"), ("key: Text @Secret", "key: Text @Personal"), ("email: Text @Personal", "email: Text")];
    let mut live = relabelled(&changes).await;
    let gone = ["Member.codes is no longer secret", "Member.email is no longer personal", "Member.key is no longer secret, only personal"];
    assert_eq!(reasons(&mut live, &widening(&[])).await, gone);
    let e = live.promote().await;
    let text = format_evidence(&e);
    assert!(gone.iter().all(|g| text.lines().any(|l| l.trim() == *g)), "{text}");
    assert_eq!(json!(e.lowered[2]), json!({ "what": "Member.key", "was": "Secret", "now": "Personal" }));
    // What the version before had is not asked about again.
    live.edit(r#"fn me(req: Request): Text { "a" }"#).await;
    assert_eq!(reasons(&mut live, &widening(&[])).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_label_comes_from_an_operation_or_a_signature_too() {
    // `opened` gives back what the operation does, and `keyOf` a field: their labels follow those.
    let mut live =
        relabelled(&[("Text): Text @Secret }", "Text): Text }"), ("Request): Text @Secret", "Request): Text"), ("opened(): Text @Secret", "opened(): Text")])
            .await;
    assert_eq!(reasons(&mut live, &widening(&[])).await, ["Vault.open is no longer secret", "token() is no longer secret"]);
}

#[tokio::test]
async fn a_label_that_moves_into_the_type_of_a_field_is_not_lost() {
    let changes = [
        ("type Member = {", "type Key = { raw: Text @Secret }\ntype Member = {"),
        ("codes: List<Text @Secret>", "codes: List<Key>"),
        ("key: Text @Secret, codes", "key: Key, codes"),
        ("{ m.key }", "{ m.key.raw }"),
        ("key: \"k\"", "key: Key { raw: \"k\" }"),
    ];
    let mut live = relabelled(&changes).await;
    assert_eq!(reasons(&mut live, &widening(&[])).await, Vec::<String>::new());
}
