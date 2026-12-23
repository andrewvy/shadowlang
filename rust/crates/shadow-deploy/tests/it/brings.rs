//! What commands say of a version that goes to an environment: the whole text, as people read it.

use crate::live::{Live, shown};
use shadow_deploy::brings;
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::lineage::{Said, Way};
use shadow_deploy::look::Look;
use shadow_deploy::records::{Evidence, Policy};

const SHOP: &str = r#"
type Order = { item: Text, by: Text @Personal }
table orders: Table<Text, Order>
table notes: Table<Text, Text>
origin pay = "https://pay.example.com"
/// How many of something there are.
fn some(n: Int, what: Text): Text { if n == 1 { "1 ${what}" } else { "${n} ${what}s" } }
test some.counts { some(1, "order") == "1 order" && some(2, "order") == "2 orders" }
fn home(req: Request): Text { "Hello" }
fn list(req: Request): Text / {Db} { some(Table.count(orders), "order") }
fn note(req: Request): Text / {Db<notes>} { Table.put(notes, "a", Request.body(req)); "ok" }
fn buy(req: Request): Text / {Db<orders>, Net<pay>} {
  match Http.send(pay, Request.post("/charge") |> Request.withBody(Request.body(req))) {
    Ok(_) => { Table.put(orders, "a", Order { item: "tea", by: "ann" }); "Thanks" },
    Err(_) => "Try again",
  }
}
"#;

async fn shop() -> Live {
    let mut live = Live::new(&[("GET /", "home"), ("GET /orders", "list"), ("POST /notes", "note"), ("POST /orders", "buy")]).await;
    live.edit(SHOP).await;
    live
}

/// The text without the version, whose name comes from every hash in it.
fn of(e: &Evidence, text: &str) -> String {
    text.replace(&Look::default().version(&e.to), "V")
}

/// What `shadow check` says of promoting `main` there.
async fn check(live: &mut Live, env: &str) -> String {
    let e = live.evidence(env).await;
    of(&e, &shown(&e))
}

#[tokio::test]
async fn a_version_says_what_it_does_that_the_one_before_did_not() {
    let mut live = shop().await;
    let first = "✓ V can go to live
  + GET /
  + GET /orders   reads orders
  + POST /notes   writes notes
  + POST /orders  writes orders; uses https://pay.example.com
  + tables notes, orders
  ! a rollback can't undo what it sends to https://pay.example.com
  1 test passes";
    assert_eq!(check(&mut live, "live").await, first);
    live.promote().await;
    assert_eq!(check(&mut live, "live").await, "live is on V already: nothing to promote");

    // What other code does is the same as before, so there is nothing to say of it.
    live.edit("fn list(req: Request): Text / {Db} { \"There are \" ++ some(Table.count(orders), \"order\") }").await;
    assert_eq!(check(&mut live, "live").await, "✓ V can go to live\n  ~ GET /orders runs changed code\n  1 test passes");
    live.edit("fn list(req: Request): Text / {Db<orders>} { some(Table.count(orders), \"order\") }").await;
    assert_eq!(check(&mut live, "live").await, "✓ V can go to live\n  ~ GET /orders  now uses only table orders\n  1 test passes");
    live.promote().await;

    live.edit("fn list(req: Request): Text / {Db} { Table.delete(notes, \"a\"); some(Table.count(orders), \"order\") }").await;
    live.edit("fn buy(req: Request): Text { \"Closed\" }").await;
    let next = "✓ V can go to live
  ~ GET /orders   now writes notes
  ~ POST /orders  no longer uses table orders, https://pay.example.com
  1 test passes";
    assert_eq!(check(&mut live, "live").await, next);
}

#[tokio::test]
async fn what_is_in_the_way_is_said_once_with_what_helps() {
    let mut live = shop().await;
    live.edit("fn some(n: Int, what: Text): Text { if n == 1 { \"one ${what}\" } else { ?many } }").await;
    let news = "  + GET /
  + GET /all      reads orders
  + POST /notes   writes notes
  + POST /orders  writes orders; uses https://pay.example.com
  + tables notes, orders
  ! a rollback can't undo what it sends to https://pay.example.com";
    let hole = "hole ?many is not filled in yet";
    let fails = "  ✗ its test fails\n      some.counts: returned false";
    for (env, policy) in [("strict", Policy::strict()), ("relaxed", Policy::relaxed())] {
        let routes = [("GET /", "home"), ("GET /all", "list"), ("POST /notes", "note"), ("POST /orders", "buy")];
        let routes = routes.iter().map(|(r, f)| (r.to_string(), f.to_string())).collect();
        live.envs.create(env, Some(routes), Some(vec!["Db<notes>".into()]), Some(policy), "agent:a").await.unwrap();
        let grants = "Db,Net<https://pay.example.com>";
        let lacks = format!(
            "  ✗ GET /all needs Db, which {env} does not grant
  ✗ POST /orders needs Db<orders>, Net<https://pay.example.com>, which {env} does not grant
    help: a person can promote it with `--grant '{grants}'`, which grants that with this version"
        );
        let text = match env {
            "strict" => format!("{news}\n\n  ✗ {hole}\n{fails}\n{lacks}"),
            _ => format!("{news}\n  ? {hole}\n{fails}\n\n{lacks}"),
        };
        assert_eq!(check(&mut live, env).await, format!("✗ V can't go to {env} yet\n{text}"));
    }
}

/// Routes that are given to an environment by hand.
#[tokio::test]
async fn a_route_without_its_function_says_which_one_it_could_run() {
    let mut live = shop().await;
    let mut why = async |route: &str, name: &str| {
        let env = format!("{name}s");
        live.create(&env, &[("GET /", "home"), (route, name)]).await;
        let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
        let e = live.envs.evaluate(&env, &ns, &PromoteOptions::default()).await.err().unwrap();
        (e.text.clone(), e.help.iter().map(|h| h.message.clone()).collect::<Vec<_>>())
    };
    let near = "it has `note`: `shadow env set notas --route \"POST /notes=note\"`";
    assert_eq!(why("POST /notes", "nota").await, ("POST /notes of notas runs `nota`, which this version doesn't have".into(), vec![near.into()]));
    let none = "save a `reminder`, or do without: `shadow env set reminders --unroute \"POST /due\"`";
    assert_eq!(why("POST /due", "reminder").await, ("POST /due of reminders runs `reminder`, which this version doesn't have".into(), vec![none.into()]));
}

#[tokio::test]
async fn too_much_is_counted_and_what_matters_stays() {
    let routes: Vec<(String, String)> = (0..20).map(|i| (format!("GET /{i}"), format!("get{i}"))).collect();
    let mut live = Live::new(&routes.iter().map(|(r, f)| (r.as_str(), f.as_str())).collect::<Vec<_>>()).await;
    let does = |i: usize| match i {
        0 | 1 => format!("fn get{i}(req: Request): Text {{ \"{i}\" }}"),
        19 => "fn get19(req: Request): Text / {Db<notes>} { Table.put(notes, \"19\", \"\"); \"\" }".into(),
        _ => format!("fn get{i}(req: Request): Text / {{Db<notes>}} {{ Option.withDefault(Table.get(notes, \"{i}\"), \"\") }}"),
    };
    live.edit(&format!("table notes: Table<Text, Text>\n{}", (0..20).map(does).collect::<Vec<_>>().join("\n"))).await;
    let reads: String = (2..13).map(|i| format!("  + {:<7}  reads notes\n", format!("GET /{i}"))).collect();
    let news = format!("  + GET /0, GET /1\n{reads}  + GET /19  writes notes\n    and 6 more\n  + table notes");
    assert_eq!(check(&mut live, "live").await, format!("✓ V can go to live\n{news}\n  no tests"));

    live.envs.create("small", Some(routes.into_iter().collect()), Some(vec![]), None, "agent:a").await.unwrap();
    let lacks = "  ✗ GET /2, GET /3, GET /4, GET /5, GET /6 and 13 more need Db<notes>, which small does not grant
    help: a person can promote it with `--grant 'Db<notes>'`, which grants that with this version";
    assert_eq!(check(&mut live, "small").await, format!("✗ V can't go to small yet\n{news}\n\n{lacks}"));
}

#[tokio::test]
async fn changes_come_first_and_a_narrow_terminal_gets_whole_words() {
    let mut live = shop().await;
    let e = live.evidence("live").await;
    let change = |title: &str| Said { author: "human:ann".into(), intent: title.into(), time: String::new() };
    let long = "a page to start with, which says how much one can buy here";
    let way: Way = (vec![change("take orders"), change(long)], vec![change("say hello")]);
    let narrow = "✓ V can go to live
  + take orders
  + a page to start with, which says how much one c…
  - say hello

  + GET /
  + GET /orders   reads orders
  + POST /notes   writes notes
  + POST /orders  writes orders; uses
                  https://pay.example.com
  + tables notes, orders
  ! a rollback can't undo what it sends to https://pay.example.com
  1 test passes";
    assert_eq!(of(&e, &brings::checked(&Look { columns: Some(52), ..Look::default() }, &e, Some(&way))), narrow);

    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let p = live.envs.promote("live", &ns, "agent:a", PromoteOptions::default()).await.unwrap();
    // A command that asked for an approval said there what is new.
    let done = format!("✓ live is now V\n  + take orders\n  + {long}\n  - say hello\n  1 test passes");
    assert_eq!(of(&e, &brings::done(&Look::default(), &p, Some(&way), true)), done);
}
