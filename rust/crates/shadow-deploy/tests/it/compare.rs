//! What a review is given to read: every name in its author's order, code folded and marked,
//! a few names at a time, what changed since a revision, and what lies between two versions.

use crate::away::{Away, no_answer};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest, LibChange, PatchOp};
use shadow_core::ast::LibDef;
use shadow_deploy::compare::{Comparison, Entry, Outline, Wrote, between, json_size};
use shadow_deploy::requests::{self, Opening};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

/// An edit at a time of its own: changes made in the same millisecond go in the order of their ids.
async fn edit(cb: &mut Codebase, branch: &str, src: &str, intent: &str) {
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let req = EditRequest { source: Some(src.into()), author: "human:ada".into(), intent: intent.into(), ..Default::default() };
    cb.edit(branch, &req).await.unwrap();
}

/// Open request 1, bringing `next` into main.
async fn open(cb: &mut Codebase) {
    let o = Opening { source: "next".into(), target: "main".into(), title: "Next".into(), description: String::new() };
    requests::open(cb, &o, "human:ada", None).await.unwrap();
}

/// Request 1 as a review opens it, which is the same whether some of it was in memory or not.
async fn outline(cb: &mut Codebase, since: Option<usize>, room: usize) -> Outline {
    let mut anew = Codebase::new(cb.store.clone());
    let read = requests::outline(&mut anew, None, 1, since, room).await.unwrap().1;
    for _ in 0..2 {
        assert_eq!(json!(requests::outline(cb, None, 1, since, room).await.unwrap().1), json!(read));
    }
    read
}

/// These names of request 1 with their code: the same before and after its outline was read.
async fn entries(cb: &mut Codebase, since: Option<usize>, names: &[&str]) -> Vec<Entry> {
    let mut anew = Codebase::new(cb.store.clone());
    let read = requests::entries(&mut anew, None, 1, since, names).await.unwrap();
    requests::outline(&mut anew, None, 1, since, 0).await.unwrap();
    for cb in [cb, &mut anew] {
        assert_eq!(json!(requests::entries(cb, None, 1, since, names).await.unwrap()), json!(read));
    }
    read
}

fn names(o: &Outline) -> Vec<&str> {
    o.names.iter().map(|n| n.name.as_str()).collect()
}

fn entry<'a>(o: &'a Outline, name: &str) -> &'a Entry {
    o.names.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no {name} in {:?}", names(o)))
}

const BASE: &str = "fn price(): Int { 5 }\nfn count(): Int { 2 }\nfn total(): Int { price() * count() }\ntest totalIsTen { total() == 10 }\n";

#[tokio::test]
async fn names_come_in_the_order_their_author_wrote_them_and_followers_apart() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", "fn zebra(): Int { 1 }\nfn price(): Int { 5 + 0 }\nfn apple(): Int { zebra() }\n", "Three").await;
    edit(&mut cb, "next", "fn count(): Int { 1 + 1 }", "And count").await;
    open(&mut cb).await;
    let o = outline(&mut cb, None, 1000).await;
    assert_eq!(names(&o), ["zebra", "price", "apple", "count"]);
    // Nobody edited these; what they call moved.
    assert_eq!(o.follows, ["total", "totalIsTen"]);
    let price = entry(&o, "price");
    assert_eq!((price.kind.as_str(), price.added, price.removed, price.rows, price.tests), ("fn", 1, 1, 4, Some(1)));
    assert_eq!((entry(&o, "zebra").before.is_none(), entry(&o, "zebra").tests), (true, Some(0)));
    // A small request has all its code; a large one, the first names' only.
    assert!(o.names.iter().all(|n| n.code.is_some()));
    let o = outline(&mut cb, None, 6).await;
    assert_eq!(o.names.iter().map(|n| n.code.is_some()).collect::<Vec<_>>(), [true, false, true, false], "zebra and apple take 3 rows, price and count 4");
    assert_eq!(names(&o).len(), 4);
    // The rest, a few at a time; a name it doesn't change is left out. Asked for, a name says which tests reach it.
    let rest = entries(&mut cb, None, &["count", "price", "nope"]).await;
    assert_eq!(rest.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["count", "price"]);
    assert!(rest.iter().all(|n| n.code.is_some() && n.tested_by == ["totalIsTen"]), "{rest:?}");
    // Someone who follows a link to a follower sees it too.
    let total = entries(&mut cb, None, &["total"]).await;
    assert_eq!((total[0].added, total[0].removed), (0, 0));
}

#[tokio::test]
async fn rows_say_how_high_the_code_is_where_lines_wrap() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn f(): Text { \"short\" }", "base").await;
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", &format!("fn f(): Text {{ \"{}\" }}", "long ".repeat(30)), "Longer").await;
    open(&mut cb).await;
    let diff = requests::compared(&mut cb, None, 1, None).await.unwrap().1.unwrap();
    let mut rows = async |width| diff.outline(&mut cb, 0, width, None).await.unwrap().names[0].rows;
    assert_eq!((rows(None).await, rows(Some(100)).await, rows(Some(50)).await), (4, 5, 7), "the line it adds has 154 characters");
}

#[tokio::test]
async fn code_is_numbered_folded_and_marked() {
    let mut cb = fresh().await;
    let body = |label: &str| {
        let lets: String = (1..=12).map(|i| format!("  let v{i} = {i} * 2;\n")).collect();
        format!(
            "fn rate(): Int {{ 3 }}\nfn sum(on: Bool): Text / {{Log}} {{\n{lets}  Log.info(\"{label}\");\n  if on {{ Int.toText(v1 + v12 + rate()) }} else {{ \"none\" }}\n}}\n"
        )
    };
    edit(&mut cb, "main", &body("summing now"), "base").await;
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", &body("adding now"), "Say it better").await;
    open(&mut cb).await;
    let o = outline(&mut cb, None, 100).await;
    assert_eq!(entry(&o, "sum").rows, 9, "the first line, a fold, and the 7 lines around the change");
    let v = json!(entry(&o, "sum").code);
    let runs = v.as_array().unwrap();
    assert_eq!(
        runs.iter().map(|r| (r["folded"] == true, r["lines"].as_array().unwrap().len(), r["more"].as_u64().unwrap())).collect::<Vec<_>>(),
        [(false, 1, 0), (true, 9, 0), (false, 7, 0)]
    );
    let lines: Vec<&Value> = runs.iter().flat_map(|r| r["lines"].as_array().unwrap()).collect();
    let find = |op: &str, text: &str| -> &Value {
        lines
            .iter()
            .find(|l| l["op"] == op && l["s"].as_array().unwrap().iter().any(|p| p["t"].as_str().unwrap().contains(text)))
            .unwrap_or_else(|| panic!("no {op}{text} in {v}"))
    };
    // Numbered on each side.
    let (was, is) = (find("-", "summing"), find("+", "adding"));
    assert_eq!((was["a"].as_u64(), was["b"].as_u64(), is["a"].as_u64(), is["b"].as_u64()), (Some(14), None, None, Some(14)));
    // What each piece is, and which words changed.
    let pieces = |l: &Value| {
        l["s"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["t"].as_str().unwrap().to_string(), p["c"].as_str().unwrap_or("").to_string(), p["x"] == true))
            .collect::<Vec<_>>()
    };
    let p = pieces(is);
    let has = |t: &str, c: &str, x: bool| p.contains(&(t.to_string(), c.to_string(), x));
    assert!(has("Log.info", "b", false) && has("adding", "s", true) && has(" now\"", "s", false), "{p:?}");
    let p: Vec<_> = lines.iter().filter(|l| l["op"] == " ").flat_map(|l| pieces(l)).collect();
    let has = |t: &str, c: &str| p.contains(&(t.to_string(), c.to_string(), false));
    assert!(has("if", "k") && has("else", "k") && has("rate", "n") && has("Int.toText", "b") && has("\"none\"", "s"), "{p:?}");
    // Joined again, the pieces are the line.
    assert_eq!(pieces(is).iter().map(|p| p.0.as_str()).collect::<String>(), "  Log.info(\"adding now\");");
}

#[tokio::test]
async fn the_same_edit_in_many_places_is_said_to_be_the_same() {
    let mut cb = fresh().await;
    let each = |of: &str| {
        let fns: String = ["a", "b", "c"].iter().map(|n| format!("fn use.{n}(x: Int): Int {{ {of}(x) + {} }}\n", n.len() + x_of(n))).collect();
        format!("fn old(x: Int): Int {{ x }}\nfn new(x: Int): Int {{ x + 1 }}\n{fns}fn other(x: Int): Int {{ x }}\n")
    };
    fn x_of(n: &str) -> usize {
        n.as_bytes()[0] as usize
    }
    edit(&mut cb, "main", &each("old"), "base").await;
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", &each("new").replace("other(x: Int): Int { x }", "other(x: Int): Int { x * 3 }"), "Use new").await;
    open(&mut cb).await;
    let o = outline(&mut cb, None, 100).await;
    let like = |n: &str| entry(&o, n).like.clone();
    assert!(like("use.a").is_some() && like("use.a") == like("use.b") && like("use.b") == like("use.c"), "{:?}", names(&o));
    assert_eq!(like("other"), None);
}

/// The code under its namespaces, each where its first name comes up, then the tests; and each name
/// knows its section, which names with the same edit share.
#[tokio::test]
async fn a_review_shows_code_by_namespace_then_tests_and_says_where_each_name_is() {
    let mut cb = fresh().await;
    let base = "fn old(x: Int): Int { x }\nfn new(x: Int): Int { x + 1 }\n\
                fn b.two(): Int { old(2) }\nfn a.one(): Int { old(1) }\nfn b.one(): Int { old(3) }\nfn lone(): Int { 1 }\n";
    edit(&mut cb, "main", base, "base").await;
    cb.fork("main", "next").await.unwrap();
    let uses =
        "test isOne { lone() == 1 || true }\nfn b.two(): Int { new(2) }\nfn a.one(): Int { new(1) }\nfn lone(): Int { 1 + 0 }\nfn b.one(): Int { new(3) }";
    edit(&mut cb, "next", uses, "Use new").await;
    edit(&mut cb, "next", "fn a.more(): Int { a.one() }\nfn b.more(): Int { b.one() + lone() }", "More").await;
    open(&mut cb).await;

    let o = outline(&mut cb, None, 100).await;
    let all = [
        ("b.two", 0, None),
        ("b.one", 0, Some("b.two")),
        ("b.more", 1, None),
        ("a.one", 0, Some("b.two")),
        ("a.more", 2, None),
        ("lone", 3, None),
        ("isOne", 4, None),
    ];
    let spots = |o: &Outline| -> Vec<(String, usize, Option<String>)> {
        o.names.iter().map(|n| (n.name.clone(), n.spot.as_ref().unwrap().section, n.spot.as_ref().unwrap().under.clone())).collect()
    };
    let these = |xs: &[(&str, usize, Option<&str>)]| -> Vec<(String, usize, Option<String>)> {
        xs.iter().map(|(n, s, u)| (n.to_string(), *s, u.map(String::from))).collect()
    };
    assert_eq!((spots(&o), o.all), (these(&all), None));

    // One of its changes is a review of its own, which says where the rest is.
    let (v, diff) = requests::compared(&mut cb, None, 1, None).await.unwrap();
    let (diff, more) = (diff.unwrap(), v.changes[1].id.as_str());
    let part = diff.outline(&mut cb, 100, None, Some(more)).await.unwrap();
    assert_eq!((spots(&part), part.all), (these(&[("a.more", 0, None), ("b.more", 1, None)]), Some(7)));
    assert_eq!((part.more_names, part.follows.len()), (0, 0));
    let places = diff.places(&mut cb, Some(more)).await.unwrap();
    let at = |n: &str| (places[n].section, places[n].under.as_deref(), places[n].whole);
    assert_eq!((places.len(), at("a.more"), at("b.more")), (7, (0, None, false), (1, None, false)));
    assert_eq!((at("a.one"), at("isOne")), ((0, Some("b.two"), true), (4, None, true)));
    let places = diff.places(&mut cb, None).await.unwrap();
    assert!(all.iter().all(|(n, section, under)| (places[*n].section, places[*n].under.as_deref(), places[*n].whole) == (*section, *under, false)));
}

/// A page reads so much JSON at once: code goes first, then names are only counted.
#[tokio::test]
async fn an_outline_leaves_out_what_does_not_fit() {
    let mut cb = fresh().await;
    let uses: String = (0..40).map(|i| format!("fn use.a{i}(): Int {{ one() + {i} }}\n")).collect();
    let all = |to: usize| (0..20).map(|i| format!("fn step.b{i}(): Int {{ {i} * {to} }}\n")).collect::<String>();
    edit(&mut cb, "main", &format!("fn one(): Int {{ 1 }}\n{uses}{}", all(1)), "base").await;
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", &format!("fn one(): Int {{ 2 }}\n{}", all(2)), "More").await;
    open(&mut cb).await;
    let o = outline(&mut cb, None, 1000).await;
    assert_eq!((o.names.len(), o.follows.len(), o.more_names, o.more_follows), (21, 40, 0, 0));
    let size = json_size(&o);
    let fit = |most: usize| {
        let mut x = o.clone();
        x.fit(most);
        assert_eq!((x.names.len() + x.more_names, x.follows.len() + x.more_follows), (21, 40), "every name is there or counted");
        assert!(json_size(&x) <= most + 100, "{} bytes, not {most}", json_size(&x));
        assert!(names(&o).starts_with(&names(&x)) && o.follows.starts_with(&x.follows));
        (x.names.iter().filter(|n| n.code.is_some()).count(), x.names.len(), x.follows.len())
    };
    // Followers get at most a tenth of it.
    assert_eq!(fit(size * 2), (21, 21, 40));
    let (code, whole, _) = fit(size - 1000);
    assert!(code < 21 && whole == 21, "{code} with code of {whole}");
    let bare = json_size(&outline(&mut cb, None, 0).await);
    let (code, some, follows) = fit(bare / 4);
    assert!(code < some && (2..10).contains(&some) && (5..40).contains(&follows), "{code} with code of {some}, {follows} follow");
    assert_eq!(fit(0), (0, 0, 0));
}

#[tokio::test]
async fn a_revision_shows_what_is_new_since_the_one_before_and_what_was_seen_stays_seen() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", "fn price(): Int { 6 }\nfn count(): Int { 3 }\nfn total(): Int { price() * count() + 1 }\ntest totalIsTen { total() == 19 }", "More")
        .await;
    open(&mut cb).await;
    let first = outline(&mut cb, None, 100).await;
    edit(&mut cb, "next", "fn count(): Int { 4 }\ntest totalIsTen { total() == 25 }", "Even more").await;
    requests::revise(&mut cb, 1, "human:ada", None).await.unwrap();
    let now = outline(&mut cb, None, 100).await;
    assert_eq!(names(&now), ["price", "count", "total", "totalIsTen"]);
    // `total` has another hash by now (it calls count), and still reads the same.
    let (was, is) = (entry(&first, "total"), entry(&now, "total"));
    assert!(was.after != is.after && was.seen == is.seen);
    assert_ne!(entry(&first, "count").seen, entry(&now, "count").seen);
    let since = outline(&mut cb, Some(1), 100).await;
    assert_eq!((names(&since), since.follows.clone()), (vec!["count", "totalIsTen"], vec!["total".to_string()]));
    let code = json!(entry(&since, "count").code);
    let was: Vec<&Value> = code[0]["lines"].as_array().unwrap().iter().filter(|l| l["op"] == "-").collect();
    assert!(was.len() == 1 && was[0]["s"].to_string().contains('3'), "{code}");
    // Who reads only what changed since has seen all of it, so it counts as seen in the whole.
    let part = entries(&mut cb, Some(1), &["count"]).await;
    assert!(part[0].seen == entry(&now, "count").seen && entry(&since, "count").seen == part[0].seen);
    assert!(requests::outline(&mut cb, None, 1, Some(3), 0).await.is_err(), "there is no revision 3");
    // Merged, there is nothing left to compare a revision with.
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    assert_eq!(names(&outline(&mut cb, None, 100).await), ["price", "count", "total", "totalIsTen"]);
    assert!(requests::outline(&mut cb, None, 1, Some(1), 0).await.is_err());
}

#[tokio::test]
async fn there_is_no_review_while_the_store_gives_no_answer() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", "fn price(): Int { 6 }\ntest totalIsTen { total() == 12 }", "Six").await;
    open(&mut cb).await;
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    let store = Arc::new(Away::new(cb.store.clone(), "defs/"));
    let mut later = Codebase::new(store.clone());
    // One that shows no code would look as if nothing was written.
    assert!(no_answer(requests::outline(&mut later, None, 1, None, 100).await));
    assert!(no_answer(requests::entries(&mut later, None, 1, None, &["price"]).await));
    store.is_back();
    let o = outline(&mut later, None, 100).await;
    assert_eq!((names(&o), entry(&o, "price").added, entry(&o, "price").tests), (vec!["price", "totalIsTen"], 1, Some(1)));
}

#[tokio::test]
async fn a_review_shows_all_of_the_new_code_when_old_code_is_gone() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let base = cb.ns_hash_of("main").await.unwrap();
    let price = cb.get_ns(&base).await.unwrap()["price"].clone();
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", "fn price(): Int { 6 }\ntest totalIsTen { total() == 12 }", "Six").await;
    open(&mut cb).await;
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    assert!(cb.store.delete(&format!("defs/{price}")).await.unwrap());
    let mut later = Codebase::new(cb.store.clone());
    let o = requests::outline(&mut later, None, 1, None, 100).await.unwrap().1;
    assert_eq!(names(&o), ["price", "totalIsTen"]);
    assert!(o.names.iter().all(|n| (n.added, n.removed) == (3, 0) && n.code.is_some()), "{o:?}");
}

#[tokio::test]
async fn what_a_change_wrote_never_looks_as_if_it_only_followed() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let served = cb.ns_hash_of("main").await.unwrap();
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", "fn price(): Int { 6 }", "Six").await;
    edit(&mut cb, "next", "fn count(): Int { 3 }", "Three").await;
    open(&mut cb).await;
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    let offered = cb.ns_hash_of("main").await.unwrap();
    let (id, merge) = between(&cb, Some(&served), &offered).await.unwrap().remove(0);
    let away = Away::new(cb.store.clone(), "patches/");
    assert!(no_answer(Wrote::patch(&Codebase::new(Arc::new(away)), &id, &merge).await));
    // One of its two changes is gone for good.
    let six = &merge.set.as_ref().unwrap().added[0];
    assert!(cb.store.delete(&format!("patches/{six}")).await.unwrap());
    let mut later = Codebase::new(cb.store.clone());
    let wrote = [Wrote::patch(&later, &id, &merge).await.unwrap()];
    let (before, after) = (later.get_ns(&served).await.unwrap(), later.get_ns(&offered).await.unwrap());
    let c = Comparison::new(&mut later, before, after, &wrote).await.unwrap();
    assert_eq!((c.written, c.follows), (vec!["count".to_string(), "price".into()], vec!["total".to_string(), "totalIsTen".into()]));
}

/// Give something on main another name.
async fn rename(cb: &mut Codebase, from: &str, to: &str) {
    let renames = vec![(from.into(), to.into())];
    cb.edit("main", &EditRequest { author: "human:bo".into(), intent: format!("Call it {to}"), renames, ..Default::default() }).await.unwrap();
}

/// The request's author knows nothing of the new name, so none of the changes has it.
#[tokio::test]
async fn a_change_to_what_main_has_renamed_is_shown_by_the_new_name() {
    for another in [None, Some("fn price(): Text { \"no price\" }")] {
        let mut cb = fresh().await;
        edit(&mut cb, "main", BASE, "base").await;
        cb.fork("main", "next").await.unwrap();
        edit(&mut cb, "next", "fn zebra(): Int { 1 }\nfn price(): Int { 5 + 0 }\nfn apple(): Int { 2 }", "Three").await;
        edit(&mut cb, "next", "fn price(): Int { 5 + 1 }", "Raise it").await;
        open(&mut cb).await;
        rename(&mut cb, "price", "cost").await;
        if let Some(price) = another {
            edit(&mut cb, "main", price, "Another one").await;
        }
        let served = cb.ns_hash_of("main").await.unwrap();
        let (v, _) = requests::compared(&mut cb, None, 1, None).await.unwrap();
        let ids: Vec<String> = v.changes.iter().map(|c| c.id.clone()).collect();

        let o = outline(&mut cb, None, 100).await;
        assert_eq!((names(&o), &o.follows[..]), (vec!["zebra", "cost", "apple"], &["total".to_string(), "totalIsTen".into()][..]));
        let shows = |o: &Outline, line: &str| {
            let cost = entry(o, "cost");
            assert_eq!((cost.renamed_from.as_deref(), cost.added, cost.removed), (None, 1, 1));
            let code = json!(cost.code);
            let new = code[0]["lines"].as_array().unwrap().iter().filter(|l| l["op"] == "+");
            let text = |l: &Value| l["s"].as_array().unwrap().iter().map(|p| p["t"].as_str().unwrap()).collect::<String>();
            assert_eq!(new.map(text).collect::<Vec<_>>(), [format!("  {line}")], "{code}");
        };
        shows(&o, "5 + 1");
        assert_eq!(entry(&o, "cost").by, ids);
        for (id, its) in ids.iter().zip([vec!["zebra", "cost", "apple"], vec!["cost"]]) {
            let (_, d) = requests::compared(&mut cb, None, 1, None).await.unwrap();
            assert_eq!(names(&d.unwrap().outline(&mut cb, 100, None, Some(id)).await.unwrap()), its);
        }

        // So does what is new since a revision, and what the merge logs, with a review of that.
        edit(&mut cb, "next", "fn price(): Int { 5 + 2 }", "Raise it more").await;
        requests::revise(&mut cb, 1, "human:ada", None).await.unwrap();
        let since = outline(&mut cb, Some(1), 100).await;
        assert_eq!(names(&since), ["cost"]);
        shows(&since, "5 + 2");
        requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
        let merged = outline(&mut cb, None, 100).await;
        shows(&merged, "5 + 2");
        assert_eq!(merged.follows, o.follows);
        let offered = cb.ns_hash_of("main").await.unwrap();
        let steps = between(&cb, Some(&served), &offered).await.unwrap();
        assert!(steps[0].1.ops.iter().any(|op| matches!(op, PatchOp::Replace { name, .. } if name == "cost")), "{:?}", steps[0].1.ops);
        let wrote = [Wrote::patch(&cb, &steps[0].0, &steps[0].1).await.unwrap()];
        let (before, after) = (cb.get_ns(&served).await.unwrap(), cb.get_ns(&offered).await.unwrap());
        let o = Comparison::new(&mut cb, before, after, &wrote).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap();
        assert_eq!((names(&o), &o.follows), (vec!["zebra", "apple", "cost"], &merged.follows));
        shows(&o, "5 + 2");
    }
}

/// Whatever the changes say, or don't: code that says something else is never told as unedited.
#[tokio::test]
async fn only_what_says_the_same_follows() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let was = cb.ns_hash_of("main").await.unwrap();
    rename(&mut cb, "price", "cost").await;
    edit(&mut cb, "main", "fn cost(): Int { 6 }\nfn price(): Int { 0 }\nfn count(): Int { 3 }", "Three").await;
    let is = cb.ns_hash_of("main").await.unwrap();
    let (before, after) = (cb.get_ns(&was).await.unwrap(), cb.get_ns(&is).await.unwrap());
    let wrote = |names: &[&str], renames: &[(&str, &str)]| {
        let renames = renames.iter().map(|(from, to)| (from.to_string(), to.to_string())).collect();
        [Wrote { id: "a".into(), names: names.iter().map(|n| n.to_string()).collect(), renames, ..Default::default() }]
    };
    let mut compare = async |wrote: &[Wrote]| {
        let c = Comparison::new(&mut cb, before.clone(), after.clone(), wrote).await.unwrap();
        (c.written, c.follows)
    };
    let of = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    // `total` calls the price `cost` now, which is a new name for the same thing, though there is
    // another price.
    let all = wrote(&["cost", "price", "count"], &[("price", "cost")]);
    assert_eq!(compare(&all).await, (of(&["cost", "price", "count"]), of(&["total", "totalIsTen"])));
    assert_eq!(compare(&wrote(&["cost", "price"], &[("price", "cost")])).await, (of(&["cost", "price", "count"]), of(&["total", "totalIsTen"])));
    assert_eq!(compare(&wrote(&["cost", "price"], &[])).await, (of(&["cost", "price", "count", "total"]), of(&["totalIsTen"])));
}

#[tokio::test]
async fn a_type_that_others_may_look_inside_has_changed() {
    let mut cb = fresh().await;
    let email = |friends: &str| format!("opaque type Email = {{ raw: Text }} for {friends}\n");
    edit(&mut cb, "main", &format!("{}fn make(raw: Text): Email {{ Email {{ raw: raw }} }}\nfn show(e: Email): Text {{ e.raw }}", email("make, show")), "base")
        .await;
    let served = cb.ns_hash_of("main").await.unwrap();
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", &format!("fn host(e: Email): Text {{ Text.trim(e.raw) }}\n{}", email("make, show, host")), "Let host in").await;
    open(&mut cb).await;
    let o = outline(&mut cb, None, 100).await;
    let was = |o: &Outline| {
        let e = entry(o, "Email");
        assert_eq!((e.kind.as_str(), e.added, e.removed, e.by.len()), ("type", 1, 1, 1));
        assert_eq!(e.before, e.after, "the same type");
    };
    assert_eq!(names(&o), ["host", "Email"], "both were written, and nobody else changes");
    assert!(o.follows.is_empty());
    was(&o);
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    was(&outline(&mut cb, None, 100).await);

    // Between two versions, whether or not patches lead from one to the other.
    let offered = cb.ns_hash_of("main").await.unwrap();
    let mut wrote = vec![];
    for (id, p) in between(&cb, Some(&served), &offered).await.unwrap() {
        wrote.push(Wrote::patch(&cb, &id, &p).await.unwrap());
    }
    let (a, b) = (cb.get_ns(&served).await.unwrap(), cb.get_ns(&offered).await.unwrap());
    let o = Comparison::new(&mut cb, a.clone(), b.clone(), &wrote).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap();
    assert_eq!(names(&o), ["host", "Email"]);
    let o = Comparison::new(&mut cb, b, a, &[]).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap();
    assert_eq!(names(&o), ["Email", "host"]);

    // Someone on the list with another name is no news about the type.
    let renames = vec![("host".to_string(), "domain".to_string())];
    let r = cb.edit("main", &EditRequest { author: "human:ada".into(), intent: "Say domain".into(), renames, ..Default::default() }).await.unwrap();
    let patches = between(&cb, Some(&r.base), &r.result).await.unwrap();
    let wrote = [Wrote::patch(&cb, &patches[0].0, &patches[0].1).await.unwrap()];
    let (a, b) = (cb.get_ns(&r.base).await.unwrap(), cb.get_ns(&r.result).await.unwrap());
    assert_eq!(names(&Comparison::new(&mut cb, a, b, &wrote).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap()), ["domain"]);
}

#[tokio::test]
async fn what_lies_between_two_versions_is_what_their_patches_wrote() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let served = cb.ns_hash_of("main").await.unwrap();
    cb.fork("main", "next").await.unwrap();
    edit(&mut cb, "next", "fn zebra(): Int { 1 }\nfn price(): Int { 5 + 0 }\n", "On a branch").await;
    open(&mut cb).await;
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    // A library brings many names; it is one line of a review.
    let f = cb.get_ns(&served).await.unwrap()["price"].clone();
    let pin = |version: &str| LibDef {
        name: "acme/geo".into(),
        version: version.into(),
        release: String::new(),
        exports: [("area".to_string(), f.clone()), ("side".to_string(), f.clone())].into(),
        allow: vec![],
        publisher: String::new(),
        human: false,
        require_human: false,
        sealed: None,
        tables: None,
        source: None,
    };
    let def = cb.put_lib(pin("1.0.0"));
    let libs = vec![LibChange { alias: "geo".into(), def: Some(def) }];
    cb.edit("main", &EditRequest { author: "human:ada".into(), intent: "Pin geo".into(), libs, ..Default::default() }).await.unwrap();
    let offered = cb.ns_hash_of("main").await.unwrap();

    let compare = async |cb: &mut Codebase, from: Option<&str>, to: &str| {
        let patches = between(cb, from, to).await;
        let mut wrote = vec![];
        for (id, p) in patches.iter().flatten() {
            wrote.push(Wrote::patch(cb, id, p).await.unwrap());
        }
        let before = match from {
            Some(f) => cb.get_ns(f).await.unwrap(),
            None => Default::default(),
        };
        let after = cb.get_ns(to).await.unwrap();
        let o = Comparison::new(cb, before, after, &wrote).await.unwrap().outline(cb, 100, None, None).await.unwrap();
        (patches.map(|ps| ps.iter().map(|(_, p)| p.intent.clone()).collect::<Vec<_>>()), o)
    };
    let (intents, o) = compare(&mut cb, Some(&served), &offered).await;
    assert_eq!(intents.unwrap().len(), 2, "the merge and the library");
    // In the order the branch wrote them, though a merge brought them.
    assert_eq!(names(&o), ["zebra", "price", "geo"]);
    assert_eq!(entry(&o, "geo").kind, "lib");
    assert_eq!(o.follows, ["total", "totalIsTen"]);
    // The first version an environment is offered: everything is new.
    let (_, o) = compare(&mut cb, None, &served).await;
    assert_eq!((names(&o).len(), o.follows.len()), (4, 0));
    // Backwards, no patch leads there: the names that read differently, and the ones that follow.
    let (intents, o) = compare(&mut cb, Some(&offered), &served).await;
    assert_eq!(intents, None);
    assert_eq!((names(&o), o.follows.clone()), (vec!["geo", "price", "zebra"], vec!["total".to_string(), "totalIsTen".to_string()]));

    // Code of the app's own is shown, also under the library's name: where an older build let it
    // be, and where it took the place of a library that is gone.
    let pinned = cb.get_ns(&offered).await.unwrap();
    let mut own = pinned.clone();
    own.insert("geo.mine".into(), f.clone());
    let o = Comparison::new(&mut cb, pinned.clone(), own.clone(), &[]).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap();
    assert_eq!(names(&o), ["geo.mine"]);
    own.shift_remove("geo");
    own.shift_remove("geo.side");
    own.insert("geo.area".into(), pinned["price"].clone());
    let o = Comparison::new(&mut cb, pinned, own, &[]).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap();
    assert_eq!(names(&o), ["geo", "geo.area", "geo.mine"]);
}

/// Back to a version from before some changes, what they wrote is what differs.
#[tokio::test]
async fn changes_that_are_taken_back_are_read_the_other_way() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let older = cb.ns_hash_of("main").await.unwrap();
    let renames = vec![("price".into(), "cost".into())];
    cb.edit("main", &EditRequest { author: "human:ada".into(), intent: "Call it a cost".into(), renames, ..Default::default() }).await.unwrap();
    edit(&mut cb, "main", "fn cost(): Int { 6 }\nfn zebra(): Int { 1 }", "Raise it").await;
    let served = cb.ns_hash_of("main").await.unwrap();
    let steps = between(&cb, Some(&older), &served).await.unwrap();
    let mut undone = vec![];
    for (id, p) in steps.iter().rev() {
        undone.push(Wrote::patch(&cb, id, p).await.unwrap().undone());
    }
    let (before, after) = (cb.get_ns(&served).await.unwrap(), cb.get_ns(&older).await.unwrap());
    let o = Comparison::new(&mut cb, before, after, &undone).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap();
    assert_eq!((names(&o), o.follows.clone()), (vec!["zebra", "price"], vec!["total".to_string(), "totalIsTen".to_string()]));
    let price = entry(&o, "price");
    assert_eq!((price.renamed_from.as_deref(), &price.by), (Some("cost"), &vec![steps[1].0.clone(), steps[0].0.clone()]));
    let zebra = entry(&o, "zebra");
    assert_eq!((&zebra.after, &zebra.by), (&None, &vec![steps[1].0.clone()]));
}

/// A library brings names by the hundred: its entry says which version it is, and what came and went.
#[tokio::test]
async fn a_library_shows_its_version_and_the_names_that_came_and_went() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let served = cb.ns_hash_of("main").await.unwrap();
    let f = cb.get_ns(&served).await.unwrap()["price"].clone();
    let mut pin = async |version: &str, names: &[&str]| {
        let def = LibDef {
            name: "acme/geo".into(),
            version: version.into(),
            release: String::new(),
            exports: names.iter().map(|n| (n.to_string(), f.clone())).collect(),
            allow: vec![],
            publisher: "key".into(),
            human: false,
            require_human: false,
            sealed: None,
            tables: None,
            source: None,
        };
        let from = cb.ns_hash_of("main").await.unwrap();
        let libs = vec![LibChange { alias: "geo".into(), def: Some(cb.put_lib(def)) }];
        cb.edit("main", &EditRequest { author: "human:ada".into(), intent: "Pin geo".into(), libs, ..Default::default() }).await.unwrap();
        let (before, after) = (cb.get_ns(&from).await.unwrap(), cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap());
        let o = Comparison::new(&mut cb, before, after, &[]).await.unwrap().outline(&mut cb, 100, None, None).await.unwrap();
        let code = json!(entry(&o, "geo").code);
        let lines = code.as_array().unwrap().iter().flat_map(|run| run["lines"].as_array().unwrap());
        let text = |l: &Value| l["s"].as_array().unwrap().iter().map(|p| p["t"].as_str().unwrap()).collect::<String>();
        lines.map(|l| format!("{} {}", l["op"].as_str().unwrap(), text(l))).collect::<Vec<_>>()
    };
    assert_eq!(pin("1.0.0", &["area", "side"]).await, ["+ // library geo = acme/geo 1.0.0, published by key", "+ // allowed effects: {}"]);
    assert_eq!(
        pin("2.0.0", &["area", "volume", "width"]).await,
        [
            "- // library geo = acme/geo 1.0.0, published by key",
            "+ // library geo = acme/geo 2.0.0, published by key",
            "  // allowed effects: {}",
            "- // exports geo.side",
            "+ // exports geo.volume",
            "+ // exports geo.width",
        ]
    );
}
