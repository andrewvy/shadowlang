//! Signals are declared with the type of what is sent with them, so whoever sends one and whoever
//! waits for it agree on it.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

const APP: &str = "type Answer = { ok: Bool }
signal shop.answered: Answer
fn shop.order(_id: Text): Bool / {Durable} { match Durable.wait(shop.answered, 1000) { Some(a) => a.ok, None => false } }
fn shop.answer(run: Text, ok: Bool): Bool / {Workflows} { Workflows.signal(run, shop.answered, Answer { ok: ok }) }
fn shop.first(signals: List<Signal<Answer>>): Signal<Answer> { match List.get(signals, 0) { Some(s) => s, None => shop.answered } }
";

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

/// Save `src`: the error of an edit that fails to check, as JSON (message, label, notes, help).
async fn edit(cb: &mut Codebase, src: &str) -> Result<shadow_codebase::EditResult, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map_err(|e| e.to_json().to_string())
}

async fn hash(cb: &mut Codebase, name: &str) -> String {
    let ns = cb.ns_hash_of("main").await.unwrap();
    cb.get_ns(&ns).await.unwrap()[name].clone()
}

async fn view(cb: &mut Codebase, name: &str) -> String {
    let ns = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    cb.view(&ns, name).await.unwrap()
}

#[tokio::test]
async fn a_signal_is_a_value_of_the_type_it_is_declared_with() {
    let mut cb = fresh().await;
    let r = edit(&mut cb, APP).await.unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert_eq!(view(&mut cb, "shop.answered").await, "signal shop.answered: Answer");
    let ns = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    assert_eq!(cb.ls(&ns).await.unwrap().into_iter().find(|l| l.name == "shop.answered").unwrap().sig, "Signal<Answer>");
    // It reads back as it was, with what uses it.
    let printed = [view(&mut cb, "shop.answered").await, view(&mut cb, "shop.order").await, view(&mut cb, "shop.first").await].join("\n\n");
    assert!(edit(&mut cb, &printed).await.unwrap().noop, "{printed}");
    // As text in a list, or as another type, it is not what is waited for.
    for (src, says) in [
        ("fn f(run: Text): Bool / {Workflows} { Workflows.signal(run, shop.answered, true) }", "expected `Answer`, found `Bool`"),
        ("fn f(): Option<Bool> / {Durable} { Durable.wait(shop.answered, 1) }", "expected `Option<Bool>`, found `Option<Answer>`"),
        ("fn f(): Option<Bool> / {Durable} { Durable.wait(\"answered\", 1) }", "found `Text`"),
        ("signal shop.answered: Answer\nfn shop.answered(): Int { 1 }", "shop.answered"),
        ("signal shop.paid", "a signal needs a type"),
        ("signal shop.paid = true", "write the type of what is sent with it: `signal shop.paid: Bool`"),
    ] {
        let e = edit(&mut cb, src).await.err().unwrap_or_else(|| panic!("was accepted: {src}"));
        assert!(e.contains(says), "{src}\nwants {says}\ngot {e}");
    }
}

#[tokio::test]
async fn a_signal_carries_plain_data() {
    let mut cb = fresh().await;
    for (src, holds) in [
        ("signal s: Secret<Text>", "this holds a secret"),
        ("type Login = { key: Option<Secret<Text>> }\nsignal s: Login", "this holds a secret"),
        ("signal s: Html<Int>", "this holds markup"),
        ("signal s: fn(Int) -> Int", "this holds a function"),
        ("signal s: List<Signal<Bool>>", "this holds a value of type `Signal`"),
    ] {
        let e = edit(&mut cb, src).await.err().unwrap_or_else(|| panic!("was accepted: {src}"));
        for says in ["S0406", "a signal's value must be plain data", holds] {
            assert!(e.contains(says), "{src}\nwants {says}\ngot {e}");
        }
    }
    let e = edit(&mut cb, "signal s: List<a>").await.err().unwrap();
    assert!(e.contains("unknown type") && e.contains("`a`"), "{e}");
    edit(&mut cb, "signal s: List<Option<Asset<Image>>>\nsignal t: Unit\nsignal u: Table<Text, Int>").await.unwrap();
}

#[tokio::test]
async fn what_comes_with_a_signal_has_the_labels_of_its_fields() {
    let mut cb = fresh().await;
    let e = edit(&mut cb, "signal joined: Text @Personal").await.err().unwrap();
    for says in ["S0344", "`@Personal` does nothing in a signal's type", "send a record that has a labelled field"] {
        assert!(e.contains(says), "wants {says}\ngot {e}");
    }
    let member = "type Member = { email: Text @Personal, at: Int }\nsignal joined: Member";
    let wait = |then: &str| format!("fn greet(): Unit / {{Durable, Log}} {{ match Durable.wait(joined, 1000) {{ Some(m) => Log.info({then}), None => () }} }}");
    edit(&mut cb, &format!("{member}\n{}", wait("Show.show(m.at)"))).await.unwrap();
    let e = edit(&mut cb, &wait("m.email")).await.err().unwrap();
    assert!(e.contains("S0340") && e.contains("personal data reaches"), "{e}");
}

/// What a type holds is part of a signal, as it is of a table: a change of `Answer` makes it
/// another one, which a run on the old code isn't sent.
#[tokio::test]
async fn a_signal_follows_the_types_it_names() {
    let mut cb = fresh().await;
    edit(&mut cb, APP).await.unwrap();
    let (signal, order) = (hash(&mut cb, "shop.answered").await, hash(&mut cb, "shop.order").await);
    let r = edit(&mut cb, "type Answer = { ok: Bool, why: Text }").await.unwrap();
    assert_eq!(r.todos.len(), 1, "only shop.answer makes one: {:?}", r.todos);
    assert_ne!(hash(&mut cb, "shop.answered").await, signal);
    assert_ne!(hash(&mut cb, "shop.order").await, order);
    assert_eq!(view(&mut cb, "shop.answered").await, "signal shop.answered: Answer");
    // One that uses nothing of the type stays.
    edit(&mut cb, "signal shop.paid: Int").await.unwrap();
    let paid = hash(&mut cb, "shop.paid").await;
    edit(&mut cb, "type Answer = { ok: Bool }").await.unwrap();
    assert_eq!((hash(&mut cb, "shop.paid").await, hash(&mut cb, "shop.answered").await), (paid, signal));

    // A type that comes to hold what can't be sent stops its signals.
    let mut cb = fresh().await;
    edit(&mut cb, APP).await.unwrap();
    let r = edit(&mut cb, "type Answer = { ok: Bool, key: Secret<Text> }").await.unwrap();
    let todos: Vec<&str> = r.todos.iter().filter(|t| t.error.starts_with("a signal's value must be plain data")).map(|t| t.name.as_str()).collect();
    assert_eq!(todos, ["shop.answer", "shop.first", "shop.order"]);
}
