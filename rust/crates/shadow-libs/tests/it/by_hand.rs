//! A library's code has to be what its own text gives. Each release here was changed in the
//! store after it was saved, as no edit would.

use super::manage::{MAIL, add, edit, fresh, id_of, name, ns, point_at, publish, publisher, registry};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::ast::Def;
use shadow_libs::{add_library, fetch_release, verify_pins, wrong_pins};

/// Put a value at each of these places (JSON pointers) in the definition of `name`.
async fn change(cb: &mut Codebase, name: &str, changes: &[(&str, Value)]) {
    let mut names = ns(cb).await;
    let mut def = serde_json::to_value(&*cb.def(&names[name])).unwrap();
    for (at, to) in changes {
        *def.pointer_mut(at).unwrap_or_else(|| panic!("{name} has no {at}")) = to.clone();
    }
    let def: Def = serde_json::from_value(def).unwrap();
    names.insert(name.into(), cb.put_built(def));
    point_at(cb, names).await;
}

/// Publish what is on the branch, and say why it was refused.
async fn refused(cb: &mut Codebase) -> String {
    let (id, says) = id_of(publish(cb, &registry(), &publisher("agent:acme").await, "acme/x", "1.0.0").await);
    assert_eq!(id, "S0903", "{says}");
    says
}

#[tokio::test]
async fn a_librarys_code_is_what_its_text_gives() {
    let text = json!({ "t": "Text" });
    let quiet = json!([{ "n": "f", "t": { "t": "fn", "params": [], "ret": { "t": "Unit" }, "eff": [] } }]);
    for (source, changes) in [
        // The signature says that it takes something else than its body does.
        ("pub fn f(x: Int): Int { x }", vec![("/sig/params/0", text.clone())]),
        ("pub fn f(x: Int, y: Int): Int { x }", vec![("/sig/params", json!([{ "t": "Int" }]))]),
        ("pub fn f(g: fn() -> Unit / {Log}): fn() -> Unit { fn() => () }", vec![("/body/params", quiet), ("/body/body", json!({ "k": "local", "i": 0 }))]),
        // A type that no code can write.
        ("pub fn f(x: Int): Int { x }", vec![("/sig/ret", json!({ "t": "var", "id": 7 }))]),
        ("pub type f = { x: Int }", vec![("/record/0/1", json!({ "t": "var", "id": 7 }))]),
        // A name that reads as more than a name.
        ("pub fn f(x: Int): Int { x }", vec![("/body/params/0/n", json!("x: Int, y")), ("/body/body", json!({ "k": "lit", "v": 7 }))]),
    ] {
        let mut lib = fresh().await;
        edit(&mut lib, source).await;
        publish(&mut lib, &registry(), &publisher("agent:acme").await, "acme/x", "1.0.0").await.unwrap();
        change(&mut lib, "f", &changes).await;
        let says = refused(&mut lib).await;
        assert!(says.contains("`f` "), "{source}: {says}");
    }
}

/// A release goes by the version it was made with, where a built-in has changed since.
#[tokio::test]
async fn a_release_of_an_earlier_version_installs() {
    let (reg, mut lib) = (registry(), fresh().await);
    let source = "pub fn box(inside: Html<Never>): Html { <div>{Html.map(fn(n: Never) => n, inside)}</div> }";
    let before = EditRequest { source: Some(source.into()), saved_before: true, author: "agent:acme".into(), intent: "box".into(), ..Default::default() };
    lib.edit("main", &before).await.unwrap();
    publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/box", "1.0.0").await.unwrap();

    let mut app = fresh().await;
    add_library(&mut app, add("acme/box", Some(&reg), &[])).await.unwrap();
    edit(&mut app, "fn page(): Html { box.box(<b>hi</b>) }\ntest itIsThere { Html.render(page()) == \"<div><b>hi</b></div>\" }").await;
    assert!(verify_pins(&mut app, "main").await.unwrap().iter().all(|p| p.ok));
}

#[tokio::test]
async fn a_librarys_names_are_its_own_code_or_what_it_pins() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let mut mail = fresh().await;
    edit(&mut mail, MAIL).await;
    publish(&mut mail, &reg, &signer, "acme/mail", "1.0.0").await.unwrap();
    let mut lib = fresh().await;
    add_library(&mut lib, add("acme/mail", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, "pub fn f(x: Int): Int { x }").await;
    publish(&mut lib, &reg, &signer, "acme/x", "1.0.0").await.unwrap();
    let names = ns(&mut lib).await;

    // Something else under the alias of the library that it pins.
    let mut more = names.clone();
    more.insert("mail.Email.peek".into(), names["f"].clone());
    point_at(&mut lib, more).await;
    let says = refused(&mut lib).await;
    assert!(says.contains("`mail.Email.peek` is not what acme/mail exports"), "{says}");

    // A pin that keeps quiet about the types only that library may look inside, or says that it is
    // another library or version than it is.
    for (at, to, why) in [
        ("/sealed", json!({}), "its pin `mail` does not name the opaque types"),
        ("/name", json!("acme/post"), "its pin `mail` says acme/post 1.0.0, but is acme/mail 1.0.0"),
        ("/version", json!("1.2.0"), "its pin `mail` says acme/mail 1.2.0, but is acme/mail 1.0.0"),
    ] {
        point_at(&mut lib, names.clone()).await;
        change(&mut lib, "mail", &[(at, to)]).await;
        let says = refused(&mut lib).await;
        assert!(says.contains(why), "{says}");
    }
}

#[tokio::test]
async fn the_standard_librarys_name_is_the_toolchains() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    for name in ["acme/one", "shadowlang/std"] {
        let mut cb = fresh().await;
        edit(&mut cb, "pub fn one(): Int { 1 }").await;
        publish(&mut cb, &reg, &signer, name, "1.0.0").await.unwrap();
    }
    let (_, std) = reg.release_of("shadowlang/std", None).await.unwrap();
    let mut lib = fresh().await;
    fetch_release(reg.store.clone(), lib.store.as_ref(), &std).await.unwrap();
    add_library(&mut lib, add("acme/one", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, "pub fn two(): Int { one.one() + 1 }").await;
    change(&mut lib, "one", &[("/name", json!("shadowlang/std")), ("/release", json!(std))]).await;
    let (id, says) = id_of(publish(&mut lib, &reg, &signer, "acme/two", "1.0.0").await);
    assert!(id == "S0902" && says.contains("but shadowlang/std belongs to the toolchain"), "{id}: {says}");
}

#[tokio::test]
async fn code_left_on_an_older_version_is_not_published() {
    let mut lib = fresh().await;
    edit(&mut lib, "fn half(n: Int): Int { n / 2 }\npub fn quarter(n: Int): Int { half(half(n)) }").await;
    let r = edit(&mut lib, "fn half(n: Int, up: Bool): Int { if up { (n + 1) / 2 } else { n / 2 } }").await;
    assert_eq!(r.todos.len(), 1);
    let says = refused(&mut lib).await;
    assert!(says.contains("`quarter` still uses #") && says.contains("to fit what it uses now"), "{says}");
    edit(&mut lib, "pub fn quarter(n: Int): Int { half(half(n, false), false) }").await;
    publish(&mut lib, &registry(), &publisher("agent:acme").await, "acme/x", "1.0.0").await.unwrap();
}

/// What a review says of a library is read from its pin, so before anyone approves a new one it is
/// held against the release that its publisher signed.
#[tokio::test]
async fn a_pin_says_what_its_release_says() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let mut mail = fresh().await;
    edit(&mut mail, MAIL).await;
    edit(&mut mail, "pub fn note(t: Text): Unit / {Log} { Log.info(t) }\npub type Sent = { at: Int }\npub table sent: Table<Text, Sent>").await;
    name(&mut mail, "acme/mail").await;
    publish(&mut mail, &reg, &signer, "acme/mail", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    app.check_pins_with(wrong_pins);
    add_library(&mut app, add("acme/mail", Some(&reg), &["Log"])).await.unwrap();
    let names = ns(&mut app).await;
    let was = app.wrong_pins(&[names["mail"].clone()]).await.unwrap();
    assert_eq!(was, [None]);

    let note = json!(names["mail.note"]);
    let mut by_hand = serde_json::to_value(&*app.def(&names["mail"])).unwrap();
    by_hand["human"] = json!(true);
    for (at, to, why) in [
        ("/name", json!("acme/post"), "its release is acme/mail 1.0.0"),
        ("/version", json!("1.2.0"), "its release is acme/mail 1.0.0"),
        ("/publisher", json!("ed25519:someone"), "its release is signed by "),
        ("", by_hand, "its release is signed by "),
        ("/exports/note", json!(names["mail"]), "its release exports other code as `note`"),
        ("/exports", json!({ "note": note, "more": note }), "its release exports no `more`"),
        ("/exports", json!({ "note": note }), "which its release exports"),
        ("/sealed", json!({}), "it does not name the opaque types of its release"),
        ("/tables", json!({}), "it does not name the tables of its release"),
        ("/allow", json!([]), "performs effects the pin does not allow: Log"),
        ("/publisher", json!("toolchain"), "this Shadowlang does not know that release of acme/mail"),
        ("/release", note.clone(), "is not in the store"),
    ] {
        point_at(&mut app, names.clone()).await;
        change(&mut app, "mail", &[(at, to)]).await;
        let pin = ns(&mut app).await["mail"].clone();
        let said = app.wrong_pins(&[pin]).await.unwrap();
        assert!(said[0].as_ref().is_some_and(|s| s.contains(why)), "{at}: {said:?}");
        let pins = verify_pins(&mut app, "main").await.unwrap();
        assert!(!pins[0].ok, "{at}: {pins:?}");
    }
}
