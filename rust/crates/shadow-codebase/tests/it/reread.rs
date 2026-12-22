//! Whether all of a namespace's code is what its own text gives, as a library's has to be.

use shadow_codebase::{Codebase, EditRequest, Mismatch};
use shadow_lang::lint::{AllowEntry, LintConfig};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn saved(steps: &[EditRequest]) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    for step in steps {
        cb.edit("main", step).await.unwrap();
    }
    cb
}

fn source(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

fn rename(from: &str, to: &str) -> EditRequest {
    EditRequest { source: None, renames: vec![(from.into(), to.into())], ..source("") }
}

/// What a release of `main` would hold that its text does not give.
async fn misread(cb: &mut Codebase) -> Option<(String, Mismatch)> {
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let r = cb.misread(&ns.for_release()).await.unwrap();
    assert_eq!(cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap(), ns, "nothing moves");
    r.map(|m| (m.name, m.how))
}

#[tokio::test]
async fn code_that_edits_saved_reads_back() {
    // Functions that call each other, twice and with the same code.
    let cycles = "fn even(n: Int): Bool { if n == 0 { true } else { odd(n - 1) } }
fn odd(n: Int): Bool { if n == 0 { false } else { even(n - 1) } }
fn also.even(n: Int): Bool { if n == 0 { true } else { also.odd(n - 1) } }
fn also.odd(n: Int): Bool { if n == 0 { false } else { also.even(n - 1) } }
fn down(n: Int): Int { if n == 0 { 0 } else { down(n - 1) } }
fn again(n: Int): Int { if n == 0 { 0 } else { again(n - 1) } }
fn both(n: Int): Bool { even(n) == also.even(n) && down(n) == again(n) }
test evens { both(4) && also.odd(3) }";
    // Three of them, where each calls both others.
    let three = |p: &str| {
        format!(
            "fn {p}a(n: Int): Int {{ if n == 0 {{ 1 }} else {{ {p}b(n - 1) + {p}c(n - 1) }} }}\nfn {p}b(n: Int): Int {{ {p}c(n) + {p}a(n) }}\nfn {p}c(n: Int): Int {{ if n > 3 {{ {p}a(n - 2) }} else {{ {p}b(n - 1) }} }}\n"
        )
    };
    // A table that moved with its type, under other names than they were made with.
    let shop = "type Item = { name: Text }\ntable items: Table<Text, Item>\nfn count(): Int / {Db<items>} { Table.count(items) }";
    let more = "type Thing = { name: Text, price: Int }\nfn up(t: ThingV1): Thing { Thing { name: t.name, price: 0 } }\nfn back(t: Thing): ThingV1 { ThingV1 { name: t.name } }
table goods: Table<Text, Thing> { from ThingV1 up up down back }";
    let opaque = "opaque type Email = { raw: Text } for Email.of, readsEmail\nfn Email.of(t: Text): Email { Email { raw: t } }\ntest readsEmail { Email.of(\"a\").raw == \"a\" }";
    let shapes = "type shapes.Size = { n: Int }\ntrait Big<a> { fn big(x: a): Int }\nfn most<a: Big>(x: a): Int { Big.big(x) }";
    let cases = [
        vec![source(cycles)],
        vec![source(&(three("x") + &three("y") + &three("z")))],
        vec![source(shop), rename("items", "goods"), rename("Item", "Thing"), source("type Other = { name: Text, price: Int }")],
        vec![source(opaque), rename("Email", "Mail"), rename("Email.of", "Mail.of")],
        // Impls that go by other names than their texts give: of an imported type, and of renamed ones.
        vec![source(shapes), source("use shapes.{Size}\nimpl Big<Size> { fn big(s: Size): Int { s.n } }"), rename("shapes.Size", "shapes.Length")],
        vec![
            source(shapes),
            source("impl Big<shapes.Size> { fn big(s: shapes.Size): Int { s.n } }"),
            rename("Big.shapes.Size", "sizes"),
            rename("Big", "Large"),
        ],
        // A lint is about how code is written, not about what it is.
        vec![EditRequest {
            lints: Some(LintConfig { levels: None, allow: Some(vec![AllowEntry { lint: "eq_op".into(), def: "same".into(), reason: None }]) }),
            ..source("fn same(n: Int): Bool { n == n }")
        }],
    ];
    for steps in cases {
        assert_eq!(misread(&mut saved(&steps).await).await, None, "{steps:?}");
    }

    let mut cb = saved(&[source(shop), rename("items", "goods"), rename("Item", "Thing")]).await;
    let old = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap()["Thing"].clone();
    cb.edit("main", &source("type Thing = { name: Text, price: Int }")).await.unwrap();
    cb.edit("main", &rename(&old, "ThingV1")).await.unwrap();
    cb.edit("main", &source(more)).await.unwrap();
    assert_eq!(misread(&mut cb).await, None);
}

#[tokio::test]
async fn code_that_its_text_does_not_give_is_found() {
    // It was left on the version that it was written for.
    let mut cb = saved(&[
        source("fn half(n: Int): Int { n / 2 }\nfn quarter(n: Int): Int { half(half(n)) }\nfn eighth(n: Int): Int { half(quarter(n)) }"),
        source("fn half(n: Int, up: Bool): Int { if up { (n + 1) / 2 } else { n / 2 } }"),
    ])
    .await;
    let Some((name, Mismatch::Left { .. })) = misread(&mut cb).await else { panic!("both callers are to-dos") };
    assert_eq!(name, "eighth");

    // It shows a key the built-in way, though there is an `impl` for that by now.
    let mut cb = saved(&[
        source("type Key = { name: Text }\nfn shown(k: Key): Text { Show.show(k) }\nfn twice(k: Key): Text { shown(k) ++ shown(k) }"),
        source("impl Show<Key> { fn show(k: Key): Text { k.name } }"),
    ])
    .await;
    assert_eq!(misread(&mut cb).await, Some(("shown".into(), Mismatch::Moved)));
    cb.edit("main", &source("fn shown(k: Key): Text { Show.show(k) }")).await.unwrap();
    assert_eq!(misread(&mut cb).await, None);

    // Nobody can write this name.
    let mut cb = saved(&[source("fn f(n: Int): Int { n }"), rename("f", "not a name")]).await;
    let Some((name, Mismatch::Refused(_))) = misread(&mut cb).await else { panic!("the text can't be read") };
    assert_eq!(name, "not a name");
}
