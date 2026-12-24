//! What waits, in words: the title of each change and how it stands.

use serde_json::{Value, json};
use shadow_deploy::lineage::{Moves, Step};
use shadow_deploy::records::{EnvConfig, EnvRecord, Needs, PendingRequest};
use shadow_deploy::waiting::{Asked, Waiting, brief, title};

fn config(grants: &[&str], extra: Value) -> EnvConfig {
    let mut c = json!({"routes": {}, "grants": grants, "policy": {"requireTests": true, "blockHoles": true}});
    c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    serde_json::from_value(c).unwrap()
}

/// What `prod` is now, and a change of it to `config`.
fn change(kind: &str, was: &EnvConfig, config: &EnvConfig) -> (PendingRequest, EnvRecord) {
    let ns = format!("sh2_{}", "ab12cd34ef".repeat(7));
    let cur = json!({
        "v": 2, "env": "prod", "seq": 3, "ns": ns, "entries": {}, "config": was, "history": [], "evidence": null, "prev": null,
        "signer": "human:ada",
    });
    let request = json!({
        "v": 2, "id": "req_1", "env": "prod", "kind": kind, "prev": "p", "from": ns, "ns": ns, "entries": {}, "config": config,
        "evidence": "e", "initiator": "agent:claude", "initiatorKey": "k", "created": "2026-12-22T00:00:00.000Z",
        "needs": {"min": 1, "notInitiator": false, "reasons": []},
    });
    (serde_json::from_value(request).unwrap(), serde_json::from_value(cur).unwrap())
}

fn configures(was: &EnvConfig, now: &EnvConfig) -> String {
    let (r, cur) = change("configure", was, now);
    title(&r, &cur, &Moves::default())
}

/// Changes that say this.
fn steps(intents: &[&str]) -> Vec<Step> {
    let patch = |intent: &&str| json!({"v": 1, "base": "", "result": "", "parent": null, "author": "human:ada", "intent": intent, "time": "", "ops": [], "todos": [], "holes": []});
    intents.iter().map(|i| (String::new(), serde_json::from_value(patch(i)).unwrap())).collect()
}

#[test]
fn a_configuration_says_what_it_changes() {
    let grants = |g: &[&str]| config(g, json!({}));
    let was = grants(&["Db"]);
    assert_eq!(configures(&was, &grants(&["Db", "Clock"])), "Let prod use Clock");
    assert_eq!(configures(&was, &grants(&["Db", "Clock", "Log", "Random"])), "Let prod use Clock, Log and Random");
    assert_eq!(configures(&was, &grants(&["Db", "Clock", "Http", "Log", "Random"])), "Let prod use Clock, Http and 2 more");
    assert_eq!(configures(&was, &grants(&[])), "Stop prod from using Db");
    assert_eq!(configures(&was, &grants(&["Clock"])), "Change what prod may use");
    assert_eq!(configures(&was, &was), "Change prod's configuration");

    let secret = |hash: &str, host: &str| json!({"hash": hash, "for": [host], "by": "human:ada", "at": "2026-12-22T00:00:00.000Z"});
    let with = |secrets: Value| config(&["Db"], json!({"secretsKey": "age1", "secrets": secrets}));
    let one = with(json!({"STRIPE_KEY": secret("h1", "https://api.stripe.com")}));
    let two = with(json!({"STRIPE_KEY": secret("h1", "https://api.stripe.com"), "MAIL_KEY": secret("h2", "https://mail.test")}));
    assert_eq!(configures(&with(json!({})), &one), "Add the secret STRIPE_KEY to prod");
    assert_eq!(configures(&with(json!({})), &two), "Add 2 secrets to prod");
    assert_eq!(configures(&two, &one), "Remove the secret MAIL_KEY from prod");
    assert_eq!(configures(&one, &with(json!({"STRIPE_KEY": secret("h9", "https://api.stripe.com")}))), "Replace the secret STRIPE_KEY on prod");
    let elsewhere = with(json!({"STRIPE_KEY": secret("h1", "https://files.stripe.com")}));
    assert_eq!(configures(&one, &elsewhere), "Change where prod may send the secret STRIPE_KEY");
    assert_eq!(configures(&was, &with(json!({}))), "Give prod a key for its secrets");
    // The first secret brings the key that it is sealed to, which is nothing to read about.
    assert_eq!(configures(&was, &one), "Add the secret STRIPE_KEY to prod");
    let other_key = config(&["Db"], json!({"secretsKey": "age2", "secrets": {}}));
    assert_eq!(configures(&one, &other_key), "Change prod's key and secrets");

    let set = |settings: Value| config(&["Db"], json!({"settings": settings}));
    assert_eq!(configures(&was, &set(json!({"THEME": "dark"}))), "Set THEME to dark on prod");
    assert_eq!(configures(&was, &set(json!({"THEME": "dark", "LIMIT": "3"}))), "Set 2 settings on prod");
    assert_eq!(configures(&set(json!({"THEME": "dark"})), &was), "Remove the setting THEME from prod");
    assert_eq!(configures(&was, &set(json!({"NOTE": "n".repeat(60)}))), "Set the setting NOTE on prod");

    let may_take = |g: &[&str], limits: Value| config(g, json!({"limits": limits}));
    let more = may_take(&["Db"], json!({"requestSteps": 50_000_000}));
    assert_eq!(configures(&was, &more), "Let requests to prod take 50,000,000 steps");
    assert_eq!(configures(&more, &was), "Let requests to prod take 20,000,000 steps");
    let jobs = may_take(&["Db"], json!({"requestSteps": 50_000_000, "jobSteps": 2_000_000_000}));
    assert_eq!(configures(&more, &jobs), "Let jobs of prod take 2,000,000,000 steps");
    assert_eq!(configures(&was, &jobs), "Change how many steps prod may take");
    assert_eq!(configures(&was, &may_take(&["Db", "Clock"], json!({"jobSteps": 2_000_000_000}))), "Change prod's permissions and limits");
}

#[test]
fn a_promotion_is_called_what_it_brings() {
    let c = config(&["Db"], json!({}));
    let (r, cur) = change("promote", &c, &c);
    let called = |brings: &[&str], back: &[&str]| title(&r, &cur, &Moves { brings: steps(brings), takes_back: steps(back) });
    assert_eq!(called(&["Say hello"], &[]), "Promote prod: Say hello");
    assert_eq!(called(&["merge request #12: Say hello", "Add a page"], &[]), "Promote prod: Say hello and 1 more");
    // One to an older version is called what it takes back.
    assert_eq!(called(&[], &["merge request #12: Say hello"]), "Roll back \"Say hello\" on prod");
    assert_eq!(called(&["Fix the login"], &["Say hello"]), "Promote prod: Fix the login");
    // With no change to name it by, its version does, and what else it brings where prod has that.
    let older = EnvRecord { ns: Some(format!("sh2_{}", "9".repeat(64))), ..cur.clone() };
    assert_eq!(title(&r, &older, &Moves::default()), "Promote frosty-comet ab12cd to prod");
    let (r, cur) = change("promote", &c, &config(&["Db", "Clock"], json!({})));
    assert_eq!(title(&r, &cur, &Moves::default()), "Let prod use Clock");
    let (r, cur) = change("rollback", &c, &c);
    let called = |back: &[&str]| title(&r, &cur, &Moves { takes_back: steps(back), ..Moves::default() });
    assert_eq!(called(&["Say hello", "Add a page", "Start"]), "Roll back \"Say hello\" and 2 more on prod");
    assert_eq!(called(&[]), "Roll prod back to frosty-comet ab12cd");
}

#[test]
fn how_it_stands_says_whose_word_is_missing() {
    let needs = |min: i64, reasons: &[&str]| Needs { min, not_initiator: false, reasons: reasons.iter().map(|r| r.to_string()).collect() };
    let w = Waiting { id: "7".into(), kind: "merge".into(), title: "Say hello".into(), by: "agent:claude".into(), ..Waiting::default() };
    let w = Waiting { source: Some("polite".into()), target: Some("main".into()), needs: needs(1, &[]), ..w };
    assert_eq!(w.text(), "#7  Say hello\n    polite into main, by agent:claude: needs 1 approval");
    let stands = |w: Waiting| w.text().rsplit_once(": ").unwrap().1.to_string();
    let by = |who: &[&str]| who.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(stands(Waiting { needs: needs(0, &[]), ..w.clone() }), "needs no approval");
    assert_eq!(stands(Waiting { approved: true, approved_by: by(&["human:ada"]), ..w.clone() }), "approved by human:ada");
    let two = Waiting { needs: needs(2, &[]), approved_by: by(&["human:ada"]), ..w.clone() };
    assert_eq!(stands(two), "needs 2 approvals, has human:ada's");
    // Enough approved, but not anyone other than who asked.
    let own = Waiting { approved_by: by(&["human:ada"]), ..w.clone() };
    assert_eq!(stands(own), "approved by human:ada, and needs someone else's approval");

    // What someone wants changed comes before what it needs, until it was revised.
    let asked = |revised| vec![Asked { by: "human:morgan".into(), revised }];
    assert_eq!(stands(Waiting { asks: asked(false), comments: 2, ..w.clone() }), "human:morgan asked for changes");
    assert_eq!(stands(Waiting { asks: asked(true), ..w.clone() }), "revised after human:morgan asked for changes, needs 1 approval");

    let promote =
        Waiting { id: "req_1".into(), kind: "promote".into(), title: "Promote prod: Say hello".into(), by: "agent:claude".into(), ..Waiting::default() };
    let promote = Waiting { needs: needs(1, &["grants widen: +Clock", "effects widen: GET / +{Clock}"]), comments: 1, ..promote };
    let text = "req_1  Promote prod: Say hello\n    by agent:claude, 1 comment: needs 1 approval\n    grants widen: +Clock; effects widen: GET / +{Clock}";
    assert_eq!(promote.text(), text);
}

#[test]
fn reasons_stay_short() {
    let brief = |r: &[&str]| brief(&r.iter().map(|r| r.to_string()).collect::<Vec<_>>());
    // Everything is new to an environment that never served anything.
    assert_eq!(brief(&["effects widen: GET / +{Db}", "first promotion"]), ["first promotion"]);
    assert_eq!(brief(&["grants widen: +Clock"]), ["grants widen: +Clock"]);
    let routes: Vec<String> = (1..=9).map(|n| format!("GET /things/{n} +{{Db, Log}}")).collect();
    let [one] = &brief(&[&format!("effects widen: {}", routes.join("; "))])[..] else { panic!() };
    assert_eq!(one, "effects widen: GET /things/1 +{Db, Log}; GET /things/2 +{Db, Log} and 7 more");
}
