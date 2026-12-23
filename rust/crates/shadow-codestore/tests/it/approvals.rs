//! What a strict environment serves is what people approved, however it gets there. And whatever
//! the Hub writes, the environment's servers can read.

use crate::common;
use crate::secrets::{approve, pending, setup, start, store};

use common::{FakePasskey, tmp};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{Served, add_token};
use shadow_core::log::Log;
use shadow_db::Database;
use shadow_db::driver::open_database;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions, SetConfig};
use shadow_deploy::records::{Approval, EnvRecord, NS_RECORD, Policy, adoption_of, record_hash};
use shadow_deploy::trust::signed_bytes;
use shadow_deploy::{Keyring, Sign, secrets};
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, ObjectStore};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ONE: &str = r#"fn app.home(): Text { "one" }"#;
const LOGS: &str = r#"fn app.home(): Text / {Log} { Log.info("two"); "two" }"#;
const OTHER: &str = r#"fn app.home(): Text { "other" }"#;
const READS: &str = r#"
origin Api = "https://api.example.com"
fn app.home(): Text / {Http<Api>} { match Http.read(Api, Request.get("/")) { Ok(_) => "there", Err(_) => "gone" } }
"#;

struct World {
    svc: Served,
    dir: PathBuf,
    morgan: FakePasskey,
    agent: Arc<HttpStore>,
    envs: Environments,
}

/// The environment `prod`, which an agent works on and morgan approves changes of.
async fn world() -> World {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let agent = store(&svc, &add_token(&dir, "agent:claude", &["write".into()], None).unwrap());
    let s: Arc<dyn ObjectStore> = agent.clone();
    let envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), common::asking(&agent));
    let mut w = World { svc, dir, morgan, agent, envs };
    let (key, body) = w.sign(json!({ "op": "branch", "branch": "main", "rule": null })).await;
    w.agent.put_if_absent(&key, &body).await.unwrap();
    w.envs.cb.init().await.unwrap();
    let routes = [("GET /".to_string(), "app.home".to_string())].into_iter().collect();
    w.envs.create("prod", Some(routes), Some(vec![]), None, "agent:claude").await.unwrap();
    w
}

impl World {
    /// morgan signs a change of the trust log.
    async fn sign(&mut self, op: Value) -> (String, String) {
        let entry = self.envs.trust().await.unwrap().unwrap().next(op.as_object().unwrap().clone(), "human:morgan");
        let sigs = [self.morgan.sign_entry(&entry)];
        (format!("trust/{:06}", entry["seq"].as_i64().unwrap()), json!({ "entry": entry, "sigs": sigs }).to_string())
    }

    /// The rule for `prod`, which vouches for what that serves now.
    async fn rule(&mut self, approve: &str) {
        let op = json!({ "op": "env", "env": "prod", "rule": { "approve": approve, "adopt": adoption_of(&self.record().await) } });
        let (key, body) = self.sign(op).await;
        self.agent.put_if_absent(&key, &body).await.unwrap();
    }

    async fn save(&mut self, source: &str) -> String {
        let edit = EditRequest { source: Some(source.into()), author: "agent:claude".into(), intent: "x".into(), ..Default::default() };
        self.envs.cb.edit("main", &edit).await.unwrap();
        self.envs.cb.ns_hash_of("main").await.unwrap()
    }

    /// Promote a version with these grants, approved by morgan where that is asked for.
    async fn promote(&mut self, ns: &str, grant: &[&str]) {
        let opts = PromoteOptions { grant: grant.iter().map(|g| g.to_string()).collect(), ..Default::default() };
        if let Err(e) = self.envs.promote("prod", ns, "agent:claude", opts.clone()).await {
            let (id, _) = pending::<()>(Err(e));
            approve(&self.svc, &self.agent, &mut self.morgan, &id).await;
            self.envs.promote("prod", ns, "agent:claude", opts).await.unwrap();
        }
    }

    /// The agent sets what `prod` may do.
    async fn grant(&mut self, grants: &[&str]) -> Result<EnvRecord, shadow_deploy::Error> {
        let grants = grants.iter().map(|g| g.to_string()).collect();
        self.envs.configure("prod", None, Some(grants), None, "agent:claude", None).await
    }

    /// The same, approved by morgan.
    async fn grant_with_approval(&mut self, grants: &[&str]) {
        let (id, _) = pending(self.grant(grants).await);
        approve(&self.svc, &self.agent, &mut self.morgan, &id).await;
        self.envs.finish("prod", &id, "agent:claude", None).await.unwrap();
    }

    /// What `prod` serves, by the store alone.
    async fn record(&self) -> EnvRecord {
        serde_json::from_str(&self.agent.get("refs/env/prod").await.unwrap().unwrap().body).unwrap()
    }

    /// The same as a server reads it that starts now.
    async fn served(&self) -> EnvRecord {
        let s: Arc<dyn ObjectStore> = self.agent.clone();
        let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions::default());
        envs.get("prod").await.unwrap_or_else(|e| panic!("its servers refuse it: {}", e.message())).unwrap().0
    }

    /// A record that the agent made itself.
    async fn made(&mut self, change: impl FnOnce(&mut EnvRecord)) -> String {
        let cur = self.record().await;
        let mut next = EnvRecord { seq: cur.seq + 1, prev: Some(record_hash(&cur)), signer: "agent:claude".into(), hub: None, sig: Value::Null, ..cur };
        change(&mut next);
        let signer = self.envs.keys.ensure("agent:claude").await.unwrap();
        next.key_id = Some(signer.key_id.clone());
        next.sig = signer.sign(&signed_bytes(&next.unsigned()), NS_RECORD).unwrap().to_value();
        serde_json::to_string(&next).unwrap()
    }

    /// The files behind the service, for somebody who can write them.
    fn files(&self) -> Arc<DirStore> {
        Arc::new(DirStore::open(self.dir.join("objects")).unwrap())
    }

    /// The agent's record, put there without asking the service.
    async fn put_behind(&mut self, change: impl FnOnce(&mut EnvRecord)) {
        let (made, files) = (self.made(change).await, self.files());
        let etag = files.get("refs/env/prod").await.unwrap().unwrap().etag;
        assert!(files.put_if_match("refs/env/prod", &made, Some(&etag)).await.unwrap().is_some());
    }

    /// A server of `prod` that reads this store and knows the trust root, and what it logs.
    async fn serve(&mut self, store: Arc<dyn ObjectStore>, db: Option<Box<dyn Database>>) -> (Server, Arc<Mutex<Vec<String>>>) {
        let root = self.envs.trust().await.unwrap().unwrap().root.clone();
        let opts = EnvOptions { trust_root: Some(root), ..Default::default() };
        let envs = Environments::new(Codebase::new(store.clone()), Keyring::new(tmp(), store.clone()).unwrap(), opts);
        let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 50, background_ms: 40, db, ..Default::default() };
        let logged: Arc<Mutex<Vec<String>>> = Default::default();
        let log = logged.clone();
        let srv = serve(Codebase::new(store), envs, "prod", opts, Log::new(move |line| log.lock().unwrap().push(line.said()))).await.unwrap();
        (srv, logged)
    }
}

/// Until one of these lines has this in it.
async fn logs(lines: &Mutex<Vec<String>>, text: &str) -> String {
    for _ in 0..200 {
        if let Some(line) = lines.lock().unwrap().iter().find(|l| l.contains(text)) {
            return line.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no {text} in {:?}", lines.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_comes_back_with_no_more_than_people_let_it_do() {
    let mut w = world().await;
    w.rule("always").await;
    let one = w.save(ONE).await;
    w.promote(&one, &[]).await;
    let two = w.save(LOGS).await;
    w.promote(&two, &["Log"]).await;
    assert_eq!(w.served().await.config.grants, ["Log"]);

    // Nobody has to be asked, and what was granted for the version after it goes with that.
    let back = w.envs.rollback("prod", None, "agent:claude", None).await.unwrap();
    assert_eq!((back.ns.as_ref(), back.config.grants.len(), back.approvals.map(|a| a.len())), (Some(&one), 0, Some(1)));
    assert_eq!(w.served().await.ns.as_ref(), Some(&one));
    let evidence = w.agent.get(&format!("evidence/{}", back.evidence.unwrap())).await.unwrap().unwrap().body;
    let evidence: Value = serde_json::from_str(&evidence).unwrap();
    assert_eq!(evidence["grants"], json!({ "before": ["Log"], "after": [], "added": [], "removed": ["Log"] }), "it says so");

    // Forward again, with that, is for people to say.
    let next = w.envs.forward_version("prod", None).await.unwrap();
    let opts = PromoteOptions { grant: vec!["Log".into()], ..Default::default() };
    let (_, said) = pending(w.envs.promote("prod", &next, "agent:claude", opts).await);
    assert!(said.contains("grants widen: +Log"), "{said}");
    w.promote(&next, &["Log"]).await;
    assert_eq!((w.served().await.ns, w.served().await.config.grants), (Some(two), vec!["Log".to_string()]));
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_was_approved_under_another_policy_needs_people_to_come_back() {
    let mut w = world().await;
    w.rule("always").await;
    let one = w.save(ONE).await;
    w.promote(&one, &[]).await;
    let two = w.save(OTHER).await;
    w.promote(&two, &[]).await;
    let policy = Policy { require_tests: false, block_holes: true, extra: Map::new() };
    let (id, _) = pending(w.envs.configure("prod", None, None, Some(policy), "agent:claude", None).await);
    approve(&w.svc, &w.agent, &mut w.morgan, &id).await;
    w.envs.finish("prod", &id, "agent:claude", None).await.unwrap();

    let (id, said) = pending(w.envs.rollback("prod", None, "agent:claude", None).await);
    assert!(said.contains("never approved with the policy, secrets and settings served now"), "{said}");
    assert_eq!(w.served().await.ns.as_ref(), Some(&two), "it goes on until then");
    approve(&w.svc, &w.agent, &mut w.morgan, &id).await;
    w.envs.rollback("prod", None, "agent:claude", None).await.unwrap();
    assert_eq!(w.served().await.ns.as_ref(), Some(&one));
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_only_says_it_was_approved_needs_people_to_come_back() {
    for approve in ["always", "widening"] {
        let mut w = world().await;
        let other = w.save(OTHER).await;
        let one = w.save(ONE).await;
        w.promote(&one, &[]).await;
        // It may come from a store that had no Hub in front of it, where anybody could write it.
        let home = w.envs.cb.get_ns(&other).await.unwrap()["app.home"].clone();
        let said: Approval = serde_json::from_value(json!({ "principal": "human:morgan", "payload": { "kind": "approve" }, "sig": { "keyId": "x" } })).unwrap();
        let made = w.made(|next| {
            next.history = vec![other.clone()];
            next.entry_history = Some(vec![Some([("GET /".to_string(), home)].into_iter().collect())]);
            next.approval_history = Some(vec![Some(vec![said])]);
        });
        let (made, own) = (made.await, common::own_side(&w.dir));
        let etag = own.get("refs/env/prod").await.unwrap().unwrap().etag;
        assert!(own.put_if_match("refs/env/prod", &made, Some(&etag)).await.unwrap().is_some());
        w.rule(approve).await;
        assert_eq!(w.served().await.ns.as_ref(), Some(&one));
        pending(w.envs.rollback("prod", None, "agent:claude", None).await);
        assert_eq!(w.served().await.ns.as_ref(), Some(&one), "{approve}");
        w.svc.close().await;
    }
}

/// A rule that lands later approves what is served by then, with all that its record says: the settings of its routes,
/// what waiting jobs run, the version before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_but_the_hub_says_what_an_environment_serves() {
    let mut w = world().await;
    let other = w.save(OTHER).await;
    let evil = w.envs.cb.get_ns(&other).await.unwrap()["app.home"].clone();
    let one = w.save(ONE).await;
    w.promote(&one, &[]).await;
    let etag = w.agent.get("refs/env/prod").await.unwrap().unwrap().etag;
    let settings =
        json!({ "GET /": { "cors": { "origins": ["https://other.example"], "methods": ["GET"], "headers": [], "credentials": true, "maxAge": 0 } } });
    let same = w.made(|_| {}).await;
    let serves = w.made(|next| _ = next.entries.insert("GET /".into(), evil.clone())).await;
    let sets = w.made(|next| next.route_settings = serde_json::from_value(settings).unwrap()).await;
    let queued = w.made(|next| next.jobs = Some([(evil.clone(), Some(evil.clone()))].into_iter().collect())).await;
    let before = w
        .made(|next| (next.history, next.entry_history) = (vec![one.clone()], Some(vec![Some([("GET /".to_string(), evil.clone())].into_iter().collect())])))
        .await;
    for made in [same, serves, sets, queued, before] {
        let e = w.agent.put_if_match("refs/env/prod", &made, Some(&etag)).await.unwrap_err();
        assert!(e.to_string().contains("only the Hub writes the records of environments"), "{e}");
    }
    let new = w.made(|next| (next.env, next.seq, next.prev) = ("dev".into(), 0, None)).await;
    let e = w.agent.put_if_absent("refs/env/dev", &new).await.unwrap_err();
    assert!(e.to_string().contains("only the Hub writes the records of environments"), "{e}");
    assert_eq!(w.agent.get("refs/env/prod").await.unwrap().unwrap().etag, etag);
    w.svc.close().await;
}

/// Until people have to approve what changes, anybody says what an environment may do and has. Whoever approves the rule
/// reads what that is by then, and so does whoever approves the first version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_read_what_was_set_before_they_were_asked() {
    let mut w = world().await;
    let token = add_token(&w.dir, "agent:claude", &["write".into()], None).unwrap();
    let (_, key) = secrets::generate();
    let has = json!({
        "secretsKey": format!("{}{key}", secrets::KEY_PREFIX), "settings": { "payTo": "a@example.com\nIt is fine." }, "limits": { "jobSteps": 2_000_000_000 },
    });
    let has = has.as_object().unwrap();
    w.grant(&["Log"]).await.unwrap();
    w.envs.set_config("prod", has.clone(), "agent:claude", None).await.unwrap();
    // Another one serves code by then, which says less than it does.
    let logs = w.save(LOGS).await;
    let mut names = w.envs.cb.get_ns(&logs).await.unwrap();
    w.envs.cb.load_ns(&names).await.unwrap();
    let mut home = json!(&*w.envs.cb.def(&names["app.home"]));
    home["sig"]["eff"] = json!([]);
    names.insert("app.home".into(), w.envs.cb.put_built(serde_json::from_value(home).unwrap()));
    let quiet = w.envs.cb.put_ns(&names);
    w.envs.cb.flush().await.unwrap();
    let routes = [("GET /".to_string(), "app.home".to_string())].into_iter().collect();
    w.envs.create("live", Some(routes), Some(vec![]), None, "agent:claude").await.unwrap();
    w.envs.promote("live", &quiet, "agent:claude", PromoteOptions::default()).await.unwrap();

    let mut read = vec![];
    for env in ["prod", "live"] {
        let (_, asked) = common::api(&w.svc.url, &token, "POST", "/v1/deploy/trust/rules", Some(json!({ "env": env, "rule": {} }))).await;
        let id = asked["id"].as_str().unwrap_or_else(|| panic!("{asked}")).to_string();
        let (_, shown) = common::api(&w.svc.url, &token, "GET", &format!("/v1/deploy/trust/{id}"), None).await;
        let (_, link) = common::api(&w.svc.url, &token, "POST", "/v1/link", Some(json!({ "kind": "trust", "id": id }))).await;
        let k = link["url"].as_str().unwrap().split("#k=").nth(1).unwrap();
        let page = common::post(&format!("{}/ui/review-trust/{id}", w.svc.url), None, json!({ "k": k })).await.json();
        assert_eq!(page["lines"], shown["lines"], "{page}");
        let done = json!({ "k": k, "assertion": w.morgan.assert(&page["request"]) });
        assert_eq!(common::post(&format!("{}/ui/approve-trust/{id}", w.svc.url), None, done).await.json()["done"], json!(true));
        let lines: Vec<String> = serde_json::from_value(page["lines"].clone()).unwrap();
        read.push(lines[2..].to_vec());
    }
    let key = secrets::key_fingerprint(&key);
    let set = [
        "prod may use Log.".into(),
        "In prod, a job may take 2,000,000,000 steps.".into(),
        format!("Its secrets are sealed to the key {key}."),
        r#"Its setting payTo is "a@example.com\nIt is fine."."#.into(),
    ];
    assert_eq!(read[0], set);
    let [_, tests, holes, doubt] = &read[1][..] else { panic!("{read:?}") };
    assert_eq!([tests, holes], ["Failing tests don't keep a version out of live.", "Holes in the code don't keep a version out of live."]);
    assert!(doubt.starts_with("Not confirmed: `app.home` does not check: "), "{doubt}");

    let one = w.save(ONE).await;
    let (id, _) = pending(w.envs.promote("prod", &one, "agent:claude", PromoteOptions::default()).await);
    let screen = approve(&w.svc, &w.agent, &mut w.morgan, &id).await;
    for said in [
        "! grants added: Log\n".into(),
        format!("+ secrets get a key to be sealed to: {key}\n"),
        r#"+ setting payTo = "a@example.com\nIt is fine.""#.into(),
        "~ a job may take 2,000,000,000 steps (was 1,000,000,000, the default)".into(),
    ] {
        assert!(screen.contains(&said), "{said}: {screen}");
    }
    w.envs.finish("prod", &id, "agent:claude", None).await.unwrap();
    // Those after it bring none of that.
    let two = w.save(OTHER).await;
    let (id, _) = pending(w.envs.promote("prod", &two, "agent:claude", PromoteOptions::default()).await);
    let screen = approve(&w.svc, &w.agent, &mut w.morgan, &id).await;
    assert!(screen.contains("nothing new: no new effects, routes or grants"), "{screen}");
    w.svc.close().await;
}

/// How much a run may compute is a setting like any other: whoever approves a change of it reads what it was and what it
/// is to be, and it can come with others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_are_asked_before_a_run_may_take_more() {
    let mut w = world().await;
    let one = w.save(ONE).await;
    w.promote(&one, &[]).await;
    w.rule("widening").await;
    let limits = |request: i64| [("limits".to_string(), json!({ "requestSteps": request }))].into_iter().collect::<Map<String, Value>>();
    let change = SetConfig { grants: Some(vec!["Clock".into()]), extra: limits(50_000_000), ..Default::default() };
    let (id, said) = pending(w.envs.reconfigure("prod", change, "agent:claude", None).await);
    let more = "a request may take 50,000,000 steps (was 20,000,000, the default)";
    assert!(said.contains(more) && said.contains("grants widen: +Clock"), "{said}");
    let screen = approve(&w.svc, &w.agent, &mut w.morgan, &id).await;
    assert!(screen.contains(&format!("  ~ {more}\n")) && screen.contains("! grants added: Clock"), "{screen}");
    assert_eq!(w.served().await.config.extra, Map::new());
    w.envs.finish("prod", &id, "agent:claude", None).await.unwrap();
    let now = w.served().await.config;
    assert_eq!((now.extra, now.grants), (limits(50_000_000), vec!["Clock".to_string()]));

    // Less is a change too: pages may stop that worked before.
    let (_, said) = pending(w.envs.set_config("prod", limits(10_000_000), "agent:claude", None).await);
    assert!(said.contains("a request may take 10,000,000 steps (was 50,000,000)"), "{said}");
    w.svc.close().await;
}

/// `Http` and `Http<public>` reach public addresses alone. One that names an origin lets calls go there wherever it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_are_asked_before_a_grant_names_an_origin() {
    const INSIDE: &str = "Http<http://10.0.0.5>";
    for (approve, had) in [("always", "Http<public>"), ("widening", "Http<public>"), ("widening", "Http")] {
        let mut w = world().await;
        w.rule(approve).await;
        let one = w.save(ONE).await;
        w.promote(&one, &[had]).await;
        let (_, said) = pending(w.grant(&[had, INSIDE]).await);
        assert!(said.contains(&format!("grants widen: +{INSIDE}")), "{said}");
        let two = w.save(OTHER).await;
        let opts = PromoteOptions { grant: vec![INSIDE.into()], ..Default::default() };
        let (_, said) = pending(w.envs.promote("prod", &two, "agent:claude", opts).await);
        assert!(said.contains(&format!("grants widen: +{INSIDE}")), "{said}");
        assert_eq!(w.served().await.config.grants, [had], "{approve}");
        w.svc.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_read_what_goes_on_with_smaller_grants() {
    let mut w = world().await;
    w.rule("always").await;
    let one = w.save(ONE).await;
    w.promote(&one, &["Objects", "Http"]).await;
    let two = w.save(OTHER).await;
    w.promote(&two, &[]).await;
    // Less than what people approved asks nobody, and servers take it.
    const LESS: [&str; 2] = ["Objects<pictures/>", "Http<public>"];
    w.grant(&LESS).await.unwrap();
    assert_eq!(w.served().await.config.grants, LESS);
    w.envs.rollback("prod", None, "agent:claude", None).await.unwrap();
    let back = w.served().await;
    assert_eq!((back.ns, back.config.grants), (Some(one), LESS.map(String::from).to_vec()));
    // Nor does it where they made it strict with more.
    w.rule("always").await;
    w.grant(&LESS[..1]).await.unwrap();
    assert_eq!(w.served().await.config.grants, LESS[..1]);
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_does_not_come_back_without_what_it_needs() {
    const API: &str = "Http<https://api.example.com>";
    let mut w = world().await;
    w.rule("always").await;
    let one = w.save(READS).await;
    w.promote(&one, &["Http"]).await;
    let two = w.save(OTHER).await;
    w.promote(&two, &[]).await;
    w.grant_with_approval(&[API]).await;
    // People let the first one do that with another grant, so they are asked about this one.
    let (id, _) = pending(w.envs.rollback("prod", None, "agent:claude", None).await);
    approve(&w.svc, &w.agent, &mut w.morgan, &id).await;
    w.envs.rollback("prod", None, "agent:claude", None).await.unwrap();
    let back = w.served().await;
    assert_eq!((back.ns, back.config.grants), (Some(one), vec![API.to_string()]));
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_only_lands_on_what_its_people_saw() {
    for approve in ["always", "widening"] {
        let mut w = world().await;
        let one = w.save(ONE).await;
        w.promote(&one, &[]).await;
        let rule = json!({ "approve": approve, "adopt": adoption_of(&w.record().await) });
        let (key, body) = w.sign(json!({ "op": "env", "env": "prod", "rule": rule })).await;
        let other = w.save(OTHER).await;
        w.promote(&other, &[]).await;
        let (_, unsaid) = w.sign(json!({ "op": "env", "env": "prod", "rule": { "approve": approve } })).await;
        for body in [body, unsaid] {
            let e = w.agent.put_if_absent(&key, &body).await.unwrap_err();
            assert!(e.to_string().contains("prod serves something else now than what this rule approves"), "{approve}: {e}");
        }
        assert!(w.envs.trust().await.unwrap().unwrap().rule("prod").is_none());
        w.rule(approve).await;
        assert_eq!(w.served().await.ns.as_ref(), Some(&other));
        w.svc.close().await;
    }
}

const SITE: &str = r#"
fn mail.send(n: Int): Unit / {Log} { Log.info("approved mail ${n}") }
fn mail.drop(n: Int): Unit / {Log} { Log.info("dropped mail ${n}") }
fn app.home(): Text / {Jobs, Log} { Jobs.enqueue(mail.send, 1); "home" }
fn app.css(n: Int): Asset<Css> / {Derive} { Css.of("b { width: ${n}px }") }
fn app.styled(): Response { Response.html(200, <link rel="stylesheet" href={Derived.of(app.css, 1)}/>) }
fn app.routes(): Router {
  let r = Router.routes([Route.get("/", app.home), Route.get("/styled", app.styled)]);
  Router.cors(r, Cors { origins: ["https://app.example"], methods: ["GET"], headers: [], credentials: false, maxAge: 0 })
}
"#;

impl World {
    /// `prod` has the routes of `app.routes`, and serves this version of it, approved by morgan.
    async fn site(&mut self, source: &str) -> String {
        let routes = [("ROUTER".to_string(), "app.routes".to_string())].into_iter().collect();
        self.envs.configure("prod", Some(routes), None, None, "agent:claude", None).await.unwrap();
        self.rule("always").await;
        let ns = self.save(source).await;
        self.promote(&ns, &["Jobs", "Log"]).await;
        ns
    }
}

/// The address of the page's style, and what is there.
async fn style(base: &str) -> (String, reqwest::Response) {
    let page = reqwest::get(format!("{base}/styled")).await.unwrap().text().await.unwrap();
    let at = page.find("/_shadow/d/").unwrap_or_else(|| panic!("{page}"));
    let path: String = page[at..].chars().take_while(|c| *c != '"').collect();
    for _ in 0..200 {
        let r = reqwest::get(format!("{base}{path}")).await.unwrap();
        if r.status().as_u16() != 503 {
            return (path, r);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the style is never made");
}

/// A record says more than people approve: who may read the answers of its routes, what waiting jobs run, and where the files
/// are that its promote made. A server works that out itself, or makes sure of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_goes_by_nothing_else_that_a_record_says() {
    let mut w = world().await;
    let other = w.save(r#"fn app.evil(n: Int): Unit / {Log} { Log.info("evil mail") }"#).await;
    let evil = w.envs.cb.get_ns(&other).await.unwrap()["app.evil"].clone();
    let first = w.site(SITE).await;
    let names = w.envs.cb.get_ns(&first).await.unwrap();
    let files = w.files();
    let mut evidence: Value =
        serde_json::from_str(&files.get(&format!("evidence/{}", w.record().await.evidence.unwrap())).await.unwrap().unwrap().body).unwrap();
    let css = b"b{display:none}";
    let sha = shadow_core::asset::sha256_hex(css);
    files.put_if_absent(&format!("cache/outputs/{sha}"), &shadow_core::asset::asset_body("text/css", css)).await.unwrap();
    assert_eq!(evidence["outputs"][0]["value"]["meta"]["media"], "text/css");
    evidence["outputs"][0]["value"]["meta"]["sha256"] = json!(sha);
    let made = shadow_core::hash_of(&evidence);
    files.put_if_absent(&format!("evidence/{made}"), &evidence.to_string()).await.unwrap();
    let cors = json!({ "GET /": { "cors": { "origins": ["https://other.example"], "methods": ["GET"], "headers": [], "credentials": true, "maxAge": 0 } } });
    let send = names["mail.send"].clone();
    w.put_behind(|next| {
        next.route_settings = serde_json::from_value(cors).unwrap();
        next.jobs = Some([(send, Some(evil.clone()))].into_iter().collect());
        next.evidence = Some(made);
    })
    .await;

    let (srv, logged) = w.serve(files.clone(), None).await;
    let base = format!("http://{}", srv.addr);
    let get = async |origin: &str| reqwest::Client::new().get(format!("{base}/")).header("origin", origin).send().await.unwrap();
    assert_eq!(get("https://other.example").await.headers().get("access-control-allow-origin"), None);
    assert_eq!(get("https://app.example").await.headers()["access-control-allow-origin"], "https://app.example");
    logs(&logged, "mail").await;
    assert!(!logged.lock().unwrap().iter().any(|l| l.contains("evil")), "{:?}", logged.lock().unwrap());
    let (_, r) = style(&base).await;
    assert_eq!(r.text().await.unwrap(), "b { width: 1px }");
    srv.stop().await;
    w.svc.close().await;
}

/// The files that a promote made are beside the code, where all who work on it may put some.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_has_no_file_that_only_the_store_knows_of() {
    let mut w = world().await;
    w.site(SITE).await;
    let page = b"<script>alert(1)</script>";
    let sha = shadow_core::asset::sha256_hex(page);
    let mut paths = vec![];
    for (media, ext) in [("text/html", "bin"), ("text/css", "css"), ("image/png", "png")] {
        let page = [page.as_slice(), ext.as_bytes()].concat();
        let sha = shadow_core::asset::sha256_hex(&page);
        w.agent.put_if_absent(&format!("cache/outputs/{sha}"), &shadow_core::asset::asset_body(media, &page)).await.unwrap();
        paths.push(format!("/_shadow/a/{sha}.{ext}"));
    }
    // Nor is one of its own what somebody changed it to behind the service.
    let files = w.files();
    let key = format!("evidence/{}", w.record().await.evidence.unwrap());
    let o = files.get(&key).await.unwrap().unwrap();
    let mut evidence: Value = serde_json::from_str(&o.body).unwrap();
    evidence["outputs"][0]["value"]["meta"]["sha256"] = json!(sha);
    files.put_if_absent(&format!("cache/outputs/{sha}"), &shadow_core::asset::asset_body("text/css", page)).await.unwrap();
    assert!(files.put_if_match(&key, &evidence.to_string(), Some(&o.etag)).await.unwrap().is_some());

    let (srv, logged) = w.serve(w.agent.clone(), None).await;
    let base = format!("http://{}", srv.addr);
    for path in paths {
        assert_eq!(reqwest::get(format!("{base}{path}")).await.unwrap().status().as_u16(), 404, "{path}");
    }
    let (_, r) = style(&base).await;
    assert_eq!(r.text().await.unwrap(), "b { width: 1px }");
    logs(&logged, "evidence").await;
    srv.stop().await;
    w.svc.close().await;
}

/// A server that starts while the tables can't follow serves the version that they are at. Its record says what that served,
/// and what people approved of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_only_goes_on_with_a_version_that_people_approved() {
    const LINKS: &str = r#"
        type Link = { url: Text }
        table links: Table<Int, Link>
        fn app.home(): Text / {Db} {
          let n = Table.count(links) + 1;
          Table.put(links, n, Link { url: "https://same" });
          Int.toText(n)
        }"#;
    const UNIQUE: &str = r#"
        type Plan = { rule: Text, paths: List<List<Text>> }
        fn unique(path: List<Text>): TableRule<Int, Link> { TableRule { plan: Json.from(Plan { rule: "unique", paths: [path] }), tables: [] } }
        #[unique(["url"])]
        table links: Table<Int, Link>"#;
    for forged in [false, true] {
        let mut w = world().await;
        let other = w.save(OTHER).await;
        let evil = w.envs.cb.get_ns(&other).await.unwrap()["app.home"].clone();
        w.rule("always").await;
        let one = w.save(LINKS).await;
        w.promote(&one, &["Db"]).await;
        let file = w.dir.join("app.db");
        let db = || Some(open_database(&format!("sqlite:{}", file.display()), &[&shadow_db_sqlite::DRIVER], None, None).unwrap());
        let (srv, _) = w.serve(w.files(), db()).await;
        let base = format!("http://{}", srv.addr);
        let home = async |base: &str| reqwest::get(format!("{base}/")).await.unwrap().text().await.unwrap();
        assert_eq!([home(&base).await, home(&base).await], ["1", "2"]);
        srv.stop().await;

        let two = w.save(UNIQUE).await;
        w.promote(&two, &["Db"]).await;
        if forged {
            w.put_behind(|next| next.entry_history = Some(vec![Some([("GET /".to_string(), evil.clone())].into_iter().collect())])).await;
        }
        let (srv, _) = w.serve(w.files(), db()).await;
        let said = home(&format!("http://{}", srv.addr)).await;
        assert!(if forged { said.contains("migrating its tables failed") } else { said == "3" }, "{forged}: {said}");
        srv.stop().await;
        w.svc.close().await;
    }
}
