//! Where labelled data goes, also through functions that are used as values.

use super::batch::{codebase, edit, holds};
use shadow_codebase::Codebase;

/// What the programs of a file start with, and each one after the line `=== name`.
fn programs(file: &str) -> (&str, Vec<(&str, &str)>) {
    let (common, rest) = file.split_once("\n=== ").unwrap();
    (common, rest.split("\n=== ").map(|p| p.split_once('\n').unwrap()).collect())
}

/// Every name on the branch with its hash, and how it all prints.
async fn all_of(cb: &mut Codebase) -> (Vec<(String, String)>, String) {
    let (b, _) = cb.get_branch("main").await.unwrap().unwrap();
    let ns = cb.get_ns(&b.ns).await.unwrap();
    let mut text = Vec::new();
    for name in ns.keys() {
        text.push(cb.view(&ns, name).await.unwrap());
    }
    (ns.iter().map(|(n, h)| (n.clone(), h.clone())).collect(), text.join("\n\n"))
}

#[tokio::test]
async fn labelled_data_stays_where_a_label_says_so() {
    let (common, all) = programs(include_str!("labels/refused.txt"));
    for (head, src) in all {
        let (name, want) = head.split_once(": ").unwrap();
        let (code, words) = want.split_once(" | ").unwrap_or((want, ""));
        let mut two = codebase().await;
        edit(&mut two, common).await.unwrap();
        for (how, r) in [("in one edit", edit(&mut codebase().await, &format!("{common}\n{src}")).await), ("after the rest", edit(&mut two, src).await)] {
            let e = r.map(|_| ()).expect_err(&format!("{name}, {how}\n{src}"));
            assert!(e.contains(&format!("\"{code}\"")), "{name}, {how}: wanted {code}\n{src}\n{e}");
            assert!(words.split(" | ").all(|w| e.contains(w)), "{name}, {how}: wanted {words}\n{src}\n{e}");
        }
    }
}

#[tokio::test]
async fn labels_keep_nothing_else_out() {
    let (common, all) = programs(include_str!("labels/accepted.txt"));
    for (name, src) in all {
        let save = async |cb: &mut Codebase, text: &str| _ = edit(cb, text).await.unwrap_or_else(|e| panic!("{name}\n{text}\n{e}"));
        let (mut one, mut two, mut again) = (codebase().await, codebase().await, codebase().await);
        save(&mut one, &format!("{common}\n{src}")).await;
        holds(&mut one, src).await;
        save(&mut two, common).await;
        save(&mut two, src).await;
        let (hashes, text) = all_of(&mut one).await;
        assert_eq!(all_of(&mut two).await.0, hashes, "{name}: saved in two edits, it is something else");
        save(&mut again, &text).await;
        assert_eq!(all_of(&mut again).await.0, hashes, "{name}: what it prints is something else\n{text}");
    }
}

/// An impl that stays on its old version runs with the impls that this names. What it gives out
/// doesn't change with the ones around it.
#[tokio::test]
async fn an_impl_is_judged_by_the_impls_that_it_runs_with() {
    let base = "type Address = { street: Text @Secret, city: Text }
type Member = { id: Text, address: Address }
fn plain(t: Text): Text { t }";
    let hides = "impl Encode<Address> { fn encode(a: Address): Json { Json.from(a.city) } }";
    let shows = "impl Encode<Address> { fn encode(a: Address): Json { Json.from([a.city, a.street]) } }";
    let member = "impl Encode<Member> { fn encode(m: Member): Json { Json.from([Json.from(plain(m.id)), Json.from(m.address)]) } }";
    // After this, the impl for a member doesn't check any more.
    let moved = "fn plain(n: Int): Text { Int.toText(n) }";
    let answers = "fn show(r: Request): Member { Member { id: \"m1\", address: Address { street: \"s\", city: \"c\" } } }
fn app(): Router { Router.routes([Route.get(\"/me\", show)]) }";
    let logs = "fn note(m: Member): Unit / {Log} { Log.info(Json.encode(m)) }";
    for (before, after, leaks) in [("", hides, true), (shows, hides, true), (hides, shows, false)] {
        let mut cb = codebase().await;
        edit(&mut cb, &[base, before, member].join("\n")).await.unwrap();
        let r = edit(&mut cb, &[after, moved].join("\n")).await.unwrap();
        assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Encode.Member"]);
        for (src, code) in [(answers, "S0346"), (logs, "S0340")] {
            match edit(&mut cb, src).await {
                Err(e) => assert!(leaks && e.contains(&format!("\"{code}\"")), "{before}\n{after}\n{src}\n{e}"),
                Ok(_) => assert!(!leaks, "{before}\n{after}\n{src}"),
            }
        }
    }
}
