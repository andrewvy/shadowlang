//! Edits follow the names code was written with. Names whose definitions have the same body
//! share one hash, so a hash can't say which of them a caller means: only the code written with
//! a name moves with it, and it reads back as it was written.

use shadow_codebase::{Called, Codebase, EditRequest, EditResult, NsMap, PatchOp};
use shadow_core::ast::{Expr, ExprKind};
use shadow_lang::core::walk_expr;
use shadow_store::MemoryStore;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

fn request() -> EditRequest {
    EditRequest { author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

fn source(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), ..request() }
}

fn rename(from: &str, to: &str) -> EditRequest {
    EditRequest { renames: vec![(from.into(), to.into())], ..request() }
}

async fn edit(cb: &mut Codebase, src: &str) -> EditResult {
    cb.edit("main", &source(src)).await.unwrap()
}

async fn ns_of(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

async fn ns(cb: &mut Codebase) -> NsMap {
    ns_of(cb, "main").await
}

async fn view(cb: &mut Codebase, name: &str) -> String {
    let n = ns(cb).await;
    cb.view(&n, name).await.unwrap()
}

async fn callers(cb: &mut Codebase, name: &str) -> Vec<String> {
    let n = ns(cb).await;
    cb.callers(&n, name).await.unwrap()
}

/// The names a definition's code calls, in order (every function here takes nothing).
fn calls(text: &str) -> Vec<String> {
    let body = &text[text.find('{').unwrap()..];
    let mut out = vec![];
    for (i, _) in body.match_indices("()") {
        let name = body[..i].rsplit(|c: char| !(c.is_alphanumeric() || c == '.' || c == '#')).next().unwrap();
        out.push(name.to_string());
    }
    out
}

/// What a function built from whole numbers, `+` and calls works out to.
fn value(cb: &Codebase, h: &str) -> i64 {
    let d = cb.def(h);
    let mut sum = 0;
    walk_expr(&d.as_term().unwrap().body, &mut |e: &Expr| match &e.k {
        ExprKind::Lit { v, .. } => sum += v.as_i64().unwrap(),
        ExprKind::Ref { h, .. } => sum += value(cb, h),
        _ => {}
    });
    sum
}

/// Each name an edit changed, with how.
fn ops(r: &EditResult) -> BTreeSet<String> {
    let one = |o: &PatchOp| match o {
        PatchOp::Add { name, .. } => format!("+ {name}"),
        PatchOp::Replace { name, .. } => format!("~ {name}"),
        PatchOp::Propagate { name, .. } => format!("> {name}"),
        PatchOp::Rename { from, to, .. } => format!("{from} -> {to}"),
        PatchOp::Delete { name, .. } => format!("- {name}"),
        PatchOp::Open { ty, by } => format!("+ {by} in {ty}"),
        PatchOp::Close { ty, by } => format!("- {by} in {ty}"),
    };
    r.ops.iter().map(one).collect()
}

fn set<const N: usize>(xs: [&str; N]) -> BTreeSet<String> {
    xs.map(str::to_string).into()
}

const LIMITS: &str = "fn pageSize(): Int { 20 }\nfn maxTags(): Int { 20 }\nfn links(): Int { 1 + pageSize() }\nfn tags(): Int { 2 + maxTags() }\n";

#[tokio::test]
async fn an_edit_moves_only_the_code_written_with_its_name() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    let n0 = ns(&mut cb).await;
    assert_eq!(n0["pageSize"], n0["maxTags"], "the same body is the same hash");
    assert_eq!(calls(&view(&mut cb, "links").await), ["pageSize"]);
    assert_eq!(calls(&view(&mut cb, "tags").await), ["maxTags"]);
    assert_eq!(callers(&mut cb, "pageSize").await, ["links"]);
    assert_eq!(callers(&mut cb, "maxTags").await, ["tags"]);
    // Asked for the hash itself: everyone who refers to it.
    let h = n0["maxTags"].clone();
    assert_eq!(callers(&mut cb, &h).await, ["links", "tags"]);
    assert_eq!(cb.deps(&n0, "tags").await.unwrap(), ["maxTags"]);

    let r = edit(&mut cb, "fn pageSize(): Int { 50 }").await;
    assert_eq!(ops(&r), set(["~ pageSize", "> links"]));
    let n1 = ns(&mut cb).await;
    assert_eq!(n1["tags"], n0["tags"]);
    assert_eq!((value(&cb, &n1["links"]), value(&cb, &n1["tags"])), (51, 22));

    let r = edit(&mut cb, "fn maxTags(): Int { 5 }").await;
    assert_eq!(ops(&r), set(["~ maxTags", "> tags"]));
    let n2 = ns(&mut cb).await;
    assert_eq!((value(&cb, &n2["links"]), value(&cb, &n2["tags"])), (51, 7));

    // The two come to the same body again, and part again.
    edit(&mut cb, "fn maxTags(): Int { 50 }").await;
    let r = edit(&mut cb, "fn pageSize(): Int { 9 }").await;
    assert_eq!(ops(&r), set(["~ pageSize", "> links"]));
    assert_eq!(calls(&view(&mut cb, "tags").await), ["maxTags"]);
}

#[tokio::test]
async fn code_that_calls_both_names_follows_each() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    edit(&mut cb, "fn both(): Int { maxTags() + pageSize() + maxTags() }").await;
    let n = ns(&mut cb).await;
    let kept = n.written().get("both").and_then(|w| w.get(&n["maxTags"])).cloned();
    assert_eq!(kept, Some(Called::Each(["maxTags", "pageSize", "maxTags"].map(str::to_string).into())));
    assert_eq!(calls(&view(&mut cb, "both").await), ["maxTags", "pageSize", "maxTags"]);
    assert_eq!(cb.deps(&n, "both").await.unwrap(), ["maxTags", "pageSize"]);
    assert_eq!(callers(&mut cb, "pageSize").await, ["both", "links"]);
    let r = edit(&mut cb, "fn maxTags(): Int { 5 }").await;
    assert_eq!(ops(&r), set(["~ maxTags", "> both", "> tags"]));
    let n = ns(&mut cb).await;
    assert_eq!(value(&cb, &n["both"]), 30);
    assert_eq!(calls(&view(&mut cb, "both").await), ["maxTags", "pageSize", "maxTags"]);
    assert!(n.written().is_empty(), "every name holds other code now: nothing is left to keep");
}

#[tokio::test]
async fn a_rename_takes_along_the_code_written_with_the_name() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    let r = cb.edit("main", &rename("maxTags", "tagLimit")).await.unwrap();
    assert_eq!(ops(&r), set(["maxTags -> tagLimit"]));
    assert_eq!(calls(&view(&mut cb, "tags").await), ["tagLimit"]);
    assert_eq!(calls(&view(&mut cb, "links").await), ["pageSize"]);
    // Sorted before the other name now, it is still only itself.
    cb.edit("main", &rename("tagLimit", "aLimit")).await.unwrap();
    assert_eq!(calls(&view(&mut cb, "links").await), ["pageSize"]);
    assert_eq!(calls(&view(&mut cb, "tags").await), ["aLimit"]);
    let r = edit(&mut cb, "fn aLimit(): Int { 5 }").await;
    assert_eq!(ops(&r), set(["~ aLimit", "> tags"]));
    // A name taken over in the edit that renames it: the old code goes along, the new is new.
    let req = EditRequest { renames: vec![("aLimit".into(), "oldLimit".into())], ..source("fn aLimit(): Int { 5 }\nfn news(): Int { aLimit() }") };
    let r = cb.edit("main", &req).await.unwrap();
    assert_eq!(ops(&r), set(["aLimit -> oldLimit", "+ aLimit", "+ news"]));
    assert_eq!(calls(&view(&mut cb, "tags").await), ["oldLimit"]);
    let r = edit(&mut cb, "fn aLimit(): Int { 6 }").await;
    assert_eq!(ops(&r), set(["~ aLimit", "> news"]));
}

#[tokio::test]
async fn a_name_in_use_is_not_deleted_for_another_with_its_body() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    let delete = |name: &str| EditRequest { deletes: vec![name.into()], ..request() };
    for (name, user) in [("maxTags", "tags"), ("pageSize", "links")] {
        let e = cb.edit("main", &delete(name)).await.unwrap_err();
        assert_eq!((e.message(), &e.notes[0]), (format!("`{name}` is still used, so nothing was deleted"), &format!("{user} uses `{name}`")));
        assert_eq!(e.help[0].message, format!("change `{user}` first, or delete it at the same time: `shadow delete {name} {user}`"));
    }
    // Code that calls the other name now: the change is to its text alone, and its hash stays.
    let before = ns(&mut cb).await;
    let r = edit(&mut cb, "fn tags(): Int { 2 + pageSize() }").await;
    assert!(!r.noop);
    assert_eq!(ops(&r), set(["~ tags"]));
    let after = ns(&mut cb).await;
    assert_eq!(after["tags"], before["tags"]);
    assert_eq!(calls(&view(&mut cb, "tags").await), ["pageSize"]);
    assert!(edit(&mut cb, "fn tags(): Int { 2 + pageSize() }").await.noop);
    let r = cb.edit("main", &delete("maxTags")).await.unwrap();
    assert_eq!(ops(&r), set(["- maxTags"]));
    let r = edit(&mut cb, "fn pageSize(): Int { 50 }").await;
    assert_eq!(ops(&r), set(["~ pageSize", "> links", "> tags"]));
}

#[tokio::test]
async fn code_left_on_an_old_version_follows_no_other_name_that_holds_it() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    // `tags` can't take the new type of `maxTags`: it stays on the old version, as a to-do.
    let r = edit(&mut cb, "fn maxTags(): Text { \"five\" }").await;
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["tags"]);
    let old = ns(&mut cb).await["pageSize"].clone();
    // `pageSize` holds that version too, and is not what `tags` was written with.
    let shown = calls(&view(&mut cb, "tags").await);
    assert!(shown.len() == 1 && shown[0].starts_with('#'), "{shown:?}");
    assert_eq!(callers(&mut cb, "pageSize").await, ["links"]);
    let r = edit(&mut cb, "fn pageSize(): Int { 50 }").await;
    assert_eq!(ops(&r), set(["~ pageSize", "> links"]));
    let n = ns(&mut cb).await;
    assert_eq!(value(&cb, &n["tags"]), 22);
    assert!(cb.def(&old).as_term().is_some());
    // Back to a number: the to-do follows its name again.
    let r = edit(&mut cb, "fn maxTags(): Int { 7 }").await;
    assert_eq!(ops(&r), set(["~ maxTags", "> tags"]), "{:?}", r.todos);
    assert!(edit(&mut cb, "fn tags(): Int { 2 + maxTags() }").await.noop);
    let r = edit(&mut cb, "fn maxTags(): Int { 8 }").await;
    assert_eq!(ops(&r), set(["~ maxTags", "> tags"]));
}

#[tokio::test]
async fn functions_that_call_each_other_keep_their_own_names() {
    let mut cb = fresh().await;
    let pair = |a: &str, b: &str| {
        let f = |x: &str, y: &str, end: &str| format!("fn {x}(n: Int): Bool {{ if n < 1 {{ {end} }} else {{ {y}(n - 1) }} }}\n");
        f(a, b, "true") + &f(b, a, "false")
    };
    let src = pair("isEven", "isOdd") + &pair("even", "odd") + "fn six(): Bool { even(6) }\nfn seven(): Bool { isOdd(7) }\n";
    edit(&mut cb, &src).await;
    let n0 = ns(&mut cb).await;
    assert_eq!((&n0["isEven"], &n0["isOdd"]), (&n0["even"], &n0["odd"]));
    assert!(view(&mut cb, "even").await.contains("odd(n - 1)"));
    assert!(view(&mut cb, "isEven").await.contains("isOdd(n - 1)"));
    assert!(view(&mut cb, "six").await.contains("even(6)"));
    assert_eq!(callers(&mut cb, "isOdd").await, ["isEven", "seven"]);
    let r = edit(&mut cb, "fn odd(n: Int): Bool { if n < 1 { false } else { !odd(n - 1) } }").await;
    assert_eq!(ops(&r), set(["~ odd", "> even", "> six"]));
    let n1 = ns(&mut cb).await;
    assert_eq!((&n1["isEven"], &n1["isOdd"], &n1["seven"]), (&n0["isEven"], &n0["isOdd"], &n0["seven"]));
    assert!(view(&mut cb, "isOdd").await.contains("isEven(n - 1)"));
    // A function that calls itself, under two names.
    edit(&mut cb, "fn up(n: Int): Int { if n > 9 { n } else { up(n + 1) } }\nfn climb(n: Int): Int { if n > 9 { n } else { climb(n + 1) } }").await;
    assert!(view(&mut cb, "climb").await.contains("climb(n + 1)"));
    assert!(view(&mut cb, "up").await.contains("up(n + 1)"));
    let r = edit(&mut cb, "fn climb(n: Int): Int { if n > 99 { n } else { climb(n + 1) } }").await;
    assert_eq!(ops(&r), set(["~ climb"]));
}

#[tokio::test]
async fn a_type_under_two_names_moves_only_what_was_written_with_the_one_edited() {
    let mut cb = fresh().await;
    edit(&mut cb, "type Link = { url: Text }\nfn first(l: Link): Text { l.url }\n").await;
    // The old shape under a new name, and the name for a new shape: how a type is versioned.
    let req = EditRequest {
        renames: vec![("Link".into(), "LinkV1".into())],
        ..source("type Link = { url: Text, hits: Int }\nfn upgrade(old: LinkV1): Link { Link { url: old.url, hits: 0 } }")
    };
    cb.edit("main", &req).await.unwrap();
    assert!(view(&mut cb, "first").await.starts_with("fn first(l: LinkV1): Text"));
    assert!(view(&mut cb, "upgrade").await.starts_with("fn upgrade(old: LinkV1): Link"));
    let r = edit(&mut cb, "type Link = { url: Text, hits: Int, title: Text }").await;
    assert!(ops(&r).contains("~ Link") && !ops(&r).contains("> first"), "{:?}", ops(&r));
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["upgrade"], "it builds a Link without a title");
    // A type that holds an edited type moves with it, and so does what is written with either.
    let mut cb = fresh().await;
    edit(&mut cb, "type Price = { cents: Int }\ntype Item = { name: Text, price: Price }\ntype Cart = { items: List<Item> }\nfn size(c: Cart): Int { List.length(c.items) }").await;
    let r = edit(&mut cb, "type Price = { cents: Int, currency: Text }").await;
    assert_eq!(ops(&r), set(["~ Price", "> Item", "> Cart", "> size"]));
    let n = ns(&mut cb).await;
    assert!(cb.view(&n, "size").await.unwrap().starts_with("fn size(c: Cart): Int"));
    // Edited together with one that doesn't change itself.
    let r = edit(&mut cb, "type Price = { cents: Int }\ntype Cart = { items: List<Item>, note: Text }").await;
    assert_eq!(ops(&r), set(["~ Price", "> Item", "~ Cart", "> size"]));
}

#[tokio::test]
async fn merges_follow_names_in_every_order() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    for (branch, src) in [("page", "fn pageSize(): Int { 50 }"), ("tag", "fn maxTags(): Int { 5 }"), ("more", "fn more(): Int { 3 + maxTags() }")] {
        cb.fork("main", branch).await.unwrap();
        cb.edit(branch, &source(src)).await.unwrap();
    }
    let mut seen = BTreeSet::new();
    for (i, order) in [["page", "tag", "more"], ["more", "page", "tag"], ["tag", "more", "page"], ["more", "tag", "page"]].iter().enumerate() {
        let into = format!("into{i}");
        cb.fork("main", &into).await.unwrap();
        for from in order {
            cb.merge(from, &into, "human:me").await.unwrap();
        }
        let n = ns_of(&mut cb, &into).await;
        assert_eq!(["links", "tags", "more"].map(|x| value(&cb, &n[x])), [51, 7, 8], "{order:?}");
        assert_eq!(calls(&cb.view(&n, "more").await.unwrap()), ["maxTags"]);
        seen.insert(cb.ns_hash_of(&into).await.unwrap());
        // Worked out from the changes alone, it is the same.
        let (ptr, _) = cb.get_branch(&into).await.unwrap().unwrap();
        let heads = cb.branch_set(&ptr).await.unwrap().heads;
        let m = cb.materialize(&heads).await.unwrap();
        assert_eq!(cb.put_ns(&m), ptr.ns);
    }
    assert_eq!(seen.len(), 1);
}

/// One branch deletes `maxTags`, and another writes code with it. `pageSize` is the same code.
#[tokio::test]
async fn code_written_with_a_name_that_is_gone_follows_no_other_name_that_holds_its_body() {
    let mut cb = fresh().await;
    edit(&mut cb, "fn pageSize(): Int { 20 }\nfn maxTags(): Int { 20 }\nfn links(): Int { 1 + pageSize() }\n").await;
    for branch in ["less", "more", "back"] {
        cb.fork("main", branch).await.unwrap();
    }
    let gone = cb.edit("less", &EditRequest { deletes: vec!["maxTags".into()], ..request() }).await.unwrap();
    cb.edit("more", &source("fn tags(): Int { 2 + maxTags() + pageSize() }")).await.unwrap();
    for (from, into) in [("less", "more"), ("more", "less")] {
        let r = cb.merge(from, into, "human:me").await.unwrap();
        let [t] = &r.todos[..] else { panic!("{:?}", r.todos) };
        assert_eq!(
            (t.name.as_str(), t.error.as_str()),
            ("tags", "uses `maxTags`, which is gone; it keeps running the old version until you change it. `pageSize` has the same code")
        );
    }
    let n = ns_of(&mut cb, "less").await;
    assert_eq!(n, ns_of(&mut cb, "more").await);
    let shown = calls(&cb.view(&n, "tags").await.unwrap());
    assert!(shown[0].starts_with('#') && shown[1] == "pageSize", "{shown:?}");
    let (ptr, _) = cb.get_branch("less").await.unwrap().unwrap();
    let heads = cb.branch_set(&ptr).await.unwrap().heads;
    let made = cb.materialize(&heads).await.unwrap();
    assert_eq!(cb.put_ns(&made), ptr.ns);

    // An edit of the other name moves what was written with that, and later merges have nothing to
    // say about the rest.
    let r = cb.edit("less", &source("fn pageSize(): Int { 50 }")).await.unwrap();
    assert_eq!(ops(&r), set(["~ pageSize", "> links", "> tags"]));
    let n = ns_of(&mut cb, "less").await;
    assert_eq!((value(&cb, &n["links"]), value(&cb, &n["tags"])), (51, 72));
    cb.edit("back", &source("fn more(): Int { 3 }")).await.unwrap();
    assert!(cb.merge("back", "less", "human:me").await.unwrap().todos.is_empty());

    // Whoever has the name again calls it, and follows it.
    let id = cb.change_id(gone.patch.as_deref().unwrap()).await.unwrap();
    cb.back_out(&id, "more", false, "human:me").await.unwrap();
    let n = ns_of(&mut cb, "more").await;
    assert_eq!(calls(&cb.view(&n, "tags").await.unwrap()), ["maxTags", "pageSize"]);
    cb.fork("less", "other").await.unwrap();
    let r = cb.merge("more", "other", "human:me").await.unwrap();
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    let n = ns_of(&mut cb, "other").await;
    assert_eq!(calls(&cb.view(&n, "tags").await.unwrap()), ["maxTags", "pageSize"]);
    let r = cb.edit("more", &source("fn maxTags(): Int { 5 }")).await.unwrap();
    assert_eq!(ops(&r), set(["~ maxTags", "> tags"]));
    // Written with the other one, it is that one's.
    let r = cb.edit("less", &source("fn tags(): Int { 2 + pageSize() }")).await.unwrap();
    assert!(r.todos.is_empty());
    let r = cb.edit("less", &source("fn pageSize(): Int { 60 }")).await.unwrap();
    assert_eq!(ops(&r), set(["~ pageSize", "> links", "> tags"]));
}

#[tokio::test]
async fn backing_out_an_edit_gives_its_callers_back_and_no_others() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    let base = cb.ns_hash_of("main").await.unwrap();
    let r = edit(&mut cb, "fn maxTags(): Int { 5 }").await;
    let id = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    edit(&mut cb, "fn pageSize(): Int { 50 }").await;
    cb.back_out(&id, "main", false, "human:me").await.unwrap();
    let n = ns(&mut cb).await;
    assert_eq!((value(&cb, &n["links"]), value(&cb, &n["tags"])), (51, 22));
    assert_eq!(calls(&view(&mut cb, "tags").await), ["maxTags"]);
    edit(&mut cb, "fn pageSize(): Int { 20 }").await;
    assert_eq!(cb.ns_hash_of("main").await.unwrap(), base);
}

#[tokio::test]
async fn a_conflict_between_names_with_one_body_is_only_about_the_name_written() {
    let mut cb = fresh().await;
    edit(&mut cb, LIMITS).await;
    cb.fork("main", "other").await.unwrap();
    edit(&mut cb, "fn maxTags(): Int { 5 }").await;
    cb.edit("other", &source("fn maxTags(): Int { 6 }")).await.unwrap();
    cb.merge("other", "main", "human:me").await.unwrap();
    assert_eq!(cb.held("main").await.unwrap().iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["maxTags"]);
    edit(&mut cb, "fn pageSize(): Int { 50 }").await;
    edit(&mut cb, "fn maxTags(): Int { 7 }").await;
    let n = ns(&mut cb).await;
    assert_eq!((value(&cb, &n["links"]), value(&cb, &n["tags"])), (51, 9));
}

/// What `name` prints as. Saved again, it is the same definition.
async fn reads_back(cb: &mut Codebase, name: &str) -> String {
    let (before, text) = (ns(cb).await, view(cb, name).await);
    edit(cb, &text).await;
    assert_eq!(ns(cb).await[name], before[name], "{text}");
    text
}

#[tokio::test]
async fn code_reads_back_once_a_definition_has_a_locals_name() {
    let mut cb = fresh().await;
    edit(&mut cb, "fn total(xs: List<Int>): Int { List.length(xs) }\nfn twice(sum: Int): Int { total([sum]) + sum }").await;
    cb.edit("main", &rename("total", "sum")).await.unwrap();
    assert_eq!(reads_back(&mut cb, "twice").await, "fn twice(sum2: Int): Int {\n  sum([sum2]) + sum2\n}");
}

#[tokio::test]
async fn code_reads_back_beside_names_that_the_language_has_too() {
    let mut cb = fresh().await;
    let src = "fn check(t: Text): Int / {Fail<Text>} { if t == \"\" { Fail.fail(t) } else { List.length(Text.split(t, \" \")) } }
fn run(t: Text): Result<Int, Text> { handle check(t) with Fail { fail(e) => Err(e), return(v) => Ok(v) } }
fn half(n: Int): Option<Int> { if n % 2 == 0 { Some(n / 2) } else { None } }
fn turn(a: Int, b: Int): Ordering { match Order.compare(a, b) { Less => Greater, Greater => Less, same => same } }";
    edit(&mut cb, src).await;
    for name in ["check", "run", "half", "turn"] {
        assert!(!reads_back(&mut cb, name).await.contains("builtin."));
    }
    // Later the program has its own.
    let own = "type Result = Fine(Int) | Failed
type Size = Less | More
effect Fail { fn fail(x: Int): Unit }
fn Text.split(t: Text, n: Int): Text { t }
fn Err(n: Int): Int { n }
fn Some(n: Int): Int { n }";
    edit(&mut cb, own).await;
    let check = reads_back(&mut cb, "check").await;
    assert!(check.contains("/ {builtin.Fail<Text>}") && check.contains("builtin.Fail.fail(t)") && check.contains("builtin.Text.split(t, \" \")"), "{check}");
    let run = reads_back(&mut cb, "run").await;
    assert!(run.contains("): builtin.Result<Int, Text> {") && run.contains("with builtin.Fail {"), "{run}");
    assert!(run.contains("=> builtin.Result.Err(e)") && run.contains("=> Ok(v)"), "{run}");
    let turn = reads_back(&mut cb, "turn").await;
    assert!(turn.contains("Less => Greater,") && turn.contains("Greater => Ordering.Less,"), "{turn}");
    assert!(reads_back(&mut cb, "half").await.contains("Option.Some(n / 2)"));
}

#[tokio::test]
async fn a_constructor_of_two_types_reads_back_as_the_one_it_is() {
    let mut cb = fresh().await;
    edit(&mut cb, "type Light = Red | Green\nfn stop(): Light { Red }\nfn go(): Light { Green }").await;
    edit(&mut cb, "type Paint = Red | Blue\nfn wall(): Paint { Paint.Red }").await;
    assert!(reads_back(&mut cb, "stop").await.contains("  Light.Red\n"));
    assert!(reads_back(&mut cb, "wall").await.contains("  Paint.Red\n"));
    assert!(reads_back(&mut cb, "go").await.contains("  Green\n"));
}

#[tokio::test]
async fn effects_print_on_the_function_that_performs_them() {
    let mut cb = fresh().await;
    let src = "effect mail.Email { fn send(to: Text): Unit }
fn adder(n: Int): fn(Int) -> Int / {} / {mail.Email} { mail.Email.send(\"a\"); fn(x: Int) => x + n }
fn sender(to: Text): fn(Int) -> Unit / {mail.Email} { fn(n: Int) => mail.Email.send(to) }
trait Told<a> { fn tell(x: a): fn(Int) -> Unit / {} / {Log} }
impl Told<Text> { fn tell(x: Text): fn(Int) -> Unit / {} / {Log} { Log.info(x); fn(n: Int) => () } }";
    edit(&mut cb, src).await;
    assert!(reads_back(&mut cb, "adder").await.starts_with("fn adder(n: Int): fn(Int) -> Int / {} / {mail.Email} {"));
    assert!(reads_back(&mut cb, "sender").await.starts_with("fn sender(to: Text): fn(Int) -> Unit / {mail.Email} {"));
    assert!(reads_back(&mut cb, "Told").await.contains("): fn(Int) -> Unit / {} / {Log}\n"));
    reads_back(&mut cb, "Told.Text").await;
}

#[tokio::test]
async fn doc_links_keep_the_name_they_were_written_with() {
    let mut cb = fresh().await;
    edit(&mut cb, &format!("{LIMITS}\n/// See [maxTags], not [pageSize].\nfn about(): Int {{ 1 }}\n\n/// Beside it, [trim].\nfn b.about(): Int {{ 1 }}\nfn a.trim(): Int {{ 3 }}\nfn b.trim(): Int {{ 3 }}\n")).await;
    let doc = async |cb: &mut Codebase, name: &str| {
        let (n, m) = (ns(cb).await, cb.doc_map("main").await.unwrap());
        cb.doc_source(&n, &m, name).await.unwrap().unwrap().0
    };
    assert_eq!(doc(&mut cb, "about").await.trim(), "See [maxTags], not [pageSize].");
    assert_eq!(doc(&mut cb, "b.about").await.trim(), "Beside it, [b.trim].");
    // Edited or renamed, a target is still the one that was written.
    edit(&mut cb, "fn maxTags(): Int { 5 }\nfn b.trim(): Int { 4 }").await;
    assert_eq!(doc(&mut cb, "about").await.trim(), "See [maxTags], not [pageSize].");
    assert_eq!(doc(&mut cb, "b.about").await.trim(), "Beside it, [b.trim].");
    cb.edit("main", &rename("pageSize", "perPage")).await.unwrap();
    assert_eq!(doc(&mut cb, "about").await.trim(), "See [maxTags], not [perPage].");
}

// ---------- any edits, against a model that knows only names ----------

/// A function: how deep it may sit (it calls only shallower ones), a number and what it calls.
#[derive(Clone, Debug)]
struct F {
    depth: usize,
    n: i64,
    calls: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct Model(BTreeMap<String, F>);

impl Model {
    fn source(&self, name: &str) -> String {
        let f = &self.0[name];
        format!("fn {name}(): Int {{ {}{} }}\n", f.n, f.calls.iter().map(|c| format!(" + {c}()")).collect::<String>())
    }
    fn value(&self, name: &str) -> i64 {
        let f = &self.0[name];
        f.n + f.calls.iter().map(|c| self.value(c)).sum::<i64>()
    }
    fn callers(&self, name: &str) -> Vec<String> {
        self.0.iter().filter(|(_, f)| f.calls.iter().any(|c| c == name)).map(|(n, _)| n.clone()).collect()
    }
    fn rename(&mut self, from: &str, to: &str) {
        let f = self.0.remove(from).unwrap();
        self.0.insert(to.into(), f);
        for c in self.0.values_mut().flat_map(|f| &mut f.calls).filter(|c| *c == from) {
            *c = to.into();
        }
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
    fn pick<'a>(&mut self, xs: &'a [String]) -> &'a String {
        &xs[self.below(xs.len())]
    }
    /// A body: few numbers and few calls, so that names often share one.
    fn body(&mut self, m: &Model, depth: usize) -> F {
        let below: Vec<String> = m.0.iter().filter(|(_, f)| f.depth < depth).map(|(n, _)| n.clone()).collect();
        let calls = if below.is_empty() { vec![] } else { (0..self.below(4)).map(|_| self.pick(&below).clone()).collect() };
        F { depth, n: 1 + self.below(2) as i64, calls }
    }
}

/// The branch is what the model says: every name's value, text and callers, however many share
/// a body; its text saves to itself, and its changes alone give the same namespace.
async fn agrees(cb: &mut Codebase, branch: &str, m: &Model, after: &str) {
    let n = ns_of(cb, branch).await;
    assert_eq!(n.keys().cloned().collect::<BTreeSet<_>>(), m.0.keys().cloned().collect(), "{after}");
    let mut all = String::new();
    for (name, f) in &m.0 {
        assert_eq!(value(cb, &n[name]), m.value(name), "{after}: {name}");
        let text = cb.view(&n, name).await.unwrap();
        assert_eq!(calls(&text), f.calls, "{after}: {name}");
        assert_eq!(cb.callers(&n, name).await.unwrap(), m.callers(name), "{after}: {name}");
        all += &(text + "\n");
    }
    let r = cb.edit(branch, &source(&all)).await.unwrap();
    assert!(r.noop, "{after}: {:?}", r.ops);
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_set(&ptr).await.unwrap().heads;
    let made = cb.materialize(&heads).await.unwrap();
    assert_eq!(cb.put_ns(&made), ptr.ns, "{after}");
}

#[tokio::test]
async fn any_edits_follow_names() {
    for seed in 1..=6u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut cb = fresh().await;
        let mut m = Model::default();
        for i in 0..9 {
            let f = rng.body(&m, i / 3);
            m.0.insert(format!("f{}", (i * 5) % 9), f);
        }
        let all: String = m.0.keys().map(|n| m.source(n)).collect();
        edit(&mut cb, &all).await;
        agrees(&mut cb, "main", &m, "the first edit").await;
        for step in 0..25 {
            let names: Vec<String> = m.0.keys().cloned().collect();
            let mut req = request();
            match rng.below(10) {
                // New bodies for one to three names, one of them perhaps new.
                0..=5 => {
                    let mut src = String::new();
                    for _ in 0..=rng.below(3) {
                        let name = if rng.below(6) == 0 { format!("g{step}") } else { rng.pick(&names).clone() };
                        let depth = m.0.get(&name).map_or(2, |f| f.depth);
                        let f = rng.body(&m, depth);
                        m.0.insert(name.clone(), f);
                        src += &format!("//{name}\n");
                    }
                    let written: BTreeSet<&str> = src.lines().map(|l| &l[2..]).collect();
                    req.source = Some(written.into_iter().map(|n| m.source(n)).collect());
                }
                // A new name, before or after the others that share its body.
                6 | 7 => {
                    let (from, to) = (rng.pick(&names).clone(), format!("{}{step}", ["a", "z"][rng.below(2)]));
                    m.rename(&from, &to);
                    if rng.below(2) == 0 {
                        // And the old name for something else, in the same edit.
                        let f = rng.body(&m, m.0[&to].depth);
                        m.0.insert(from.clone(), f);
                        req.source = Some(m.source(&from));
                    }
                    req.renames = vec![(from, to)];
                }
                // Gone, if nothing calls it.
                _ => {
                    let name = rng.pick(&names).clone();
                    req.deletes = vec![name.clone()];
                    if !m.callers(&name).is_empty() {
                        assert!(cb.edit("main", &req).await.is_err(), "seed {seed}, step {step}: {name} is in use");
                        continue;
                    }
                    m.0.remove(&name);
                }
            }
            let after = format!("seed {seed}, step {step}: {:?} {:?} {:?}", req.renames, req.deletes, req.source);
            cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{after}: {}", e.message()));
            agrees(&mut cb, "main", &m, &after).await;
        }
    }
}

#[tokio::test]
async fn any_merges_follow_names() {
    for seed in 1..=6u64 {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
        let mut cb = fresh().await;
        let mut m = Model::default();
        for i in 0..9 {
            let f = rng.body(&m, i / 3);
            m.0.insert(format!("f{}", (i * 5) % 9), f);
        }
        let all: String = m.0.keys().map(|n| m.source(n)).collect();
        edit(&mut cb, &all).await;
        for round in 0..5 {
            let side = format!("side{round}");
            cb.fork("main", &side).await.unwrap();
            // Each side writes names of its own, against the code both started from.
            let start = m.clone();
            let names: Vec<String> = m.0.keys().cloned().collect();
            for (at, branch) in ["main", side.as_str()].into_iter().enumerate() {
                for step in 0..1 + rng.below(3) {
                    let mine: Vec<String> = names.iter().enumerate().filter(|(i, _)| i % 2 == at).map(|(_, n)| n.clone()).collect();
                    let name = if rng.below(5) == 0 { format!("g{round}{at}{step}") } else { rng.pick(&mine).clone() };
                    let f = rng.body(&start, start.0.get(&name).map_or(2, |f| f.depth));
                    m.0.insert(name.clone(), f);
                    cb.edit(branch, &source(&m.source(&name))).await.unwrap();
                }
            }
            cb.merge(&side, "main", "human:me").await.unwrap();
            cb.merge("main", &side, "human:me").await.unwrap();
            assert_eq!(cb.ns_hash_of("main").await.unwrap(), cb.ns_hash_of(&side).await.unwrap(), "seed {seed}, round {round}");
            agrees(&mut cb, "main", &m, &format!("seed {seed}, round {round}")).await;
        }
    }
}

/// Numbers, which often share a body, and sums that call them by name.
#[derive(Clone, Default)]
struct Sums {
    numbers: BTreeMap<String, i64>,
    /// What each calls: a name, or what that was if it is gone.
    sums: BTreeMap<String, Vec<Result<String, i64>>>,
    /// The names that are called something else now, or nothing.
    renamed: BTreeMap<String, Option<String>>,
}

impl Sums {
    fn is_called(&self, name: &str) -> bool {
        self.sums.values().flatten().any(|c| c.as_ref().is_ok_and(|c| c == name))
    }

    fn moves(&mut self, from: &str, to: Option<&str>) {
        let was = self.renamed.iter().find(|(_, now)| now.as_deref() == Some(from)).map_or(from, |(was, _)| was).to_string();
        self.renamed.insert(was, to.map(str::to_string));
        let calls = self.sums.values_mut().flatten().filter_map(|c| c.as_mut().ok()).filter(|c| *c == from);
        calls.for_each(|c| *c = to.expect("nothing calls what is deleted").to_string());
    }

    /// An edit of the names with this letter: a number less, one or a sum under another name, a
    /// number that is written, or a sum.
    fn edit(&mut self, rng: &mut Rng, letter: char, new: &str) -> EditRequest {
        let all: Vec<String> = self.numbers.keys().cloned().collect();
        let own: Vec<String> = all.iter().filter(|n| n.starts_with(letter)).cloned().collect();
        let free: Vec<String> = own.iter().filter(|n| !self.is_called(n)).cloned().collect();
        let sums: Vec<String> = self.sums.keys().filter(|n| n.contains(letter)).cloned().collect();
        match rng.below(10) {
            0 | 1 if !free.is_empty() => {
                let name = rng.pick(&free);
                self.numbers.remove(name);
                self.moves(name, None);
                EditRequest { deletes: vec![name.clone()], ..request() }
            }
            2 if !own.is_empty() => {
                let (from, to) = (rng.pick(&own), format!("{letter}{new}"));
                let n = self.numbers.remove(from).unwrap();
                self.numbers.insert(to.clone(), n);
                self.moves(from, Some(&to));
                rename(from, &to)
            }
            3 if !sums.is_empty() => {
                let (from, to) = (rng.pick(&sums), format!("sum.{letter}{new}"));
                let calls = self.sums.remove(from).unwrap();
                self.sums.insert(to.clone(), calls);
                rename(from, &to)
            }
            4..=6 => {
                let name = if own.is_empty() || rng.below(3) == 0 { format!("{letter}{new}") } else { rng.pick(&own).clone() };
                let n = 1 + rng.below(3) as i64;
                self.numbers.insert(name.clone(), n);
                source(&format!("fn {name}(): Int {{ {n} }}"))
            }
            _ => {
                let name = if sums.is_empty() || rng.below(3) > 0 { format!("sum.{letter}{new}") } else { rng.pick(&sums).clone() };
                let calls: Vec<String> = (0..1 + rng.below(3)).map(|_| rng.pick(&all).clone()).collect();
                let text = format!("fn {name}(): Int {{ 0{} }}", calls.iter().map(|c| format!(" + {c}()")).collect::<String>());
                self.sums.insert(name, calls.into_iter().map(Ok).collect());
                source(&text)
            }
        }
    }
}

/// What one branch deletes, the other may have written code with. That stays on what it was, as a
/// to-do of the merge that brings the two together, and follows nothing else with the same body.
#[tokio::test]
async fn any_merges_leave_code_on_what_is_gone() {
    let mut left = 0;
    for seed in 1..=20u64 {
        let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407));
        let mut cb = fresh().await;
        let mut m = Sums { numbers: ["a1", "a2", "a3", "b1", "b2", "b3"].map(|n| (n.to_string(), 1 + rng.below(2) as i64)).into(), ..Sums::default() };
        edit(&mut cb, &m.numbers.iter().map(|(n, v)| format!("fn {n}(): Int {{ {v} }}\n")).collect::<String>()).await;
        for round in 0..6 {
            let (side, after) = (format!("side{round}"), format!("seed {seed}, round {round}"));
            cb.fork("main", &side).await.unwrap();
            // Each side changes names of its own, and calls any.
            let mut both = Sums::default();
            for (letter, branch) in [('a', "main"), ('b', side.as_str())] {
                let mut here = m.clone();
                for step in 0..1 + rng.below(4) {
                    let req = here.edit(&mut rng, letter, &format!("{round}{step}"));
                    cb.edit(branch, &req).await.unwrap_or_else(|e| panic!("{after}: {:?} {}", req.source, e.message()));
                }
                both.numbers.extend(here.numbers.into_iter().filter(|(n, _)| n.contains(letter)));
                both.sums.extend(here.sums.into_iter().filter(|(n, _)| n.contains(letter)));
                both.renamed.extend(here.renamed);
            }
            let renamed = std::mem::take(&mut both.renamed);
            let mut todos = BTreeSet::new();
            for (name, calls) in &mut both.sums {
                for c in calls {
                    let Ok(n) = c else { continue };
                    match renamed.get(n) {
                        Some(Some(now)) => *n = now.clone(),
                        Some(None) => {
                            todos.insert(name.clone());
                            *c = Err(m.numbers[n]);
                        }
                        None => {}
                    }
                }
            }
            left += todos.len();
            m = both;

            for (from, into) in [(side.as_str(), "main"), ("main", side.as_str())] {
                let r = cb.merge(from, into, "human:me").await.unwrap();
                assert_eq!(r.todos.iter().map(|t| t.name.clone()).collect::<BTreeSet<_>>(), todos, "{after}, into {into}: {:?}", r.todos);
                let n = ns_of(&mut cb, into).await;
                assert_eq!(n.keys().collect::<BTreeSet<_>>(), m.numbers.keys().chain(m.sums.keys()).collect(), "{after}");
                for (name, called) in &m.sums {
                    let text = cb.view(&n, name).await.unwrap();
                    let sum: i64 = called.iter().map(|c| c.as_ref().map_or_else(|n| *n, |c| m.numbers[c])).sum();
                    assert_eq!(value(&cb, &n[name]), sum, "{after}, into {into}: {text}");
                    let shown: Vec<Option<String>> = calls(&text).into_iter().map(|c| Some(c).filter(|c| !c.starts_with('#'))).collect();
                    assert_eq!(shown, called.iter().map(|c| c.clone().ok()).collect::<Vec<_>>(), "{after}, into {into}: {text}");
                }
            }
            let (ptr, _) = cb.get_branch("main").await.unwrap().unwrap();
            assert_eq!(cb.ns_hash_of(&side).await.unwrap(), ptr.ns, "{after}");
            let heads = cb.branch_set(&ptr).await.unwrap().heads;
            let made = cb.materialize(&heads).await.unwrap();
            assert_eq!(cb.put_ns(&made), ptr.ns, "{after}");
        }
    }
    assert!(left >= 15, "only {left} were left on what is gone");
}

#[tokio::test]
async fn a_spread_copies_the_fields_its_type_has_now() {
    let mut cb = fresh().await;
    let task = "type Task = { id: Int, title: Text }\n";
    let uses = "fn finish(t: Task): Task { Task { title: t.title ++ \" (done)\", ..t } }\n\
                fn new(id: Int): Task { Task { id: id, title: \"\" } }\n\
                type Shown = { title: Text }\n\
                fn show(t: Task): Shown { Shown { title: t.title } }\n";
    edit(&mut cb, &format!("{task}{uses}")).await;

    // A field more: only the function that has to say what goes in it is left.
    let r = edit(&mut cb, "type Task = { id: Int, title: Text, notes: List<Text> }").await;
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["new"]);
    let finish = view(&mut cb, "finish").await;
    assert!(finish.contains("Task { title: t.title ++ \" (done)\", ..t }"), "{finish}");
    // It is what saving its text again gives.
    assert!(edit(&mut cb, &finish).await.noop);
    edit(
        &mut cb,
        "fn new(id: Int): Task { Task { id: id, title: \"\", notes: [] } }\ntest keeps { finish(Task { notes: [\"a\"], ..new(1) }).notes == [\"a\"] }",
    )
    .await;

    // One with another name, and one less.
    let r = edit(
        &mut cb,
        "type Task = { id: Int, title: Text, remarks: List<Text> }\nfn new(id: Int): Task { Task { id: id, title: \"\", remarks: [] } }\ntest keeps { true }",
    )
    .await;
    assert!(r.todos.is_empty(), "{:?}", r.todos.iter().map(|t| &t.name).collect::<Vec<_>>());
    let r = edit(&mut cb, "type Task = { id: Int, title: Text }\nfn new(id: Int): Task { Task { id: id, title: \"\" } }").await;
    assert!(r.todos.is_empty());
    assert!(edit(&mut cb, &finish).await.noop);
}
