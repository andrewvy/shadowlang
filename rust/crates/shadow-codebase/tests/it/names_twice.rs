//! A merge goes by definitions, not by the names that they have: one that both sides call something
//! else, one whose name another one has by now, and one that is gone.

use crate::both::{fresh, held, names, view};
use crate::orders::Rng;
use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap, PatchOp};
use shadow_core::ast::{Expr, ExprKind, plain_name};
use shadow_lang::core::walk_expr;
use std::collections::{BTreeMap, BTreeSet};

/// Does what a line says. `side of main` is a new branch and `main + side` a merge into main. On a
/// branch, `main: a is b` gives something another name, `main: no a` deletes it, and all else is code.
async fn does(cb: &mut Codebase, line: &str) -> Option<EditResult> {
    let r = act(cb, line).await?;
    whole(cb, line.split([':', ' ']).next().unwrap(), line).await;
    Some(r)
}

async fn act(cb: &mut Codebase, line: &str) -> Option<EditResult> {
    let Some((branch, what)) = line.split_once(": ") else {
        let Some((into, from)) = line.split_once(" + ") else {
            let (new, from) = line.split_once(" of ").unwrap();
            cb.fork(from, new).await.unwrap();
            return None;
        };
        return Some(cb.merge(from, into, "human:morgan").await.unwrap_or_else(|e| panic!("{line}: {e}")));
    };
    let mut req = EditRequest { author: format!("human:{branch}"), intent: line.lines().next().unwrap().into(), ..Default::default() };
    if what.starts_with("fn ") {
        req.source = Some(what.into());
    } else if let Some(name) = what.strip_prefix("no ") {
        req.deletes = vec![name.into()];
    } else {
        let (was, is) = what.split_once(" is ").unwrap();
        req.renames = vec![(was.into(), is.into())];
    }
    Some(cb.edit(branch, &req).await.unwrap_or_else(|e| panic!("{line}: {e}")))
}

async fn all(lines: &[&str]) -> Codebase {
    let mut cb = fresh().await;
    for line in lines {
        does(&mut cb, line).await;
    }
    cb
}

/// A branch is what its changes give from nothing, but for which version of something that is gone the
/// code left on it goes by.
async fn whole(cb: &mut Codebase, branch: &str, after: &str) {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_heads(&ptr).await.unwrap();
    let (new, is) = (cb.materialize(&heads).await.unwrap(), names(cb, branch).await);
    if new != is {
        assert!(!is.written().is_empty(), "{after}\nhas {:#?}\nand from nothing {:#?}", texts(cb, &is).await, texts(cb, &new).await);
        assert_eq!(texts(cb, &new).await, texts(cb, &is).await, "{after}");
    }
}

/// The code of a namespace, and on how much that is gone each of it is left.
async fn texts(cb: &mut Codebase, ns: &NsMap) -> BTreeMap<String, (String, usize)> {
    let mut out = BTreeMap::new();
    for n in ns.keys() {
        let mut text = cb.view(ns, n).await.unwrap();
        while let Some(at) = text.find('#') {
            text.replace_range(at..at + 11, "?");
        }
        out.insert(n.clone(), (text, ns.written().get(n).map_or(0, |m| m.len())));
    }
    out
}

/// What a name holds on a branch, in one line.
async fn code(cb: &mut Codebase, branch: &str, name: &str) -> String {
    view(cb, branch, name).await.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn all_names(cb: &mut Codebase, branch: &str) -> Vec<String> {
    let mut out: Vec<String> = names(cb, branch).await.keys().cloned().collect();
    out.sort();
    out
}

/// A function with a line for each of two people to change.
fn f(name: &str, a: usize, b: usize) -> String {
    format!("fn {name}(x: Int): Int {{ let a = x + {a}; let b = x + {b}; a * b }}")
}

/// The same as people write it.
fn on(branch: &str, name: &str, a: usize, b: usize) -> String {
    format!("{branch}: {}", f(name, a, b).replace("{ ", "{\n  ").replace("; ", ";\n  ").replace(" }", "\n}"))
}

/// The names of what the code of `name` calls, and what it does for 0.
async fn calls(cb: &mut Codebase, branch: &str, name: &str) -> (Vec<String>, i64) {
    let ns = names(cb, branch).await;
    let text = cb.view(&ns, name).await.unwrap();
    let is_name = |c: char| c.is_alphanumeric() || c == '#';
    let called = text.match_indices("()").skip(1).map(|(i, _)| text[..i].rsplit(|c: char| !is_name(c)).next().unwrap().to_string()).collect();
    (called, value(cb, &ns[name]))
}

/// What a function of whole numbers, `+` and calls works out to.
fn value(cb: &Codebase, h: &str) -> i64 {
    let mut sum = 0;
    walk_expr(&cb.def(h).as_term().unwrap().body, &mut |e: &Expr| match &e.k {
        ExprKind::Lit { v, .. } => sum += v.as_i64().unwrap(),
        ExprKind::Ref { h, .. } => sum += value(cb, h),
        _ => {}
    });
    sum
}

#[tokio::test]
async fn a_function_with_two_names_has_every_change_by_both() {
    let start = [&on("main", "price", 1, 1), "one of main", "two of main", "main: price is cost", "one: price is fee", &on("two", "price", 1, 77)];
    let mut cb = all(&start).await;
    // Whoever merges first.
    for (i, order) in
        [["main", "one", "two"], ["main", "two", "one"], ["one", "two", "main"], ["two", "main", "one"], ["two", "one", "main"]].iter().enumerate()
    {
        does(&mut cb, &format!("all{i} of {}", order[0])).await;
        for from in &order[1..] {
            does(&mut cb, &format!("all{i} + {from}")).await;
        }
        assert_eq!(held(&mut cb, &format!("all{i}")).await, [""; 0]);
        assert_eq!(names(&mut cb, &format!("all{i}")).await, names(&mut cb, "all0").await, "{order:?}");
    }
    for name in ["cost", "fee"] {
        assert_eq!(code(&mut cb, "all0", name).await, f(name, 1, 77));
    }
    // Who has both changes one of them, and who knows of one name only changes both.
    for line in [&on("all0", "fee", 55, 77), &on("main", "cost", 1, 66), "all1 + main", "all1 + all0", "all0 + main"] {
        does(&mut cb, line).await;
    }
    for branch in ["all0", "all1"] {
        assert_eq!(held(&mut cb, branch).await, ["cost", "fee"], "77 or 66");
    }
    let start = [&on("main", "price", 1, 1), "one of main", "main: price is cost", "one: price is fee", "three of main", "main + one"];
    let mut cb = all(&start).await;
    for line in [&on("main", "fee", 55, 1), &on("three", "cost", 1, 66), "main + three"] {
        does(&mut cb, line).await;
    }
    assert_eq!((code(&mut cb, "main", "cost").await, code(&mut cb, "main", "fee").await), (f("cost", 1, 66), f("fee", 55, 66)));
    // One name goes without the other.
    does(&mut cb, "main: no fee").await;
    does(&mut cb, "three + main").await;
    for branch in ["main", "three"] {
        assert_eq!(all_names(&mut cb, branch).await, ["cost"]);
    }
}

/// Whoever writes something may not know what it is called where that goes, so a merge tells it by the
/// names that it has there. It logs as written what somebody wrote, and nothing else.
#[tokio::test]
async fn what_somebody_wrote_is_told_by_the_names_that_it_has_now() {
    let f = "side: fn f(): Int { 2 }";
    let cases: [(&[&str], &[&str], &str); 5] = [
        (&["main: f is g", f], &["g"], "f: g"),
        (&["main: f is g", "main: fn f(): Int { 8 }", f], &["g"], "f: g"),
        (&["main: f is g", f, "side: f is h"], &["g"], "f: g h"),
        (&["main: f is g", "side: f is h", "side: fn h(): Int { 2 }"], &["g"], "h: g"),
        (&["main: f is g", "main: g is k", "main: fn g(): Int { 8 }", f], &["k"], "f: k"),
    ];
    for (lines, written, told) in cases {
        let mut cb = all(&["main: fn f(): Int { 1 }\nfn home(): Int { f() + 1 }", "side of main"]).await;
        for line in lines {
            does(&mut cb, line).await;
        }
        let (ptr, _) = cb.get_branch("side").await.unwrap().unwrap();
        let heads = cb.branch_heads(&ptr).await.unwrap();
        let p = cb.preview("main", &heads).await.unwrap();
        let now = p.changes.iter().filter_map(|c| p.renamed_of(&c.id)).flatten().map(|(was, is)| {
            let mut is = is.clone();
            is.sort();
            format!("{was}: {}", is.join(" "))
        });
        assert_eq!(now.collect::<Vec<_>>(), [told], "{lines:?}");
        let r = does(&mut cb, "main + side").await.unwrap();
        assert_eq!(r.ops, p.ops(), "{lines:?}");
        let names = |of: fn(&PatchOp) -> bool| r.ops.iter().filter(|op| of(op)).flat_map(PatchOp::names).collect::<Vec<_>>();
        assert_eq!(names(|op| matches!(op, PatchOp::Replace { .. })), written, "{lines:?}");
        assert_eq!(names(|op| matches!(op, PatchOp::Propagate { .. })), ["home"], "{lines:?}");
    }
}

#[tokio::test]
async fn what_one_side_deletes_goes_on_by_the_name_that_the_other_gave_it() {
    let start = ["main: fn f(): Int { 1 }", "side of main", "side: f is g", "main: no f"];
    let mut cb = all(&start).await;
    for (into, from) in [("main", "side"), ("side", "main")] {
        let r = does(&mut cb, &format!("{into} + {from}")).await.unwrap();
        assert_eq!(r.goes_on.iter().map(|g| (g.was.as_str(), g.name.as_str())).collect::<Vec<_>>(), [("f", "g")]);
        assert_eq!((all_names(&mut cb, into).await, held(&mut cb, into).await), (vec!["g".to_string()], vec![]));
    }
    // It is told once.
    does(&mut cb, "side: fn h(): Int { 2 }").await;
    assert!(does(&mut cb, "main + side").await.unwrap().goes_on.is_empty());
    does(&mut cb, "main: no g").await;
    assert_eq!(all_names(&mut cb, "main").await, ["h"]);

    // Somebody changed what the other deleted.
    let start = ["main: fn f(): Int { 1 }", "side of main", "side: f is g", "late of side", "main: no f", "late + main", "side: fn g(): Int { 5 }"];
    let mut cb = all(&start).await;
    for (into, from) in [("late", "side"), ("main", "side"), ("side", "main")] {
        does(&mut cb, &format!("{into} + {from}")).await;
        let [h] = &cb.held(into).await.unwrap()[..] else { panic!("one conflict") };
        assert_eq!((h.name.as_str(), h.candidates.iter().filter(|c| c.hash.is_none()).count(), h.candidates.len()), ("g", 1, 2));
    }
}

/// Names go on to other definitions while somebody else works with the ones that had them.
#[tokio::test]
async fn a_name_that_another_one_has_by_now_is_not_the_one_it_was() {
    // `two` was new for one of them, and is what the other calls `one` by now.
    let start = [&on("main", "one", 1, 1), "x of main", "y of main", "y: one is four", &on("x", "one", 1, 77), &on("x", "two", 222, 222), "x: two is extra"];
    let mut cb = all(&start).await;
    for line in ["main: one is two", "z of main", "main + x", "main + y", "z + y", "z + x"] {
        does(&mut cb, line).await;
    }
    assert_eq!(names(&mut cb, "main").await, names(&mut cb, "z").await);
    assert_eq!(all_names(&mut cb, "main").await, ["extra", "four", "two"]);
    for (name, a, b) in [("extra", 222, 222), ("two", 1, 77), ("four", 1, 77)] {
        assert_eq!(code(&mut cb, "main", name).await, f(name, a, b));
    }

    // `b` has two new names, and `a` gets the first of them.
    let start = ["main: fn a(): Int { 1 }\nfn b(): Int { 10 + a() }", "side of main", "side: b is d", "side: d is n", "main: a is d"];
    let mut cb = all(&start).await;
    does(&mut cb, "main + side").await;
    assert_eq!((all_names(&mut cb, "main").await, calls(&mut cb, "main", "n").await), (vec!["d".into(), "n".into()], (vec!["d".into()], 11)));

    // Both give `a` another name, and one of them writes a new one.
    let start = [
        "main: fn a(): Int { 1 }\nfn old(): Int { 10 + a() }",
        "one of main",
        "two of main",
        "two: a is x",
        "two: fn a(): Int { 3 }\nfn new(): Int { 30 + a() }",
    ];
    let mut cb = all(&start).await;
    for line in ["one: a is y", "main + one", "main + two", "one + two"] {
        does(&mut cb, line).await;
    }
    for branch in ["main", "one"] {
        assert_eq!(all_names(&mut cb, branch).await, ["a", "new", "old", "x", "y"]);
        assert_eq!((calls(&mut cb, branch, "new").await, calls(&mut cb, branch, "old").await), ((vec!["a".into()], 33), (vec!["x".into()], 11)));
    }

    // One gives the name of `a` to `c`, which the other changes.
    let start = ["main: fn a(): Int { 1 }\nfn c(): Int { 2 }\nfn usesA(): Int { 10 + a() }\nfn usesC(): Int { 20 + c() }", "one of main", "two of main"];
    let mut cb = all(&start).await;
    for line in ["two: a is x", "two: c is a", "one: fn c(): Int { 5 }", "two + one", "one: a is y", "one + two", "main + one"] {
        does(&mut cb, line).await;
    }
    for (branch, of) in [("two", "x"), ("main", "x"), ("one", "x")] {
        assert_eq!((calls(&mut cb, branch, "usesA").await, calls(&mut cb, branch, "usesC").await), ((vec![of.into()], 11), (vec!["a".into()], 25)), "{branch}");
    }
}

/// `total` was written with a `price` that somebody else deleted.
#[tokio::test]
async fn code_stays_on_what_is_gone_whatever_has_its_name_by_now() {
    let start = [
        "main: fn price(): Int { 1 }\nfn withTax(): Int { 2 }\nfn other(): Int { 9 }",
        "side of main",
        "side: fn total(): Int { 10 + price() }",
        "main: no price",
    ];
    let is_left = |(called, value): (Vec<String>, i64)| called.len() == 1 && called[0].starts_with('#') && value == 11;
    let gone = "uses `price`, which is gone; it keeps running the old version until you change it";
    for next in ["main: withTax is price", "main: fn price(): Int { 3 }"] {
        let mut cb = all(&start).await;
        does(&mut cb, "first of main").await;
        does(&mut cb, next).await;
        does(&mut cb, "late of side").await;
        // All at once, one after the other, and the other way round.
        for (into, from) in [("main", "side"), ("late", "first"), ("late", "main"), ("side", "main")] {
            let r = does(&mut cb, &format!("{into} + {from}")).await.unwrap();
            let todos: Vec<(&str, &str)> = r.todos.iter().map(|t| (t.name.as_str(), t.error.as_str())).collect();
            assert!((into, from) == ("late", "main") || todos == [("total", gone)], "{next}, {into} + {from}: {todos:?}");
            assert!(is_left(calls(&mut cb, into, "total").await), "{next}, {into} + {from}");
        }
        assert_eq!(names(&mut cb, "main").await, names(&mut cb, "late").await);
        // Nor does it go on later.
        for line in ["main: fn price(): Int { 4 }", "main: fn other(): Int { 8 }", "main: price is cost"] {
            does(&mut cb, line).await;
            assert!(is_left(calls(&mut cb, "main", "total").await), "{next}, {line}");
        }
        // Then the name is free, and whoever gives it to something sees what goes on with that.
        does(&mut cb, "main: cost is price").await;
        assert_eq!(calls(&mut cb, "main", "total").await, (vec!["price".into()], 14));
        // It does when somebody saves it, and so everywhere.
        does(&mut cb, "main: fn total(): Int { 20 + price() }").await;
        does(&mut cb, "side + main").await;
        for branch in ["main", "side"] {
            assert_eq!(calls(&mut cb, branch, "total").await, (vec!["price".into()], 24));
        }
    }
}

/// Where the name is free, whoever gives it to something sees what goes on with that.
#[tokio::test]
async fn code_left_on_what_is_gone_goes_on_with_what_gets_its_name() {
    let start = [
        "main: fn price(): Int { 1 }\nfn withTax(): Int { 2 }",
        "side of main",
        "other of main",
        "side: fn total(): Int { 10 + price() }",
        "main: no price",
        "main + side",
    ];
    for (next, sum) in [("main: withTax is price", 12), ("main: fn price(): Int { 3 }", 13)] {
        let mut cb = all(&start).await;
        does(&mut cb, "before of main").await;
        let r = does(&mut cb, next).await.unwrap();
        assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Replace { name, .. } if name == "total")), "{next}: {:?}", r.ops);
        for branch in ["main", "before", "side", "other"] {
            if branch != "main" {
                does(&mut cb, &format!("{branch} + main")).await;
            }
            assert_eq!(calls(&mut cb, branch, "total").await, (vec!["price".into()], sum), "{next}: {branch}");
        }
    }
    // Never with itself.
    let mut cb = all(&start).await;
    does(&mut cb, "main: total is price").await;
    let (called, sum) = calls(&mut cb, "main", "price").await;
    assert!(called[0].starts_with('#') && sum == 11, "{called:?} {sum}");
    // What is back is what it was written for.
    let mut cb = all(&start[..4]).await;
    let gone = does(&mut cb, "main: no price").await.unwrap();
    does(&mut cb, "main + side").await;
    let id = cb.change_id(gone.patch.as_deref().unwrap()).await.unwrap();
    cb.back_out(&id, "main", false, "human:main").await.unwrap();
    whole(&mut cb, "main", "backed out").await;
    does(&mut cb, "side + main").await;
    for branch in ["main", "side"] {
        assert_eq!(calls(&mut cb, branch, "total").await, (vec!["price".into()], 11));
    }
}

/// Whoever deletes a function has seen what a merge made of it, if that is what they had.
#[tokio::test]
async fn what_a_merge_put_together_is_no_news_for_whoever_deletes_it() {
    let mut cb = all(&["main: fn tax(x: Int): Int { x }", "main: fn price(x: Int): Int { x + 1 + tax(x) }", "one of main", "two of main"]).await;
    let lines =
        ["two: fn price(x: Int): Int { x + 2 + tax(x) }", "one: price is cost", "main + two", "one + main", "main: no price", "two + one", "main + two"];
    let mut last = None;
    for line in lines {
        last = does(&mut cb, line).await;
    }
    assert_eq!((held(&mut cb, "main").await, last.unwrap().goes_on.len()), (vec![], 1));
    assert_eq!(code(&mut cb, "main", "cost").await, "fn cost(x: Int): Int { x + 2 + tax(x) }");
}

/// Whoever gives a function a new name, and something that it calls too, changed neither. So it goes on
/// calling that, also in the version that another one wrote, who has something else by the new name.
#[tokio::test]
async fn a_new_name_for_what_is_called_says_nothing_new_of_the_caller() {
    let old = |name: &str, n: usize, called: &str| {
        format!("fn {name}(x: Int): Int {{\n  let one = x + {n};\n  let two = x * 2;\n  let three = {called}(x);\n  one * two * three\n}}")
    };
    let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let start = [
        &format!("main: fn a(x: Int): Int {{ x + 1 }}\n{}", old("b", 1, "a")),
        "side of main",
        "side: a is e",
        "side: b is d",
        &format!("main: {}", old("b", 5, "a")),
    ];
    // All of it comes, and nothing else has the name.
    let mut cb = all(&start).await;
    does(&mut cb, "main + side").await;
    assert_eq!(all_names(&mut cb, "main").await, ["d", "e"]);
    assert_eq!(code(&mut cb, "main", "d").await, line(&old("d", 5, "e")));

    // Only the function's own new name comes, to where `e` is something else.
    for other in ["main: fn e(x: Int): Int { x + 500 }", "main: fn z(x: Int): Int { 0 }"] {
        let mut cb = all(&start).await;
        does(&mut cb, other).await;
        let (ptr, _) = cb.get_branch("side").await.unwrap().unwrap();
        let named = cb.change_id(&ptr.head.unwrap()).await.unwrap();
        cb.pick(&named, "main", "human:main").await.unwrap();
        whole(&mut cb, "main", other).await;
        assert_eq!((held(&mut cb, "main").await, code(&mut cb, "main", "d").await), (vec![], line(&old("d", 5, "a"))), "{other}");
    }
}

/// Two functions want one name. That is a conflict, and what calls either of them goes on doing so once
/// they have names of their own.
#[tokio::test]
async fn two_that_want_one_name_are_told_apart_again() {
    // `f` was written for what is `q` on main, and `q` on x is something else. Whoever came first has it.
    let (on_x, on_main) = (["x: fn q(): Int { 5 }", "x: fn user(): Int { 20 + q() }"], ["main: f is q", "main: fn f(): Int { 9 + q() }"]);
    for first in [&on_x, &on_main] {
        for has_another_name in [false, true] {
            let mut cb = all(&["main: fn f(): Int { 1 }", "x of main"]).await;
            for line in first.iter().chain([&on_x, &on_main].into_iter().filter(|other| *other != first).flatten()) {
                does(&mut cb, line).await;
            }
            if has_another_name {
                does(&mut cb, "x: f is p").await;
            }
            for line in ["y of main", "main: q is r", "x + y"] {
                does(&mut cb, line).await;
            }
            assert_eq!(held(&mut cb, "x").await, ["q"]);
            if has_another_name {
                assert_eq!(calls(&mut cb, "x", "f").await, (vec![if first == &on_x { "p".into() } else { "q".into() }], 10));
            }
            does(&mut cb, "x + main").await;
            assert_eq!(held(&mut cb, "x").await, [""; 0]);
            assert_eq!((calls(&mut cb, "x", "f").await.1, calls(&mut cb, "x", "user").await), (10, (vec!["q".into()], 25)));
        }
    }

    // Also where the branch had them the other way round for a while.
    let start = [
        "main: fn one(): Int { 1 }\nfn four(): Int { 4 }",
        "x of main",
        "y of main",
        "y: four is q",
        "x: fn q(): Int { 7 }",
        "x: fn user(): Int { 10 + q() }",
        "x + y",
        "main + y",
        "y: q is z",
        "y: fn one(): Int { 15 }",
        "main: fn one(): Int { 18 }",
        "main: fn q(): Int { 19 }",
        "x + main",
        "x + y",
    ];
    let mut cb = all(&start).await;
    assert_eq!((held(&mut cb, "x").await, calls(&mut cb, "x", "user").await), (vec!["one".to_string()], (vec!["q".into()], 17)));

    // Whoever says what has the name decides nothing about the other one, which goes by another name.
    let start = [
        "main: fn one(): Int { 1 }\nfn four(): Int { 4 }",
        "x of main",
        "y of main",
        "y: fn n(): Int { 16 }",
        "y: four is p",
        "y: one is four",
        "x: four is n",
        "y + x",
        "y: fn n(): Int { 22 }",
        "x + y",
    ];
    let mut cb = all(&start).await;
    for branch in ["x", "y"] {
        let mut has = vec![];
        for name in all_names(&mut cb, branch).await {
            has.push((name.clone(), calls(&mut cb, branch, &name).await.1));
        }
        assert_eq!((held(&mut cb, branch).await, has), (vec![], vec![("four".into(), 1), ("n".into(), 22), ("p".into(), 4)]), "{branch}");
    }
}

/// Of two functions that want one name, one goes on by the name that it had. Whoever settles that may
/// change it too, or have given it another name or deleted it, and that goes for everybody.
#[tokio::test]
async fn the_one_that_went_without_its_name_is_the_same_everywhere() {
    type Is = Option<(&'static str, i64)>;
    let orders: [(&str, &[&str], &str, i64); 4] = [
        ("x: f is q", &["main: g is q"], "g", 2),
        ("x: f is q", &["main: g is q", "main: fn q(): Int { 5 }"], "g", 5),
        ("main: g is q", &["x: f is q"], "f", 1),
        ("main: g is q", &["x: f is q", "x: fn q(): Int { 5 }"], "f", 5),
    ];
    for (first, other, stays, was) in orders {
        // The other one goes by the name `_`; after each way it has the name and gives the number beside it.
        let ways: [(&[&str], Is); 6] = [
            (&["_ 30\nq 40"], Some(("_", 30))),
            (&["q 40\n_ 30"], Some(("_", 30))),
            (&["_ is r", "q 40"], Some(("r", was))),
            (&["_ is r", "r 30", "q 40"], Some(("r", 30))),
            (&["_ 30", "_ is r", "q 40"], Some(("r", 30))),
            (&["no _", "q 40"], None),
        ];
        for (way, is) in ways {
            let start = ["main: fn f(): Int { 1 }\nfn g(): Int { 2 }", "x of main", "y of main", first];
            let mut cb = all(&[&start[..], other, &["main + x"]].concat()).await;
            assert_eq!((held(&mut cb, "main").await, all_names(&mut cb, "main").await), (vec!["q".to_string()], vec![stays.to_string(), "q".into()]));
            for line in way {
                let line = line.replace('_', stays);
                let code = |l: &str| l.split_once(' ').map(|(name, n)| format!("fn {name}(): Int {{ {n} }}")).unwrap();
                let writes = line.ends_with(|c: char| c.is_ascii_digit());
                let line = if writes { line.lines().map(code).collect::<Vec<_>>().join("\n") } else { line };
                does(&mut cb, &format!("main: {line}")).await;
            }
            does(&mut cb, "y + main").await;
            let mut is: Vec<(String, i64)> = is.iter().map(|(name, n)| (name.replace('_', stays), *n)).chain([("q".into(), 40)]).collect();
            is.sort();
            for branch in ["main", "y"] {
                let mut has = vec![];
                for name in all_names(&mut cb, branch).await {
                    has.push((name.clone(), calls(&mut cb, branch, &name).await.1));
                }
                assert_eq!((held(&mut cb, branch).await, &has), (vec![], &is), "{first}, {other:?}, then {way:?}: {branch}");
            }
        }
    }
}

/// Whoever gives a name that is free to a function says nothing of the one that had it before, also if
/// they can't know why the new name of that one is free as well.
#[tokio::test]
async fn a_name_that_is_free_again_is_nobody_elses() {
    let one = ["x: b is e", "x: e is d", "x: a is b", "y: c is e", "x + y", "x: b is c"];
    let other = ["x: c is d", "x: fn b(): Int { 20 }", "y: b is d", "x: d is n", "x + y", "x: a is b"];
    for (lines, is) in [(one, [("c", 1), ("d", 2), ("e", 3)]), (other, [("b", 1), ("d", 20), ("n", 3)])] {
        let start = ["main: fn a(): Int { 1 }\nfn b(): Int { 2 }\nfn c(): Int { 3 }", "x of main", "y of main"];
        let mut cb = all(&[&start[..], &lines, &["y + x"]].concat()).await;
        for branch in ["x", "y"] {
            let mut has = vec![];
            for name in all_names(&mut cb, branch).await {
                has.push((name.clone(), calls(&mut cb, branch, &name).await.1));
            }
            assert_eq!((held(&mut cb, branch).await, has), (vec![], is.map(|(name, n)| (name.to_string(), n)).to_vec()), "{branch}");
        }
    }
}

/// What two people did to a function is still a conflict where its new name is one as well, also after
/// that is settled.
#[tokio::test]
async fn a_conflict_about_a_name_hides_no_other() {
    let changed = ["y of main", "x: fn f(): Int { 5 }", "main: fn f(): Int { 13 }", "x + main", "y: f is g"];
    let deleted = ["y of main", "x: no f", "y: fn f(): Int { 8 }", "y: f is g"];
    for start in [&changed[..], &deleted[..]] {
        let mut cb = all(&["main: fn f(): Int { 1 }", "x of main", "x: fn g(): Int { 6 }"]).await;
        for line in start.iter().chain(&["x + y"]) {
            does(&mut cb, line).await;
        }
        assert_eq!(held(&mut cb, "x").await, ["f", "g"], "{start:?}");
        does(&mut cb, "x: fn g(): Int { 7 }").await;
        does(&mut cb, "main + x").await;
        for branch in ["x", "main"] {
            assert_eq!(held(&mut cb, branch).await, ["f"], "{start:?} on {branch}");
        }
    }
}

/// One side gives the name of a function to another one, which the other side changed meanwhile. Whoever
/// settles that leaves the other one as it is, by the name that it goes by there.
#[tokio::test]
async fn what_has_no_name_of_its_own_is_not_what_somebody_settles() {
    let replaced = ["y: no f", "y: fn g(): Int { 2 }", "y: g is f"];
    for first in [true, false] {
        for (way, f) in [("x: fn f(): Int { 30 }", 30), ("x: r is f", 7)] {
            let mut lines = vec!["main: fn f(): Int { 1 }\nfn r(): Int { 7 }", "x of main", "y of main", "x: fn f(): Int { 10 }"];
            lines.splice(if first { 3..3 } else { 4..4 }, replaced);
            let mut cb = all(&lines).await;
            does(&mut cb, "x + y").await;
            assert_eq!((held(&mut cb, "x").await, all_names(&mut cb, "x").await.contains(&"g".to_string())), (vec!["f".to_string()], true));
            if all_names(&mut cb, "x").await.contains(&"f".to_string()) && way.contains(" is ") {
                continue;
            }
            for line in [way, "main + x", "y + x"] {
                does(&mut cb, line).await;
            }
            for branch in ["x", "main", "y"] {
                let mut has = vec![];
                for name in ["f", "g"] {
                    has.push(calls(&mut cb, branch, name).await.1);
                }
                assert_eq!((held(&mut cb, branch).await, has), (vec![], vec![f, 2]), "{first}, {way}: {branch}");
            }
        }
    }
}

/// Code that is in conflict and was left on something that is gone goes on with what gets its name when
/// somebody settles the conflict, not before.
#[tokio::test]
async fn a_conflict_stays_one_whatever_gets_a_name() {
    for first in ["main", "x"] {
        let mut lines = vec!["main: fn d(): Int { 4 }", "x of main", "y of main", "x: no d"];
        let both = ["main: fn f(): Int { 1 + d() }", "x: fn f(): Int { 2 }"];
        lines.extend(if first == "main" { both } else { [both[1], both[0]] });
        let mut cb = all(&lines).await;
        for line in ["main + x", "main: fn d(): Int { 5 }", "y + main"] {
            does(&mut cb, line).await;
        }
        for branch in ["main", "y"] {
            assert_eq!(held(&mut cb, branch).await, ["f"], "{first} is first: {branch}");
        }
        does(&mut cb, "main: fn f(): Int { 1 + d() }").await;
        does(&mut cb, "y + main").await;
        for branch in ["main", "y"] {
            assert_eq!((held(&mut cb, branch).await, calls(&mut cb, branch, "f").await), (vec![], (vec!["d".to_string()], 6)), "{first} is first: {branch}");
        }
    }
}

/// Both sides change one line of a function, and one of them calls it something else. Whoever settles
/// that has it get the name that they write it by, for everybody.
#[tokio::test]
async fn a_conflict_beside_a_new_name_is_settled_by_either_name() {
    let wrote = |name: &str| (on("main", name, 100, 1), Some(name.to_string()));
    let called = |name: &str| (format!("main: f is {name}"), Some(name.to_string()));
    // The last is how a file says it, that has what is in conflict by its new name.
    let ways = [wrote("f"), wrote("g"), called("g"), called("k"), ("main: no f".to_string(), None), ("main: g for f".to_string(), Some("g".to_string()))];
    for ((renames, first), (way, name)) in [("x", "x"), ("x", "main"), ("main", "x"), ("main", "main")].iter().flat_map(|r| ways.iter().map(move |w| (r, w))) {
        let mut cb = all(&[&on("main", "f", 1, 1), "x of main"]).await;
        for (branch, a) in if *first == "x" { [("x", 8), ("main", 9)] } else { [("main", 9), ("x", 8)] } {
            if branch == "x" && name.is_some() {
                does(&mut cb, "x: fn total(): Int { f(0) }").await;
            }
            does(&mut cb, &on(branch, "f", a, 1)).await;
            if branch == *renames {
                does(&mut cb, &format!("{branch}: f is g")).await;
            }
        }
        for line in ["y of x", "z of main", "main + x"] {
            does(&mut cb, line).await;
        }
        let case = format!("{renames} renames, {first} is first, then {way}");
        assert_eq!(held(&mut cb, "main").await, ["f"], "{case}");
        // The side that was first has its name there.
        let has_new = names(&mut cb, "main").await.contains_key("g");
        assert_eq!(has_new, renames == first, "{case}");
        if has_new && way.contains(" is ") {
            continue;
        }
        if way.contains(" for ") {
            let settles = vec![("g".to_string(), vec!["f".to_string()])];
            let req = EditRequest { source: Some(f("g", 100, 1)), author: "human:main".into(), intent: way.clone(), settles, ..Default::default() };
            let r = cb.edit("main", &req).await.unwrap();
            assert!(r.todos.is_empty(), "{case}: {:?}", r.todos);
            whole(&mut cb, "main", &case).await;
        } else {
            does(&mut cb, way).await;
            if has_new && name.as_deref() == Some("g") {
                // An edit by the new name may know nothing of the conflict, so that stays.
                assert_eq!(held(&mut cb, "main").await, ["f"], "{case}");
                does(&mut cb, "main: no f").await;
            }
        }
        let is = match name {
            Some(name) => code(&mut cb, "main", name).await,
            None => String::new(),
        };
        for line in ["x + main", "y + main", "z + main"] {
            does(&mut cb, line).await;
        }
        for b in ["main", "x", "y", "z"] {
            let case = format!("{case}: {b}");
            assert!(held(&mut cb, b).await.is_empty(), "{case}");
            // Without the older name, what the first side made of it stays.
            let names: Vec<&str> = match name {
                Some(name) => vec![name, "total"],
                None => has_new.then_some("g").into_iter().collect(),
            };
            assert_eq!(all_names(&mut cb, b).await, names, "{case}");
            if let Some(name) = name {
                assert_eq!(code(&mut cb, b, name).await, is, "{case}");
                assert_eq!(code(&mut cb, b, "total").await, format!("fn total(): Int {{ {name}(0) }}"), "{case}");
            }
        }
    }
}

/// Two give a function the same new name, and a third one another.
#[tokio::test]
async fn an_old_name_does_not_come_back() {
    let start = [
        &on("main", "f", 1, 1),
        "x of main",
        "y of main",
        "x: f is b",
        "y: f is c",
        "main: f is b",
        &on("main", "b", 1, 14),
        &on("y", "c", 19, 1),
        "y + main",
        "y + x",
    ];
    let mut cb = all(&start).await;
    assert_eq!((held(&mut cb, "y").await, all_names(&mut cb, "y").await), (vec![], vec!["b".to_string(), "c".to_string()]));
    for name in ["b", "c"] {
        assert_eq!(code(&mut cb, "y", name).await, f(name, 19, 14));
    }
}

/// What a change of the random test did.
enum Did {
    /// A new function, by number, or a new name for one: `was` is the change that gave it the last.
    Named {
        of: usize,
        name: String,
        was: Option<usize>,
    },
    /// The function that has its name by that change calls another one now. `at` stands in its code.
    Wrote {
        it: usize,
        calls: Option<usize>,
        at: usize,
    },
    Deleted {
        it: usize,
    },
}

/// The changes of the random test, each with those that whoever made it had.
#[derive(Default)]
struct Changes(Vec<(BTreeSet<usize>, Vec<Did>)>);

impl Changes {
    fn add(&mut self, had: &BTreeSet<usize>, did: Vec<Did>) -> usize {
        let id = self.0.len();
        self.0.push((had | &[id].into(), did));
        id
    }

    fn knows(&self, one: usize, other: usize) -> bool {
        one != other && self.0[one].0.contains(&other)
    }

    fn did<'a>(&'a self, on: &'a BTreeSet<usize>) -> impl Iterator<Item = (usize, &'a Did)> {
        on.iter().flat_map(|i| self.0[*i].1.iter().map(|d| (*i, d)))
    }

    /// The function that a change gave a name to, that name, and the change that gave it the last.
    fn named(&self, it: usize) -> (usize, &str, Option<usize>) {
        let named = self.0[it].1.iter().find_map(|d| if let Did::Named { of, name, was } = d { Some((*of, name.as_str(), *was)) } else { None });
        named.unwrap()
    }

    /// The changes that gave a function its names up to one, the newest first.
    fn path(&self, it: usize) -> Vec<usize> {
        std::iter::successors(Some(it), |it| self.named(*it).2).collect()
    }

    /// The functions on a branch that has these changes, each as the change that gave it its name.
    fn there(&self, on: &BTreeSet<usize>) -> Vec<usize> {
        let gone = |it| self.did(on).any(|(_, d)| matches!(d, Did::Named { was: Some(x), .. } | Did::Deleted { it: x } if *x == it));
        self.did(on).filter(|(i, d)| matches!(d, Did::Named { .. }) && !gone(*i)).map(|(i, _)| i).collect()
    }

    /// Does what a change did to the function it knew as `it` go for `to` too? It does if that was one
    /// for whoever made it, and they knew it by no other name.
    fn is_to(&self, by: usize, it: usize, to: usize) -> bool {
        let known = &self.0[by].0;
        let was = self.path(to).into_iter().find(|n| known.contains(n));
        was.is_some_and(|was| self.there(known).iter().chain([&it]).filter(|n| self.path(**n).contains(&was)).all(|n| *n == it) && self.path(it).contains(&was))
    }

    /// The last changes to its code: each with what that calls and what stands in it.
    fn wrote(&self, on: &BTreeSet<usize>, to: usize) -> Vec<(usize, Option<usize>, usize)> {
        let wrote = self.did(on).filter_map(|(i, d)| if let Did::Wrote { it, calls, at } = d { Some((i, *it, *calls, *at)) } else { None });
        let wrote: Vec<_> = wrote.filter(|(i, it, ..)| self.is_to(*i, *it, to)).collect();
        wrote.iter().filter(|(i, ..)| !wrote.iter().any(|(other, ..)| self.knows(*other, *i))).map(|(i, _, calls, at)| (*i, *calls, *at)).collect()
    }

    /// Those who deleted it by another name and didn't know of this one, unless somebody did something
    /// to it since.
    fn deleted(&self, on: &BTreeSet<usize>, to: usize) -> Vec<(usize, usize)> {
        let by = self.did(on).filter_map(|(i, d)| if let Did::Deleted { it } = d { Some((i, *it)) } else { None });
        let by = by.filter(|(i, it)| *it != to && self.is_to(*i, *it, to));
        let since = |i: usize| {
            let wrote = self.did(on).any(|(w, d)| matches!(d, Did::Wrote { it, .. } if self.is_to(w, *it, to)) && self.knows(w, i));
            wrote || self.path(to).into_iter().any(|n| self.knows(n, i))
        };
        by.filter(|(i, _)| !since(*i)).collect()
    }

    /// What goes on under another name that somebody deleted: that name, and the one that it had.
    fn goes_on(&self, on: &BTreeSet<usize>) -> BTreeSet<(&str, &str)> {
        self.there(on).into_iter().flat_map(|to| self.deleted(on, to).into_iter().map(move |(_, it)| (self.named(to).1, self.named(it).1))).collect()
    }
}

/// Three people who give functions new names, trade those, delete some and write new ones with names
/// that are free again, each without knowing of the others. After every step each name holds the
/// function that somebody gave it to, with the last changes to it, and code calls the one that whoever
/// wrote it meant.
#[tokio::test]
async fn names_are_whose_they_were_given_to() {
    const WHO: [&str; 3] = ["main", "one", "two"];
    let env = |k: &str, or: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let app = |name: &str, of: usize, at: usize, calls: Option<&str>| {
        let calls = calls.map(|c| format!(" + {c}(x)")).unwrap_or_default();
        format!("fn {name}(x: Int): Int {{ x + {} * {at}{calls} }}", 1000 + of)
    };
    let number = |code: &str| {
        code.split_once('{').unwrap().1.split(|c: char| !c.is_ascii_digit()).find_map(|w| w.parse().ok().filter(|n| *n >= 1000)).map(|n: usize| n - 1000)
    };
    let called = |code: &str| code.rsplit_once("(x)").and_then(|(c, _)| c.rsplit(' ').next()).map(str::to_string);
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let first = env("NAMES_SEED", 61);
    for seed in first..first + env("NAMES_COUNT", 60) {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (seed * 7907));
        let mut cb = fresh().await;
        let mut all = Changes::default();
        let mut start = BTreeSet::new();
        for (of, name) in ["a", "b", "c"].iter().enumerate() {
            let calls = of.checked_sub(1);
            let did = vec![Did::Named { of, name: name.to_string(), was: None }, Did::Wrote { it: of, calls, at: 0 }];
            start.insert(all.add(&start, did));
        }
        does(&mut cb, &format!("main: {}\n{}\n{}", app("a", 0, 0, None), app("b", 1, 0, Some("a")), app("c", 2, 0, Some("b")))).await;
        let mut on: BTreeMap<&str, BTreeSet<usize>> = WHO.iter().map(|w| (*w, start.clone())).collect();
        for b in &WHO[1..] {
            cb.fork("main", b).await.unwrap();
        }
        // Nobody goes back to a name that a function had: that is as if it never got another.
        let mut ever: BTreeSet<(usize, String)> = [(0, "a".into()), (1, "b".into()), (2, "c".into())].into();
        // Those with two last changes. Nothing is said of their code.
        let mut unclear: BTreeSet<usize> = BTreeSet::new();
        let (mut did, mut last) = (vec![format!("seed {seed}")], 2);
        for step in 1..=24 {
            let who = WHO[rng.below(3)];
            let has = on[who].clone();
            let there = all.there(&has);
            let before = names(&mut cb, who).await;
            // The code that is left on something that is gone, with what that was called.
            let left_on = |all: &Changes, on: &BTreeSet<usize>, unclear: &BTreeSet<usize>| -> BTreeMap<usize, usize> {
                let there = all.there(on);
                let is_gone = |of: &usize| there.iter().all(|n| all.named(*n).0 != *of);
                let calls = |n: usize| if let [(_, calls, _)] = all.wrote(on, n)[..] { calls.filter(is_gone) } else { None };
                there.iter().filter(|n| !unclear.contains(&all.named(**n).0)).filter_map(|n| Some((*n, calls(*n)?))).collect()
            };
            let left = left_on(&all, &has, &unclear);
            let mut next = has.clone();
            let mut todos = None;
            if rng.below(10) < 3 {
                let from = WHO[rng.below(3)];
                if from == who {
                    continue;
                }
                next.extend(&on[from]);
                did.push(format!("{who} + {from}"));
                let r = cb.merge(from, who, "human:morgan").await.unwrap_or_else(|e| panic!("{did:#?}\n{e}"));
                *seen.entry("merges").or_default() += 1;
                let there = all.there(&next);
                let of = |name: &str| there.iter().filter(|n| all.named(**n).1 == name).map(|n| all.named(*n).0).collect::<BTreeSet<_>>();
                unclear.extend(there.iter().filter(|n| all.wrote(&next, **n).len() > 1).map(|n| all.named(*n).0));
                // Two functions want one name, or somebody deleted what another one changed.
                let clash = there.iter().map(|n| all.named(*n).1).filter(|name| of(name).len() > 1);
                let apart = |by: usize, d: &Did, n: usize| matches!(d, Did::Wrote { it, .. } if all.is_to(by, *it, n));
                let both = there.iter().filter(|n| {
                    let deleted = all.deleted(&next, **n);
                    !deleted.is_empty() && all.did(&next).any(|(w, d)| apart(w, d, **n) && deleted.iter().all(|(i, _)| !all.knows(*i, w)))
                });
                let conflicts: BTreeSet<String> = clash.chain(both.map(|n| all.named(*n).1)).map(str::to_string).collect();
                let open: BTreeSet<String> = held(&mut cb, who).await.into_iter().collect();
                // Changed by one side and deleted by the other, and there by no other name.
                let may = |name: &String| {
                    let had = |n: usize| all.path(n).into_iter().any(|n| all.named(n).1 == name);
                    let deleted = all.did(&next).filter_map(|(i, d)| if let Did::Deleted { it } = d { Some((i, *it)) } else { None });
                    let mut deleted = deleted.filter(|(_, it)| had(*it));
                    // By the name that it had before, where both sides changed it and one renamed it.
                    let changed = there.iter().any(|n| had(*n) && unclear.contains(&all.named(*n).0));
                    // What a merge wrote is news for whoever deleted it, if that had another name there. Where
                    // something else has got its new name, it is told by the one that it had.
                    let is = |n: usize| all.named(n).1 == name || had(n) && of(all.named(n).1).len() > 1;
                    let changed = changed || there.iter().any(|n| is(*n) && !all.deleted(&next, *n).is_empty());
                    changed || deleted.any(|(i, it)| all.did(&next).any(|(w, d)| apart(w, d, it) && !all.knows(i, w)))
                };
                let told = conflicts.iter().all(|n| open.contains(n) || of(n).iter().any(|n| unclear.contains(n)));
                assert!(told && open.difference(&conflicts).all(may), "{did:#?}\non {who}: conflicts {open:?}, and not {conflicts:?}");
                if !open.is_empty() {
                    *seen.entry("conflicts").or_default() += 1;
                    break;
                }
                // One that was deleted by several names is told once.
                let goes_on: BTreeSet<(&str, &str)> = r.goes_on.iter().map(|g| (g.name.as_str(), g.was.as_str())).collect();
                let [was, now] = [&has, &next].map(|on| all.goes_on(on));
                let told = |(name, _): &&(&str, &str)| was.iter().chain(&goes_on).any(|(n, _)| n == name);
                assert!(goes_on.is_subset(&now) && now.iter().all(|g| told(&g)), "{did:#?}\non {who}: {goes_on:?}, and not {now:?} after {was:?}");
                *seen.entry("goes on by another name").or_default() += goes_on.len();
                *seen.entry("two names").or_default() += there.iter().filter(|n| there.iter().any(|m| *n != m && all.named(**n).0 == all.named(*m).0)).count();
                todos = (!r.noop).then(|| r.todos.iter().map(|t| t.name.clone()).collect::<BTreeSet<String>>());
            } else {
                let used: BTreeSet<&str> = there.iter().map(|n| all.named(*n).1).collect();
                let free: Vec<String> =
                    ["a", "b", "c", "d", "e"].iter().filter(|n| !used.contains(*n)).map(|n| n.to_string()).chain([format!("n{step}")]).collect();
                let to = free[rng.below(free.len())].clone();
                let it = there[rng.below(there.len())];
                let (of, name) = (all.named(it).0, all.named(it).1.to_string());
                // What gets a name that is free takes along what was left on the one that had it, but a new
                // function nothing that it calls, or both would call each other without end.
                let mut its = vec![of];
                while let Some(n) = there.iter().find(|n| its.last() == Some(&all.named(**n).0)) {
                    its.extend(all.wrote(&has, *n).iter().find_map(|(_, calls, _)| *calls).filter(|of| !its.contains(of)));
                    if its.last() == Some(&all.named(*n).0) {
                        break;
                    }
                }
                let follow = |all: &Changes, new: bool, calls: usize| -> Vec<Did> {
                    let was = |n: &usize| before.written()[all.named(*n).1].values().flat_map(|c| c.names().to_vec()).any(|c| plain_name(&c) == to);
                    let follow = left.keys().filter(|n| if new { !its.contains(&all.named(**n).0) } else { **n != it } && was(n));
                    follow.map(|n| Did::Wrote { it: *n, calls: Some(calls), at: all.wrote(&has, *n)[0].2 }).collect()
                };
                let (line, new) = match rng.below(7) {
                    0..=3 => {
                        if !ever.insert((of, to.clone())) {
                            continue;
                        }
                        let new = [vec![Did::Named { of, name: to.clone(), was: Some(it) }], follow(&all, false, of)].into_iter().flatten().collect();
                        (format!("{who}: {name} is {to}"), new)
                    }
                    4 | 5 => {
                        last += 1;
                        ever.insert((last, to.clone()));
                        let id = all.0.len();
                        let new = vec![Did::Named { of: last, name: to.clone(), was: None }, Did::Wrote { it: id, calls: Some(of), at: step }];
                        (format!("{who}: {}", app(&to, last, step, Some(&name))), [new, follow(&all, true, last)].into_iter().flatten().collect())
                    }
                    // Only one of them ever changes a function, and it calls what was there before it.
                    _ if WHO[of % 3] == who => {
                        let calls = there.iter().copied().filter(|n| all.named(*n).0 < of).min();
                        let line = format!("{who}: {}", app(&name, of, step, calls.map(|n| all.named(n).1)));
                        (line, vec![Did::Wrote { it, calls: calls.map(|n| all.named(n).0), at: step }])
                    }
                    _ => {
                        // Nobody deletes what is still called.
                        let calls = |n: &usize| all.wrote(&has, *n).iter().any(|(_, calls, _)| *calls == Some(of)) || unclear.contains(&all.named(*n).0);
                        let others = there.iter().filter(|n| all.named(**n).0 == of).count() > 1;
                        if there.len() < 2 || others || there.iter().any(calls) {
                            continue;
                        }
                        (format!("{who}: no {name}"), vec![Did::Deleted { it }])
                    }
                };
                did.push(line.clone());
                *seen.entry("goes on with what has the name").or_default() += new.iter().filter(|d| matches!(d, Did::Wrote { at, .. } if *at != step)).count();
                act(&mut cb, &line).await;
                next.insert(all.add(&has, new));
            }

            let ns = names(&mut cb, who).await;
            let there = all.there(&next);
            assert_eq!(ns.keys().map(String::as_str).collect::<BTreeSet<_>>(), there.iter().map(|n| all.named(*n).1).collect(), "{did:#?}\non {who}");
            let (was_left, left) = (left, left_on(&all, &next, &unclear));
            // Code that was left on one of two functions which had the same name and are gone stays there,
            // also if that one is there again: nothing says which of them it was for.
            let gone = |c: &str| {
                let had = |(_, d): (usize, &Did)| {
                    if let Did::Named { of, name, .. } = d
                        && name == plain_name(c)
                    {
                        Some(*of)
                    } else {
                        None
                    }
                };
                all.did(&has).filter_map(had).filter(|of| all.there(&has).iter().all(|n| all.named(*n).0 != *of)).collect::<BTreeSet<_>>().len()
            };
            let names_of =
                |n: &usize| before.written().get(all.named(*n).1).into_iter().flat_map(|m| m.values()).flat_map(|c| c.names().to_vec()).collect::<Vec<_>>();
            if was_left.keys().filter(|n| !left.contains_key(n)).any(|n| names_of(n).iter().any(|c| gone(c) > 1)) {
                *seen.entry("left on one of two").or_default() += 1;
                break;
            }
            for n in &there {
                let (of, name, _) = all.named(*n);
                let code = cb.view(&ns, name).await.unwrap();
                let is = format!("{did:#?}\non {who}: {code}");
                assert_eq!(number(&code), Some(of), "{is}\n{name} was {of}");
                let [(_, calls, at)] = all.wrote(&next, *n)[..] else { continue };
                if unclear.contains(&of) {
                    continue;
                }
                assert!(code.contains(&format!("{} * {at}", 1000 + of)), "{is}\nisn't of step {at}");
                let Some(name) = called(&code) else {
                    assert_eq!(calls, None, "{is}\ncalls nothing");
                    continue;
                };
                let other = cb.view(&ns, &name).await.unwrap();
                assert_eq!((number(&other), name.starts_with('#')), (calls, left.contains_key(n)), "{is}\ncalls {other}");
            }
            if let Some(mut todos) = todos {
                // What was left before may be told again.
                let was = |n: &usize| was_left.keys().any(|b| all.named(*b).0 == all.named(*n).0);
                let (old, new): (Vec<usize>, Vec<usize>) = left.keys().partition(|n| was(n));
                *seen.entry("left").or_default() += new.len();
                todos.retain(|name| there.iter().any(|n| all.named(*n).1 == *name && !unclear.contains(&all.named(*n).0) && !old.contains(n)));
                assert_eq!(todos, new.iter().map(|n| all.named(*n).1.to_string()).collect(), "{did:#?}\non {who}");
            }
            whole(&mut cb, who, &format!("{did:#?}")).await;
            on.insert(who, next);
        }
    }
    if (first, env("NAMES_COUNT", 60)) == (61, 60) {
        for (what, times) in
            [("merges", 100), ("two names", 20), ("conflicts", 5), ("goes on by another name", 1), ("goes on with what has the name", 1), ("left", 1)]
        {
            assert!(seen.get(what).is_some_and(|n| *n >= times), "{what}: {seen:?}");
        }
    }
}
