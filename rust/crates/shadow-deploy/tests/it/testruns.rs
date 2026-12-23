//! Runs of a program's tests: what they may take, and which results are kept.

use crate::away::{Away, no_answer};
use crate::live::{Live, shown};
use serde_json::json;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::records::{EnvConfig, Evidence, PendingRequest, Policy, TestResult};
use shadow_deploy::requests::{self, Checks, Opening};
use shadow_runtime::turns::in_turn;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const APP: &str = r#"
fn page(): Text { "hi" }
fn one(): Int { 1 }
test oneIsOne { one() == 1 }
test oneIsTwo { one() == 2 }
"#;

/// A program whose tests must pass before it goes to `prod`.
async fn app(source: &str) -> Live {
    let mut app = Live::new(&[]).await;
    let routes = [("GET /".to_string(), "page".to_string())].into_iter().collect();
    app.envs.create("prod", Some(routes), None, Some(Policy::strict()), "agent:a").await.unwrap();
    app.edit(source).await;
    app
}

async fn version(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

/// Each test with what became of it.
fn said(results: &[TestResult]) -> Vec<(&str, &str)> {
    let word = |t: &TestResult| match (t.pass, t.late, t.cached) {
        (true, false, false) => "passed",
        (true, false, true) => "had passed",
        (false, false, false) => "failed",
        (false, false, true) => "had failed",
        (false, true, false) => "late",
        _ => panic!("{t:?}"),
    };
    results.iter().map(|t| (t.name.as_str(), word(t))).collect()
}

#[tokio::test]
async fn tests_that_had_no_time_run_when_they_are_asked_for_again() {
    let mut app = app(APP).await;
    let ns = version(&mut app.envs.cb, "main").await;
    app.envs.run_test("oneIsOne", &ns["oneIsOne"]).await.unwrap();
    app.envs.set_test_budget(Some(-1));
    let r = app.envs.run_tests(&ns).await.unwrap();
    assert_eq!(said(&r), [("oneIsOne", "had passed"), ("oneIsTwo", "late")]);
    assert_eq!(app.blocked("prod").await, ["1 of 2 tests had no time to run: try again, and only those will"]);
    assert_eq!(app.envs.kept_tests(&ns).await.unwrap(), None);
    // Where none of them counts as kept, trying again is no use.
    let fresh = PromoteOptions { fresh: true, ..Default::default() };
    let main = app.envs.cb.ns_hash_of("main").await.unwrap();
    let evidence = app.envs.evaluate("prod", &main, &fresh).await.unwrap().0;
    assert_eq!((said(&evidence.tests), evidence.blocked), (vec![("oneIsOne", "late"), ("oneIsTwo", "late")], vec!["2 of 2 tests had no time to run".into()]));
    // An environment that doesn't ask for them to pass is told too, and so is whoever reads it elsewhere.
    app.create("next", &[("GET /", "page")]).await;
    let evidence: Evidence = serde_json::from_value(json!(app.evidence("next").await)).unwrap();
    let told = shown(&evidence);
    assert!(told.contains("can go to next") && told.ends_with("\n  ! 1 of 2 tests had no time to run"), "{told}");

    app.envs.set_test_budget(Some(60_000));
    let r = app.envs.run_tests(&ns).await.unwrap();
    assert_eq!(said(&r), [("oneIsOne", "had passed"), ("oneIsTwo", "failed")]);
    assert_eq!(said(&app.envs.kept_tests(&ns).await.unwrap().unwrap()), [("oneIsOne", "had passed"), ("oneIsTwo", "had failed")]);
    assert_eq!(app.blocked("prod").await, ["failing tests: oneIsTwo"]);
}

/// Others had their turns meanwhile, and the time is over when these get theirs.
#[tokio::test]
async fn tests_that_waited_for_their_turn_use_it() {
    let mut app = app(APP).await;
    let ns = version(&mut app.envs.cb, "main").await;
    let (end, ends) = mpsc::channel::<()>();
    let ends = Arc::new(Mutex::new(ends));
    // More of them than run at once, so there is a line.
    let others = futures::future::join_all((0..100).map(|_| {
        let ends = ends.clone();
        in_turn(move || ends.lock().unwrap().recv().is_err())
    }));
    app.envs.set_test_budget(Some(50));
    let ours = async {
        let r = app.envs.run_tests(&ns).await.unwrap();
        assert_eq!(said(&r), [("oneIsOne", "passed"), ("oneIsTwo", "failed")]);
    };
    let ending = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(end);
    };
    let (others, ..) = tokio::join!(others, ours, ending);
    assert!(others.into_iter().all(|r| r.unwrap()));
}

/// No answer from the store says nothing about a test.
#[tokio::test]
async fn a_test_that_could_not_read_its_file_has_no_result() {
    let mut app = app(APP).await;
    let source = "asset words = \"words.txt\"\ntest readsThem { Asset.text(words) == \"hi\" }";
    let assets = vec![("words.txt".into(), b"hi".to_vec())];
    let edit = EditRequest { source: Some(source.into()), assets, author: "agent:a".into(), intent: "Read".into(), ..Default::default() };
    app.envs.cb.edit("main", &edit).await.unwrap();
    let store = Arc::new(Away::new(app.store.clone(), "assets/"));
    let mut envs = app.on(store.clone());
    let ns = version(&mut envs.cb, "main").await;
    assert!(no_answer(envs.run_tests(&ns).await));
    store.is_back();
    assert_eq!(said(&envs.run_tests(&ns).await.unwrap()), [("oneIsOne", "passed"), ("oneIsTwo", "failed"), ("readsThem", "passed")]);
}

/// What an approver sees is worked out anew and compared with what was asked for. Without the time
/// for that, nothing is known about it.
#[tokio::test]
async fn an_approver_is_told_that_the_tests_had_no_time() {
    let mut app = app(&APP.replace("one() == 2", "one() < 2")).await;
    let (cur, _) = app.envs.get("prod").await.unwrap().unwrap();
    let main = app.envs.cb.ns_hash_of("main").await.unwrap();
    app.envs.set_test_budget(Some(-1));
    let (_, entries, ..) = app.envs.evaluate("prod", &main, &PromoteOptions::default()).await.unwrap();
    let request: PendingRequest = serde_json::from_value(json!({
        "v": 2, "id": "req_1", "env": "prod", "kind": "promote", "prev": "", "from": null, "ns": main, "entries": entries, "evidence": "",
        "config": serde_json::to_value::<&EnvConfig>(&cur.config).unwrap(), "initiator": "agent:a", "initiatorKey": "k", "created": "",
        "needs": {"min": 1, "notInitiator": false, "reasons": []},
    }))
    .unwrap();
    for (fresh, then) in [(true, "`shadow approve req_1` gives them all the time they take"), (false, "try again, and only those will")] {
        let e = app.envs.evidence_of(&cur, &request, fresh).await.unwrap_err();
        assert_eq!((e.code.as_str(), e.message()), ("unavailable", format!("2 of 2 tests had no time to run: {then}")));
    }
    app.envs.set_test_budget(None);
    assert_eq!(said(&app.envs.evidence_of(&cur, &request, true).await.unwrap().tests), [("oneIsOne", "passed"), ("oneIsTwo", "passed")]);
}

#[tokio::test]
async fn a_test_gets_as_many_steps_as_a_request() {
    let mut app = app(&format!("{APP}test sums {{ List.fold(List.range(0, 300000), 0, fn(a, b) => a + b * 2 - b) == 44999850000 }}")).await;
    let ns = version(&mut app.envs.cb, "main").await;
    let r = app.envs.run_test("sums", &ns["sums"]).await.unwrap();
    assert!(r.pass, "{r:?}");
}

/// `price` changes from 5 to 6, on a branch that a request offers.
async fn request(tests: &str) -> Live {
    let mut app = app(&format!("fn page(): Text {{ \"hi\" }}\nfn price(): Int {{ 5 }}\n{tests}")).await;
    let cb = &mut app.envs.cb;
    cb.fork("main", "six").await.unwrap();
    let six = EditRequest { source: Some("fn price(): Int { 6 }".into()), author: "agent:a".into(), intent: "Six".into(), ..Default::default() };
    cb.edit("six", &six).await.unwrap();
    let opening = Opening { source: "six".into(), target: "main".into(), title: "Six".into(), description: String::new() };
    requests::open(cb, &opening, "agent:a", None).await.unwrap();
    app
}

async fn checks(app: &mut Live) -> Checks {
    let v = requests::view(&mut app.envs.cb, None, 1).await.unwrap();
    requests::checks(&mut app.envs, &v).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_request_shows_the_tests_that_it_breaks_first() {
    let fails = (0..60).map(|i| format!("test a{i:02} {{ price() == {} }}\n", 100 + i)).collect::<String>();
    let mut app = request(&format!("{fails}test known {{ price() > 0 }}\ntest priceIsFive {{ price() == 5 }}")).await;
    let c = checks(&mut app).await;
    assert_eq!((c.tests, c.passed, c.ran, c.left, c.failing.len()), (62, 1, 62, 0, 50));
    let new: Vec<(&str, bool)> = c.failing.iter().take(2).map(|f| (f.name.as_str(), f.new)).collect();
    assert_eq!(new, [("priceIsFive", true), ("a00", false)]);
    assert_eq!(c.failing[0].error.as_deref(), Some("`price() == 5` is false\n`price()` is 6"));
    // On main only those ran that fail with the request.
    assert_eq!(app.store.list("testcache/").await.unwrap().len(), 62 + 61);
}

#[tokio::test]
async fn a_request_says_how_many_tests_are_left_to_run() {
    let mut app = request("test known { price() > 0 }\ntest priceIsFive { price() == 5 }").await;
    app.envs.set_test_budget(Some(-1));
    let c = checks(&mut app).await;
    assert_eq!((c.tests, c.passed, c.ran, c.left, c.failing.len()), (2, 0, 0, 2, 0));
    app.envs.set_test_budget(None);
    let c = checks(&mut app).await;
    assert_eq!((c.tests, c.passed, c.ran, c.left, c.failing.len()), (2, 1, 2, 0, 1));
}
