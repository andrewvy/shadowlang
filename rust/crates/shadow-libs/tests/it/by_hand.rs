//! A library's code has to be what its own text gives. Each release here was changed in the
//! store after it was saved, as no edit would.

use super::manage::{MAIL, add, edit, fresh, id_of, ns, point_at, publish, publisher, registry};
use serde_json::{Value, json};
use shadow_codebase::Codebase;
use shadow_core::ast::Def;
use shadow_libs::add_library;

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

    // A pin that keeps quiet about the types only that library may look inside.
    point_at(&mut lib, names).await;
    change(&mut lib, "mail", &[("/sealed", json!({}))]).await;
    let says = refused(&mut lib).await;
    assert!(says.contains("its pin `mail`"), "{says}");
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
