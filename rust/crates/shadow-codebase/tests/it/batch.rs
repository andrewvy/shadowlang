//! What an edit writes is checked against what the definitions it calls have become, in any order.

use shadow_codebase::{Codebase, EditRequest, EditResult, Env};
use shadow_core::ast::{Def, ExprKind, TermDef};
use shadow_lang::core::map_expr;
use shadow_lang::lint::{Level, LintConfig};
use shadow_lang::typecheck::check_term;
use shadow_store::MemoryStore;
use std::sync::Arc;

pub(crate) async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

/// Save `src`. The error of an edit that is refused comes as JSON (message, label, notes, help).
pub(crate) async fn edit(cb: &mut Codebase, src: &str) -> Result<EditResult, String> {
    // What is written by chance may never end. It is only checked here, not run.
    let lints = LintConfig { levels: Some([("endless_recursion".to_string(), Level::Allow)].into()), allow: None };
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), lints: Some(lints), ..Default::default() };
    cb.edit("main", &req).await.map_err(|e| e.to_json().to_string())
}

pub(crate) async fn saved(cb: &mut Codebase, src: &str) -> EditResult {
    let r = edit(cb, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"));
    holds(cb, src).await;
    r
}

/// Check everything on the branch again, as it is stored: each definition has to fit the versions
/// it calls, and to say the same about what it logs.
pub(crate) async fn holds(cb: &mut Codebase, src: &str) {
    let (b, _) = cb.get_branch("main").await.unwrap().unwrap();
    let ns = cb.get_ns(&b.ns).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let (pending, tables) = Default::default();
    let env = Env::new(cb, &ns, &pending, &tables);
    let naming = cb.naming(&ns);
    for (n, h) in &ns {
        let def = cb.def(h);
        let Some(t) = def.as_term() else { continue };
        // What was left on an older version of a type goes by the impls for that.
        let mut with = ns.clone();
        if ns.written().contains_key(n) {
            let used = cb.refers(&naming, n, h).into_iter().map(|(x, _)| x);
            with.extend(used.filter(|x| cb.def(x).as_term().is_some_and(|d| d.impl_.is_some()) && !ns.values().any(|now| now == x)).map(|x| (x.clone(), x)));
        }
        let older = Env::new(cb, &with, &pending, &tables);
        let env = if with.len() > ns.len() { &older } else { &env };
        let mut d = TermDef::clone(t);
        if let Some((cycle, _)) = h.split_once('.') {
            d.body = map_expr(d.body, &mut |mut e| {
                if let ExprKind::CRef { i, d } = &e.k {
                    e.k = ExprKind::Ref { h: format!("{cycle}.{i}"), d: d.clone() };
                }
                e
            });
        }
        match check_term(n, &d, matches!(&*def, Def::Test(_)), env) {
            Ok(r) => assert_eq!(r.def.labels, t.labels, "`{n}` after\n{src}"),
            Err(e) => panic!("`{n}` after\n{src}\n{}", e.message()),
        }
    }
}

async fn refused(cb: &mut Codebase, src: &str) -> String {
    match edit(cb, src).await {
        Ok(_) => panic!("expected this to be refused:\n{src}"),
        Err(e) => e,
    }
}

/// What an edit leaves on the old version, and whether the reason is `why`.
fn todos<'a>(r: &'a EditResult, why: &str) -> Vec<(&'a str, bool)> {
    r.todos.iter().map(|t| (t.name.as_str(), t.error.contains(why))).collect()
}

/// The hash each of these names has now.
pub(crate) async fn hashes(cb: &mut Codebase, names: &[&str]) -> Vec<String> {
    let (b, _) = cb.get_branch("main").await.unwrap().unwrap();
    let ns = cb.get_ns(&b.ns).await.unwrap();
    names.iter().map(|n| ns[*n].clone()).collect()
}

/// Every order of `parts`.
fn orders<'a>(parts: &[&'a str]) -> Vec<Vec<&'a str>> {
    if parts.is_empty() {
        return vec![vec![]];
    }
    let mut out = vec![];
    for i in 0..parts.len() {
        let mut rest = parts.to_vec();
        let first = rest.remove(i);
        out.extend(orders(&rest).into_iter().map(|mut o| {
            o.insert(0, first);
            o
        }));
    }
    out
}

#[tokio::test]
async fn new_code_fits_the_version_it_will_call() {
    let mut cb = codebase().await;
    saved(
        &mut cb,
        "type P = { x: Int }
type Hook = { run: fn() -> Unit }
trait Size<a> { fn size(x: a): Int }
type Q = { n: Int }
impl Size<Q> { fn size(q: Q): Int { q.n } }
fn xOf(p: P): Int { p.x }
fn fire(h: Hook): Unit { h.run() }
fn count(ps: List<P>): Int { List.length(ps) + List.fold(ps, 0, fn(n, p) => n + p.x) }
fn total(): Int { xOf(P { x: 1 }) }",
    )
    .await;
    for (src, uses, old) in [
        // A value of the new type.
        ("type P = { x: Text }\nfn go(): Int { xOf(P { x: \"a\" }) }", "`go` uses `xOf`, which stays on its old version", "`xOf` does not check"),
        // A function that performs more than the old version's type says.
        (
            "type Hook = { run: fn() -> Unit / {Db} }\nfn go(): Unit { fire(Hook { run: fn() => Db.put(\"k\", \"v\") }) }",
            "`go` uses `fire`, which stays on its old version",
            "`fire` does not check",
        ),
        // An impl of the trait as it was.
        (
            "trait Size<a> { fn size(x: a): Text }\nfn go(): Text { Size.size(Q { n: 1 }) }",
            "`go` uses `Size.Q`, which stays on its old version",
            "`Size.Q` does not check",
        ),
        // Two at once, and a test.
        (
            "type P = { x: Text }\ntest go { let p = P { x: \"a\" }; xOf(p) + count([p]) == 1 }",
            "`go` uses `xOf` and `count`, which stay on their old versions",
            "`count` does not check with the rest of this edit: mismatched types, expected `Int`, found `Text`",
        ),
    ] {
        let e = refused(&mut cb, src).await;
        assert!(e.contains("\"S0507\"") && e.contains(uses) && e.contains(old), "{src}\n{e}");
    }
    // Nothing the old version's type has to do with the change: the new code runs the old one.
    let r = saved(&mut cb, "type P = { x: Text }\nfn go(): Int { total() }").await;
    assert_eq!(todos(&r, "mismatched types"), [("count", true), ("total", true), ("xOf", true)], "{r:?}");
    // With the definition it calls changed too, the new code is fine.
    saved(
        &mut cb,
        "type Hook = { run: fn() -> Unit / {Db} }\nfn fire(h: Hook): Unit / {Db} { h.run() }\nfn go(): Unit / {Db} { fire(Hook { run: fn() => () }) }",
    )
    .await;
}

#[tokio::test]
async fn a_types_own_impl_never_gives_way_to_the_built_in_one() {
    let mut cb = codebase().await;
    saved(
        &mut cb,
        "type User = { name: Text, key: Text }
impl Show<User> { fn show(u: User): Text { u.name } }
fn made(): User { User { name: \"ann\", key: \"k\" } }
fn first(): Text { Show.show(made()) }
fn hello(u: User): Text { \"hello \" ++ Show.show(u) }
fn all(us: List<User>): Text { Show.show(us) }
type Team = { users: List<User>, name: Text }
fn team(t: Team): Text { Show.show(t) }
type Card = { user: User }
impl Show<Card> { fn show(_c: Card): Text { \"a card\" } }
type Desk = { cards: List<Card> }
fn desk(d: Desk): Text { Show.show(d) }",
    )
    .await;
    // The impl moves to the new type and `made` can't: `first` still gets an old user from it.
    let r = saved(&mut cb, "type User = { name: Text, key: Text, age: Int }").await;
    assert_eq!(todos(&r, "it uses `made`, which has to follow first"), [("first", true), ("made", false)], "{r:?}");

    // Now `made` moves, and the impl can't.
    let users = "fn made(): User { User { name: \"ann\", key: \"k\", age: 1 } }\nfn first(): Text { Show.show(made()) }";
    saved(&mut cb, users).await;
    let ty = "type User = { nick: Text, key: Text, age: Int }\nfn made(): User { User { nick: \"ann\", key: \"k\", age: 1 } }";
    let r = saved(&mut cb, ty).await;
    let why = "it uses `Show.User`, which has to follow first";
    let left = [("Show.User", false), ("all", true), ("first", true), ("hello", true), ("team", true)];
    assert_eq!(todos(&r, why), left, "`desk` shows no user\n{r:?}");
    for src in [
        "fn go(u: User): Text { Show.show(u) }",
        "type User = { nick: Text, key: Text }\nfn go(us: List<User>): Text { Show.show(us) }",
        "fn go(t: Team): Text { Show.show(t) }",
    ] {
        let e = refused(&mut cb, src).await;
        let old = "`Show.User` is for an older version of `User`";
        assert!(e.contains("\"S0507\"") && e.contains("`go` uses `Show.User`, which is still on its old version") && e.contains(old), "{src}\n{e}");
    }
    // With the impl written for the new type, all of it goes on.
    let shows = "impl Show<User> { fn show(u: User): Text { u.nick } }";
    let r = saved(&mut cb, &format!("{shows}\nfn go(u: User): Text {{ Show.show(u) }}\nfn first(): Text {{ Show.show(made()) }}")).await;
    assert_eq!(todos(&r, why), [], "{r:?}");
    let rest =
        "fn hello(u: User): Text { \"hello \" ++ Show.show(u) }\nfn all(us: List<User>): Text { Show.show(us) }\nfn team(t: Team): Text { Show.show(t) }";
    assert!(saved(&mut cb, rest).await.noop);
}

/// Code that writes a value as JSON doesn't fall back to the structure of its type either, though
/// such code says nothing of the types it writes.
#[tokio::test]
async fn a_types_own_json_never_gives_way_to_its_structure() {
    let mut cb = codebase().await;
    saved(
        &mut cb,
        "type User = { name: Text, key: Text }
impl Encode<User> { fn encode(u: User): Text { u.name } }
type Team = { users: List<User>, name: Text }
fn one(u: User): Text { Json.encode(u) }
fn team(t: Team): Response { Response.json(200, t) }
fn names(t: Team): Json { Json.from(t.name) }",
    )
    .await;
    // The impl can't move to the new type: what writes a user stays with it, and shows no key.
    let ty = "type User = { nick: Text, key: Text }";
    let r = saved(&mut cb, ty).await;
    assert_eq!(todos(&r, "it uses `Encode.User`, which has to follow first"), [("Encode.User", false), ("one", true), ("team", true)], "{r:?}");
    for src in ["fn go(u: User): Text { Json.encode(u) }", "fn go(t: Team): Response { Response.json(200, [t]) }"] {
        let e = refused(&mut cb, src).await;
        assert!(e.contains("\"S0507\"") && e.contains("`go` uses `Encode.User`, which is still on its old version"), "{src}\n{e}");
    }
    saved(&mut cb, "fn go(t: Team): Json { Json.from([t.name]) }").await;
    let r = saved(&mut cb, "impl Encode<User> { fn encode(u: User): Text { u.nick } }\nfn one(u: User): Text { Json.encode(u) }\nfn team(t: Team): Response { Response.json(200, t) }").await;
    assert_eq!(todos(&r, ""), [], "{r:?}");
}

/// Nor does a route go back to JSON for a type that is answered in a way of its own.
#[tokio::test]
async fn a_types_own_answer_never_gives_way_to_json() {
    let mut cb = codebase().await;
    saved(
        &mut cb,
        "type User = { name: Text, key: Text }
impl Respond<User> { fn respond(u: User): Response { Response.text(200, u.name) } }
type Team = { users: List<User> }
fn user(): User { User { name: \"ann\", key: \"k\" } }
fn one(_req: Request): Result<Option<User>, HttpError> { Ok(Some(user())) }
fn team(_req: Request): Team { Team { users: [user()] } }
fn atOne(): Router { Router.routes([Route.get(\"/one\", one)]) }
fn atTeam(): Router { Router.routes([Route.get(\"/team\", team)]) }
fn all(): Router { Router.merge(atOne(), atTeam()) }",
    )
    .await;
    let r = saved(&mut cb, "type User = { nick: Text, key: Text }\nfn user(): User { User { nick: \"ann\", key: \"k\" } }").await;
    // A team was answered as JSON before, and still is.
    assert_eq!(todos(&r, "it uses `Respond.User`, which has to follow first"), [("Respond.User", false), ("atOne", true)], "{r:?}");
    let route = "fn other(): Router { Router.routes([Route.get(\"/other\", one)]) }";
    let e = refused(&mut cb, route).await;
    assert!(e.contains("\"S0507\"") && e.contains("`other` uses `Respond.User`, which is still on its old version"), "{e}");
    saved(&mut cb, "fn other(): Router { Router.routes([Route.get(\"/other\", team)]) }").await;
    let impl_ = "impl Respond<User> { fn respond(u: User): Response { Response.text(200, u.nick) } }";
    let r = saved(&mut cb, &format!("{impl_}\n{route}\nfn atOne(): Router {{ Router.routes([Route.get(\"/one\", one)]) }}")).await;
    assert_eq!(todos(&r, ""), [], "{r:?}");
}

#[tokio::test]
async fn a_table_follows_its_row_type_only_to_rows_it_can_hold() {
    let mut cb = codebase().await;
    let login = "type Login = { name: Text, key: Text }";
    saved(&mut cb, &format!("{login}\ntable logins: Table<Text, Login>\nfn known(name: Text): Bool / {{Db}} {{ Option.isSome(Table.get(logins, name)) }}"))
        .await;
    let before = hashes(&mut cb, &["Login", "logins", "known"]).await;
    let add = "fn add(l: Login): Unit / {Db} { Table.put(logins, l.name, l) }";
    for (ty, why) in [
        (
            "type Login = { name: Text, key: Secret<Text> }",
            "rows are data, and Login holds a secret, which cannot be stored: keep the text that `Seal.seal` gives",
        ),
        ("type Login = { name: Text, key: fn() -> Text }", "rows are data, and Login holds a function, which cannot be stored"),
    ] {
        // New code can't take its rows for the new ones, and is told why.
        let e = refused(&mut cb, &format!("{ty}\n{add}")).await;
        assert!(e.contains("\"S0507\"") && e.contains("`add` uses `logins`, which stays on its old version") && e.contains(why), "{ty}\n{e}");
        let r = saved(&mut cb, ty).await;
        assert_eq!(todos(&r, why), [("logins", true)], "{r:?}");
        assert_eq!(hashes(&mut cb, &["logins", "known"]).await, before[1..]);
        saved(&mut cb, login).await;
        assert_eq!(hashes(&mut cb, &["Login", "logins", "known"]).await, before);
    }
    let r = saved(&mut cb, &format!("type Login = {{ name: Text, key: Text, at: Int }}\n{add}")).await;
    assert_eq!(todos(&r, ""), []);
    assert_ne!(hashes(&mut cb, &["logins"]).await, before[1..2]);
}

/// Numbers below a bound, the same ones in every run.
fn random(mut seed: u64) -> impl FnMut(usize) -> usize {
    move |n| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    }
}

/// Types whose field is a number or a text, and functions from one of them to another.
struct Shapes {
    text: Vec<bool>,
    /// The types each function takes and returns.
    sigs: Vec<(usize, usize)>,
    /// Functions that new code can't call: they are still for an earlier version of a type.
    behind: Vec<usize>,
}

impl Shapes {
    fn type_(&self, t: usize) -> String {
        format!("type T{t} = {{ v: {} }}", if self.text[t] { "Text" } else { "Int" })
    }
    /// A value of the type `t`, in a function that takes a `mine`.
    fn value(&self, rng: &mut impl FnMut(usize) -> usize, t: usize, mine: usize, depth: usize) -> String {
        let calls: Vec<usize> = (0..self.sigs.len()).filter(|f| self.sigs[*f].1 == t && !self.behind.contains(f)).collect();
        match rng(4) {
            0 if mine == t => "t".into(),
            1 | 2 if depth > 0 && !calls.is_empty() => {
                let f = calls[rng(calls.len())];
                format!("f{f}({})", self.value(rng, self.sigs[f].0, mine, depth - 1))
            }
            _ => format!("T{t} {{ v: {} }}", if self.text[t] { "\"a\"" } else { "1" }),
        }
    }
    /// A function that fits the types as they are now.
    fn function(&self, rng: &mut impl FnMut(usize) -> usize, f: usize) -> String {
        let (takes, returns) = self.sigs[f];
        let read = rng(self.text.len());
        let n = if self.text[read] { "Text.length(r.v)" } else { "r.v + 1" };
        let (r, x, y) = (self.value(rng, read, takes, 2), self.value(rng, returns, takes, 2), self.value(rng, returns, takes, 1));
        format!("fn f{f}(t: T{takes}): T{returns} {{ let r = {r}; if {n} > 1 {{ {x} }} else {{ {y} }} }}")
    }
}

#[tokio::test]
async fn whatever_an_edit_changes_the_rest_still_fits() {
    let mut rng = random(11);
    let (mut fine, mut left, mut not) = (0, 0, 0);
    for _ in 0..60 {
        let mut p = Shapes { text: (0..3).map(|_| rng(2) == 0).collect(), sigs: (0..7).map(|_| (rng(3), rng(3))).collect(), behind: vec![] };
        let mut cb = codebase().await;
        let all: Vec<String> = (0..3).map(|t| p.type_(t)).chain((0..7).map(|f| p.function(&mut rng, f))).collect();
        saved(&mut cb, &all.join("\n")).await;
        for _ in 0..5 {
            let (before, behind) = (p.text.clone(), p.behind.clone());
            let types: Vec<usize> = (0..3).filter(|_| rng(3) == 0).collect();
            let functions: Vec<usize> = (0..7).filter(|_| rng(4) == 0).collect();
            types.iter().for_each(|t| p.text[*t] ^= true);
            p.behind.retain(|f| !functions.contains(f));
            let types: Vec<String> = types.iter().map(|t| p.type_(*t)).collect();
            let news: Vec<String> = types.iter().cloned().chain(functions.iter().map(|f| p.function(&mut rng, *f))).collect();
            let src = news.join("\n");
            match edit(&mut cb, &src).await {
                Ok(r) => {
                    holds(&mut cb, &src).await;
                    p.behind.extend(r.todos.iter().map(|t| t.name[1..].parse::<usize>().unwrap()));
                    if r.todos.is_empty() { fine += 1 } else { left += 1 }
                }
                // The new code fits the new types, so all that can be wrong is what it calls.
                Err(e) => {
                    let ids: Vec<&str> = e.split("\"id\":\"").skip(1).map(|x| &x[..5]).collect();
                    assert!(!ids.is_empty() && ids.iter().all(|id| *id == "S0507"), "{src}\n{e}");
                    (p.text, p.behind) = (before, behind);
                    not += 1;
                }
            }
        }
    }
    assert!(fine > 40 && left > 40 && not > 40, "{fine} edits move everything, {left} leave something behind and {not} are refused");
}

const USER: &str = "type User = { id: Text, email: Text @Personal }";

/// Save `parts` in every order in one edit, and one by one in the order given (callees first).
async fn in_any_order(parts: &[&str], names: &[&str]) -> Result<(), String> {
    let mut one = codebase().await;
    let mut out = edit(&mut one, USER).await.map(|_| ());
    for p in parts {
        out = out.and(edit(&mut one, p).await.map(|_| ()));
    }
    for order in orders(parts) {
        let src = format!("{USER}\n{}", order.join("\n"));
        let mut cb = codebase().await;
        match (&out, edit(&mut cb, &src).await) {
            (Ok(()), Ok(_)) => assert_eq!(hashes(&mut cb, names).await, hashes(&mut one, names).await, "{src}"),
            (Err(_), Err(_)) => {}
            (out, now) => panic!("{src}\none by one: {out:?}\ntogether: {now:?}"),
        }
    }
    out
}

#[tokio::test]
async fn what_a_function_logs_is_known_wherever_it_is_written() {
    let note = "fn note(t: Text): Unit / {Log} { Log.info(t) }";
    let e = in_any_order(&[note, "fn go(u: User): Unit / {Log} { note(u.email); () }"], &[]).await.unwrap_err();
    assert!(e.contains("\"S0340\"") && e.contains("personal data reaches `note`, which logs or publishes its parameter 1"), "{e}");
    let pass = "fn pass(n: Int, t: Text): Unit / {Log} { note(\"${n}\"); note(t) }";
    let e = in_any_order(&[note, pass, "fn go(u: User): Unit / {Log} { pass(1, u.email); () }"], &[]).await.unwrap_err();
    assert!(e.contains("`pass`, which logs or publishes its parameter 2"), "{e}");
    // An id is fine, and so is a function that only looks at its parameter.
    let long = "fn long(t: Text): Bool { Text.length(t) > 10 }";
    let log = "fn log(t: Text): Unit / {Log} { Log.info(\"long: ${long(t)}\") }";
    in_any_order(&[long, log, "fn go(u: User): Unit / {Log} { log(u.email); () }"], &["long", "log", "go"]).await.unwrap();
    let labelled = "fn taken(t: Text @Personal): Bool { long(t) }";
    in_any_order(&[long, labelled, "fn go(u: User): Bool { taken(u.email) }"], &["long", "taken", "go"]).await.unwrap();
}

#[tokio::test]
async fn what_a_function_logs_is_known_through_recursion() {
    for (src, says) in [
        // `b` is logged after one turn.
        (
            "fn swap(a: Text, b: Text, n: Int): Unit / {Log} { if n == 0 { Log.info(a) } else { swap(b, a, n - 1) } }\nfn go(u: User): Unit / {Log} { swap(\"\", u.email, 1); () }",
            "`swap`, which logs or publishes its parameter 2",
        ),
        (
            "fn go(u: User): Unit / {Log} { swap(\"\", u.email, 1); () }\nfn swap(a: Text, b: Text, n: Int): Unit / {Log} { if n == 0 { Log.info(a) } else { swap(b, a, n - 1) } }",
            "`swap`, which logs or publishes its parameter 2",
        ),
        // `ping` only logs through `pong`.
        (
            "fn go(u: User): Unit / {Log} { ping(u.email, 1); () }\nfn ping(t: Text, n: Int): Unit / {Log} { if n == 0 { () } else { pong(t, n - 1) } }\nfn pong(t: Text, n: Int): Unit / {Log} { if n == 0 { Log.info(t) } else { ping(t, n - 1) } }",
            "`ping`, which logs or publishes its parameter 1",
        ),
        // A cycle that gets personal data itself.
        (
            "fn walk(u: User, n: Int): Unit / {Log} { if n == 0 { () } else { say(u, u.email, n - 1) } }\nfn say(u: User, t: Text, n: Int): Unit / {Log} { Log.info(t); walk(u, n) }",
            "`say`, which logs or publishes its parameter 2",
        ),
    ] {
        let mut cb = codebase().await;
        let e = refused(&mut cb, &format!("{USER}\n{src}")).await;
        assert!(e.contains("\"S0340\"") && e.contains(says), "{src}\n{e}");
    }
    // `f` calls `g` for a word that has nothing to do with `t`.
    let mut cb = codebase().await;
    let word = "fn f(t: Text, n: Int): Text / {Log} { if n == 0 { \"\" } else { Log.info(g(t, n - 1)); \"\" } }\nfn g(t: Text, n: Int): Text / {Log} { f(t, n); \"word\" }";
    saved(&mut cb, &format!("{USER}\n{word}\nfn go(u: User): Unit / {{Log}} {{ f(u.email, 1); () }}")).await;
    // `b` logs what `a` returns, and that is always a word. So neither logs what it gets.
    let turns = "fn a(t: Text, u: Text, n: Int): Text / {Log} { if n == 0 { c(t, n) } else { b(u); c(t, n) } }
fn b(x: Text): Text / {Log} { Log.info(a(x, \"\", 2)); \"\" }
fn c(t: Text, n: Int): Text / {Log} { if n > 5 { a(\"\", \"\", n - 1); \"c\" } else { \"c\" } }";
    let mut cb = codebase().await;
    saved(&mut cb, &format!("{USER}\nfn go(u: User): Unit / {{Log}} {{ b(u.email); () }}\n{turns}")).await;
}

/// Functions that call each other and themselves, log some of what they get and return some of it.
fn random_functions(rng: &mut impl FnMut(usize) -> usize) -> Vec<(String, Vec<usize>)> {
    let all = 2 + rng(4);
    let mut one = |_| {
        let mut calls = vec![];
        let mut text = |rng: &mut dyn FnMut(usize) -> usize| match rng(8) {
            0 | 1 => "a".into(),
            2 | 3 => "b".into(),
            4 => "\"x\"".into(),
            _ => {
                let f = rng(all);
                calls.push(f);
                let arg = |r: usize| ["a", "b", "\"y\""][r];
                format!("f{f}({}, {}, n - 1)", arg(rng(3)), arg(rng(3)))
            }
        };
        let logged: String = (0..rng(3)).map(|_| format!("Log.info({}); ", text(rng))).collect();
        let (x, y) = (text(rng), text(rng));
        (format!("{{ {logged}if n == 0 {{ {x} }} else {{ {y} }} }}"), calls)
    };
    (0..all).map(&mut one).enumerate().map(|(i, (body, calls))| (format!("fn f{i}(a: Text, b: Text, n: Int): Text / {{Log}} {body}"), calls)).collect()
}

#[tokio::test]
async fn any_order_and_any_split_come_to_the_same() {
    let mut rng = random(7);
    let (mut fine, mut not) = (0, 0);
    for _ in 0..150 {
        let fs = random_functions(&mut rng);
        let names: Vec<String> = (0..fs.len()).map(|i| format!("f{i}")).collect();
        let names: Vec<&str> = names.iter().map(|n| n.as_str()).collect();
        // Which functions each one reaches: the ones that reach each other are saved together.
        let mut reach: Vec<Vec<bool>> = fs.iter().map(|(_, calls)| (0..fs.len()).map(|j| calls.contains(&j)).collect()).collect();
        for k in 0..fs.len() {
            for i in 0..fs.len() {
                for j in 0..fs.len() {
                    reach[i][j] |= reach[i][k] && reach[k][j];
                }
            }
        }
        let go = format!("fn go(u: User): Text / {{Log}} {{ f{}(u.email, \"\", 3); \"\" }}", rng(fs.len()));
        let mut one = codebase().await;
        saved(&mut one, USER).await;
        let mut left: Vec<usize> = (0..fs.len()).collect();
        while let Some(&i) = left.iter().find(|&&i| left.iter().all(|&j| !reach[i][j] || i == j || reach[j][i])) {
            let (now, rest): (Vec<usize>, Vec<usize>) = left.iter().partition(|&&j| i == j || (reach[i][j] && reach[j][i]));
            saved(&mut one, &now.iter().map(|&j| fs[j].0.as_str()).collect::<Vec<_>>().join("\n")).await;
            left = rest;
        }
        let split = hashes(&mut one, &names).await;
        let refused = edit(&mut one, &go).await.is_err();
        let mut all: Vec<&str> = fs.iter().map(|(src, _)| src.as_str()).chain([USER, &go]).collect();
        for i in (1..all.len()).rev() {
            all.swap(i, rng(i + 1));
        }
        let src = all.join("\n");
        let mut cb = codebase().await;
        assert_eq!(edit(&mut cb, &src).await.is_err(), refused, "{src}");
        if refused {
            all.retain(|p| *p != go);
            saved(&mut cb, &all.join("\n")).await;
        }
        assert_eq!(hashes(&mut cb, &names).await, split, "{src}");
        if refused { not += 1 } else { fine += 1 }
    }
    assert!(fine > 20 && not > 20, "{fine} programs pass and {not} don't");
}

#[tokio::test]
async fn callers_learn_what_a_function_logs_now() {
    let quiet = "fn note(t: Text): Unit / {Log} { Log.info(\"${Text.length(t)}\") }";
    let loud = "fn note(t: Text): Unit / {Log} { Log.info(t) }";
    let callers = "fn go(u: User): Unit / {Log} { note(\"start\"); pass(u.email); () }\nfn pass(t: Text): Unit / {Log} { note(t) }";
    let says = "personal data reaches `pass`, which logs or publishes its parameter 1";
    // `go` reaches `note` on its own and through `pass`, which comes after it.
    let mut cb = codebase().await;
    saved(&mut cb, &format!("{USER}\n{callers}\n{quiet}")).await;
    let r = saved(&mut cb, loud).await;
    assert_eq!(todos(&r, says), [("go", true)]);
    // New code that calls a caller.
    let e = refused(&mut cb, &format!("{loud}\nfn new(u: User): Unit / {{Log}} {{ pass(u.email); () }}")).await;
    assert!(e.contains(says), "{e}");
    let mut cb = codebase().await;
    saved(&mut cb, &format!("{USER}\n{callers}\n{quiet}")).await;
    let e = refused(&mut cb, &format!("{loud}\nfn new(u: User): Unit / {{Log}} {{ pass(u.email); () }}")).await;
    assert!(e.contains(says), "{e}");
    // And the other way: the caller logged it before this edit, and does not now.
    let mut cb = codebase().await;
    saved(&mut cb, &format!("{USER}\nfn pass(t: Text): Unit / {{Log}} {{ note(t) }}\n{loud}")).await;
    saved(&mut cb, &format!("fn new(u: User): Unit / {{Log}} {{ pass(u.email); () }}\n{quiet}")).await;
}
