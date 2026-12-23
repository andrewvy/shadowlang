//! Before people approve a change, the code that it brings is held against its own text, and the
//! libraries against their releases. Whoever may write to a store can put other code there.

use crate::live::Live;
use crate::requests::{person, root};
use crate::rules::{needed, widening};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::ast::LibDef;
use shadow_core::hash::hash_of;
use shadow_deploy::env::Need;
use shadow_deploy::requests::{self, Opening};
use shadow_deploy::trust::EnvRule;

const APP: &str = r#"
type Item = { name: Text }
table items: Table<Text, Item>
fn seed(_req: Request): Text / {Db<items>} { Table.put(items, "a", Item { name: "a" }); "ok" }
fn wipe(id: Text): Text / {Db<items>} { Table.delete(items, id); id }
fn home(_req: Request): Text { "hi" }
"#;

const ROUTES: &[(&str, &str)] = &[("GET /seed", "seed"), ("GET /", "home")];

fn always() -> EnvRule {
    EnvRule::default()
}

/// What is said of each part that can't be confirmed, and why it is asked about.
fn said(n: &Need) -> (Vec<&str>, Vec<&str>) {
    (n.unconfirmed.iter().map(|x| x.why.as_str()).collect(), n.reasons.iter().map(String::as_str).collect())
}

/// Point `main` at these names, as an edit would not.
async fn point(live: &mut Live, names: &NsMap) {
    let cb = &mut live.envs.cb;
    let ns = cb.put_ns(names);
    cb.flush().await.unwrap();
    let (ptr, etag) = cb.get_branch("main").await.unwrap().unwrap();
    let to = json!({ "v": 1, "ns": ns, "head": ptr.head, "seq": ptr.seq + 1 }).to_string();
    cb.store.put_if_match("refs/ns/main", &to, Some(&etag)).await.unwrap();
}

async fn names(live: &mut Live, branch: &str) -> NsMap {
    let ns = live.envs.cb.ns_hash_of(branch).await.unwrap();
    let ns = live.envs.cb.get_ns(&ns).await.unwrap();
    live.envs.cb.load_ns(&ns).await.unwrap();
    ns
}

/// These functions as they are, but saying that they perform nothing: what each was, and what it
/// is now. Each uses the ones before it.
fn quiet(cb: &mut Codebase, names: &NsMap, functions: &[&str]) -> Vec<(String, String)> {
    let mut moved: Vec<(String, String)> = vec![];
    for f in functions {
        let mut def = serde_json::to_value(&*cb.def(&names[*f])).unwrap();
        def["sig"]["eff"] = json!([]);
        let to = cb.put_built(serde_json::from_str(&replaced(&def.to_string(), &moved)).unwrap());
        moved.push((names[*f].clone(), to));
    }
    moved
}

fn replaced(text: &str, moved: &[(String, String)]) -> String {
    moved.iter().fold(text.to_string(), |text, (from, to)| text.replace(from, to))
}

#[tokio::test]
async fn code_that_says_less_than_it_does_needs_an_approval() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    live.promote().await;
    live.edit("fn home(_req: Request): Text / {Db<items>} { wipe(\"a\") }").await;
    let honest = names(&mut live, "main").await;
    let n = needed(&mut live, &widening(&[])).await;
    assert_eq!(said(&n), (vec![], vec!["effects widen: GET / +{Db<items>}", "now writes items: GET /"]));

    // The same code, saying nothing of the table.
    let mut quieter = honest.clone();
    let moved = quiet(&mut live.envs.cb, &honest, &["wipe", "home"]);
    quieter.extend([("wipe".to_string(), moved[0].1.clone()), ("home".to_string(), moved[1].1.clone())]);
    point(&mut live, &quieter).await;
    let wipe = "`wipe` does not check: ";
    for rule in [widening(&[]), always()] {
        let n = needed(&mut live, &rule).await;
        let (why, reasons) = said(&n);
        assert!(why.len() == 1 && why[0].starts_with(wipe) && why[0].contains("Db<items>"), "{why:?}");
        assert_eq!(reasons, ["code that may not do what it says: wipe"]);
    }

    // What runs already is not asked about again, and what an edit saves has nothing wrong.
    live.promote().await;
    live.edit("fn home(_req: Request): Text { Text.upper(wipe(\"a\")) }").await;
    assert_eq!(said(&needed(&mut live, &widening(&[])).await), (vec![], vec![]));
    point(&mut live, &honest).await;
    let n = needed(&mut live, &widening(&[])).await;
    assert_eq!(said(&n), (vec![], vec!["effects widen: GET / +{Db<items>}", "now writes items: GET /"]));
}

/// Code that was left on an older version of what it uses, was renamed since, or is only run by a
/// job is what an edit saved.
#[tokio::test]
async fn code_that_edits_saved_is_confirmed() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    live.edit(
        "trait Says<a> { fn says(x: a): Text }
type Dog = { name: Text }
opaque type Id = { raw: Text } for id
fn id(raw: Text): Id { Id { raw: raw } }
fn even(n: Int): Bool { if n == 0 { true } else { odd(n - 1) } }
fn odd(n: Int): Bool { if n == 0 { false } else { even(n - 1) } }
fn half(n: Int): Int { n / 2 }
fn quarter(n: Int): Int { half(half(n)) }
fn later(id: Text): Unit / {Db<items>} { let _ = wipe(id); () }
fn home(_req: Request): Text / {Db<items>, Jobs} {
  let _ = id(\"a\");
  Jobs.enqueue(later, \"a\");
  if even(quarter(9)) { \"even\" } else { Dog { name: \"rex\" }.name }
}",
    )
    .await;
    let left = live.edit("fn half(n: Int, up: Bool): Int { if up { (n + 1) / 2 } else { n / 2 } }").await;
    assert_eq!(left, ["quarter"]);
    live.edit("impl Says<Dog> { fn says(d: Dog): Text { d.name } }").await;
    live.rename(&[("wipe", "items.wipe"), ("Item", "Thing")]).await;
    let n = needed(&mut live, &always()).await;
    let effects = "effects widen: GET /seed +{Db<items>}; GET / +{Db<items>, Jobs}";
    assert_eq!(said(&n), (vec![], vec!["first promotion", "new routes: GET /seed, GET /", effects]));
}

/// A pin says what a library is. Nothing here verifies releases, so none of it is confirmed.
#[tokio::test]
async fn a_library_that_nobody_verified_needs_an_approval() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    let mut names = names(&mut live, "main").await;
    let home = names["home"].clone();
    let pin: LibDef = serde_json::from_value(json!({
        "name": "acme/text", "version": "1.0.0", "release": home, "exports": { "shout": home },
        "allow": [], "publisher": "ed25519:x", "human": false,
    }))
    .unwrap();
    let pin = live.envs.cb.put_lib(pin);
    names.extend([("text.shout".to_string(), home), ("text".to_string(), pin)]);
    point(&mut live, &names).await;
    let n = needed(&mut live, &always()).await;
    let (why, reasons) = said(&n);
    assert_eq!(why, ["the library `text` may not be acme/text 1.0.0: nothing here can verify its release"]);
    assert!(reasons.contains(&"code that may not do what it says: text"), "{reasons:?}");
}

#[tokio::test]
async fn a_merge_request_says_which_of_its_code_is_not_confirmed() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    let cb = &mut live.envs.cb;
    cb.fork("main", "next").await.unwrap();
    let source = "fn wipe(id: Text): Text / {Db<items>} { Table.delete(items, id); \"gone\" }\nfn home(_req: Request): Text / {Db<items>} { wipe(\"a\") }";
    let edit = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "Say hi".into(), ..Default::default() };
    cb.edit("next", &edit).await.unwrap();
    let opening = Opening { source: "next".into(), target: "main".into(), title: "Say hi".into(), description: String::new() };
    let r = requests::open(cb, &opening, "agent:a", None).await.unwrap();
    let trust = root(&[&person("human:ada", 1)], shadow_deploy::default_branch_rules());
    let v = requests::view(cb, Some(&trust), r.n).await.unwrap();
    assert!(v.unconfirmed.is_empty() && !requests::review_text(&v).contains("CONFIRMED"), "{:?}", v.unconfirmed);

    // The same change, with functions that say nothing of the table.
    let next = names(&mut live, "next").await;
    let cb = &mut live.envs.cb;
    let moved = quiet(cb, &next, &["wipe", "home"]);
    cb.flush().await.unwrap();
    let was = &r.revisions[0].heads[0];
    let change = cb.store.get(&format!("patches/{was}")).await.unwrap().unwrap().body;
    let change: Value = serde_json::from_str(&replaced(&change, &moved)).unwrap();
    let id = hash_of(&change);
    cb.store.put_if_absent(&format!("patches/{id}"), &change.to_string()).await.unwrap();
    let request = cb.store.get("requests/1").await.unwrap().unwrap();
    cb.store.put_if_match("requests/1", &request.body.replace(was.as_str(), &id), Some(&request.etag)).await.unwrap();

    let v = requests::view(cb, Some(&trust), r.n).await.unwrap();
    assert!(v.names.iter().any(|n| n.name == "home") && v.names.iter().all(|n| n.effects_added.is_empty()));
    let [x] = v.unconfirmed.as_slice() else { panic!("{:?}", v.unconfirmed) };
    assert!(x.name == "wipe" && x.why.starts_with("`wipe` does not check: "), "{x:?}");
    let screen = requests::review_text(&v);
    let (top, _) = screen.split_once("\nChanges\n").expect(&screen);
    assert!(top.contains("NOT CONFIRMED: these may do something else than this review says\n  ! `wipe` does not check: "), "{screen}");
    // An outline says it too. Its parts, which come later and one by one, don't look at all of the
    // code again.
    let (v, _) = requests::outline(cb, Some(&trust), r.n, None, 0).await.unwrap();
    assert_eq!(v.unconfirmed.len(), 1);
    let (v, _) = requests::compared(cb, Some(&trust), r.n, None).await.unwrap();
    assert!(v.approval.is_some() && v.unconfirmed.is_empty());
    // Where nobody has to approve it, nobody waits for this either.
    assert!(requests::view(cb, None, r.n).await.unwrap().unconfirmed.is_empty());
}
