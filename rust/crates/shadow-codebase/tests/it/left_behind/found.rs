//! Histories that the random test found and something went wrong in, as small as they get.

use super::random::{Twice, World, nothing_fits};
use super::*;

/// What each is about, and what happens: whose lines come next, or who gets what from whom.
const FOUND: [(&str, &str); 3] = [
    (
        "an edit is refused with the same words, whatever of the code was loaded",
        r#"
on main
impl Show<T1> { fn show(t: T1): Text { Int.toText(t.v + 1) } }
type T0 = { v: Int }
type T1 = { v: Int }
type T2 = { v: Int, t: T0 }
fn f0(t: T0): T2 { f0(t) }
fn f1(t: T1): T2 { let r = T1 { v: 1 }; if Text.length(Show.show(r)) > 1 { f1(t) } else { f0(T0 { v: 1 }) } }
fn ping(n: Int): T2 { if n < 1 { f1(T1 { v: 1 }) } else { pong(n - 1) } }
fn pong(n: Int): T2 { if n < 1 { f0(T0 { v: 1 }) } else { ping(n - 1) } }

on main
type T1 = { v: Text }
type T2 = { v: Text, t: T0 }

fork side3 from main

on side3
impl Show<T1> { fn show(t: T1): Text { Int.toText(Text.length(t.v)) } }

merge side3 into main

on main
type T1 = { v: Int }

fork side7 from main

on side7 refused
fn pong(n: Int): T2 { if n < 1 { T2 { v: "a", t: T0 { v: 1 } } } else { ping(n - 1) } }"#,
    ),
    (
        "one that is tried alone and stays has changed nothing",
        r#"
on main
impl Show<T1> { fn show(t: T1): Text { Int.toText(t.v + 1) } }
type T0 = { v: Int }
type T1 = { v: Int }
type T2 = { v: Int, t: T0 }
fn f0(t: T1): T1 { t }
fn f1(t: T2): T2 { t }
fn f3(t: T2): T0 { let r = f0(T1 { v: 1 }); if r.v + 1 > 1 { T0 { v: 1 } } else { f5(T1 { v: 1 }) } }
fn f4(t: T0): T1 { T1 { v: 1 } }
fn f5(t: T1): T0 { f3(T2 { v: 1, t: T0 { v: 1 } }) }
fn ping(n: Int): T2 { if n < 1 { T2 { v: 1, t: T0 { v: 1 } } } else { pong(n - 1) } }
fn pong(n: Int): T2 { if n < 1 { T2 { v: 1, t: f3(T2 { v: 1, t: T0 { v: 1 } }) } } else { ping(n - 1) } }

fork side1 from main

on side1
fn f4(t: T1): T0 { T0 { v: 1 } }
fn f5(t: T1): T0 { f3(f1(T2 { v: 1, t: T0 { v: 1 } })) }

on main
fn f0(t: T1): T1 { let r = f4(f5(t)); if Text.length(Show.show(r)) > 1 { t } else { t } }

merge side1 into main

fork side3 from main

on side3
fn f3(t: T1): T0 { T0 { v: 1 } }

merge side3 into main"#,
    ),
    (
        "code goes by the impl of a type that came back, whatever of it was loaded",
        r#"
on main
type Key = { id: Int }
type Line = { n: Int, key: Key }
impl Show<Key> { fn show(k: Key): Text { Int.toText(k.id) } }
fn first(l: Line): Line { Line { n: 1, key: next(1) } }
fn next(n: Int): Key { other(Line { n: 1, key: Key { id: 1 } }) }
fn other(l: Line): Key { shown(Key { id: 1 }) }
fn shown(k: Key): Key { let l = first(Line { n: 1, key: k }); if Text.length(Show.show(l)) > 1 { k } else { k } }

on main
type Key = { id: fn(Int) -> Int }
type Line = { n: Text, key: Key }

on main
impl Show<Key> { fn show(k: Key): Text { Int.toText(k.id(1)) } }
fn first(l: Line): Line { l }

on main delete first

on main
type Key = { id: Int }
type Line = { n: Int, key: Key }

on main
impl Show<Key> { fn show(k: Key): Text { Int.toText(k.id) } }"#,
    ),
];

/// The definitions of `branch`, each as it reads.
async fn texts(cb: &mut Codebase, branch: &str) -> BTreeMap<String, String> {
    let n = ns_of(cb, branch).await;
    cb.load_ns(&n).await.unwrap();
    let mut out = BTreeMap::new();
    for name in n.keys() {
        out.insert(name.clone(), cb.view(&n, name).await.unwrap());
    }
    out
}

#[tokio::test]
async fn what_went_wrong_by_chance_goes_well() {
    for (i, (what, history)) in FOUND.iter().enumerate() {
        let index = std::env::temp_dir().join(format!("shadow-found-{i}-{}", std::process::id()));
        let mut cb = Twice::new(index.clone()).await;
        for step in history.trim().split("\n\n") {
            let (how, src) = step.split_once('\n').unwrap_or((step, ""));
            let branch = match how.split(' ').collect::<Vec<_>>()[..] {
                ["on", branch] => {
                    cb.edit(branch, &source(src)).await.unwrap_or_else(|e| panic!("{what}: {src}\n{}", e.to_json()));
                    branch
                }
                ["on", branch, "refused"] => {
                    assert!(cb.edit(branch, &source(src)).await.is_err(), "{what}: {src}");
                    branch
                }
                ["on", branch, "delete", name] => {
                    cb.edit(branch, &EditRequest { deletes: vec![name.into()], ..request() }).await.unwrap();
                    branch
                }
                ["fork", branch, "from", from] => {
                    cb.fork(from, branch).await;
                    branch
                }
                ["merge", from, "into", branch] => {
                    cb.merge(from, branch).await;
                    branch
                }
                _ => panic!("{how}"),
            };
            let mut w = World::of(texts(&mut cb.whole, branch).await);
            nothing_fits(&mut cb.whole, branch, &mut w, &format!("{what}, {step}")).await;
        }
        let _ = std::fs::remove_dir_all(&index);
    }
}
