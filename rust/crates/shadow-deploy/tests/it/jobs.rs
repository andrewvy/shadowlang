//! What waiting jobs run after a promote: in the record, and in what people review.

use crate::away::{Away, no_answer};
use crate::live::{Live, shown};
use crate::rules::{reasons, widening};
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::records::{EnvRecord, Evidence};
use shadow_runtime::background::{Floor, JobEntry, enqueue, put_later, raise_floor};
use std::sync::Arc;

const APP: &str = r#"
type Member = { name: Text, email: Text @Personal }
table members: Table<Text, Member>
table seen: Table<Text, Int>
fn greet(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 1) }
fn order(req: Request): Text / {Db<seen>, Jobs} { Jobs.enqueue(greet, "a"); "queued" }
fn total(req: Request): Int { 0 }
"#;

const ROUTES: &[(&str, &str)] = &[("POST /order", "order"), ("GET /total", "total")];

/// Nothing queues `greet` any more.
const CLOSED: &str = r#"fn order(req: Request): Text { "closed" }"#;

async fn hash(live: &mut Live, name: &str) -> String {
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    live.envs.cb.get_ns(&ns).await.unwrap()[name].clone()
}

async fn record(live: &mut Live) -> EnvRecord {
    live.envs.get("live").await.unwrap().unwrap().0
}

/// What a job runs that was queued with `f`, by the record of `live`.
async fn runs(live: &mut Live, f: &str) -> Option<Option<String>> {
    record(live).await.jobs.expect("a promote says what waiting jobs run").get(f).cloned()
}

fn rows(e: &Evidence) -> Vec<String> {
    e.effect_delta.iter().map(|d| format!("{} {{{}}}", d.route, d.after.join(", "))).collect()
}

#[tokio::test]
async fn code_that_only_waiting_jobs_run_is_reviewed() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    live.promote().await;
    let queued = hash(&mut live, "greet").await;

    // While a route queues it, that route's row says what it does.
    live.edit("fn greet(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 2) }").await;
    let e = live.promote().await;
    assert_eq!(rows(&e), ["POST /order {Db<seen>, Jobs}", "GET /total {}"]);
    assert_eq!(runs(&mut live, &queued).await, Some(Some(hash(&mut live, "greet").await)));

    live.edit(CLOSED).await;
    live.edit("fn greet(id: Text): Unit / {Db<members>} { Table.delete(members, id) }").await;
    let why = reasons(&mut live, &widening(&[])).await;
    assert_eq!(
        why,
        ["effects widen: job greet (queued earlier) +{Db<members>}", "now writes members: job greet (queued earlier)"],
        "a promotion that only widens for waiting jobs asks"
    );
    assert_eq!(reasons(&mut live, &widening(&["members"])).await[2..], ["the code that writes members changes: job greet (queued earlier)"]);
    let e = live.promote().await;
    assert_eq!(rows(&e), ["POST /order {}", "GET /total {}", "JOB greet {Db<members>}"]);
    let text = shown(&e);
    assert!(text.contains("\n  ~ job greet (queued earlier)  now writes members; no longer uses table seen\n"), "{text}");
    let now = hash(&mut live, "greet").await;
    assert_eq!(runs(&mut live, &queued).await, Some(Some(now.clone())));

    // It was reviewed, so it says no more until that changes.
    live.edit("fn total(req: Request): Int { 1 }").await;
    let e = live.promote().await;
    assert_eq!(rows(&e), ["POST /order {}", "GET /total {}"]);
    assert_eq!(runs(&mut live, &queued).await, Some(Some(now)));
}

#[tokio::test]
async fn a_job_runs_what_has_its_name_if_that_takes_its_argument() {
    let mut live = Live::new(ROUTES).await;
    // `greet` and `wave` are the same code for now, so a job doesn't say which of them it is for.
    live.edit(APP).await;
    live.edit(
        r#"
fn wave(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 1) }
fn sum(n: Int): Unit / {Db<seen>} { Table.put(seen, "sum", n) }
fn drop(id: Text): Unit / {Db<seen>} { Table.delete(seen, id) }
fn total(req: Request): Int / {Db<seen>, Jobs, Clock} {
  Jobs.enqueueAt(Clock.now(), sum, 1);
  if Jobs.enqueueOnce("a", drop, "a") { 1 } else { 0 }
}"#,
    )
    .await;
    live.envs.configure("live", None, Some(["Db", "Jobs", "Clock"].map(String::from).to_vec()), None, "agent:a", None).await.unwrap();
    live.promote().await;
    let (greet, sum, drop) = (hash(&mut live, "greet").await, hash(&mut live, "sum").await, hash(&mut live, "drop").await);
    assert_eq!(greet, hash(&mut live, "wave").await);

    live.edit(
        r#"
fn wave(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 7) }
fn sum(n: Text): Unit / {Db<seen>} { Table.put(seen, n, 0) }
fn total(req: Request): Int { 0 }"#,
    )
    .await;
    live.delete(&["drop"]).await;
    live.promote().await;
    assert_eq!(runs(&mut live, &greet).await, None, "still in the version");
    assert_eq!(runs(&mut live, &sum).await, None, "it takes something else now");
    assert_eq!(runs(&mut live, &drop).await, Some(None), "gone");
    live.edit("fn greet(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 8) }").await;
    live.promote().await;
    assert_eq!(runs(&mut live, &greet).await, None, "which of the two it was isn't known");
    live.edit("fn wave(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 8) }").await;
    live.promote().await;
    assert_eq!(runs(&mut live, &greet).await, Some(Some(hash(&mut live, "greet").await)), "both are the same again");

    // A name that the function was given later, with its old name gone, is what it is called now.
    live.rename(&[("greet", "hello")]).await;
    let greeted = hash(&mut live, "hello").await;
    live.edit(r#"fn order(req: Request): Text / {Db<seen>, Jobs} { Jobs.enqueue(hello, "a"); "queued" }"#).await;
    live.delete(&["wave"]).await;
    live.promote().await;
    live.edit("fn hello(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 9) }").await;
    live.promote().await;
    assert_eq!(runs(&mut live, &greeted).await, Some(Some(hash(&mut live, "hello").await)));

    // Back in the first version there is nothing before it that queued a job.
    let first = record(&mut live).await.history[0].clone();
    live.envs.rollback("live", Some(&first), "agent:a", None).await.unwrap();
    assert_eq!(record(&mut live).await.jobs, None);
}

/// What a job was given has no label but the one that its function says. So one that says less
/// doesn't get it.
#[tokio::test]
async fn a_job_runs_nothing_that_takes_its_argument_without_the_label() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    live.promote().await;
    let public = hash(&mut live, "greet").await;
    live.edit(r#"fn greet(id: Text @Personal): Unit / {Db<seen>} { let _id = id; Table.put(seen, "all", 1) }"#).await;
    live.promote().await;
    let personal = hash(&mut live, "greet").await;
    assert_eq!(runs(&mut live, &public).await, Some(Some(personal.clone())), "it says more");

    live.edit(CLOSED).await;
    live.edit("fn greet(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 2) }").await;
    assert_eq!(live.blocked("live").await, [""; 0], "no job waits");
    enqueue(live.store.as_ref(), "live", &JobEntry { f: personal.clone(), arg: "a".into(), at: 0, key: None, enqueued: 0, hole: None }).await.unwrap();
    assert_eq!(
        live.blocked("live").await,
        ["1 queued job calls greet, whose argument loses its label in this version: let it finish first, or drop it (`shadow jobs drop live greet`, or \
          promote with --drop-pending greet)"]
    );
    // One that comes between the check and the promote runs what it was queued with.
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    live.envs.promote("live", &ns, "agent:a", PromoteOptions { drop_pending: vec!["greet".into()], ..Default::default() }).await.unwrap();
    assert_eq!(runs(&mut live, &personal).await, None);
    let now = hash(&mut live, "greet").await;
    assert_eq!(runs(&mut live, &public).await, Some(Some(now)), "what it was given had no label");
}

/// Without the code of an earlier version nobody knows which jobs may still wait.
#[tokio::test]
async fn a_promote_needs_what_waiting_jobs_were_queued_with() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    live.promote().await;
    let queued = hash(&mut live, "greet").await;
    live.edit(CLOSED).await;
    live.edit("fn greet(id: Text): Unit / {Db<seen>} { Table.put(seen, id, 2) }").await;
    live.promote().await;
    live.edit("fn greet(id: Text): Unit / {Db<members>} { Table.delete(members, id) }").await;
    let next = live.envs.cb.ns_hash_of("main").await.unwrap();

    let store = Arc::new(Away::new(live.store.clone(), &format!("defs/{queued}")));
    let mut later = live.on(store.clone());
    assert!(no_answer(later.promote("live", &next, "agent:a", PromoteOptions::default()).await));
    store.is_back();
    let e = later.promote("live", &next, "agent:a", PromoteOptions::default()).await.unwrap().evidence;
    assert_eq!(rows(&e), ["POST /order {}", "GET /total {}", "JOB greet {Db<members>}"]);
    assert_eq!(runs(&mut live, &queued).await, Some(Some(hash(&mut live, "greet").await)));
}

#[tokio::test]
async fn a_promote_waits_for_jobs_that_would_lack_a_grant() {
    let mut live = Live::new(ROUTES).await;
    live.edit(APP).await;
    live.promote().await;
    let f = hash(&mut live, "greet").await;
    live.edit(CLOSED).await;
    live.edit("fn greet(id: Text): Unit / {Clock, Log} { Log.info(Int.toText(Clock.now())) }").await;
    assert_eq!(live.blocked("live").await, [""; 0], "no job waits");
    // It waits for its time, and the servers have gone past it.
    let (store, at) = (live.envs.cb.store.clone(), 4_000_000_000_000);
    enqueue(store.as_ref(), "live", &JobEntry { f, arg: "a".into(), at, key: None, enqueued: 0, hole: None }).await.unwrap();
    put_later(store.as_ref(), "live", 1, at).await.unwrap();
    raise_floor(store.as_ref(), "live", Floor { seq: 0, past: 1 }).await.unwrap();
    assert_eq!(
        live.blocked("live").await,
        ["1 queued job calls greet, which needs Clock, Log in this version, and live does not grant that: grant it, let it finish first, or drop it \
          (`shadow jobs drop live greet`, or promote with --drop-pending greet)"]
    );
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let granted = PromoteOptions { grant: vec!["Clock".into(), "Log".into()], ..Default::default() };
    assert_eq!(live.envs.evaluate("live", &ns, &granted).await.unwrap().0.blocked, [""; 0]);
}
