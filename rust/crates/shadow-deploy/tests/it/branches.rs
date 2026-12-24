//! Deleting branches: which ones may go, what whoever does it is told, and what goes on without them.

use crate::agility::{ed, root};
use crate::live::Live;
use crate::requests::{edit, opening};
use serde_json::{Value, json};
use shadow_deploy::SoftwareSigner;
use shadow_deploy::branches::{Deleted, Done, Which, delete, restore};
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::propose::sign_and_land;
use shadow_deploy::requests::{self, Offered, Opening};
use shadow_deploy::trust::{Trust, write_trust_root};

const ADA: &str = "human:ada";

/// Changes on `branch`, which is made from `main` first, one for each of these names.
async fn branch(live: &mut Live, branch: &str, names: &[&str]) {
    live.envs.cb.fork("main", branch).await.unwrap();
    for name in names {
        edit(&mut live.envs.cb, branch, &format!("fn {name}(): Int {{ 1 }}"), &format!("Add {name}"), ADA).await;
    }
}

async fn merged(live: &mut Live, from: &str) {
    live.envs.cb.merge(from, "main", ADA).await.unwrap();
}

async fn docs(live: &mut Live, branch: &str, source: &str) {
    edit(&mut live.envs.cb, branch, source, "docs", ADA).await;
}

/// "louder: -Add b -Add a, docs twice, on live", and "main stays: why" of those that are still there.
fn said(done: &Done) -> Vec<String> {
    let gone = |d: &Deleted| {
        let lost: String = d.lost.iter().map(|c| format!(" -{}", c.intent)).collect();
        let more = |what: &str, some: &[String]| if some.is_empty() { String::new() } else { format!(", {what} {}", some.join(" and ")) };
        format!("{}:{lost}{}{}", d.branch, more("docs", &d.docs), more("on", &d.served))
    };
    done.deleted.iter().map(gone).chain(done.kept.iter().map(|(b, why)| format!("{b} stays: {}", why.text))).collect()
}

async fn these(live: &mut Live, names: &[&str]) -> Vec<String> {
    said(&delete(&mut live.envs, &Which::These(names.iter().map(|n| n.to_string()).collect()), ADA).await.unwrap())
}

async fn all_merged(live: &mut Live, keep: &[&str]) -> Vec<String> {
    said(&delete(&mut live.envs, &Which::MergedBut(keep.iter().map(|n| n.to_string()).collect()), ADA).await.unwrap())
}

#[tokio::test]
async fn whoever_deletes_a_branch_hears_what_main_doesnt_have() {
    let mut live = Live::new(&[]).await;
    live.create("later", &[]).await;
    edit(&mut live.envs.cb, "main", "fn count(): Int { 1 }", "Count", ADA).await;
    branch(&mut live, "two", &["a", "b"]).await;
    branch(&mut live, "words", &[]).await;
    docs(&mut live, "words", "/// How many there are.\nfn count(): Int { 1 }").await;
    branch(&mut live, "done", &["c"]).await;
    for (env, from) in [("live", "two"), ("later", "done")] {
        let ns = live.envs.cb.ns_hash_of(from).await.unwrap();
        live.envs.promote(env, &ns, ADA, PromoteOptions::default()).await.unwrap();
    }
    merged(&mut live, "done").await;

    // `later` serves what `done` made, which is on `main` as well now.
    let told = these(&mut live, &["two", "words", "done"]).await;
    assert_eq!(told, ["two: -Add b -Add a, on live", "words:, docs count", "done:"]);
    assert_eq!(live.envs.cb.branches().await.unwrap(), ["main"]);

    // The environment goes on, and its version is still known by the branch it was made on.
    let on = async |live: &mut Live| {
        let all = live.envs.places("main").await.unwrap();
        all.into_iter().map(|(env, x)| (env, x.branch.unwrap(), x.gone, x.ahead.unwrap())).collect::<Vec<_>>()
    };
    let place = |env: &str, branch: &str, gone, ahead| (env.to_string(), branch.to_string(), gone, ahead);
    assert_eq!(on(&mut live).await, [place("later", "main", false, 0), place("live", "two", true, 2)]);
    restore(&mut live.envs, "two", "two-again", ADA).await.unwrap();
    assert_eq!(on(&mut live).await[1], place("live", "two-again", false, 2));

    let told = these(&mut live, &["two", "nope", "two-agin", "main"]).await;
    assert_eq!(
        told,
        [
            "two stays: there is no branch `two`",
            "nope stays: there is no branch `nope`",
            "two-agin stays: there is no branch `two-agin`",
            "main stays: `main` can't be deleted: every project has it"
        ]
    );
    assert_eq!(these(&mut live, &["words"]).await, ["words stays: `words` is deleted already"]);
}

#[tokio::test]
async fn merged_branches_go_together() {
    let mut live = Live::new(&[]).await;
    edit(&mut live.envs.cb, "main", "fn count(): Int { 1 }", "Count", ADA).await;
    // Merged; merged and gone on with; merged, but for what it says of its code; and new.
    for (name, code) in [("one", "a"), ("two", "b"), ("three", "c"), ("here", "d")] {
        branch(&mut live, name, &[code]).await;
        merged(&mut live, name).await;
    }
    edit(&mut live.envs.cb, "two", "fn more(): Int { 1 }", "More", ADA).await;
    docs(&mut live, "three", "/// What c is.\nfn c(): Int { 1 }").await;
    branch(&mut live, "new", &[]).await;
    // `main` gets on with it, and takes in the docs of one.
    branch(&mut live, "words", &[]).await;
    docs(&mut live, "words", "/// How many there are.\nfn count(): Int { 1 }").await;
    merged(&mut live, "words").await;
    edit(&mut live.envs.cb, "main", "fn count(): Int { 2 }", "Count to two", ADA).await;

    let of = async |live: &mut Live| {
        let all = live.envs.branch_places("main").await.unwrap();
        all.into_iter().filter(|(_, x)| x.merged).map(|(b, _)| b).collect::<Vec<_>>()
    };
    let mut before = of(&mut live).await;
    before.sort();
    assert_eq!(before, ["here", "one", "words"]);
    assert_eq!(all_merged(&mut live, &["here"]).await, ["one:", "words:", "here stays: here was to stay"]);
    assert_eq!(live.envs.cb.branches().await.unwrap(), ["here", "main", "new", "three", "two"]);
    assert_eq!(all_merged(&mut live, &["here"]).await, ["here stays: here was to stay"]);
    assert_eq!(these(&mut live, &["three", "two"]).await, ["three:, docs c", "two: -More"]);
}

/// Far more changes than anybody looks through lie between where the two parted and now.
#[tokio::test]
async fn a_branch_from_long_ago_is_known_to_be_merged_or_not() {
    let mut live = Live::new(&[]).await;
    edit(&mut live.envs.cb, "main", "fn count(): Int { 1 }", "Count", ADA).await;
    branch(&mut live, "done", &["a"]).await;
    branch(&mut live, "open", &["b", "c"]).await;
    merged(&mut live, "done").await;
    for i in 0..320 {
        edit(&mut live.envs.cb, "main", &format!("fn main{}(): Int {{ {i} }}", i % 7), "More", ADA).await;
    }
    assert_eq!(all_merged(&mut live, &[]).await, ["done:"]);
    assert_eq!(these(&mut live, &["open"]).await, ["open: -Add c -Add b"]);
}

#[tokio::test]
async fn a_branch_that_a_request_or_a_rule_is_about_stays() {
    let mut live = Live::new(&[]).await;
    edit(&mut live.envs.cb, "main", "fn count(): Int { 1 }", "Count", ADA).await;
    branch(&mut live, "next", &["a"]).await;
    branch(&mut live, "ten", &["b"]).await;
    branch(&mut live, "stable", &["c"]).await;
    for (source, target, title) in [("ten", "main", "Ten of them"), ("ten", "next", "Ten there too")] {
        let o = Opening { target: target.into(), ..opening(source, title) };
        requests::open(&mut live.envs.cb, &o, ADA, None).await.unwrap();
    }
    let ada = SoftwareSigner::new(ADA, ed(1));
    let store = live.envs.cb.store.clone();
    write_trust_root(store.as_ref(), root(&[&ada], json!({})).log.remove(0)).await.unwrap();
    let rule = async |live: &mut Live, rule: Value| {
        let trust = live.envs.trust().await.unwrap().unwrap();
        let op = json!({ "op": "branch", "branch": "stable", "rule": rule });
        let entry = trust.next(op.as_object().unwrap().clone(), ADA);
        assert!(sign_and_land(store.as_ref(), &trust, entry, &[&ada]).await.unwrap().landed);
    };
    rule(&mut live, json!({ "when": "always", "min": 1 })).await;

    let a_rule = "stable stays: the project's trust log has a rule for stable";
    assert_eq!(
        these(&mut live, &["ten", "next", "stable"]).await,
        ["ten stays: request #2 still offers ten: Ten there too", "next stays: request #2 is for next: Ten there too", a_rule]
    );
    // Nor when all that is merged should go.
    for from in ["next", "ten", "stable"] {
        merged(&mut live, from).await;
    }
    assert_eq!(all_merged(&mut live, &[]).await.len(), 3);

    for n in [1, 2] {
        requests::close(store.as_ref(), n, ADA).await.unwrap();
    }
    assert_eq!(these(&mut live, &["ten", "next", "stable"]).await, ["ten:", "next:", a_rule]);
    rule(&mut live, Value::Null).await;
    assert_eq!(these(&mut live, &["stable"]).await, ["stable:"]);
    // Nobody gets around a rule by bringing an older branch back in its place.
    rule(&mut live, json!({ "when": "always", "min": 1 })).await;
    for (name, to) in [("stable", "stable"), ("ten", "stable"), ("ten", "Stable")] {
        let e = restore(&mut live.envs, name, to, ADA).await.unwrap_err();
        assert_eq!((e.code.as_str(), e.text), ("guard", format!("the project's trust log has a rule for {to}, which this would go around")));
    }
    restore(&mut live.envs, "stable", "older", ADA).await.unwrap();
}

#[tokio::test]
async fn a_finished_request_knows_what_became_of_its_branch() {
    let mut live = Live::new(&[]).await;
    edit(&mut live.envs.cb, "main", "fn count(): Int { 1 }", "Count", ADA).await;
    branch(&mut live, "louder", &["a"]).await;
    branch(&mut live, "idea", &["b"]).await;
    for source in ["louder", "idea"] {
        requests::open(&mut live.envs.cb, &opening(source, source), ADA, None).await.unwrap();
    }
    let about = async |live: &mut Live, trust: Option<&Trust>, n: u64| requests::view(&mut live.envs.cb, trust, n).await.unwrap().branch;
    let there = |ahead: usize, merged: bool| Some(Offered { deleted: None, ahead, merged });
    assert_eq!(about(&mut live, None, 1).await, None);
    requests::merge(&mut live.envs.cb, None, 1, ADA).await.unwrap();
    requests::close(live.envs.cb.store.clone().as_ref(), 2, ADA).await.unwrap();
    assert_eq!((about(&mut live, None, 1).await, about(&mut live, None, 2).await), (there(0, true), there(1, false)));

    // Docs count as well, and one that has a rule isn't to be deleted.
    docs(&mut live, "louder", "/// How many there are.\nfn count(): Int { 1 }").await;
    assert_eq!(about(&mut live, None, 1).await, there(0, false));
    let ada = SoftwareSigner::new(ADA, ed(1));
    let ruled = crate::requests::root(&[&ada], json!({ "louder": { "when": "always", "min": 1 } }));
    assert_eq!((about(&mut live, Some(&ruled), 1).await, about(&mut live, Some(&ruled), 2).await), (None, there(1, false)));

    // Both may have moved on a good deal since they parted.
    for i in 0..12 {
        for name in ["main", "idea"] {
            edit(&mut live.envs.cb, name, &format!("fn {name}{i}(): Int {{ {i} }}"), "More", ADA).await;
        }
    }
    assert_eq!(about(&mut live, None, 2).await, there(13, false));
    merged(&mut live, "idea").await;
    assert_eq!(about(&mut live, None, 2).await, there(0, true));

    these(&mut live, &["louder", "idea"]).await;
    let gone = about(&mut live, None, 2).await.unwrap();
    assert_eq!((gone.deleted.unwrap().by, gone.ahead, gone.merged), (ADA.into(), 0, false));
}

#[tokio::test]
async fn only_what_was_deleted_comes_back() {
    let mut live = Live::new(&[]).await;
    branch(&mut live, "idea", &["a"]).await;
    let fails = async |live: &mut Live, name: &str, to: &str| {
        let e = restore(&mut live.envs, name, to, ADA).await.unwrap_err();
        format!("{}; {}", e.text, e.help.iter().map(|h| h.message.clone()).collect::<Vec<_>>().join(", "))
    };
    assert_eq!(fails(&mut live, "idea", "idea").await, "`idea` isn't deleted; `shadow switch idea` goes to it");
    assert_eq!(fails(&mut live, "nope", "nope").await, "no branch `nope` was deleted; `shadow branch restore` lists those that were");
    these(&mut live, &["idea"]).await;
    assert!(fails(&mut live, "idea", "../idea").await.starts_with("a branch can't be called `../idea`; it takes letters"));
    live.envs.cb.fork("main", "idea").await.unwrap();
    let again = "there is a branch `idea` again; `shadow branch restore idea idea-2` brings the older one back beside it";
    assert_eq!(fails(&mut live, "idea", "idea").await, again);
    assert_eq!(restore(&mut live.envs, "idea", "idea-2", ADA).await.unwrap().seq, 1);
}
