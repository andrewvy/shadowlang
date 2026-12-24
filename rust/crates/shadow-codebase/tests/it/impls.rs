//! All code comes to one impl of `Eq`, `Order` and `Hash` for a type: a `std.Map` filled in one
//! order can't be read in another. An impl that arrives after the code that needs it, by an edit
//! or a merge, moves that code; one that not all code could use is refused.

use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap};
use shadow_store::MemoryStore;
use std::sync::Arc;

const KEY: &str = "type Key = { name: Text, n: Int }";
const ORDER: &str = "impl Order<Key> { fn compare(a: Key, b: Key): Ordering { Order.compare(b.n, a.n) } }";
const CODE: &str = "fn first(a: Key, b: Key): Ordering { Order.compare(a, b) }
fn inList(a: Key, b: Key): Ordering { Order.compare([Some(a)], [Some(b)]) }
fn caller(a: Key): Ordering { first(a, a) }
fn other(a: Key): Text { Show.show(a) }";

async fn codebase(sources: &[&str]) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    for src in sources {
        saved(&mut cb, "main", src).await;
    }
    cb
}

/// Save `src` on `branch`: the error of an edit that is refused, as JSON (message, label, notes, help).
async fn edit(cb: &mut Codebase, branch: &str, src: &str) -> Result<EditResult, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit(branch, &req).await.map_err(|e| e.to_json().to_string())
}

async fn saved(cb: &mut Codebase, branch: &str, src: &str) -> EditResult {
    edit(cb, branch, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"))
}

async fn delete(cb: &mut Codebase, branch: &str, name: &str) {
    let req = EditRequest { deletes: vec![name.into()], author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit(branch, &req).await.unwrap();
}

async fn ns(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

/// The changes of `branch` applied from nothing give what it holds.
async fn replays(cb: &mut Codebase, branch: &str) {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_set(&ptr).await.unwrap().heads;
    let again = cb.materialize(&heads).await.unwrap();
    assert_eq!(cb.put_ns(&again), ptr.ns);
}

#[tokio::test]
async fn code_uses_the_impl_whichever_was_written_first() {
    let mut want = codebase(&[KEY, ORDER, CODE]).await;
    let want = ns(&mut want, "main").await;

    let mut cb = codebase(&[KEY, CODE]).await;
    let built_in = ns(&mut cb, "main").await;
    let r = saved(&mut cb, "main", ORDER).await;
    assert!(r.todos.is_empty());
    let now = ns(&mut cb, "main").await;
    for n in ["first", "inList", "caller"] {
        assert_ne!(built_in[n], now[n], "{n}");
    }
    assert_eq!(built_in["other"], now["other"]);
    assert_eq!(now, want);
    replays(&mut cb, "main").await;

    // In one edit with code that calls it, too.
    let mut cb = codebase(&[KEY, CODE]).await;
    saved(&mut cb, "main", &format!("{ORDER}\nfn caller(a: Key): Ordering {{ first(a, a) }}\nfn new(a: Key): Ordering {{ first(a, a) }}")).await;
    let now = ns(&mut cb, "main").await;
    assert_eq!((&now["first"], &now["caller"], &now["new"]), (&want["first"], &want["caller"], &want["caller"]));
}

#[tokio::test]
async fn code_about_a_type_that_holds_one_with_an_impl_uses_it_too() {
    let held = "type Holder = { key: Key, more: List<Int> }
fn held(a: Holder): Int { Hash.hash(a) }
fn generic<a: Order>(x: a): Ordering { Order.compare(x, x) }
fn inside(a: Holder): Ordering { generic(Some(a)) }";
    let mut want = codebase(&[KEY, ORDER, held]).await;
    let want = ns(&mut want, "main").await;

    let mut cb = codebase(&[KEY, held]).await;
    let before = ns(&mut cb, "main").await;
    let r = saved(&mut cb, "main", ORDER).await;
    assert!(r.todos.is_empty());
    let now = ns(&mut cb, "main").await;
    assert_ne!(before["inside"], now["inside"]);
    assert_eq!(now, want);
    replays(&mut cb, "main").await;

    // It moves with the impl, and then to one of the type itself.
    let r = saved(&mut cb, "main", "impl Order<Key> { fn compare(a: Key, b: Key): Ordering { Order.compare(a.n, b.n) } }").await;
    assert!(r.todos.is_empty());
    let other = ns(&mut cb, "main").await;
    assert_ne!(now["inside"], other["inside"]);
    let r = saved(&mut cb, "main", "impl Order<Holder> { fn compare(a: Holder, b: Holder): Ordering { Order.compare(a.key, b.key) } }").await;
    assert!(r.todos.is_empty());
    let last = ns(&mut cb, "main").await;
    assert_ne!(other["inside"], last["inside"]);
    for n in ["held", "generic"] {
        assert_eq!(before[n], last[n], "{n}");
    }
    replays(&mut cb, "main").await;

    // By a merge, too.
    for (here, there) in [(held, ORDER), (ORDER, held)] {
        let mut cb = codebase(&[KEY]).await;
        cb.fork("main", "x").await.unwrap();
        saved(&mut cb, "main", here).await;
        saved(&mut cb, "x", there).await;
        assert!(cb.merge("x", "main", "agent:a").await.unwrap().todos.is_empty());
        assert_eq!(ns(&mut cb, "main").await, want);
        replays(&mut cb, "main").await;
    }
}

#[tokio::test]
async fn a_merge_brings_code_and_impl_together() {
    let mut want = codebase(&[KEY, ORDER, CODE]).await;
    let want = ns(&mut want, "main").await;

    for (here, there) in [(CODE, ORDER), (ORDER, CODE)] {
        let mut cb = codebase(&[KEY]).await;
        cb.fork("main", "x").await.unwrap();
        saved(&mut cb, "main", here).await;
        saved(&mut cb, "x", there).await;
        let r = cb.merge("x", "main", "agent:a").await.unwrap();
        assert!(r.todos.is_empty());
        assert_eq!(ns(&mut cb, "main").await, want);
        replays(&mut cb, "main").await;
    }
}

#[tokio::test]
async fn code_that_meets_no_impl_any_more_goes_back_to_the_built_in_one() {
    let mut want = codebase(&[KEY, CODE]).await;
    let want = ns(&mut want, "main").await;

    // The impl is deleted where nothing used it, on one side or the other.
    for (deleted_on, code_on) in [("x", "main"), ("main", "x")] {
        let mut cb = codebase(&[KEY, ORDER]).await;
        cb.fork("main", "x").await.unwrap();
        delete(&mut cb, deleted_on, "Order.Key").await;
        saved(&mut cb, code_on, CODE).await;
        cb.merge("x", "main", "agent:a").await.unwrap();
        assert_eq!(ns(&mut cb, "main").await, want, "deleted on {deleted_on}");
        replays(&mut cb, "main").await;
    }
}

/// An impl that is deleted leaves its code with the built-in one, as if it had never been there.
/// Code that the impl uses itself goes by it too.
#[tokio::test]
async fn code_goes_by_the_built_in_impl_once_its_own_is_deleted() {
    let show = "impl Show<Key> { fn show(k: Key): Text { k.name } }";
    let tree = "type Tree = { name: Text, kids: List<Tree> }";
    let shown = "impl Show<Tree> { fn show(t: Tree): Text { t.name ++ all(t.kids) } }";
    let all = "fn all(ts: List<Tree>): Text { Text.join(List.map(ts, fn(t: Tree) => Show.show(t)), \", \") }";
    let mut want = codebase(&[KEY, CODE, tree, all]).await;
    let want = ns(&mut want, "main").await;

    let mut cb = codebase(&[KEY, ORDER, show, CODE, tree, &format!("{shown}\n{all}")]).await;
    for (name, code) in [("Order.Key", ["first", "inList", "caller"].as_slice()), ("Show.Key", &["other"]), ("Show.Tree", &["all"])] {
        let before = ns(&mut cb, "main").await;
        delete(&mut cb, "main", name).await;
        let after = ns(&mut cb, "main").await;
        for n in code {
            assert_ne!(before[*n], after[*n], "{n}");
        }
        replays(&mut cb, "main").await;
    }
    assert_eq!(ns(&mut cb, "main").await, want);
}

/// Code that was left on an older version of a type with its impl doesn't keep that from going, and
/// goes on by the built-in one then.
#[tokio::test]
async fn an_impl_left_on_an_older_version_of_its_type_can_be_deleted() {
    let user = "type User = { name: Text }";
    let show = "impl Show<User> { fn show(u: User): Text { u.name } }";
    let hello = "fn hello(u: User): Text { \"hello \" ++ Show.show(u) }";
    let mut cb = codebase(&[user, show, hello]).await;
    let user = "type User = { first: Text, last: Text }";
    let r = saved(&mut cb, "main", user).await;
    assert_eq!(r.todos.iter().map(|t| &t.name[..]).collect::<Vec<_>>(), ["Show.User", "hello"]);
    let e = edit(&mut cb, "main", hello).await.map(|_| ()).unwrap_err();
    assert!(e.contains("\"S0507\"") && e.contains("to go by the built-in one from now on, delete the old one: `shadow delete Show.User`"), "{e}");

    delete(&mut cb, "main", "Show.User").await;
    let mut want = codebase(&[user, hello]).await;
    assert_eq!(ns(&mut cb, "main").await["hello"], ns(&mut want, "main").await["hello"]);
    replays(&mut cb, "main").await;
}

/// Code doesn't say what an impl is called that has no name of its own, so it stays with one that
/// goes and comes back under another.
#[tokio::test]
async fn code_stays_with_an_impl_that_is_written_again_for_a_renamed_type() {
    let show = |ty: &str| format!("impl Show<{ty}> {{ fn show(k: {ty}): Text {{ k.name }} }}");
    let mut cb = codebase(&[KEY, &show("Key")]).await;
    cb.fork("main", "x").await.unwrap();
    saved(&mut cb, "x", "fn shown(k: Key): Text { Show.show(k) }").await;
    let before = ns(&mut cb, "main").await;
    delete(&mut cb, "main", "Show.Key").await;
    let rename = EditRequest { renames: vec![("Key".into(), "Name".into())], author: "agent:a".into(), ..Default::default() };
    cb.edit("main", &rename).await.unwrap();
    saved(&mut cb, "main", &show("Name")).await;
    assert_eq!(ns(&mut cb, "main").await["Show.Name"], before["Show.Key"]);
    for (from, into) in [("x", "main"), ("main", "x")] {
        let r = cb.merge(from, into, "agent:a").await.unwrap();
        assert!(r.todos.is_empty(), "{:?}", r.todos);
        assert!(ns(&mut cb, into).await.written().is_empty());
        replays(&mut cb, into).await;
    }
}

/// Code that writes plain data as JSON says nothing of the types it writes. It is found by the types
/// that it, and what it calls, are about.
#[tokio::test]
async fn code_that_writes_json_follows_the_types_own_encode() {
    let types = "type Point = { x: Int, y: Int }\ntype Path = { at: Point, more: List<Point> }";
    let own = "impl Encode<Point> { fn encode(p: Point): Text { Int.toText(p.x) ++ \",\" ++ Int.toText(p.y) } }";
    let code = "fn written(p: Point): Text { Json.encode(p) }
fn inPath(p: Path): Response { Response.json(200, [Some(p)]) }
fn start(): Path { Path { at: Point { x: 1, y: 2 }, more: [] } }
fn unnamed(): Json { Json.from(start()) }
fn passed(ps: List<Point>): List<Json> { List.map(ps, Json.from) }
fn generic<a: Encode>(x: a): Json { Json.from(x) }
fn throughGeneric(p: Point): Json { generic(p) }
fn caller(p: Point): Int { Text.length(written(p)) }
fn numbers(p: Point): Json { Json.from([p.x, p.y]) }
fn listed(xs: List<Int>): Text { Json.encode(xs) }
fn handler(_req: Request): Option<Path> { Some(start()) }
fn routes(): Router { Router.routes([Route.get(\"/\", handler)]) }";
    let moved = ["written", "inPath", "unnamed", "passed", "throughGeneric", "caller", "routes"];
    let stays = ["start", "generic", "numbers", "listed", "handler"];
    let again = "fn written(p: Point): Text { Json.encode(p) }";
    follows(types, ("Encode.Point", own), code, &moved, &stays, again).await;
}

/// A test goes through the routes that code has, and a promoted version through those with the impls
/// that are there by then.
#[tokio::test]
async fn code_that_names_a_handler_follows_what_answers_and_fills_it() {
    let types = "type Point = { x: Int, y: Int }\ntype Path = { at: Point }\ntype Ask = { n: Int }\ntype Caller = { name: Text }";
    let own = "impl Respond<Point> { fn respond(p: Point): Response { Response.text(200, Int.toText(p.x)) } }";
    let code = "fn one(_req: Request): Point { Point { x: 1, y: 2 } }
fn maybe(req: Request): Option<Point> { Some(one(req)) }
fn tried(req: Request): Result<Text, Point> { Err(one(req)) }
fn held(req: Request): Path { Path { at: one(req) } }
fn listed(req: Request): List<Point> { [one(req)] }
fn atOne(): Router { Router.routes([Route.get(\"/\", one)]) }
fn atMaybe(): Route { Route.get(\"/\", maybe) }
fn atTried(): Router { Router.fallback(Router.routes([]), tried) }
fn atHeld(): Route { Route.get(\"/\", held) }
fn atListed(): Route { Route.get(\"/\", listed) }
fn all(): Router { Router.merge(atOne(), atTried()) }";
    let moved = ["atOne", "atMaybe", "atTried", "all"];
    let stays = ["one", "maybe", "tried", "held", "listed", "atHeld", "atListed"];
    follows(types, ("Respond.Point", own), code, &moved, &stays, "fn atMaybe(): Route { Route.get(\"/\", maybe) }").await;

    let own = "impl Form<Ask> { fn fromForm(_j: Json): Result<Ask, Text> { Ok(Ask { n: 7 }) } }";
    let code = "fn asked(q: Query<Ask>): Int { q.value.n }
fn sent(f: FormBody<Ask>): Int { f.value.n }
fn body(b: Body<Ask>): Int { b.value.n }
fn read(req: Request): Result<Ask, HttpError> { Request.decodeQuery(req) }
fn atAsked(): Route { Route.get(\"/\", asked) }
fn atSent(): Route { Route.post(\"/\", sent) }
fn atBody(): Route { Route.post(\"/\", body) }";
    let again = "fn atAsked(): Route { Route.get(\"/\", asked) }";
    follows(types, ("Form.Ask", own), code, &["read", "atAsked", "atSent"], &["asked", "sent", "body", "atBody"], again).await;

    let own = "impl Extract<Caller> { fn extract(req: Request): Result<Caller, HttpError> { Ok(Caller { name: Request.path(req) }) } }";
    let code = "fn mine(c: Caller): Text { c.name }
fn guard(req: Request): Result<Caller, HttpError> { Ok(Caller { name: Request.path(req) }) }
fn atMine(): Route<Caller> { Route.get(\"/\", mine) }
fn guarded(): Route { Route.with(guard, Router.routes([atMine()])) }";
    follows(types, ("Extract.Caller", own), code, &["atMine", "guarded"], &["mine", "guard"], "fn atMine(): Route<Caller> { Route.get(\"/\", mine) }").await;
}

#[tokio::test]
async fn code_that_reads_a_form_follows_how_its_fields_are_read() {
    let types = "type Sort = Newest | Oldest
type Search = { q: Text, sort: Sort, then: Option<Sort> }
type Page = { number: Int }";
    let own = "impl Decode<Sort> { fn decode(j: Json): Result<Sort, Text> { match Json.text(j) { Some(\"new\") => Ok(Newest), _ => Ok(Oldest) } } }";
    let code = "fn read(req: Request): Result<Search, HttpError> { Request.decodeQuery(req) }
fn body(req: Request): Result<Search, HttpError> { Request.decode(req) }
fn find(q: Query<Search>): Text { q.value.q }
fn send(f: FormBody<Search>): Text { f.value.q }
fn atFind(): Route { Route.get(\"/\", find) }
fn atSend(): Route { Route.post(\"/\", send) }
fn page(req: Request): Result<Page, HttpError> { Request.decodeQuery(req) }";
    let again = "fn atFind(): Route { Route.get(\"/\", find) }";
    follows(types, ("Decode.Sort", own), code, &["read", "body", "atFind", "atSend"], &["find", "send", "page"], again).await;

    // The record's own way comes first, and then how its fields are read says nothing.
    let types = format!("{types}\nimpl Form<Search> {{ fn fromForm(_j: Json): Result<Search, Text> {{ Err(\"no\") }} }}");
    follows(&types, ("Decode.Sort", own), code, &["body"], &["read", "find", "send", "atFind", "atSend", "page"], again).await;

    // One that goes leaves the code that has no other way to read its field.
    let day = "opaque type Day = { n: Int } for Decode.Day, day.number\nfn day.number(d: Day): Int { d.n }";
    let own = "impl Decode<Day> { fn decode(j: Json): Result<Day, Text> { match Json.int(j) { Some(n) => Ok(Day { n: n }), None => Err(\"no day\") } } }";
    let code = "type On = { day: Day, or: Option<Day> }\nfn on(req: Request): Result<On, HttpError> { Request.decodeQuery(req) }";
    let mut cb = codebase(&[&format!("{day}\n{own}"), code]).await;
    let req = EditRequest { deletes: vec!["Decode.Day".into()], author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let e = cb.edit("main", &req).await.map(|_| ()).map_err(|e| e.to_json().to_string()).unwrap_err();
    assert!(e.contains("`Decode.Day` is still used, so nothing was deleted") && e.contains("on uses `Decode.Day`"), "{e}");
}

/// An impl can be for one use of a generic type alone. Code about another use goes by its structure
/// until an impl is for that one too.
#[tokio::test]
async fn code_follows_an_impl_that_comes_to_be_for_other_uses_of_its_type() {
    let types = "type Kind<a> = New | Used\ntype Held = { kind: Kind<Text>, n: Int }";
    let impls = |params: &str, of: &str| {
        format!(
            "impl{params} Order<Kind<{of}>> {{ fn compare(_a: Kind<{of}>, _b: Kind<{of}>): Ordering {{ Less }} }}
impl{params} Eq<Kind<{of}>> {{ fn eq(_a: Kind<{of}>, _b: Kind<{of}>): Bool {{ true }} }}
impl{params} Encode<Kind<{of}>> {{ fn encode(_k: Kind<{of}>): Text {{ \"a kind\" }} }}"
        )
    };
    let code = "fn first(a: Kind<Text>): Ordering { Order.compare(a, Used) }
fn number(a: Kind<Int>): Ordering { Order.compare(a, Used) }
fn held(a: Held): Ordering { Order.compare([a], []) }
fn same(a: Kind<Text>, b: Kind<Text>): Bool { a == b }
fn written(a: Held): Text { Json.encode(a) }
fn caller(a: Kind<Text>): Ordering { first(a) }
fn shown(a: Kind<Text>): Text { Show.show(a) }";
    let all = [impls("", "Int"), impls("", "Text"), impls("<a>", "a")];
    for (i, now) in all.iter().enumerate() {
        let mut want = codebase(&[types, now, code]).await;
        let want = ns(&mut want, "main").await;
        for before in all.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, b)| b) {
            let mut cb = codebase(&[types, before, code]).await;
            assert!(saved(&mut cb, "main", now).await.todos.is_empty());
            assert_eq!(ns(&mut cb, "main").await, want, "{before}\n{now}");
            replays(&mut cb, "main").await;
            // By a merge, too.
            for (here, there) in [(code, &now[..]), (now, code)] {
                let mut cb = codebase(&[types, before]).await;
                cb.fork("main", "x").await.unwrap();
                saved(&mut cb, "main", here).await;
                saved(&mut cb, "x", there).await;
                assert!(cb.merge("x", "main", "agent:a").await.unwrap().todos.is_empty());
                assert_eq!(ns(&mut cb, "main").await, want, "{before}\n{now}");
                replays(&mut cb, "main").await;
            }
        }
    }

    // Code about every use can't tell whether an impl for one is meant. It goes on once that is for all.
    let wide = "fn wide<a: Order>(x: Kind<a>): Ordering { Order.compare(x, Used) }";
    let mut want = codebase(&[types, &all[2], wide]).await;
    let mut cb = codebase(&[types, wide]).await;
    let todos = saved(&mut cb, "main", &all[0]).await.todos;
    assert!(todos.len() == 1 && todos[0].name == "wide", "{todos:?}");
    assert!(saved(&mut cb, "main", &all[2]).await.todos.is_empty());
    assert_eq!(ns(&mut cb, "main").await["wide"], ns(&mut want, "main").await["wide"]);
}

#[tokio::test]
async fn what_can_no_longer_be_compared_leaves_its_code_as_a_todo() {
    let types = "type Key = { of: Int }
type Box<a> = { v: a }
opaque type Token = { raw: Text } for token.of, Eq.Token
fn token.of(t: Text): Token { Token { raw: t } }
impl Eq<Token> { fn eq(a: Token, b: Token): Bool { a.raw == b.raw } }";
    let code = "fn keys(a: Key, b: Key): Bool { a == b }
fn boxed(a: Box<Key>, b: Box<Key>): Bool { [a] != [b] }
fn tokens(a: Token, b: Token): Bool { Some(a) == Some(b) }
fn other(a: Key): Key { a }";
    let left = |r: &EditResult| r.todos.iter().map(|t| (t.name.clone(), t.error.clone())).collect::<Vec<_>>();
    for (now, why) in [("Secret<Text>", "`Secret` is opaque, so it has no structural `Eq`"), ("fn(Int) -> Int", "`Key` has no `Eq`: it contains a function")] {
        let mut cb = codebase(&[types, code]).await;
        let before = ns(&mut cb, "main").await;
        let r = saved(&mut cb, "main", &format!("type Key = {{ of: {now} }}")).await;
        let todos = left(&r);
        assert_eq!(todos.iter().map(|(n, _)| &n[..]).collect::<Vec<_>>(), ["boxed", "keys"], "{todos:?}");
        assert!(todos.iter().all(|(_, e)| e.contains(why)), "{todos:?}");
        let after = ns(&mut cb, "main").await;
        assert_eq!((&before["keys"], &before["boxed"]), (&after["keys"], &after["boxed"]));
        replays(&mut cb, "main").await;
    }
    // An opaque type's `Eq` stays as long as code compares with it.
    let mut cb = codebase(&[types, code]).await;
    let req = EditRequest { deletes: vec!["Eq.Token".into()], author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let e = cb.edit("main", &req).await.map(|_| ()).map_err(|e| e.to_json().to_string()).unwrap_err();
    assert!(
        e.contains("`Eq.Token` is still used, so nothing was deleted")
            && e.contains("tokens uses `Eq.Token`")
            && e.contains("`tokens` doesn't check without `Eq.Token`"),
        "{e}"
    );
}

/// Code comes to the same whether the impl of a type was written before it, after it or on
/// another branch, and goes back when the impl is deleted. `moved` uses the impl and `stays` does
/// not; `again` is one of them, saved once more as it is.
async fn follows(types: &str, (name, own): (&str, &str), code: &str, moved: &[&str], stays: &[&str], again: &str) {
    let mut plain = codebase(&[types, code]).await;
    let plain = ns(&mut plain, "main").await;
    let mut want = codebase(&[types, own, code]).await;
    let want = ns(&mut want, "main").await;
    for n in moved {
        assert_ne!(plain[*n], want[*n], "{n}");
    }
    for n in stays {
        assert_eq!(plain[*n], want[*n], "{n}");
    }

    // It arrives after the code, and goes again.
    let mut cb = codebase(&[types, code]).await;
    let r = saved(&mut cb, "main", own).await;
    assert!(r.todos.is_empty());
    assert_eq!(ns(&mut cb, "main").await, want);
    let r = saved(&mut cb, "main", again).await;
    assert!(r.noop, "checked again, the code comes to the same");
    replays(&mut cb, "main").await;

    // One branch brings the impl, the other the code.
    for (here, there) in [(code, own), (own, code)] {
        let mut cb = codebase(&[types]).await;
        cb.fork("main", "x").await.unwrap();
        saved(&mut cb, "main", here).await;
        saved(&mut cb, "x", there).await;
        let r = cb.merge("x", "main", "agent:a").await.unwrap();
        assert!(r.todos.is_empty());
        assert_eq!(ns(&mut cb, "main").await, want);
        replays(&mut cb, "main").await;
    }
    // One deletes the impl where nothing used it, the other writes the code.
    let mut cb = codebase(&[types, own]).await;
    cb.fork("main", "x").await.unwrap();
    delete(&mut cb, "main", name).await;
    saved(&mut cb, "x", code).await;
    cb.merge("x", "main", "agent:a").await.unwrap();
    assert_eq!(ns(&mut cb, "main").await, plain);
    replays(&mut cb, "main").await;
}

const HOLDERS: &str = "type Key = { name: Text, n: Int }
type Holder = { key: Key, more: List<Key> }
type Box<a> = Empty | Full(a)";

#[tokio::test]
async fn code_that_compares_with_equals_follows_the_types_own_eq() {
    let own = "impl Eq<Key> { fn eq(a: Key, b: Key): Bool { a.n == b.n } }";
    let code = "fn same(a: Key, b: Key): Bool { a == b }
fn differ(a: Key, b: Key): Bool { !(a != b) }
fn start(n: Int): Holder { Holder { key: Key { name: \"a\", n: n }, more: [] } }
fn unnamed(): Bool { start(1) == start(2) }
fn inside(a: Holder, b: Holder): Bool { Some([a]) == Some([b]) }
fn boxed(a: Key, b: Key): Bool { Full(Some(a)) == Full(Some(b)) }
fn passed(a: Key, b: Key): Bool { let ask = fn(f: fn(Key, Key) -> Bool) => f(a, b); ask(fn(x, y) => x == y) }
fn generic<a: Eq>(x: a, y: a): Bool { [x] == [y] }
fn throughGeneric(a: Key, b: Key): Bool { generic(Full(a), Full(b)) }
fn listed(a: Key, xs: List<Key>): Bool { List.contains(xs, a) }
fn caller(a: Key): Bool { same(a, a) }
fn only(k: Key, xs: List<Key>): Bool { match xs == [k] { true => false, false => k.n == 1 } }
fn nothing(a: Option<Key>, xs: List<Key>): Bool { a == None && [] != xs }
fn numbers(a: Key, b: Key): Bool { [a.n] == [b.n] && a.name == b.name }
fn earlier(a: Key, b: Key): Bool { a < b }";
    let moved = ["same", "differ", "unnamed", "inside", "boxed", "passed", "throughGeneric", "listed", "caller", "only"];
    let stays = ["start", "generic", "nothing", "numbers", "earlier"];
    follows(HOLDERS, ("Eq.Key", own), code, &moved, &stays, "fn inside(a: Holder, b: Holder): Bool { Some([a]) == Some([b]) }").await;
}

#[tokio::test]
async fn code_that_shows_a_value_follows_the_types_own_show() {
    let own = "impl Show<Key> { fn show(k: Key): Text { k.name } }";
    let code = "fn one(k: Key): Text { Show.show(k) }
fn inside(h: Holder): Text { Show.show(Some(h)) }
fn boxed(k: Key): Text { Show.show(Full(k)) }
fn generic<a: Show>(x: a): Text { Show.show([x]) }
fn throughGeneric(k: Key): Text { generic(k) }
fn passed(ks: List<Key>): List<Text> { List.map(ks, fn(k) => Show.show(k)) }
fn caller(k: Key): Text { one(k) ++ \"!\" }
fn name(k: Key): Text { Show.show(k.name) }
fn less(a: Key, b: Key): Bool { a < b }";
    let moved = ["one", "inside", "boxed", "throughGeneric", "passed", "caller"];
    let stays = ["generic", "name", "less"];
    follows(HOLDERS, ("Show.Key", own), code, &moved, &stays, "fn inside(h: Holder): Text { Show.show(Some(h)) }").await;

    // The impl uses the function that it is for, which was there before it.
    let tree = "type Tree = { name: Text, kids: List<Tree> }";
    let own = "impl Show<Tree> { fn show(t: Tree): Text { t.name ++ all(t.kids) } }";
    let all = "fn all(ts: List<Tree>): Text { Text.join(List.map(ts, fn(t: Tree) => Show.show(t)), \", \") }";
    let mut want = codebase(&[tree, &format!("{own}\n{all}")]).await;
    let mut cb = codebase(&[tree, all]).await;
    assert!(saved(&mut cb, "main", own).await.todos.is_empty());
    assert_eq!(ns(&mut cb, "main").await, ns(&mut want, "main").await);
    replays(&mut cb, "main").await;
}

#[tokio::test]
async fn code_that_compares_with_less_than_follows_the_types_own_order() {
    let own = "impl Order<Key> { fn compare(a: Key, b: Key): Ordering { Order.compare(b.n, a.n) } }";
    let code = "fn less(a: Key, b: Key): Bool { a < b }
fn most(a: Key, b: Key): Bool { !(a <= b) && a > b && a >= b }
fn start(n: Int): Holder { Holder { key: Key { name: \"a\", n: n }, more: [] } }
fn unnamed(): Bool { start(1) < start(2) }
fn boxed(a: Key, b: Key): Bool { [Full(a)] < [Full(b)] }
fn generic<a: Order>(x: a, y: a): Bool { Some(x) < Some(y) }
fn throughGeneric(a: Key, b: Key): Bool { generic(a, b) }
fn sorted(xs: List<Key>): List<Key> { List.sort(xs) }
fn numbers(a: Key, b: Key): Bool { a.n < b.n && a.name < b.name && Some(a.n) < Some(b.n) }
fn same(a: Key, b: Key): Bool { a == b }";
    let moved = ["less", "most", "unnamed", "boxed", "throughGeneric", "sorted"];
    let stays = ["start", "generic", "numbers", "same"];
    follows(HOLDERS, ("Order.Key", own), code, &moved, &stays, "fn less(a: Key, b: Key): Bool { a < b }").await;
}

#[tokio::test]
async fn an_impl_for_some_uses_of_a_type_is_not_for_code_about_all_of_them() {
    let two = "type Two<a, b> = { l: a, r: b }
impl Order<Two<Text, Int>> { fn compare(x: Two<Text, Int>, y: Two<Text, Int>): Ordering { Order.compare(y.l, x.l) } }";
    let mut cb = codebase(&[two]).await;
    let e = edit(&mut cb, "main", "fn first<a: Order>(x: a, y: a): Ordering { Order.compare(Two { l: x, r: 1 }, Two { l: y, r: 1 }) }").await.unwrap_err();
    for part in ["S0324", "cannot tell which `Order` impl", "`Two<a, Int>` may be `Two<Text, Int>`, which has an impl of its own"] {
        assert!(e.contains(part), "wants {part}\ngot {e}");
    }
    for fine in [
        "fn texts(x: Text): Ordering { Order.compare(Two { l: x, r: 1 }, Two { l: x, r: 2 }) }",
        "fn ints(x: Int): Ordering { Order.compare(Two { l: x, r: 1 }, Two { l: x, r: 2 }) }",
        "fn never<a: Order>(x: a): Ordering { Order.compare(Two { l: x, r: \"\" }, Two { l: x, r: \"\" }) }",
        "fn passed<a>(x: a, using_: fn(Two<a, Int>, Two<a, Int>) -> Ordering): Ordering { using_(Two { l: x, r: 1 }, Two { l: x, r: 1 }) }",
    ] {
        saved(&mut cb, "main", fine).await;
    }

    // Code about all of them that was there before stays on the version it had, as a to-do.
    let mut cb =
        codebase(&["type Two<a, b> = { l: a, r: b }", "fn first<a: Order>(x: a): Ordering { Order.compare(Two { l: x, r: 1 }, Two { l: x, r: 1 }) }"]).await;
    let r = saved(&mut cb, "main", two.split_once('\n').unwrap().1).await;
    let todos: Vec<_> = r.todos.iter().map(|t| (t.name.as_str(), t.error.contains("cannot tell which"))).collect();
    assert_eq!(todos, [("first", true)]);
}

#[tokio::test]
async fn using_an_impl_for_one_call_is_not_for_an_opaque_type_that_is_made_with_it() {
    let bag = "opaque type Bag<k> = { items: List<k> } for bags.none, bags.with, bags.has, bags.count
fn bags.none<k>(): Bag<k> { Bag { items: [] } }
fn bags.with<k: Order>(b: Bag<k>, x: k): Bag<k> { Bag { items: List.sort(List.append(b.items, x)) } }
fn bags.has<k: Eq>(b: Bag<k>, x: k): Bool { List.contains(b.items, x) }
fn bags.count<k>(b: Bag<k>): Int { List.length(b.items) }
type Drawer<k> = { label: Text, bags: List<Bag<k>> }
fn drawers.fill<k: Order>(d: Drawer<k>, _x: k): Drawer<k> { d }
fn drawers.each<k: Order>(x: k, f: fn(Bag<k>) -> Bag<k>): Int { bags.count(f(bags.with(bags.none(), x))) }
fn larger<k: Order>(a: k, b: k): k { match Order.compare(a, b) { Less => b, _ => a } }
fn counted<k: Order>(x: k): Bag<Int> { bags.with(bags.none(), List.length([x])) }
fn labelled<k: Show>(b: Bag<k>, x: k): Text { Int.toText(bags.count(b)) ++ Show.show(x) }
impl downward: Order<Key> { fn compare(a: Key, b: Key): Ordering { Order.compare(b.n, a.n) } }
impl byName: Eq<Key> { fn eq(a: Key, b: Key): Bool { a.name == b.name } }
impl brief: Show<Key> { fn show(k: Key): Text { k.name } }";
    let mut cb = codebase(&[KEY, bag]).await;
    for (src, tr) in [
        ("fn f(b: Bag<Key>, k: Key): Bag<Key> { bags.with(b, k, using downward) }", "Order"),
        ("fn f(b: Bag<Key>, k: Key): Bool { bags.has(b, k, using byName) }", "Eq"),
        ("fn f(d: Drawer<Key>, k: Key): Drawer<Key> { drawers.fill(d, k, using downward) }", "Order"),
        ("fn f(k: Key): Int { drawers.each(k, fn(b) => b, using downward) }", "Order"),
    ] {
        let e = edit(&mut cb, "main", src).await.unwrap_err();
        for part in ["S0325".to_string(), format!("needs the `{tr}` that every `Bag` is made with"), "wrap it in a type that has another".into()] {
            assert!(e.contains(&part), "{src}\nwants {part}\ngot {e}");
        }
    }
    for fine in [
        "fn a(x: Key, y: Key): Key { larger(x, y, using downward) }",
        "fn b(x: Key): Bag<Int> { counted(x, using downward) }",
        "fn c(b: Bag<Key>, x: Key): Text { labelled(b, x, using brief) }",
        "fn d(xs: List<Key>): List<Key> { List.sort(xs, using downward) }",
    ] {
        saved(&mut cb, "main", fine).await;
    }
}
