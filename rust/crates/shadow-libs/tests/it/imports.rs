//! `use` lines: syntax only. A file written with imports stores exactly the definitions the
//! same file stores written with full names, and a short name never silently means two things.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    shadow_libs::add_std(&mut cb, "main", "agent:test").await.unwrap();
    cb
}

fn req(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }
}

/// The error id an edit fails with.
async fn fails(cb: &mut Codebase, src: &str) -> String {
    match cb.edit("main", &req(src)).await {
        Ok(_) => panic!("expected this edit to fail:\n{src}"),
        Err(e) => e.id.clone().unwrap_or_else(|| e.text.clone()),
    }
}

const FULL: &str = r#"
fn im.top(xs: List<Int>): List<Int> { std.List.take(std.List.sortBy(xs, fn(x: Int) => 0 - x), 2) }
fn im.slug(t: Text): Text { std.Text.slug(t) }
fn im.counts(): std.Map<Text, Int> { std.Map.insert(std.Map.empty(), "a", 1) }
fn im.down(): std.Dec.Rounding { std.Dec.Rounding.Down }
fn im.pair(): Pair<Int, Int> { Pair.of(1, 2) }
"#;

const IMPORTED: &str = r#"
use std.List
use std.{Map, Dec.Rounding}
use std.Text.slug as slugify

fn im.top(xs: List<Int>): List<Int> { List.take(List.sortBy(xs, fn(x: Int) => 0 - x), 2) }
fn im.slug(t: Text): Text { slugify(t) }
fn im.counts(): Map<Text, Int> { Map.insert(Map.empty(), "a", 1) }
fn im.down(): Rounding { Rounding.Down }
fn im.pair(): Pair<Int, Int> { Pair.of(1, 2) }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn imports_never_change_a_hash() {
    let mut cb = codebase().await;
    cb.fork("main", "full").await.unwrap();
    cb.edit("main", &req(IMPORTED)).await.unwrap();
    let r = cb.edit("full", &req(FULL)).await.unwrap();
    let a = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let b = cb.get_ns(&cb.ns_hash_of("full").await.unwrap()).await.unwrap();
    assert!(!r.ops.is_empty());
    for n in ["im.top", "im.slug", "im.counts", "im.down", "im.pair"] {
        assert_eq!(a[n], b[n], "{n} hashes differently with imports");
    }
    assert_eq!(cb.ns_hash_of("main").await.unwrap(), cb.ns_hash_of("full").await.unwrap());
    // Saving the full-name file over the imported one is no change at all.
    let again = cb.edit("main", &req(FULL)).await.unwrap();
    assert!(again.ops.is_empty(), "{:?}", again.ops);
}

/// The library of queries has a function `from`, which other languages start their imports with.
#[tokio::test(flavor = "multi_thread")]
async fn from_is_a_name_like_any_other() {
    let mut cb = codebase().await;
    cb.edit("main", &req("fn q.from(xs: List<Int>): List<Int> { xs }\nfn q.where(xs: List<Int>): List<Int> { xs }")).await.unwrap();
    cb.edit("main", &req("use q.{from, where}\nfn im.some(): List<Int> { from([1]); where(from([1, 2])) }")).await.unwrap();
    let trip = "type Trip = { from: Int, to: Int }
        fn im.trip(from: Int): Trip { let to = from + 1; Trip { from, to } }
        fn im.length(t: Trip): Int { let from = t.from; t.to - from }";
    cb.edit("main", &req(trip)).await.unwrap();
    // At the top of a file, it is still what other languages write there.
    assert_eq!(fails(&mut cb, "from std import List").await, "S0102");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_must_name_something() {
    let mut cb = codebase().await;
    assert_eq!(fails(&mut cb, "use std.Lisst\nfn f(): Int { 1 }").await, "S0911");
    assert_eq!(fails(&mut cb, "use nothing.here\nfn f(): Int { 1 }").await, "S0911");
    // `use std` alone imports nothing: std's names are already `std.x`.
    assert_eq!(fails(&mut cb, "use std\nfn f(): Int { 1 }").await, "S0911");
    assert_eq!(fails(&mut cb, "use std.{}\nfn f(): Int { 1 }").await, "S0911");
    // Imports go at the top of the file.
    assert_eq!(fails(&mut cb, "fn f(): Int { 1 }\nuse std.List").await, "S0911");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_cannot_take_a_name_that_is_already_used() {
    let mut cb = codebase().await;
    // A definition in the same file.
    assert_eq!(fails(&mut cb, "use std.List.take\nfn take(): Int { 1 }").await, "S0912");
    // A definition already on the branch.
    cb.edit("main", &req("fn take(): Int { 1 }")).await.unwrap();
    assert_eq!(fails(&mut cb, "use std.List.take\nfn f(): Int { 1 }").await, "S0912");
    // Two imports under one short name.
    assert_eq!(fails(&mut cb, "use std.Text.repeat as rep\nuse std.List.repeat as rep\nfn f(): Int { 1 }").await, "S0912");
    // A library's alias.
    assert_eq!(fails(&mut cb, "use other.std\nfn f(): Int { 1 }").await, "S0911");
    cb.edit("main", &req("fn other.std(): Int { 1 }")).await.unwrap();
    assert_eq!(fails(&mut cb, "use other.std\nfn f(): Int { 1 }").await, "S0912");
    // Renaming the import is the way out.
    cb.edit("main", &req("use std.List.take as firstN\nfn f(): List<Int> { firstN([1, 2, 3], 2) }")).await.unwrap();
    // The same import twice is harmless.
    cb.edit("main", &req("use std.List\nuse std.List\nfn g(): List<Int> { List.take([1], 1) }")).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_an_import_makes_ambiguous_is_refused_where_it_is_used() {
    let mut cb = codebase().await;
    // std leaves `Text.chars` to the builtin, so importing std.Text makes nothing ambiguous.
    cb.edit("main", &req("use std.Text\nfn f0(t: Text): List<Text> { Text.chars(t) }")).await.unwrap();
    // A namespace of your own that also defines `Text.chars` does.
    cb.edit("main", &req("fn my.Text.chars(t: Text): List<Text> { [t] }")).await.unwrap();
    assert_eq!(fails(&mut cb, "use my.Text\nfn f(t: Text): List<Text> { Text.chars(t) }").await, "S0913");
    // Either full name settles it; other `Text.*` names are fine.
    cb.edit("main", &req("use my.Text\nfn f(t: Text): List<Text> { builtin.Text.chars(t) }\nfn g(t: Text): List<Text> { my.Text.chars(Text.trim(t)) }"))
        .await
        .unwrap();
    // A name std no longer has is unknown, not a field of the library.
    assert_eq!(fails(&mut cb, "fn old(t: Text): List<Text> { std.Text.chars(t) }").await, "S0201");
    // An own name under the same prefix as an imported one.
    cb.edit("main", &req("fn List.take(n: Int): Int { n }")).await.unwrap();
    assert_eq!(fails(&mut cb, "use std.List\nfn k(): List<Int> { List.take([1], 1) }").await, "S0913");
    // Unused, the overlap is no error.
    cb.edit("main", &req("use std.List\nfn k2(): List<Int> { List.drop([1], 1) }")).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn local_bindings_shadow_imports() {
    let mut cb = codebase().await;
    cb.edit("main", &req("use std.List.take as pick\nfn f(pick: Int): Int { pick + 1 }\nfn g(): List<Int> { pick([1, 2], 1) }")).await.unwrap();
}

#[tokio::test]
async fn an_import_no_name_goes_through_is_a_warning() {
    let mut cb = codebase().await;
    let r =
        cb.edit("main", &req("use std.{List, Map}\nuse std.Text.slug as slugify\n\nfn uw.top(xs: List<Int>): List<Int> { List.take(xs, 2) }")).await.unwrap();
    let unused: Vec<String> =
        r.warnings.iter().filter(|w| w["lint"] == "unused_import").map(|w| w["message"].as_str().unwrap_or_default().to_string()).collect();
    assert_eq!(unused, ["`Map` is imported but never used", "`slugify` is imported but never used"], "{:?}", r.warnings);
    // A type or a constructor counts as a use too.
    let r = cb.edit("main", &req("use std.Dec.Rounding\n\nfn uw.down(): Rounding { Rounding.Down }")).await.unwrap();
    assert!(r.warnings.iter().all(|w| w["lint"] != "unused_import"), "{:?}", r.warnings);
}

const SHORT: &str = r#"
fn im.top(xs: List<Int>): List<Int> { List.take(List.sortBy(xs, fn(x: Int) => 0 - x), 2) }
fn im.slug(t: Text): Text { Text.slug(t) }
fn im.counts(): Map<Text, Int> { Map.insert(Map.empty(), "a", 1) }
fn im.down(): Dec.Rounding { Dec.Rounding.Down }
fn im.pair(): Pair<Int, Int> { Pair.of(1, 2) }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_name_nothing_else_has_is_stds() {
    let mut cb = codebase().await;
    cb.edit("main", &req(FULL)).await.unwrap();
    let short = cb.edit("main", &req(SHORT)).await.unwrap();
    assert!(short.ops.is_empty(), "{:?}", short.ops);
    // Names std doesn't have are still unknown.
    assert_eq!(fails(&mut cb, "fn f(): List<Int> { List.tkae([1], 1) }").await, "S0201");

    // The branch's own names come first, in the patch that makes them and later.
    cb.edit("main", &req("fn List.take(n: Int): Int { n }\nfn own(): Int { List.take(1) }")).await.unwrap();
    cb.edit("main", &req("fn later(): Int { List.take(2) }\nfn rest(): List<Int> { List.drop([1], 1) }")).await.unwrap();
    // With a type of its own, std's functions for the type of that name are not mixed in.
    cb.edit("main", &req("type Date = { day: Int }\nfn today(): Date { Date { day: 1 } }")).await.unwrap();
    assert_eq!(fails(&mut cb, "fn next(d: Date): Date { Date.addDays(d, 1) }").await, "S0201");
    // So do the names of the file's imports.
    cb.edit("main", &req("fn my.Set.size(n: Int): Int { n }")).await.unwrap();
    cb.edit("main", &req("use my.Set\nfn size(): Int { Set.size(3) }")).await.unwrap();
}
