//! Where versions stand on a branch's line of changes: on which branch, how far behind, and with
//! what of their own.

use crate::live::Live;
use serde_json::json;
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::compare::{History, between};
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::lineage::{Line, Moves, Place, Stand, Step, branch_stands, branches, branches_stand, stands};
use shadow_deploy::requests::{self, Opening};
use shadow_store::MemoryStore;
use std::sync::Arc;

/// Edit, and the version it makes.
async fn edit(cb: &mut Codebase, branch: &str, src: &str, intent: &str) -> String {
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let req = EditRequest { source: Some(src.into()), author: "human:ada".into(), intent: intent.into(), ..Default::default() };
    cb.edit(branch, &req).await.unwrap().result
}

/// "<branch>: <the change it has everything up to>, <behind> behind[, <its own changes>]".
fn said(line: &Line, s: &Stand) -> String {
    let Some(b) = &s.branch else { return "nowhere".into() };
    let Some(at) = s.at else { return format!("{b}: too far back") };
    let own: Vec<&str> = s.ahead.iter().flatten().map(|(_, p)| p.intent.as_str()).collect();
    let own = if own.is_empty() { String::new() } else { format!(", ahead with {}", own.join(" and ")) };
    format!("{b}: {}, {} behind{own}", line.steps[at].1.intent, s.behind().unwrap())
}

async fn main_line(cb: &Codebase) -> Line {
    Line::new("main", cb.get_branch("main").await.unwrap().unwrap().0.head)
}

/// Where these versions stand beside `main` now.
async fn on_main(cb: &Codebase, versions: &[&String]) -> Vec<String> {
    let mut line = main_line(cb).await;
    let asked: Vec<String> = versions.iter().map(|v| v.to_string()).collect();
    let got = stands(cb, &mut History::default(), &mut line, &asked).await.unwrap();
    asked.iter().map(|v| said(&line, &got[v])).collect()
}

#[tokio::test]
async fn versions_stand_on_main_or_on_the_branch_that_has_them() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let one = edit(&mut cb, "main", "fn price(): Int { 5 }\nfn count(): Int { 2 }", "One").await;
    let two = edit(&mut cb, "main", "fn count(): Int { 3 }", "Two").await;
    assert_eq!(on_main(&cb, &[&one, &two]).await, ["main: One, 1 behind", "main: Two, 0 behind"]);

    // A branch goes its own way, and main moves on.
    cb.fork("main", "agent/next").await.unwrap();
    let six = edit(&mut cb, "agent/next", "fn price(): Int { 6 }", "Six").await;
    let seven = edit(&mut cb, "agent/next", "fn price(): Int { 7 }", "Seven").await;
    edit(&mut cb, "main", "fn count(): Int { 4 }", "Three").await;
    let nowhere = format!("sh2_{}", "0".repeat(64));
    assert_eq!(
        on_main(&cb, &[&one, &six, &seven, &nowhere]).await,
        ["main: One, 2 behind", "agent/next: Two, 1 behind, ahead with Six", "agent/next: Two, 1 behind, ahead with Seven and Six", "nowhere"]
    );
    // A branch made from it later has the same versions: they stay on the one they were made on.
    cb.fork("agent/next", "a-later-one").await.unwrap();
    edit(&mut cb, "a-later-one", "fn other(): Int { 1 }", "Other").await;
    assert_eq!(on_main(&cb, &[&seven]).await, ["agent/next: Two, 1 behind, ahead with Seven and Six"]);

    // Once its request is merged, main has all of it: its versions are on main, behind what came since.
    let o = Opening { source: "agent/next".into(), target: "main".into(), title: "Raise the price".into(), description: String::new() };
    requests::open(&mut cb, &o, "human:ada", None).await.unwrap();
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    assert_eq!(on_main(&cb, &[&six, &seven]).await, ["main: Two, 2 behind", "main: Two, 1 behind"]);

    // A branch that takes in main's changes is not behind them, whatever it still has of its own.
    cb.fork("main", "side").await.unwrap();
    edit(&mut cb, "side", "fn side(): Int { 1 }", "Side").await;
    edit(&mut cb, "main", "fn count(): Int { 5 }", "Five").await;
    let taken = cb.merge("main", "side", "human:ada").await.unwrap().result;
    assert_eq!(on_main(&cb, &[&taken]).await, ["side: Five, 0 behind, ahead with Side"]);

    // What main took back out, it no longer has: a version from before that is behind.
    let five = cb.ns_hash_of("main").await.unwrap();
    let id = cb.changes("main", 1).await.unwrap().changes[0].id.clone();
    cb.back_out(&id, "main", false, "human:ada").await.unwrap();
    assert_eq!(on_main(&cb, &[&five]).await, ["main: Five, 1 behind"]);

    // Every branch, as it is now.
    let all = branches(&cb).await.unwrap();
    let got = branches_stand(&cb, &mut History::default(), &mut main_line(&cb).await, &all).await;
    let now: Vec<(String, usize, usize)> = all.iter().zip(&got).map(|((b, _), s)| (b.clone(), s.ahead.as_ref().unwrap().len(), s.behind().unwrap())).collect();
    let want = [("a-later-one", 1, 3), ("agent/next", 0, 3), ("main", 0, 0), ("side", 1, 1)];
    assert_eq!(now, want.map(|(b, ahead, behind)| (b.to_string(), ahead, behind)));
}

/// Which change made a version: the newest one, on `main` before any other branch.
#[tokio::test]
async fn versions_are_known_by_the_change_that_made_them() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let start = cb.ns_hash_of("main").await.unwrap();
    let one = edit(&mut cb, "main", "fn one(): Int { 1 }", "One").await;
    // Every branch goes on through what main did before it left.
    for i in 0..4 {
        cb.fork("main", &format!("a{i}")).await.unwrap();
        edit(&mut cb, &format!("a{i}"), &format!("fn a{i}(): Int {{ {i} }}"), "Something else").await;
    }
    cb.fork("main", "b").await.unwrap();
    let two = edit(&mut cb, "b", "fn two(): Int { 2 }", "Two").await;
    // Main has more changes since than anyone looks through.
    for i in 0..310 {
        edit(&mut cb, "main", &format!("fn main{}(): Int {{ {i} }}", i % 7), "More").await;
    }
    let three = edit(&mut cb, "main", "fn main0(): Int { 3 }", "Three").await;
    edit(&mut cb, "main", "fn main0(): Int { 4 }", "Four").await;
    assert_eq!(edit(&mut cb, "main", "fn main0(): Int { 3 }", "Three again").await, three);

    let nobody = format!("sh2_{}", "0".repeat(64));
    let asked = [&start, &one, &two, &three, &nobody].map(String::clone);
    let made = History::default().made(&cb, asked.clone()).await;
    let said: Vec<Option<&str>> = asked.iter().map(|v| made.get(v).map(|(_, (_, p))| p.intent.as_str())).collect();
    assert_eq!(said, [None, Some("One"), Some("Two"), Some("Three again"), None]);
    let brought = async |from: &str, to: &str| {
        let steps = between(&cb, Some(from), to).await?;
        Some(steps.iter().map(|(_, p)| p.intent.clone()).collect::<Vec<_>>())
    };
    assert_eq!(brought(&one, &two).await, Some(vec!["Two".to_string()]));
    assert_eq!(brought(&start, &two).await, Some(vec!["One".to_string(), "Two".to_string()]));
    assert_eq!(brought(&two, &three).await, None);
}

/// What a request to an environment that serves `from` says of going to `to`: "+" before what it
/// brings, "-" before what it takes back, the newest of each first.
async fn asks(cb: &Codebase, kind: &str, from: Option<&str>, to: &str) -> Vec<String> {
    let r = json!({
        "v": 2, "id": "req_1", "env": "prod", "kind": kind, "prev": "p", "from": from, "ns": to, "entries": {},
        "config": {"routes": {}, "grants": [], "policy": {"requireTests": true, "blockHoles": true}}, "evidence": "e", "initiator": "agent:claude",
        "initiatorKey": "k", "created": "", "needs": {"min": 1, "notInitiator": false, "reasons": []},
    });
    let m = Moves::of(cb, &mut History::default(), &serde_json::from_value(r).unwrap()).await;
    let each = |sign: &str, some: &[Step]| some.iter().map(|(_, p)| format!("{sign} {}", p.intent)).collect::<Vec<_>>();
    [each("+", &m.brings), each("-", &m.takes_back)].concat()
}

#[tokio::test]
async fn a_request_says_what_it_brings_and_what_it_takes_back() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let request = async |cb: &mut Codebase, n: u64, source: &str, title: &str| {
        let o = Opening { source: source.into(), target: "main".into(), title: title.into(), description: String::new() };
        requests::open(cb, &o, "human:ada", None).await.unwrap();
        requests::merge(cb, None, n, "human:ada").await.unwrap();
        cb.ns_hash_of("main").await.unwrap()
    };
    let one = edit(&mut cb, "main", "fn price(): Int { 5 }\nfn count(): Int { 2 }", "One").await;
    // A name before `main` in the alphabet, as an agent's branch has.
    cb.fork("main", "agent/next").await.unwrap();
    edit(&mut cb, "agent/next", "fn price(): Int { 6 }", "Six").await;
    let seven = edit(&mut cb, "agent/next", "fn price(): Int { 7 }", "No, seven").await;
    let raised = request(&mut cb, 1, "agent/next", "Raise the price").await;
    // The branch made that version first: what it says is the merge.
    assert_eq!(raised, seven);
    let merge = "+ merge request #1: Raise the price";
    assert_eq!(asks(&cb, "promote", Some(&one), &raised).await, [merge]);
    assert_eq!(asks(&cb, "promote", None, &raised).await, [merge, "+ One"]);
    // The same version again, as when only routes or schedules change.
    assert!(asks(&cb, "promote", Some(&raised), &raised).await.is_empty());

    // To an older version, whichever way that is asked for.
    let three = edit(&mut cb, "main", "fn count(): Int { 3 }", "Three of them").await;
    assert_eq!(asks(&cb, "promote", Some(&one), &raised).await, [merge]);
    for kind in ["promote", "rollback"] {
        assert_eq!(asks(&cb, kind, Some(&three), &one).await, ["- Three of them", "- merge request #1: Raise the price"]);
        assert_eq!(asks(&cb, kind, Some(&three), &raised).await, ["- Three of them"]);
    }

    // A fix that only its branch has goes with what main brings, until main has it as well.
    cb.fork("main", "agent/fix").await.unwrap();
    let fixed = edit(&mut cb, "agent/fix", "fn login(): Int { 1 }", "Fix the login").await;
    let four = edit(&mut cb, "main", "fn count(): Int { 4 }", "Four of them").await;
    assert_eq!(asks(&cb, "promote", Some(&three), &fixed).await, ["+ Fix the login"]);
    assert_eq!(asks(&cb, "promote", Some(&fixed), &four).await, ["+ Four of them", "- Fix the login"]);
    assert_eq!(asks(&cb, "promote", Some(&fixed), &three).await, ["- Fix the login"]);
    assert_eq!(asks(&cb, "rollback", Some(&fixed), &four).await, ["- Fix the login"]);
    let both = request(&mut cb, 2, "agent/fix", "Fix it").await;
    assert_eq!(asks(&cb, "promote", Some(&fixed), &both).await, ["+ Four of them"]);

    // Taking a change back out makes the version from before it again. A promotion brings that; a
    // roll back is what takes the change back.
    let five = edit(&mut cb, "main", "fn count(): Int { 5 }", "Five of them").await;
    let id = cb.changes("main", 1).await.unwrap().changes[0].id.clone();
    assert_eq!(cb.back_out(&id, "main", false, "human:ada").await.unwrap().result, both);
    assert_eq!(asks(&cb, "promote", Some(&five), &both).await, ["+ Back out \"Five of them\""]);
    assert_eq!(asks(&cb, "rollback", Some(&five), &both).await, ["- Five of them"]);

    // From a version that no branch has, all that is known is what made the other one.
    let nowhere = format!("sh2_{}", "0".repeat(64));
    assert_eq!(asks(&cb, "promote", Some(&nowhere), &raised).await, [merge]);
    assert!(asks(&cb, "rollback", Some(&nowhere), &raised).await.is_empty());
    assert!(asks(&cb, "configure", Some(&three), &one).await.is_empty());
}

/// As `shadow env ls` and `shadow branches` print them: "<name>: <branch>, <how far>: <its newest change>".
fn listed(all: Vec<(String, Place)>) -> Vec<String> {
    let words = |x: &Place| Some(format!("{}, {}: {}", x.branch.as_ref()?, x.stands()?, x.change()?));
    all.iter().map(|(name, x)| format!("{name}: {}", words(x).unwrap_or(if x.ns.is_some() { "nowhere" } else { "nothing yet" }.into()))).collect()
}

/// Of the two lines hardly more is read than what was done since they parted.
#[tokio::test]
async fn branches_are_compared_by_what_was_done_since_they_parted() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    // Each parts from main after so many changes, and gets some of its own. In the order of their names.
    let parted = [(30, 12), (5, 2), (58, 1), (60, 0)];
    for i in 1..=60 {
        edit(&mut cb, "main", &format!("fn count(): Int {{ {i} }}"), &i.to_string()).await;
        if let Some((_, own)) = parted.iter().find(|(at, _)| *at == i) {
            let branch = format!("from{i}");
            cb.fork("main", &branch).await.unwrap();
            for k in 0..*own {
                edit(&mut cb, &branch, &format!("fn own{k}(): Int {{ {i} }}"), &format!("own{k}")).await;
            }
        }
    }
    let all = branches(&cb).await.unwrap();
    let some: Vec<_> = all.into_iter().filter(|(b, _)| b != "main").collect();
    let expected = |at: usize, own: usize| {
        let on = if own == 0 { "main".into() } else { format!("from{at}") };
        let own: Vec<String> = (0..own).rev().map(|k| format!("own{k}")).collect();
        let ahead = if own.is_empty() { String::new() } else { format!(", ahead with {}", own.join(" and ")) };
        format!("{on}: {at}, {} behind{ahead}", 60 - at)
    };
    let mut line = main_line(&cb).await;
    let together = branches_stand(&cb, &mut History::default(), &mut line, &some).await;
    let mut read = vec![];
    for ((at, own), stand) in parted.into_iter().zip(&together) {
        assert_eq!(said(&line, stand), expected(at, own));
        let mut line = main_line(&cb).await;
        let one = some.iter().find(|(b, _)| *b == format!("from{at}")).unwrap();
        let stand = branch_stands(&cb, &mut History::default(), &mut line, one).await;
        assert_eq!(said(&line, &stand), expected(at, own));
        read.push(line.steps.len());
    }
    assert_eq!(read, [32, 60, 8, 8]);
}

#[tokio::test]
async fn environments_and_branches_are_listed_with_their_place() {
    let mut live = Live::new(&[]).await;
    live.create("later", &[]).await;
    let promote = async |live: &mut Live, env: &str, from: &str| {
        let ns = live.envs.cb.ns_hash_of(from).await.unwrap();
        live.envs.promote(env, &ns, "human:ada", PromoteOptions::default()).await.unwrap();
    };
    assert_eq!(listed(live.envs.places("main").await.unwrap()), ["later: nothing yet", "live: nothing yet"]);
    edit(&mut live.envs.cb, "main", "fn count(): Int { 1 }", "Count\n\nWith words on why.").await;
    promote(&mut live, "live", "main").await;
    assert_eq!(listed(live.envs.places("main").await.unwrap()), ["later: nothing yet", "live: main, up to date: Count"]);
    assert_eq!(listed(live.envs.branch_places("main").await.unwrap()), ["main: main, up to date: Count"]);

    // A branch is tried out in one environment, while main moves on.
    live.envs.cb.fork("main", "agent/next").await.unwrap();
    edit(&mut live.envs.cb, "agent/next", "fn price(): Int { 5 }", "Price").await;
    promote(&mut live, "later", "agent/next").await;
    edit(&mut live.envs.cb, "main", "fn count(): Int { 2 }", "Count to two").await;
    assert_eq!(listed(live.envs.places("main").await.unwrap()), ["later: agent/next, 1 ahead, 1 behind: Price", "live: main, 1 behind: Count"]);
    assert_eq!(
        listed(live.envs.branch_places("main").await.unwrap()),
        ["main: main, up to date: Count to two", "agent/next: agent/next, 1 ahead, 1 behind: Price"]
    );
    // Beside the branch, it is the other way around.
    assert_eq!(listed(live.envs.places("agent/next").await.unwrap()), ["later: agent/next, up to date: Price", "live: agent/next, 1 behind: Count"]);
    assert_eq!(listed(live.envs.branch_places("agent/next").await.unwrap())[1], "main: main, 1 ahead, 1 behind: Count to two");

    // What merged its request has the request's title.
    let o = Opening { source: "agent/next".into(), target: "main".into(), title: "Set a price".into(), description: String::new() };
    requests::open(&mut live.envs.cb, &o, "human:ada", None).await.unwrap();
    requests::merge(&mut live.envs.cb, None, 1, "human:ada").await.unwrap();
    promote(&mut live, "live", "main").await;
    let first = |all: Vec<(String, Place)>, i: usize| listed(all)[i].clone();
    assert_eq!(first(live.envs.places("main").await.unwrap(), 1), "live: main, up to date: Set a price");
    assert_eq!(first(live.envs.branch_places("main").await.unwrap(), 0), "main: main, up to date: Set a price");
}
