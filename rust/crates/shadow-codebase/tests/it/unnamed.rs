//! An impl without a name of its own is that of its trait for its type, whatever a text calls the
//! two: by the short name of an import, in full, or as they are called since a rename.

use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap};
use shadow_store::MemoryStore;
use std::sync::Arc;

const SIZE: &str = "type shapes.Size = { n: Int }
trait Big<a> { fn big(x: a): Int }
fn all<a: Big>(x: a, y: a): Int { Big.big(x) + Big.big(y) }";
const SHORT: &str = "use shapes.{Size}
impl Big<Size> { fn big(s: Size): Int { s.n } }
fn both(): Int { all(Size { n: 1 }, Size { n: 2 }) }";
const FULL: &str = "impl Big<shapes.Size> { fn big(s: shapes.Size): Int { s.n * 2 } }";

async fn codebase(sources: &[&str]) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    for src in sources {
        saved(&mut cb, src).await;
    }
    cb
}

fn source(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

async fn saved(cb: &mut Codebase, src: &str) -> EditResult {
    cb.edit("main", &source(src)).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()))
}

async fn rename(cb: &mut Codebase, from: &str, to: &str) -> EditResult {
    cb.edit("main", &EditRequest { source: None, renames: vec![(from.into(), to.into())], ..source("") }).await.unwrap()
}

async fn ns(cb: &mut Codebase) -> NsMap {
    cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap()
}

/// The names that hold the impls of `trait_`, in order.
async fn impls(cb: &mut Codebase, trait_: &str) -> Vec<String> {
    let mut names: Vec<String> = ns(cb).await.keys().filter(|n| n.starts_with(&format!("{trait_}."))).cloned().collect();
    names.sort();
    names
}

/// What names `r` added, changed or renamed.
fn ops(r: &EditResult) -> Vec<String> {
    r.ops.iter().map(|o| o.names().join(" -> ")).collect()
}

#[tokio::test]
async fn an_impl_is_the_same_however_its_type_is_written() {
    let mut cb = codebase(&[SIZE, SHORT]).await;
    assert_eq!(impls(&mut cb, "Big").await, ["Big.Size"]);
    let r = saved(&mut cb, FULL).await;
    assert_eq!(ops(&r), ["Big.Size", "both"], "it is changed, and what uses it follows");
    assert!(r.todos.is_empty());
    // Its docs go with it.
    let r = saved(&mut cb, &format!("/// Twice as big.\n{FULL}")).await;
    assert_eq!(r.docs, ["Big.Size"]);
    // What it is shown as saves as what it is.
    let h = ns(&mut cb).await;
    let text = cb.print(&cb.naming(&h), "Big.Size", &h["Big.Size"], &[]).unwrap();
    assert!(text.starts_with("impl Big<shapes.Size> {"), "{text}");
    assert!(saved(&mut cb, &text).await.noop);

    // An opaque type that lets it look inside does so by the name it has.
    let opaque = SIZE.replace("type shapes.Size = { n: Int }", "opaque type shapes.Size = { n: Int } for Big.Size, both");
    let mut cb = codebase(&[&format!("{SHORT}\n{opaque}")]).await;
    saved(&mut cb, FULL).await;
}

#[tokio::test]
async fn an_edit_based_on_an_older_impl_is_stale() {
    let mut cb = codebase(&[SIZE, SHORT]).await;
    let base = cb.ns_hash_of("main").await.unwrap();
    saved(&mut cb, &SHORT.replace("s.n", "s.n + 1")).await;
    let e = cb.edit("main", &EditRequest { base: Some(base), ..source(FULL) }).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.detail["conflicts"][0]["name"].as_str()), ("stale", Some("Big.Size")), "{}", e.message());
}

#[tokio::test]
async fn an_impl_is_renamed_with_its_type_and_its_trait() {
    let mut cb = codebase(&["type Size = { n: Int }\ntrait Big<a> { fn big(x: a): Int }", "impl Big<Size> { fn big(s: Size): Int { s.n } }"]).await;
    assert_eq!(ops(&rename(&mut cb, "Size", "Length").await), ["Size -> Length", "Big.Size -> Big.Length"]);
    assert_eq!(ops(&rename(&mut cb, "Big", "Large").await), ["Big -> Large", "Big.Length -> Large.Length"]);
    // So another type may have the name, and an impl.
    saved(&mut cb, "type Size = { m: Int }\nimpl Large<Size> { fn big(s: Size): Int { s.m } }").await;
    assert_eq!(impls(&mut cb, "Large").await, ["Large.Length", "Large.Size"]);

    // One that is called something else keeps its name, and is still the one a text is about.
    rename(&mut cb, "Large.Size", "ofSizes").await;
    assert_eq!(ops(&rename(&mut cb, "Size", "Width").await), ["Size -> Width"]);
    assert_eq!(ops(&saved(&mut cb, "impl Large<Width> { fn big(s: Width): Int { s.m + 1 } }").await), ["ofSizes"]);
    assert_eq!(impls(&mut cb, "Large").await, ["Large.Length"]);
}

#[tokio::test]
async fn an_impl_for_another_type_is_not_replaced() {
    let mut cb = codebase(&[SIZE, SHORT]).await;
    let own = "type Size = { m: Int }\nimpl Big<Size> { fn big(s: Size): Int { s.m } }";
    let e = cb.edit("main", &source(own)).await.unwrap_err();
    assert_eq!(e.id.as_deref(), Some("S0505"));
    assert!(e.message().starts_with("`Big.Size` is already the impl of `Big` for `shapes.Size`"), "{}", e.message());
    assert!(e.help[0].message.contains("`shadow rename Big.Size Big.shapes.Size`"), "{:?}", e.help);
    rename(&mut cb, "Big.Size", "Big.shapes.Size").await;
    saved(&mut cb, own).await;
    assert_eq!(impls(&mut cb, "Big").await, ["Big.Size", "Big.shapes.Size"]);
}

#[tokio::test]
async fn an_impl_left_on_an_older_version_of_its_type_is_replaced() {
    let old = "type Size = { n: Int }\ntrait Big<a> { fn big(x: a): Int }\nimpl Big<Size> { fn big(s: Size): Int { s.n } }";
    let mut cb = codebase(&[old]).await;
    let was = ns(&mut cb).await["Size"].clone();
    let r = saved(&mut cb, "type Size = { w: Int, h: Int }").await;
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Big.Size"]);
    // Also once the older version has a name, as a migration of its rows needs.
    rename(&mut cb, &was, "SizeV1").await;
    saved(&mut cb, "impl Big<Size> { fn big(s: Size): Int { s.w * s.h } }").await;
    assert_eq!(impls(&mut cb, "Big").await, ["Big.Size"]);
}
