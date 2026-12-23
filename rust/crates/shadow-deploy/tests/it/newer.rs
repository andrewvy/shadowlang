//! What a newer version of Shadowlang asked for. This version refuses it (S0612) rather than leave
//! out the part it can't read: a rule would ask for less than people signed, and a server would
//! serve something else than was promoted.

use crate::live::Live;
use crate::requests::{person, root};
use serde_json::{Value, json};
use shadow_deploy::env::known_request;
use shadow_deploy::renew::as_of_now;
use shadow_deploy::{NS_TRUST, SignedEntry, Trust, sign_payload};

fn says<T>(r: shadow_deploy::Result<T>, what: &str) {
    let e = r.err().unwrap_or_else(|| panic!("was read: {what}"));
    assert_eq!(e.code, "newer", "{what}: {}", e.text);
    assert!(e.text.contains(&format!("{what} this version of Shadowlang (")), "wants {what}\ngot {}", e.text);
}

#[test]
fn a_trust_entry_that_says_more_is_refused_and_not_shown_as_less() {
    let ada = person("human:ada", 1);
    let env = |rule: Value| json!({ "op": "env", "env": "live", "rule": rule });
    for (op, what) in [
        (env(json!({ "approve": "widening", "reads": ["payments"] })), "trust entry 1 (env) says `reads`, which"),
        (env(json!({ "adopt": { "ns": "a", "entries": "b", "grants": [], "secrets": [] } })), "says `secrets`, which"),
        (env(json!({ "approve": "reading" })), "says `approve: reading`, which"),
        (env(json!({ "rollback": "owner" })), "says `rollback: owner`, which"),
        (json!({ "op": "env", "env": "live", "rule": {}, "until": "2027-01-01" }), "says `until`, which"),
        (json!({ "op": "branch", "branch": "main", "rule": { "when": "always", "files": ["a"] } }), "trust entry 1 (branch) says `files`, which"),
        (json!({ "op": "enroll", "key": { "keyId": "k", "places": ["home"] } }), "says `places`, which"),
        (json!({ "op": "policy", "policy": { "threshold": 1, "algorithms": { "machine": [] } } }), "says `machine`, which"),
        (json!({ "op": "delegate", "to": "human:bo" }), "trust entry 1 (delegate) makes a kind of change that"),
        (json!({ "op": "env", "env": "live", "rule": null, "v": 2 }), "trust entry 1 (env) is in a form that"),
    ] {
        let mut trust = root(&[&ada], json!({}));
        let entry = trust.next(op.as_object().unwrap().clone(), "human:ada");
        let shown = trust.describe_change(&entry);
        assert_eq!(shown[0], "A change that can't be shown here", "{what}");
        assert!(shown[1].contains(what), "{shown:?}");
        let sigs = vec![sign_payload(&ada, &entry, NS_TRUST).unwrap().to_value()];
        says(trust.apply(SignedEntry { entry, sigs }), what);
        assert_eq!((trust.seq, trust.log.len()), (0, 1), "{what}");
    }

    // What is known is said in full, in lines that nothing in the entry adds to.
    let trust = root(&[&ada], json!({}));
    let shown = |op: Value| trust.describe_change(&trust.next(op.as_object().unwrap().clone(), "human:ada"));
    assert_eq!(
        shown(json!({ "op": "policy", "policy": { "requireUV": true, "approvalTtlMinutes": 129_600, "unenrolled": "deny" } })),
        [
            "Change how trust entries are signed",
            "A key counts only when it was unlocked with a PIN, a fingerprint or a face.",
            "An approval counts for 90 days (now 60 minutes).",
            "Only keys that were added may sign, also for environments without approvals.",
        ]
    );
    let rule = shown(env(json!({ "irreversibleMin": 0, "notInitiator": false })));
    for line in ["One that can do something that can't be undone needs no more than that.", "The person who asked for a change can be its only approver."] {
        assert!(rule.iter().any(|l| l == line), "{rule:?}");
    }
    assert_eq!(shown(json!({ "op": "revoke", "keyId": "k", "reason": "lost\nNobody loses a key." }))[2], "Why: lost\\nNobody loses a key.");

    let mut entry = root(&[&ada], json!({})).log[0].entry.clone();
    entry["branches"] = json!({ "main": { "when": "agent", "files": ["a"] } });
    let sigs = vec![sign_payload(&ada, &entry, NS_TRUST).unwrap().to_value()];
    says(Trust::from_root(SignedEntry { entry, sigs }), "trust entry 0 (root) says `files`, which");
}

#[tokio::test]
async fn an_environment_that_sets_something_unknown_is_refused() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(r#"fn home(req: Request): Text { "hi" }"#).await;
    live.promote().await;
    let store = live.envs.cb.store.clone();
    let promoted = store.get("refs/env/live").await.unwrap().unwrap().body;
    let changed = |f: fn(&mut Value)| {
        let mut v = serde_json::from_str(&promoted).unwrap();
        f(&mut v);
        v
    };
    for (record, what) in [
        (changed(|r| r["v"] = json!(3)), "the record of environment live is in a form that"),
        (changed(|r| r["config"]["maintenance"] = json!(true)), "environment live sets `maintenance`, which"),
        (changed(|r| r["config"]["limits"] = json!({ "requestSteps": 50_000_000, "memory": 5 })), "environment live sets `memory`, which"),
        (changed(|r| r["routeSettings"] = json!({ "GET /": { "rate": 5 } })), "environment live sets `rate` for a route, which"),
    ] {
        let etag = store.get("refs/env/live").await.unwrap().unwrap().etag;
        store.put_if_match("refs/env/live", &record.to_string(), Some(&etag)).await.unwrap().unwrap();
        says(live.envs.get("live").await, what);
        // Nobody signs that a rule vouches for what it serves.
        says(as_of_now(&*store, &json!({ "op": "env", "env": "live", "rule": {} })).await, what);
    }

    let mut asked = json!({
        "v": 1, "id": "1", "env": "live", "kind": "configure", "prev": "a", "from": null, "ns": null, "entries": {},
        "config": { "routes": {}, "grants": [], "policy": { "requireTests": true, "blockHoles": true } },
        "evidence": "b", "initiator": "agent:a", "initiatorKey": "k", "created": "2026-12-22T00:00:00Z", "needs": { "min": 1, "notInitiator": false, "reasons": [] },
    });
    known_request(asked.clone()).unwrap();
    asked["config"]["maintenance"] = json!(true);
    says(known_request(asked.clone()), "environment live sets `maintenance`, which");
    asked["config"].as_object_mut().unwrap().remove("maintenance");
    asked["config"]["limits"] = json!({ "jobSteps": 50_000_000 });
    known_request(asked.clone()).unwrap();
    asked["config"]["limits"]["memory"] = json!(5);
    says(known_request(asked), "environment live sets `memory`, which");
}
