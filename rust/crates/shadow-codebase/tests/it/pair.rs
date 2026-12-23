//! `Pair` is a type of the language and of std at once: `Task.both` gives one, and it has one hash,
//! whoever declares it. Before 1.0 the language called its own `Both`. Code that was saved then
//! goes on, and what it gives is a `Pair`.

use shadow_codebase::fix::FixOptions;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::hash::current_version;
use shadow_lang::core::pairs;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

async fn codebase(store: &Arc<MemoryStore>) -> Codebase {
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    cb
}

async fn edit(cb: &mut Codebase, source: &str) -> Result<bool, String> {
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|r| r.noop).map_err(|e| e.text.to_string())
}

async fn main(cb: &mut Codebase) -> NsMap {
    let h = cb.ns_hash_of("main").await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

/// The hash of `Pair` in the version that is written.
fn pair() -> &'static str {
    pairs().find(|(h, _)| h.starts_with(&format!("{}_", current_version()))).unwrap().0
}

const BOTH: &str = r#"fn both(): Pair<Int, Text> {
  Task.both(fn() => 1, fn() => "a")
}"#;

#[tokio::test]
async fn task_both_gives_a_pair() {
    let mut cb = codebase(&Arc::new(MemoryStore::new())).await;
    let more = r#"
fn second(p: Pair<Int, Text>): Text { p.second }
fn text(): Text { second(both()) }
fn firsts(): List<Int> { List.map([both(), Pair { first: 2, second: "b" }], fn(p) => p.first) }
fn json(): Text { Json.encode(Task.both(fn() => 1, fn() => "a")) }
test same { both() == Pair { first: 1, second: "a" } }
"#;
    assert_eq!(edit(&mut cb, &format!("{BOTH}{more}")).await, Ok(false));
    let ns = main(&mut cb).await;
    assert_eq!(cb.view(&ns, "both").await.unwrap(), BOTH);
    for name in ["both", "second", "firsts", "json", "same"] {
        let shown = cb.view(&ns, name).await.unwrap();
        assert_eq!(edit(&mut cb, &shown).await, Ok(true), "{shown}");
    }
}

/// Every codebase knows the type, so the first one to need it in a store has to put it there.
#[tokio::test]
async fn code_that_needs_a_pair_brings_its_type_along() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = codebase(&store).await;
    let key = format!("defs/{}", pair());
    assert_eq!(edit(&mut cb, "fn one(): Int { 1 }").await, Ok(false));
    assert!(store.get(&key).await.unwrap().is_none(), "nothing needs it yet");
    assert_eq!(edit(&mut cb, BOTH).await, Ok(false));
    assert!(store.get(&key).await.unwrap().is_some());

    let ns = main(&mut cb).await;
    let entry = [ns["both"].clone()];
    assert!(cb.reached(entry.iter()).await.unwrap().contains(pair()));
    assert!(cb.put_bundle(entry.iter()).await.unwrap());
    let mut server = Codebase::new(store.clone());
    assert!(server.load_bundle(entry.iter()).await.unwrap());
    assert!(server.def(&entry[0]).as_term().is_some());
}

/// What a program calls `Pair` is its own type, unless it is the same one.
#[tokio::test]
async fn a_program_may_declare_a_pair() {
    let mut cb = codebase(&Arc::new(MemoryStore::new())).await;
    let own = "type Pair = { left: Int, right: Int }\nfn made(): Pair { Pair { left: 1, right: 2 } }\n";
    let wrong = format!("{own}fn both(): Pair {{ Task.both(fn() => 1, fn() => 2) }}");
    assert!(edit(&mut cb, &wrong).await.unwrap_err().contains("expected `Pair`, found `builtin.Pair<Int, Int>`"));
    let right = format!("{own}fn both(): builtin.Pair<Int, Int> {{ Task.both(fn() => 1, fn() => 2) }}");
    assert_eq!(edit(&mut cb, &right).await, Ok(false));
    let ns = main(&mut cb).await;
    assert!(cb.view(&ns, "both").await.unwrap().starts_with("fn both(): builtin.Pair<Int, Int> {"));

    let mut cb = codebase(&Arc::new(MemoryStore::new())).await;
    let same = format!("type Pair<a, b> = {{ first: a, second: b }}\n{BOTH}");
    assert_eq!(edit(&mut cb, &same).await, Ok(false));
    assert_eq!(main(&mut cb).await["Pair"], pair());
}

/// The language's own code goes by the built-in order of a pair, and so does std's.
#[tokio::test]
async fn nobody_says_how_a_pair_compares() {
    let of =
        |t: &str| format!("impl Order<{t}<Int, Int>> {{ fn compare(a: {t}<Int, Int>, b: {t}<Int, Int>): Ordering {{ Order.compare(b.first, a.first) }} }}");
    let refused = "`Pair` already has `Order`";
    let mut cb = codebase(&Arc::new(MemoryStore::new())).await;
    assert!(edit(&mut cb, &of("Pair")).await.unwrap_err().contains(refused));
    let declared = format!("type Pair<a, b> = {{ first: a, second: b }}\n{}", of("Pair"));
    assert!(edit(&mut cb, &declared).await.unwrap_err().contains(refused));
    let other = format!("type Two<a, b> = {{ first: a, second: b }}\n{}", of("Two"));
    assert_eq!(edit(&mut cb, &other).await, Ok(false));
}

#[tokio::test]
async fn both_is_called_pair() {
    let mut cb = codebase(&Arc::new(MemoryStore::new())).await;
    let ns = main(&mut cb).await;
    for before in
        ["fn both(): Both<Int, Text> { Task.both(fn() => 1, fn() => \"a\") }", "test same { Task.both(fn() => 1, fn() => 2) == Both { first: 1, second: 2 } }"]
    {
        assert!(edit(&mut cb, before).await.is_err(), "{before}");
        let fixed = cb.fix_source(&ns, before, &FixOptions { maybe: true, ..Default::default() }).await.unwrap();
        assert_eq!((fixed.source, fixed.checks), (before.replace("Both", "Pair"), true));
    }
}

/// `builtin.Both` is how a definition that was saved with it shows.
#[tokio::test]
async fn code_saved_with_both_goes_on() {
    let mut cb = codebase(&Arc::new(MemoryStore::new())).await;
    let saved = r#"
type Kept = { id: Text, both: builtin.Both<Int, Text> }
fn both(): builtin.Both<Int, Text> { Task.both(fn() => 1, fn() => "a") }
fn made(): builtin.Both<Int, Text> { builtin.Both { first: 1, second: "a" } }
fn kept(): Kept { Kept { id: "a", both: both() } }
test same { both() == made() }
"#;
    assert_eq!(edit(&mut cb, saved).await, Ok(false));
    let ns = main(&mut cb).await;
    assert!(cb.def(&ns["both"]).as_term().is_some_and(|t| serde_json::to_string(t).unwrap().contains(r#""h":"Both""#)), "as it was saved");
    for name in ["Kept", "both", "made", "kept", "same"] {
        let shown = cb.view(&ns, name).await.unwrap();
        assert_eq!(edit(&mut cb, &shown).await, Ok(true), "{shown}");
    }
    assert!(cb.view(&ns, "both").await.unwrap().starts_with("fn both(): builtin.Both<Int, Text> {"));

    // It goes wherever a `Pair` does, and takes one.
    let new = r#"
fn pair(): Pair<Int, Text> { both() }
fn list(): List<Pair<Int, Text>> { [both(), pair(), Pair { first: 2, second: "b" }] }
fn keeps(): Kept { Kept { id: "b", both: pair() } }
test equal { both() == pair() }
"#;
    assert_eq!(edit(&mut cb, new).await, Ok(false));
}
