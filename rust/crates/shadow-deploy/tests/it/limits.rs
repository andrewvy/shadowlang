//! How many steps the code of an environment may take, where somebody set that.

use crate::live::Live;
use serde_json::{Map, Value, json};
use shadow_deploy::env::SetConfig;
use shadow_deploy::limits::{self, Of};
use shadow_deploy::records::EnvRecord;
use shadow_deploy::{Error, Result};

const APP: &str = r#"
fn count(to: Int, at: Int): Int { if at >= to { at } else { count(to, at + 1) } }
fn wide(px: Int): Asset<Css> / {Derive} { Css.of("main { width: ${count(px, 0)}px }") }
fn home(): Html { <main><link rel="stylesheet" href={Derived.of(wide, 400000)} /></main> }
"#;

fn extra(limits: Value) -> Map<String, Value> {
    [(limits::KEY.to_string(), limits)].into_iter().collect()
}

async fn set(live: &mut Live, limits: Value) -> Result<EnvRecord> {
    live.envs.set_config("live", extra(limits), "agent:a", None).await
}

fn may_take(r: &EnvRecord) -> [i64; 2] {
    limits::ALL.map(|of| limits::steps(&r.config, of))
}

fn says(e: Error) -> String {
    assert_eq!(e.code, "usage", "{}", e.text);
    e.text.to_string()
}

#[tokio::test]
async fn each_limit_is_set_apart_from_the_other() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    let [request, job] = may_take(&live.envs.get("live").await.unwrap().unwrap().0);
    let first = set(&mut live, json!({ "requestSteps": 50_000_000 })).await.unwrap();
    assert_eq!(may_take(&first), [50_000_000, job]);
    assert_eq!(limits::told(&first.config).as_deref(), Some("a request may take 50,000,000 steps"));
    // The command sets one of them, and the other stays.
    let both = limits::with(&first.config.extra, &[(Of::Job, Some(2_000_000_000))]);
    let second = set(&mut live, both.clone()).await.unwrap();
    assert_eq!(may_take(&second), [50_000_000, 2_000_000_000]);
    assert_eq!(limits::told(&second.config).as_deref(), Some("a request may take 50,000,000 steps, a job 2,000,000,000"));
    // The same number written as JSON also writes it: the record would have the same hash.
    let mut spelled = second.config.clone();
    spelled.extra = extra(json!({ "requestSteps": 5e7, "jobSteps": 2e9 }));
    assert_eq!(limits::ALL.map(|of| limits::steps(&spelled, of)), [50_000_000, 2_000_000_000]);
    // What is so already is no change.
    assert_eq!(set(&mut live, both).await.unwrap().seq, second.seq);

    // Another environment starts with the same ones.
    let same = live.envs.like("live").await.unwrap();
    let like = live.envs.create_with("like", same, "agent:a").await.unwrap();
    assert_eq!(may_take(&like), [50_000_000, 2_000_000_000]);

    let one = limits::with(&second.config.extra, &[(Of::Request, None)]);
    assert_eq!(may_take(&set(&mut live, one.clone()).await.unwrap()), [request, 2_000_000_000]);
    let none = limits::with(&extra(one), &[(Of::Job, None)]);
    let last = set(&mut live, none).await.unwrap();
    assert_eq!((may_take(&last), limits::told(&last.config)), ([request, job], None));
    assert!(last.config.extra.is_empty());
}

#[tokio::test]
async fn what_can_not_be_a_limit_is_refused() {
    for (says, steps) in [("50000000", 50_000_000), ("50_000_000", 50_000_000), ("1,000,000,000,000", 1_000_000_000_000), ("1000000", 1_000_000)] {
        assert_eq!(limits::asked(Of::Request, says).unwrap(), Some(steps), "{says}");
    }
    assert_eq!(limits::asked(Of::Job, "default").unwrap(), None);
    for wrong in ["", "0", "999999", "-50000000", "1e9", "50m", "1000000000001", "99999999999999999999", "Default"] {
        assert_eq!(
            says(limits::asked(Of::Job, wrong).unwrap_err()),
            "--job-steps takes a number of steps from 1,000,000 to 1,000,000,000,000, or `default`: a job may take 1,000,000,000 then",
            "{wrong}"
        );
    }

    let mut live = Live::new(&[("GET /", "home")]).await;
    let range = |k: &str| format!("limits.{k} is a number of steps from 1,000,000 to 1,000,000,000,000");
    for (limits, why) in [
        (json!({ "memory": 5 }), "limits has no \"memory\", only requestSteps and jobSteps".to_string()),
        (json!({ "requestSteps": 0 }), range("requestSteps")),
        (json!({ "requestSteps": 50_000_000, "jobSteps": "2000000000" }), range("jobSteps")),
        (json!({ "jobSteps": 2e9 }), range("jobSteps")),
        (json!({ "jobSteps": null }), range("jobSteps")),
        (json!({}), "limits is an object with requestSteps and jobSteps, or null".to_string()),
        (json!(50_000_000), "limits is an object with requestSteps and jobSteps, or null".to_string()),
    ] {
        assert_eq!(says(set(&mut live, limits.clone()).await.unwrap_err()), why, "{limits}");
        let first = SetConfig { extra: extra(limits.clone()), ..Default::default() };
        assert_eq!(says(live.envs.create_with("more", first, "agent:a").await.unwrap_err()), why, "{limits}");
    }
    // A secret is sealed to a key that a new environment has yet to get.
    for (k, v) in [("secretsKey", json!("age1")), ("settings", json!({ "THEME": "dark" })), (limits::KEY, Value::Null)] {
        let first = SetConfig { extra: [(k.to_string(), v)].into_iter().collect(), ..Default::default() };
        assert!(live.envs.create_with("more", first, "agent:a").await.is_err(), "{k}");
    }
    assert!(live.envs.get("more").await.unwrap().is_none());
}

/// A promote makes the recipes that pages link: each may take what a job there may.
#[tokio::test]
async fn a_promote_makes_recipes_within_the_limit_of_jobs() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(APP).await;
    set(&mut live, json!({ "requestSteps": 1_000_000 })).await.unwrap();
    assert_eq!(live.blocked("live").await, [] as [&str; 0]);
    set(&mut live, json!({ "jobSteps": 1_000_000 })).await.unwrap();
    let blocked = live.blocked("live").await;
    let why = "evaluation ran out of fuel after 1,000,000 steps: an endless loop, or too much data for one run (`shadow env set live --job-steps` sets another limit)";
    assert!(blocked.len() == 1 && blocked[0].starts_with("recipe #") && blocked[0].contains(&format!(" (wide) failed: {why}")), "{blocked:?}");
}
