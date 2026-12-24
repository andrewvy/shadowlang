//! What can't take a change stays on the version it had, as a to-do. It follows the names it was
//! written with again as soon as it fits what they hold, whoever mends that and however.

mod random;

use serde_json::Value;
use shadow_codebase::{Called, CbResult, Codebase, EditRequest, EditResult, NsMap, PatchOp, Todo};
use shadow_lang::lint::{Level, LintConfig};
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    cb
}

fn request() -> EditRequest {
    // What is written by chance may never end. It is only checked here, not run.
    let lints = LintConfig { levels: Some([("endless_recursion".to_string(), Level::Allow)].into()), allow: None };
    EditRequest { author: "agent:a".into(), intent: "x".into(), lints: Some(lints), ..Default::default() }
}

fn source(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), ..request() }
}

async fn ns_of(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

async fn saved(cb: &mut Codebase, branch: &str, src: &str) -> EditResult {
    let r = cb.edit(branch, &source(src)).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
    if branch == "main" {
        crate::batch::holds(cb, src).await;
    }
    r
}

async fn deleted(cb: &mut Codebase, name: &str) -> EditResult {
    cb.edit("main", &EditRequest { deletes: vec![name.into()], ..request() }).await.unwrap()
}

/// What a change did to the names (`~` written, `>` follows what it uses), and the to-dos it gives.
#[track_caller]
fn gives(r: &EditResult, ops: &[&str], left: &[&str]) {
    let one = |o: &PatchOp| match o {
        PatchOp::Add { name, .. } => format!("+ {name}"),
        PatchOp::Replace { name, .. } => format!("~ {name}"),
        PatchOp::Propagate { name, .. } => format!("> {name}"),
        PatchOp::Rename { from, to, .. } => format!("{from} is {to}"),
        o => o.line(),
    };
    let (did, gave): (BTreeSet<String>, BTreeSet<&str>) = (r.ops.iter().map(one).collect(), r.todos.iter().map(|t| t.name.as_str()).collect());
    assert_eq!((did, gave), (ops.iter().map(|o| o.to_string()).collect(), left.iter().copied().collect()));
}

/// The branch is what its changes give when they are applied from nothing.
async fn replays(cb: &mut Codebase, branch: &str) {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_set(&ptr).await.unwrap().heads;
    assert_eq!(cb.materialize(&heads).await.unwrap(), ns_of(cb, branch).await);
}

/// What happened, the edits in their order, each with what it leaves on an older version, and the
/// text of all that waited.
type Case<'a> = (&'a str, &'a [(&'a str, &'a [&'a str])], &'a str);

const CASES: &[Case] = &[
    (
        "a signature is taken back, with another body",
        &[
            ("fn price(n: Int): Int { n * 2 }\nfn total(): Int { price(3) }\nfn twice(): Int { total() + total() }", &[]),
            ("fn price(n: Int, tax: Int): Int { n * 2 + tax }", &["total"]),
            ("fn price(n: Int): Int { n * 5 }", &[]),
        ],
        "fn total(): Int { price(3) }\nfn twice(): Int { total() + total() }",
    ),
    (
        "two that call each other",
        &[
            (
                "fn less(n: Int): Int { n - 1 }
fn even(n: Int): Bool { if n == 0 { true } else { odd(less(n)) } }
fn odd(n: Int): Bool { if n == 0 { false } else { even(less(n)) } }
fn four(): Bool { even(4) }",
                &[],
            ),
            ("fn less(n: Int, by: Int): Int { n - by }", &["even", "odd"]),
            ("fn less(n: Int): Int { 0 + n - 1 }", &[]),
        ],
        "fn even(n: Int): Bool { if n == 0 { true } else { odd(less(n)) } }
fn odd(n: Int): Bool { if n == 0 { false } else { even(less(n)) } }
fn four(): Bool { even(4) }",
    ),
    (
        "what a caller waits for is written again",
        &[
            (
                "type User = { name: Text, key: Text }
fn made(): User { User { name: \"ann\", key: \"k\" } }
fn label(u: User): Text { u.name }
fn page(u: User): Text { \"hi \" ++ label(u) ++ u.key }
fn both(): Text { page(made()) }",
                &[],
            ),
            ("type User = { nick: Text, key: Text }\nfn made(): User { User { nick: \"ann\", key: \"k\" } }", &["both", "label", "page"]),
            ("fn label(u: User): Text { u.nick }", &[]),
        ],
        "fn page(u: User): Text { \"hi \" ++ label(u) ++ u.key }\nfn both(): Text { page(made()) }",
    ),
    (
        "a type gets its field back, beside another",
        &[
            (
                "type User = { name: Text, key: Text }
fn made(): User { User { name: \"ann\", key: \"k\" } }
fn label(u: User): Text { u.name }
fn page(u: User): Text { \"hi \" ++ label(u) ++ u.key }
fn both(): Text { page(made()) }",
                &[],
            ),
            ("type User = { nick: Text, key: Text }", &["label", "made", "page"]),
            ("type User = { name: Text, nick: Option<Text>, key: Text }\nfn made(): User { User { name: \"ann\", nick: None, key: \"k\" } }", &[]),
        ],
        "fn label(u: User): Text { u.name }
fn page(u: User): Text { \"hi \" ++ label(u) ++ u.key }
fn both(): Text { page(made()) }",
    ),
    (
        "an impl is written again",
        &[
            (
                "type User = { name: Text, key: Text }
impl Respond<User> { fn respond(u: User): Response { Response.text(200, u.name) } }
impl Order<User> { fn compare(a: User, b: User): Ordering { Order.compare(a.name, b.name) } }
fn user(): User { User { name: \"ann\", key: \"k\" } }
fn one(_req: Request): User { user() }
fn atOne(): Router { Router.routes([Route.get(\"/one\", one)]) }
fn sorted(b: User): Bool { user() < b }",
                &[],
            ),
            (
                "type User = { nick: Text, key: Text }\nfn user(): User { User { nick: \"ann\", key: \"k\" } }",
                &["Order.User", "Respond.User", "atOne", "sorted"],
            ),
            (
                "impl Respond<User> { fn respond(u: User): Response { Response.text(200, u.nick) } }
impl Order<User> { fn compare(a: User, b: User): Ordering { Order.compare(a.nick, b.nick) } }",
                &[],
            ),
        ],
        "fn atOne(): Router { Router.routes([Route.get(\"/one\", one)]) }\nfn sorted(b: User): Bool { user() < b }",
    ),
    (
        "an impl that was missing is written",
        &[
            ("type Rule = { name: Text }\nfn same(a: Rule, b: Rule): Bool { a == b }\nfn alone(a: Rule): Bool { same(a, a) }", &[]),
            ("type Rule = { name: Text, holds: fn(Int) -> Bool }", &["alone", "same"]),
            ("impl Eq<Rule> { fn eq(a: Rule, b: Rule): Bool { a.name == b.name } }", &[]),
        ],
        "fn same(a: Rule, b: Rule): Bool { a == b }\nfn alone(a: Rule): Bool { same(a, a) }",
    ),
    (
        "a type that waited fits again",
        &[
            ("type Box<a> = { v: a }\ntype Shelf = { first: Box<Int> }\nfn top(s: Shelf): Int { s.first.v }", &[]),
            ("type Box<a, b> = { v: a, w: b }", &["Shelf"]),
            ("type Box<a> = { v: a, full: Bool }", &[]),
        ],
        "type Shelf = { first: Box<Int> }\nfn top(s: Shelf): Int { s.first.v }",
    ),
    (
        "a table that waited can hold its rows again",
        &[
            (
                "type Item = { name: Text }
table items: Table<Text, Item>
fn all(): List<Text> / {Db} { List.map(Table.rows(items), fn(i) => i.name) }",
                &[],
            ),
            ("type Item = { name: Text, price: fn(Int) -> Int }", &["items"]),
            ("type Item = { name: Text, price: Option<Int> }", &[]),
        ],
        "table items: Table<Text, Item>\nfn all(): List<Text> / {Db} { List.map(Table.rows(items), fn(i) => i.name) }",
    ),
];

/// Saving the text of what waited again changes nothing.
#[tokio::test]
async fn it_goes_on_with_the_first_edit_that_makes_it_fit() {
    for (what, edits, waits) in CASES {
        let mut cb = fresh().await;
        for (i, (src, left)) in edits.iter().enumerate() {
            let r = saved(&mut cb, "main", src).await;
            let todos: BTreeSet<&str> = r.todos.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(todos, left.iter().copied().collect(), "{what}, edit {}", i + 1);
        }
        assert!(saved(&mut cb, "main", waits).await.ops.is_empty(), "{what}");
    }
}

#[tokio::test]
async fn what_a_merge_left_on_an_older_version_follows_once_it_fits() {
    let mut cb = fresh().await;
    saved(&mut cb, "main", "fn price(): Int { 5 }\nfn note(): Text { \"each\" }").await;
    cb.fork("main", "side").await.unwrap();
    saved(&mut cb, "side", "fn price(): Text { \"five\" }").await;
    saved(&mut cb, "main", "fn twice(): Int { price() * 2 }\nfn four(): Int { twice() * 2 }").await;
    let r = cb.merge("side", "main", "agent:a").await.unwrap();
    gives(&r, &["~ price"], &["twice"]);

    // Nothing of what it waits for: it isn't looked at, nor told again.
    let r = saved(&mut cb, "main", "fn note(): Text { \"a piece\" }").await;
    gives(&r, &["~ note"], &[]);
    // It moved, and still doesn't fit.
    let r = saved(&mut cb, "main", "fn price(): Text { \"six\" }").await;
    gives(&r, &["~ price"], &["twice"]);
    assert_eq!(r.todos[0].error, "mismatched types, expected `Int`, found `Text` (line 1, col 19)");
    // It fits. Whoever uses it comes along.
    let r = saved(&mut cb, "main", "fn price(): Int { 7 }").await;
    gives(&r, &["~ price", "> twice", "> four"], &[]);
    assert!(ns_of(&mut cb, "main").await.written().is_empty());
    replays(&mut cb, "main").await;
}

/// It makes no difference what mends it: an edit, another branch, or the change being taken back.
#[tokio::test]
async fn what_mends_it_may_come_from_anywhere() {
    let start = "type Price = { cents: Int }\nfn five(): Price { Price { cents: 5 } }\nfn six(): Int { five().cents + 1 }";
    let broken = "type Price = { cents: Text }";
    let mut cb = fresh().await;
    saved(&mut cb, "main", start).await;
    let before = ns_of(&mut cb, "main").await;
    cb.fork("main", "side").await.unwrap();
    let r = saved(&mut cb, "main", broken).await;
    // `six` goes on with what the old `five` gives.
    gives(&r, &["~ Price"], &["five"]);

    cb.fork("main", "back").await.unwrap();
    let r = cb.back_out(r.patch.as_ref().unwrap(), "back", false, "agent:a").await.unwrap();
    gives(&r, &["~ Price"], &[]);
    assert_eq!(ns_of(&mut cb, "back").await, before);

    cb.fork("main", "edit").await.unwrap();
    let r = saved(&mut cb, "edit", "opaque type Price = { cents: Int } for five, six").await;
    gives(&r, &["~ Price", "> five", "> six"], &[]);
    cb.fork("main", "merge").await.unwrap();
    saved(&mut cb, "side", "fn seven(): Int { 7 }").await;
    cb.merge("side", "merge", "agent:a").await.unwrap();
    let r = cb.merge("edit", "merge", "agent:a").await.unwrap();
    gives(&r, &["~ Price", "> five", "> six"], &[]);
    let (edit, merge) = (ns_of(&mut cb, "edit").await, ns_of(&mut cb, "merge").await);
    assert!(edit.written().is_empty() && ["Price", "five", "six"].iter().all(|n| edit[*n] == merge[*n]));
    for branch in ["back", "edit", "merge"] {
        replays(&mut cb, branch).await;
    }
}

/// Types and tables too, with all that uses them.
#[tokio::test]
async fn types_and_tables_follow_as_well() {
    let mut cb = fresh().await;
    let start = "type Shape = { size: Int }
type Drawing = { shape: Shape, name: Text }
table drawings: Table<Int, Drawing>
fn drawn(): List<Drawing> / {Db<drawings>} { Table.rows(drawings) }
fn names(): Text / {Db<drawings>} { Text.join(List.map(drawn(), fn(d) => d.name), \", \") }";
    saved(&mut cb, "main", start).await;
    let before = ns_of(&mut cb, "main").await;
    // No row can hold a function.
    let r = saved(&mut cb, "main", "type Shape = { size: fn() -> Int }").await;
    gives(&r, &["~ Shape", "> Drawing"], &["drawings", "drawn"]);
    let r = saved(&mut cb, "main", "type Shape = { size: Int, sides: Int }").await;
    gives(&r, &["~ Shape", "> Drawing", "> drawings", "> drawn", "> names"], &[]);
    saved(&mut cb, "main", "type Shape = { size: Int }").await;
    assert_eq!(ns_of(&mut cb, "main").await, before);
    replays(&mut cb, "main").await;
}

/// Two types that would hold each other: the one that a merge left alone follows once the other lets
/// go of it.
#[tokio::test]
async fn a_type_follows_once_it_would_not_hold_itself() {
    let mut cb = fresh().await;
    saved(&mut cb, "main", "type Team = { name: Text }\ntype User = { name: Text }").await;
    cb.fork("main", "side").await.unwrap();
    saved(&mut cb, "main", "type Team = { name: Text, lead: Option<User> }").await;
    saved(&mut cb, "side", "type User = { name: Text, team: Option<Team> }").await;
    let r = cb.merge("side", "main", "agent:a").await.unwrap();
    assert_eq!(r.todos.len(), 1, "{:?}", r.todos);
    let left = r.todos[0].name.clone();
    let (other, alone) = if left == "User" { ("Team", "type Team = { name: Text, size: Int }") } else { ("User", "type User = { name: Text, age: Int }") };
    // An edit of the other one doesn't bring the ring back, and isn't refused for it.
    let field = if other == "Team" { "lead: Option<User>" } else { "team: Option<Team>" };
    let r = saved(&mut cb, "main", &format!("type {other} = {{ name: Text, {field}, since: Int }}")).await;
    gives(&r, &[&format!("~ {other}")], &[&left]);
    let r = saved(&mut cb, "main", alone).await;
    gives(&r, &[&format!("~ {other}"), &format!("> {left}")], &[]);
    replays(&mut cb, "main").await;
}

/// Code that goes on may be of another type then. Nobody else is left behind for it, and no edit is
/// refused: it waits, and says for whom.
#[tokio::test]
async fn nobody_else_pays_for_what_was_left_behind() {
    let mut cb = fresh().await;
    let money = |field: &str| format!("type Money = {{ {field} }}");
    saved(&mut cb, "main", &(money("cents: Int") + "\nfn price(): Money { Money { cents: 5 } }")).await;
    let r = saved(&mut cb, "main", &money("cents: Text")).await;
    gives(&r, &["~ Money"], &["price"]);
    saved(&mut cb, "main", "fn shown(): Text { Int.toText(price().cents) }").await;

    // `price` may look inside, `shown` may not.
    let opaque = "opaque type Money = { cents: Int } for price";
    let r = saved(&mut cb, "main", opaque).await;
    gives(&r, &["~ Money"], &["price"]);
    let why = &r.todos[0].error;
    assert!(why.starts_with("it fits again, but `shown` would not: ") && why.contains("`Money` is opaque"), "{why}");
    // Nor where `shown` is written in the same edit.
    saved(&mut cb, "main", &money("cents: Text")).await;
    let r = saved(&mut cb, "main", &format!("{opaque}\nfn shown(): Text {{ Int.toText(price().cents) ++ \" cents\" }}")).await;
    gives(&r, &["~ Money", "~ shown"], &["price"]);

    let r = saved(&mut cb, "main", "opaque type Money = { cents: Int } for price, shown").await;
    gives(&r, &["> price", "> shown", "+ shown may look inside Money"], &[]);
    assert!(ns_of(&mut cb, "main").await.written().is_empty());
    replays(&mut cb, "main").await;
}

/// A type has one impl of a trait. One that was left behind, and whose type has another by now, stays,
/// and no edit is refused for it.
#[tokio::test]
async fn an_impl_left_behind_never_gets_in_the_way_of_another() {
    let mut cb = fresh().await;
    let order = |by: &str| format!("impl Order<User> {{ fn compare(a: User, b: User): Ordering {{ Order.compare(a.{by}, b.{by}) }} }}");
    saved(&mut cb, "main", &format!("type User = {{ name: Text }}\n{}", order("name"))).await;
    gives(&saved(&mut cb, "main", "type User = { nick: Text }").await, &["~ User"], &["Order.User"]);
    let rename = EditRequest { renames: vec![("Order.User".into(), "older".into())], ..request() };
    cb.edit("main", &rename).await.unwrap();
    saved(&mut cb, "main", &order("nick")).await;
    let before = ns_of(&mut cb, "main").await;
    let r = saved(&mut cb, "main", "type User = { name: Text, nick: Text }").await;
    gives(&r, &["~ User", "> Order.User"], &["older"]);
    assert_eq!(before["older"], ns_of(&mut cb, "main").await["older"]);
}

/// Code that is on an older version of a type shows, sorts and compares it as that did, also after
/// something else that it uses has moved.
#[tokio::test]
async fn code_on_an_older_type_keeps_that_types_impls() {
    let mut cb = fresh().await;
    let start = "type Money = { cents: Int }
impl Show<Money> { fn show(m: Money): Text { \"$\" ++ Int.toText(m.cents) } }
impl Order<Money> { fn compare(a: Money, b: Money): Ordering { Order.compare(b.cents, a.cents) } }
fn prices(): List<Money> { [Money { cents: 1 }, Money { cents: 5 }] }
fn note(): Text { \"each: \" }
fn label(): Text { note() ++ Show.show(prices()) }
fn highest(): Text { note() ++ Show.show(List.sort(prices())) }
test shown { label() == \"each: [$1, $5]\" }";
    saved(&mut cb, "main", start).await;
    let used = |cb: &Codebase, n: &NsMap, name: &str| {
        let naming = cb.naming(n);
        cb.refers(&naming, name, &n[name]).into_iter().map(|(h, _)| h).collect::<BTreeSet<String>>()
    };
    let before = ns_of(&mut cb, "main").await;
    let impls = [before["Show.Money"].clone(), before["Order.Money"].clone()];
    let new = "type Money = { cents: Text }
impl Show<Money> { fn show(m: Money): Text { m.cents } }
impl Order<Money> { fn compare(a: Money, b: Money): Ordering { Order.compare(a.cents, b.cents) } }";
    let r = saved(&mut cb, "main", new).await;
    gives(&r, &["~ Money", "~ Show.Money", "~ Order.Money"], &["highest", "label", "prices"]);

    let r = saved(&mut cb, "main", "fn note(): Text { \"every: \" }").await;
    gives(&r, &["~ note", "> highest", "> label", "> shown"], &[]);
    let n = ns_of(&mut cb, "main").await;
    assert!(used(&cb, &n, "label").contains(&impls[0]) && impls.iter().all(|h| used(&cb, &n, "highest").contains(h)));

    // New code can't go by the ones for the type of now, and doesn't quietly go by its structure.
    for src in ["fn go(): Text { Show.show(prices()) }", "fn go(): List<Money> { List.sort(prices()) }"] {
        let e = cb.edit("main", &source(src)).await.unwrap_err().message();
        assert!(e.contains("`go` uses `prices`, which is still on its old version"), "{e}");
    }
    let r = saved(&mut cb, "main", "fn prices(): List<Money> { [Money { cents: \"1\" }] }").await;
    gives(&r, &["~ prices", "> highest", "> label", "> shown"], &[]);
    let n = ns_of(&mut cb, "main").await;
    assert!(n.written().is_empty() && used(&cb, &n, "highest").contains(&n["Order.Money"]) && used(&cb, &n, "label").contains(&n["Show.Money"]));
    replays(&mut cb, "main").await;
}

/// Who may look inside a type decides what fits, too, whether an edit says so or a merge brings it.
#[tokio::test]
async fn code_that_may_look_inside_again_goes_on() {
    for by_merge in [false, true] {
        let mut cb = fresh().await;
        saved(&mut cb, "main", "type Key = { id: Int }\nfn made(): Key { Key { id: 1 } }\nfn read(k: Key): Int { k.id }").await;
        let r = saved(&mut cb, "main", "opaque type Key = { id: Int } for made").await;
        gives(&r, &["~ Key", "> made"], &["read"]);
        cb.fork("main", "side").await.unwrap();
        let branch = if by_merge { "side" } else { "main" };
        let mut r = saved(&mut cb, branch, "opaque type Key = { id: Int } for made, read").await;
        if by_merge {
            r = cb.merge("side", "main", "agent:a").await.unwrap();
        }
        gives(&r, &["> read", "+ read may look inside Key"], &[]);
        assert!(ns_of(&mut cb, "main").await.written().is_empty());
        replays(&mut cb, "main").await;
    }
}

/// A name that is gone may come back, by an edit or for another definition.
#[tokio::test]
async fn code_follows_a_name_that_comes_back() {
    for renamed in [false, true] {
        let mut cb = fresh().await;
        saved(&mut cb, "main", "fn price(): Int { 5 }\nfn cost(): Int { 9 }\nfn twice(): Int { price() * 2 }").await;
        saved(&mut cb, "main", "fn price(): Text { \"five\" }").await;
        deleted(&mut cb, "price").await;
        let left = ns_of(&mut cb, "main").await["twice"].clone();
        let r = if renamed {
            cb.edit("main", &EditRequest { renames: vec![("cost".into(), "price".into())], ..request() }).await.unwrap()
        } else {
            saved(&mut cb, "main", "fn price(): Int { 8 }").await
        };
        let how = if renamed { "cost is price" } else { "+ price" };
        gives(&r, &[how, "> twice"], &[]);
        let n = ns_of(&mut cb, "main").await;
        assert!(n["twice"] != left && n.written().is_empty());
        replays(&mut cb, "main").await;
    }
}

const EVEN: &str = "fn even(n: Int): Bool { if n < 1 { true } else { odd(n - 1) } }";
const ODD: &str = "fn odd(n: Int): Bool { if n < 1 { false } else { even(n - 1) } }";

/// Of two functions that call each other a branch may write one again later than both. The other
/// one goes on calling it by its name, on the branch and where that is merged.
#[tokio::test]
async fn a_merge_keeps_functions_that_call_each_other_together() {
    let mut cb = fresh().await;
    cb.fork("main", "side").await.unwrap();
    saved(&mut cb, "side", &format!("{EVEN}\n{ODD}")).await;
    saved(&mut cb, "side", &EVEN.replace("n < 1", "n <= 0")).await;
    let r = cb.merge("side", "main", "agent:a").await.unwrap();
    gives(&r, &["+ even", "+ odd"], &[]);
    let n = ns_of(&mut cb, "main").await;
    assert_eq!(n, ns_of(&mut cb, "side").await);
    assert_eq!(cb.view(&n, "odd").await.unwrap().split_whitespace().collect::<Vec<_>>().join(" "), ODD);
}

/// One of two that call each other may be gone after a merge. The other one says so, and follows the
/// name once it is back.
#[tokio::test]
async fn a_merge_says_who_lost_another_of_its_cycle() {
    let mut cb = fresh().await;
    saved(&mut cb, "main", &format!("{EVEN}\n{ODD}")).await;
    cb.fork("main", "side").await.unwrap();
    let r = saved(&mut cb, "side", "fn odd(n: Int): Int { n }").await;
    gives(&r, &["~ odd"], &["even"]);
    cb.edit("side", &EditRequest { deletes: vec!["odd".into()], ..request() }).await.unwrap();
    let r = cb.merge("side", "main", "agent:a").await.unwrap();
    gives(&r, &["- odd"], &["even"]);
    assert_eq!(r.todos[0].error, "uses `odd`, which is gone; it keeps running the old version until you change it");
    let r = saved(&mut cb, "main", "fn odd(n: Int): Bool { n > 0 }").await;
    gives(&r, &["+ odd", "> even"], &[]);
    replays(&mut cb, "main").await;
}

/// Of functions that call each other only those stay behind that don't fit.
#[tokio::test]
async fn of_functions_that_call_each_other_the_others_go_on() {
    let mut cb = fresh().await;
    let start = "fn most(): Int { 9 }
fn step(): Int { 1 }
fn first(n: Int): Int { if n < 1 { 0 } else { second(n) } }
fn second(n: Int): Int { if n < most() { third(n) } else { 9 } }
fn third(n: Int): Int { first(n - step()) }";
    saved(&mut cb, "main", start).await;
    let r = saved(&mut cb, "main", "fn most(): Text { \"9\" }\nfn step(): Int { 2 }").await;
    gives(&r, &["~ most", "~ step", "> third", "> first"], &["second"]);
    let r = saved(&mut cb, "main", "fn most(): Int { 8 }").await;
    gives(&r, &["~ most", "> first", "> second", "> third"], &[]);
    replays(&mut cb, "main").await;
}

/// What was tried and doesn't do leaves nothing in the store.
#[tokio::test]
async fn a_try_that_fails_leaves_nothing_behind() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    let start = "type Money = { cents: Int }\nfn price(): Money { Money { cents: 5 } }\nfn note(): Text { \"a\" }\nfn label(): Text { note() ++ Int.toText(price().cents) }";
    saved(&mut cb, "main", start).await;
    saved(&mut cb, "main", "type Money = { cents: Text }").await;
    let definitions = async || store.list("defs/").await.unwrap().len();
    let before = definitions().await;
    // `price` fits again, and `label` would not.
    let r = saved(&mut cb, "main", "opaque type Money = { cents: Int } for price").await;
    gives(&r, &["~ Money"], &["price"]);
    assert_eq!(definitions().await, before + 1);
}

/// Code that is fine itself, and only waits for something else to follow, says so. So does the error
/// of new code that something else is too old for.
#[tokio::test]
async fn it_says_what_is_waited_for() {
    let mut cb = fresh().await;
    let start = "type User = { name: Text, key: Text }
type Page = { of: User }
table users: Table<Text, User>
impl Order<User> { fn compare(a: User, b: User): Ordering { Order.compare(a.name, b.name) } }
fn made(): User { User { name: \"ann\", key: \"k\" } }
fn hi(): Text { \"hi \" }
fn label(u: User): Text { u.name }
fn page(u: User): Text { hi() ++ label(u) ++ u.key }
fn both(): Text { page(made()) }
fn add(u: User): Unit / {Db} { Table.put(users, u.key, u) }
fn less(u: User): Bool { made() < u }
fn own(u: User): Text { label(u) ++ u.name }";
    saved(&mut cb, "main", start).await;
    let next = "type User = { nick: Text, key: Text, as: fn(Text) -> Text }\nfn made(): User { User { nick: \"ann\", key: \"k\", as: fn(t) => t } }";
    let r = cb.edit("main", &source(next)).await.unwrap();
    let says = |n: &str| r.todos.iter().find(|t| t.name == n).unwrap_or_else(|| panic!("{n} is no to-do")).error.as_str();
    assert_eq!(says("page"), "it uses `label`, which has to follow first");
    assert_eq!(says("both"), "it uses `page`, which has to follow first");
    assert_eq!(says("add"), "it uses `users`, which has to follow first");
    assert_eq!(says("less"), "it uses `Order.User`, which has to follow first");
    // What is wrong with it itself comes first.
    assert_eq!(says("label"), "`User` has no field `name` (line 7, col 29)");
    assert_eq!(says("own"), "`User` has no field `name` (line 12, col 39)");

    let refused = async |cb: &mut Codebase, src: &str| {
        let e = cb.edit("main", &source(src)).await.unwrap_err().to_json();
        let one = e["errors"][0].as_object().cloned().unwrap_or_default();
        let texts = |k: &str| {
            one.get(k).and_then(Value::as_array).into_iter().flatten().map(|x| x["message"].as_str().or(x.as_str()).unwrap().to_string()).collect::<Vec<_>>()
        };
        (
            one["id"].as_str().unwrap().to_string(),
            one["message"].as_str().unwrap().to_string(),
            one["label"].as_str().unwrap().to_string(),
            texts("notes"),
            texts("help"),
        )
    };
    let (id, message, label, notes, help) = refused(&mut cb, "fn again(u: User): Text { page(u) }").await;
    assert_eq!((&*id, &*message), ("S0507", "`again` uses `page`, which is still on its old version"));
    assert_eq!(label, "`page` is for an older version of `User`");
    let own = "does not check with what it uses by now";
    assert_eq!(notes[0], format!("`page` {own}: it uses `label`, which has to follow first"));
    assert!(notes[1].starts_with(&format!("`label` {own}: `User` has no field `name`")), "{notes:?}");
    assert_eq!(help, ["change `label` in the same edit, or save `again` after it"]);
    // In an edit that moves something else they use, or leaves them behind once more, too.
    for with in ["fn hi(): Text { \"hello \" }", "type User = { nick: Text, key: Text }"] {
        let (id, message, _, _, help) = refused(&mut cb, &format!("{with}\nfn again(u: User): Text {{ page(u) }}")).await;
        assert_eq!((&*id, &*message), ("S0507", "`again` uses `page`, which is still on its old version"), "{with}");
        assert_eq!(help, ["change `label` in the same edit, or save `again` after it"], "{with}");
    }
}

/// A function can't take the place of a type, whatever it gives, nor a type that of a function. What
/// was written with such a name stays on what that held, and goes on when it holds one again.
#[tokio::test]
async fn it_says_which_name_holds_another_sort_of_thing() {
    let user = "fn user(run: Text): Bool / {Workflows} { Workflows.signal(run, thing, 1) }";
    let sorts = [
        ("a type", "type thing = { n: Int }", "fn user(x: thing): Int { x.n }\ntype User = { x: thing }\ntable users: Table<Int, thing>"),
        ("a signal", "signal thing: Int", user),
        ("a table", "table thing: Table<Int, Text>", "fn user(): Option<Text> / {Db<thing>} { Table.get(thing, 1) }"),
        ("a function", "fn thing(): Int { 1 }", "fn user(): Int { thing() }"),
    ];
    for (was, old, users) in sorts {
        for (now, new, _) in sorts {
            // One type for another is for the checker to say.
            if now == was || [was, now] == ["a type", "a signal"] || [was, now] == ["a signal", "a type"] {
                continue;
            }
            let says = |r: &EditResult| {
                let mut names: Vec<&str> = r.todos.iter().map(|t| t.name.as_str()).collect();
                names.sort_unstable();
                assert_eq!(names, if was == "a type" { vec!["User", "user", "users"] } else { vec!["user"] }, "{was}, {now}");
                r.todos.iter().for_each(|t| assert_eq!(t.error, format!("`thing` is {now} now, not {was}"), "{}", t.name));
            };
            let mut cb = fresh().await;
            saved(&mut cb, "main", old).await;
            cb.fork("main", "side").await.unwrap();
            saved(&mut cb, "main", users).await;
            let start = ns_of(&mut cb, "main").await;
            cb.fork("main", "other").await.unwrap();

            says(&saved(&mut cb, "main", new).await);
            assert!(saved(&mut cb, "main", old).await.todos.is_empty());
            assert_eq!(ns_of(&mut cb, "main").await, start);

            saved(&mut cb, "side", new).await;
            says(&cb.merge("side", "other", "agent:a").await.unwrap());
            assert!(saved(&mut cb, "other", old).await.todos.is_empty());
            assert_eq!(ns_of(&mut cb, "other").await, start);
        }
    }
}

#[tokio::test]
async fn it_says_that_what_it_waits_for_is_gone() {
    let mut cb = fresh().await;
    saved(&mut cb, "main", "type Row = { n: Int }\ntable rows: Table<Int, Row>\nfn load(): Option<Row> / {Db<rows>} { Table.get(rows, 1) }").await;
    gives(&saved(&mut cb, "main", "type Row = { n: Text }\ntable rows: Table<Text, Row>").await, &["~ Row", "~ rows"], &["load"]);
    let r = deleted(&mut cb, "rows").await;
    gives(&r, &["- rows"], &["load"]);
    assert_eq!(r.todos[0].error, "uses `rows`, which is gone; it keeps running the old version until you change it");
}
