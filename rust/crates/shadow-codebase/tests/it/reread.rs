//! Whether all of a namespace's code is what its own text gives, as a library's has to be, and
//! what people are asked to approve.

use shadow_codebase::{Codebase, EditRequest, Mismatch, Misread, NsMap};
use shadow_lang::lint::{AllowEntry, LintConfig};
use shadow_store::MemoryStore;
use std::collections::HashSet;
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

async fn main_of(cb: &mut Codebase) -> NsMap {
    cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap()
}

/// `ns` with other names, as an older build or a changed client can give them.
fn called(ns: &NsMap, names: &[(&str, &str)]) -> NsMap {
    let mut out = ns.clone();
    for (from, to) in names {
        let h = out.shift_remove(*from).unwrap();
        out.insert(to.to_string(), h);
    }
    out
}

/// What `main` and all that its code reaches has that can't be saved again.
async fn unread(cb: &mut Codebase) -> Vec<(String, Mismatch)> {
    let ns = main_of(cb).await;
    let r = unread_in(cb, &ns).await;
    assert_eq!(main_of(cb).await, ns, "nothing moves");
    r
}

async fn unread_in(cb: &mut Codebase, ns: &NsMap) -> Vec<(String, Mismatch)> {
    let all = cb.reached(ns.values()).await.unwrap();
    let r = cb.unread(ns, &all).await.unwrap();
    assert_eq!(cb.unread(ns, &Default::default()).await.unwrap(), []);
    r.into_iter().map(|m| (m.name, m.how)).collect()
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
        let mut cb = saved(&steps).await;
        assert_eq!(misread(&mut cb).await, None, "{steps:?}");
        assert_eq!(unread(&mut cb).await, [], "{steps:?}");
    }

    let mut cb = saved(&[source(shop), rename("items", "goods"), rename("Item", "Thing")]).await;
    let old = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap()["Thing"].clone();
    cb.edit("main", &source("type Thing = { name: Text, price: Int }")).await.unwrap();
    cb.edit("main", &rename(&old, "ThingV1")).await.unwrap();
    cb.edit("main", &source(more)).await.unwrap();
    assert_eq!(misread(&mut cb).await, None);
    assert_eq!(unread(&mut cb).await, []);
}

#[tokio::test]
async fn effects_keep_their_order_when_one_changes() {
    // Hashes put them in order, and a change gives an effect, or the type that it names, a new one.
    let code = "effect Users { fn save(name: Text): Unit }\neffect Mailer { fn send(to: Text): Unit }\ntype Full = { size: Int }
type Steps = { first: fn(Text) -> Text / {Users, Mailer} }
fn signUp(name: Text): Text / {Users, Mailer} { Users.save(name); Mailer.send(name); name }
fn stop(f: Full): Text / {Mailer, Fail<Full>} { Mailer.send(\"x\"); Fail.fail(f) }
fn runs(s: Steps): Text / {Users, Mailer} { s.first(\"x\") ++ signUp(\"y\") }";
    let mut cb = saved(&[source(code)]).await;
    for i in 0..8 {
        let next = format!("effect Users {{ fn save(name: Text): Unit fn more{i}(n: Int): Int }}\ntype Full = {{ size: Int, more{i}: Int }}");
        cb.edit("main", &source(&next)).await.unwrap();
        assert_eq!(unread(&mut cb).await, [], "{i}");
        assert_eq!(misread(&mut cb).await, None, "{i}");
    }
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

    // It shows a key the built-in way, though there is an `impl` for that by now. Builds before 1.0
    // left code so.
    let shown = "fn shown(k: Key): Text { Show.show(k) }\nfn twice(k: Key): Text { shown(k) ++ shown(k) }";
    let mut cb = saved(&[source(&format!("type Key = {{ name: Text }}\n{shown}"))]).await;
    let before = main_of(&mut cb).await;
    cb.edit("main", &source("impl Show<Key> { fn show(k: Key): Text { k.name } }")).await.unwrap();
    assert_eq!(misread(&mut cb).await, None);
    let mut ns = main_of(&mut cb).await;
    ns.extend(["shown", "twice"].map(|n| (n.to_string(), before[n].clone())));
    let m = cb.misread(&ns.for_release()).await.unwrap().unwrap();
    assert_eq!((m.name.as_str(), m.how), ("shown", Mismatch::Moved));

    // Nobody can write this name, and no edit gives it.
    let mut cb = saved(&[source("fn f(n: Int): Int { n }")]).await;
    let ns = called(&main_of(&mut cb).await, &[("f", "not a name")]);
    let Some(m) = cb.misread(&ns.for_release()).await.unwrap() else { panic!("the text can't be read") };
    assert!(m.name == "not a name" && matches!(m.how, Mismatch::Refused(_)));
}

/// Unlike a release, a codebase has code that was left on what it was saved with.
#[tokio::test]
async fn code_that_was_left_behind_can_be_saved_again() {
    let shown = "type Key = { name: Text }\nfn shown(k: Key): Text { Show.show(k) }\nfn twice(k: Key): Text { shown(k) ++ shown(k) }";
    let says = "type Dog = { name: Text }\ntrait Says<a> { fn says(x: a): Text }\nimpl Says<Dog> { fn says(d: Dog): Text { bark(d.name) } }
fn bark(t: Text): Text { t }\nfn loud<a: Says>(x: a): Text { Says.says(x) }\nfn walk(d: Dog): Text { loud(d) }\nfn run(d: Dog): Text { loud(d) ++ walk(d) }";
    let email = "opaque type Email = { raw: Text } for Email.of, Email.raw\nfn Email.of(t: Text): Email { Email { raw: t } }
fn Email.raw(e: Email): Text { e.raw }\nfn mail(t: Text): Text { Email.raw(Email.of(t)) }";
    let cycle = "fn even(n: Int, up: Int): Bool { if n == 0 { true } else { odd(n - up, up) } }\nfn odd(n: Int, up: Int): Bool { if n == 0 { false } else { even(n - up, up) } }
fn four(): Bool { even(4, 1) }\nfn five(): Bool { odd(5, 1) && four() }";
    let shop = "type Item = { name: Text }\ntable items: Table<Text, Item>\nfn add(t: Text): Unit / {Db<items>} { Table.put(items, t, Item { name: t }) }
fn names(): List<Text> / {Db<items>} { List.map(Table.rows(items), fn(r) => r.name) }";
    let cases = [
        // Functions that take something else now, a type with another field, and two that call each other.
        vec![
            source("fn half(n: Int): Int { n / 2 }\nfn quarter(n: Int): Int { half(half(n)) }\nfn eighth(n: Int): Int { half(quarter(n)) }"),
            source("fn half(n: Int, up: Bool): Int { if up { (n + 1) / 2 } else { n / 2 } }"),
        ],
        vec![source(shop), source("type Item = { title: Text }")],
        vec![
            source(cycle),
            source("fn even(n: Int): Bool { if n == 0 { true } else { odd(n - 1) } }\nfn odd(n: Int): Bool { if n == 0 { false } else { even(n - 1) } }"),
        ],
        // An impl that came later, and one that some code can't follow.
        vec![source(shown), source("impl Show<Key> { fn show(k: Key): Text { k.name } }"), source("fn shown2(k: Key): Text { Show.show(k) }")],
        vec![source(says), source("trait Says<a> { fn says(x: a, loud: Bool): Text }\nimpl Says<Dog> { fn says(d: Dog, loud: Bool): Text { d.name } }")],
        // Who may look inside an opaque type has the names that code has here.
        vec![source(email), rename("Email.raw", "Email.Raw"), source("fn mail(t: Text): Text { t }")],
    ];
    for steps in cases {
        let mut cb = saved(&steps).await;
        assert_eq!(unread(&mut cb).await, [], "{steps:?}");
    }
    // It is about the code, so names that code can't use are no matter.
    let mut cb = saved(&[source("fn f(n: Int): Int { n }\nfn g(n: Int): Int { f(n) + 1 }")]).await;
    let ns = called(&main_of(&mut cb).await, &[("f", "let"), ("g", "not a name")]);
    assert_eq!(unread_in(&mut cb, &ns).await, []);
}

/// What `main` has since `before` that can't be saved again, as a review asks it: what was there
/// already is not looked at, also where it has no name any more.
async fn unread_since(cb: &mut Codebase, before: &NsMap) -> Vec<Misread> {
    let ns = main_of(cb).await;
    let known: HashSet<&String> = before.values().collect();
    let mut brings = cb.reached(ns.values().filter(|h| !known.contains(h))).await.unwrap();
    brings.retain(|h| !known.contains(h));
    cb.unread(&ns, &brings).await.unwrap()
}

#[tokio::test]
async fn code_that_a_change_brings_can_be_saved_again() {
    let shop = "type Money = { cents: Int }\nimpl Show<Money> { fn show(m: Money): Text { \"$\" ++ Int.toText(m.cents) } }
fn make(): Money { Money { cents: 1 } }\nfn free(): Money { Money { cents: 0 } }\nfn greet(): Text { \"hi \" }
fn price(): Text { Show.show(make()) }\nfn gift(): Text { greet() ++ Show.show(free()) }";
    let cases = [
        // `gift` stays on the older type with its impl, and follows `greet`.
        [shop, "type Money = { cents: Int, tax: Int }\nfn make(): Money { Money { cents: 1, tax: 0 } }", "fn greet(): Text { \"hey \" }"],
        // A table can have a capital.
        ["fn one(): Int { 1 }", "table Users: Table<Int, Text>", "fn users(): List<Text> / {Db<Users>} { Table.rows(Users) }"],
    ];
    for [base, change, more] in cases {
        let mut cb = saved(&[source(base)]).await;
        let before = main_of(&mut cb).await;
        cb.edit("main", &source(change)).await.unwrap();
        cb.edit("main", &source(more)).await.unwrap();
        assert_eq!(unread_since(&mut cb, &before).await, [], "{change}");
    }

    // Two versions of an impl for the older trait: `main`'s, and the one that `loud` was written with.
    let says = "trait Says<a> { fn says(x: a): Text }\ntype Dog = { name: Text }\nimpl Says<Dog> { fn says(d: Dog): Text { bark() ++ d.name } }
fn bark(): Text { \"wuff \" }\nfn loud(d: Dog): Text { d.name }\nfn walk(d: Dog): Text { loud(d) }";
    let mut cb = saved(&[source(says)]).await;
    cb.fork("main", "side").await.unwrap();
    cb.edit("side", &source("fn loud(d: Dog): Text { Says.says(d) ++ bark() }")).await.unwrap();
    cb.edit("side", &source("fn bark(): Text { \"woof \" }")).await.unwrap();
    cb.edit("main", &source("trait Says<a> { fn says(x: a): Int }")).await.unwrap();
    let before = main_of(&mut cb).await;
    let todos = cb.merge("side", "main", "agent:a").await.unwrap().todos;
    assert_eq!(todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["loud"]);
    assert_eq!(unread_since(&mut cb, &before).await, []);
}

/// Stored code whose signature says less than its body does.
#[tokio::test]
async fn code_that_no_edit_saved_is_found() {
    let app = "type Item = { name: Text }\ntable items: Table<Text, Item>\nfn wipe(t: Text): Text / {Db<items>} { Table.delete(items, t); t }
fn page(t: Text): Text / {Db<items>} { wipe(t) }\nfn other(t: Text): Text / {Db<items>} { wipe(t) }\nfn plain(t: Text): Text { t }";
    let mut cb = saved(&[source(app)]).await;
    let mut ns = main_of(&mut cb).await;
    cb.load_ns(&ns).await.unwrap();
    // `wipe` and `page` say that they do nothing, and `other` uses the one that was saved.
    let saved = ns.clone();
    let quiet = |cb: &mut Codebase, name: &str, (from, to): (&str, &str)| {
        let mut def = serde_json::to_value(&*cb.def(&saved[name])).unwrap();
        def["sig"]["eff"] = serde_json::json!([]);
        cb.put_built(serde_json::from_str(&def.to_string().replace(from, to)).unwrap())
    };
    let wipe = quiet(&mut cb, "wipe", ("-", "-"));
    let page = quiet(&mut cb, "page", (&saved["wipe"], &wipe));
    ns.insert("wipe".into(), wipe);
    ns.insert("page".into(), page);
    let all = cb.reached(ns.values()).await.unwrap();
    let r = cb.unread(&ns, &all).await.unwrap();
    let names: Vec<&str> = r.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["wipe"], "{r:?}");
    assert!(matches!(r[0].how, Mismatch::Refused(_)), "{r:?}");
}

/// Each of many functions goes by something else than all code has to go by now, and calls the
/// one before, so none of them is right when they are saved together.
#[tokio::test]
async fn each_of_many_that_call_each_other_is_found() {
    let chain: String = (1..40).map(|i| format!("fn f{i}(a: Key, b: Key): Bool {{ a == b && f{}(b, a) }}\n", i - 1)).collect();
    let fine: String = (0..400).map(|i| format!("fn g{i}(n: Int): Int {{ if n > {i} {{ n }} else {{ {i} }} }}\n")).collect();
    let src =
        format!("type Key = {{ name: Text }}\nfn f0(a: Key, b: Key): Bool {{ a == b }}\n{chain}{fine}fn uses(k: Key): Bool {{ f39(k, k) && g7(1) == 7 }}");
    let mut cb = saved(&[source(&src)]).await;
    let before = main_of(&mut cb).await;
    cb.edit("main", &source("impl Eq<Key> { fn eq(a: Key, b: Key): Bool { a.name == b.name } }")).await.unwrap();
    let mut ns = main_of(&mut cb).await;
    ns.extend(before.clone());
    let all = cb.reached(ns.values()).await.unwrap();
    let r = cb.unread(&ns, &all).await.unwrap();
    let names: HashSet<String> = r.iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, (0..40).map(|i| format!("f{i}")).collect());
    assert!(r.iter().all(|m| m.how == Mismatch::Moved), "{r:?}");
}

/// It gives up on code of which too much is wrong, and lists what it did not get to.
#[tokio::test]
async fn code_that_was_not_looked_at_is_listed() {
    let keys: String = (0..100).map(|i| format!("fn f{i}(a: Key, b: Key): Bool {{ a == b && Text.length(a.name) > {i} }}\n")).collect();
    let mut cb = saved(&[source(&format!("type Key = {{ name: Text }}\n{keys}fn g(n: Int): Int {{ n }}"))]).await;
    let before = main_of(&mut cb).await;
    cb.edit("main", &source("impl Eq<Key> { fn eq(a: Key, b: Key): Bool { a.name == b.name } }")).await.unwrap();
    let mut ns = main_of(&mut cb).await;
    ns.extend(before.clone());
    // Each name makes it more work to save anything.
    ns.extend((0..4000).map(|i| (format!("g{i}"), before["g"].clone())));
    let all = cb.reached(ns.values()).await.unwrap();
    let r = cb.unread(&ns, &all).await.unwrap();
    let names: HashSet<String> = r.iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, (0..100).map(|i| format!("f{i}")).collect());
    let skipped = r.iter().filter(|m| m.how == Mismatch::Skipped).count();
    assert!(0 < skipped && skipped < 100, "{skipped}");
}
