//! What waits for people outlives another change to the same environment, or to the trust log. An
//! approval is for exactly what was there when it was given, so once something else lands, nothing
//! that waited beside it can be carried out any more. Each is asked for again here, for the same
//! people, from what there is now, with what was said about it. It waits to be approved as it is
//! then.
//!
//! It is over instead when nothing of it is left to do, when someone else changed the same thing,
//! or when it would no longer go through.
//!
//! A rule for an environment vouches for what that serves, and waits on while it serves something
//! else: people approve it with what it serves by then (`as_of_now`).

use crate::Result;
use crate::comments::{self, About, Verdict};
use crate::compare::History;
use crate::env::{Environments, NextView, PromoteOptions, approval_needed_for, config_evidence, known_record, known_request, settings_after};
use crate::limits;
use crate::records::*;
use crate::store_err;
use crate::trust::{BranchRule, EnvRule, SignedEntry, Trust, change_id, known_entry};
use serde::Serialize;
use serde_json::{Map, Value, json};
use shadow_core::nested;
use shadow_runtime::schedule;
use shadow_store::ObjectStore;

/// The parts of a configuration whose entries are changed one by one, by name.
const NAMED: [&str; 4] = ["routes", "secrets", "settings", limits::KEY];

/// Why a change is over that the environment or the trust log has already.
const SAME: &str = "Something else did the same first.";

/// What becomes of a request once something else changed its environment.
enum Next {
    /// It is asked for again, with this evidence.
    Asked(Box<(PendingRequest, Evidence)>),
    /// It is over, and why.
    Over(String),
}

/// `now`, changed as `was` is to become `asked`. Err: why nothing of that is asked for again.
pub fn reapply(was: &EnvConfig, asked: &EnvConfig, now: &EnvConfig) -> std::result::Result<EnvConfig, String> {
    let [w, a, n] = [was, asked, now].map(object);
    // A secret is sealed to the environment's key: neither changes under the other. The first two
    // of an environment can both bring the one key that they are sealed to.
    let changed = |c: &Map<String, Value>, k: &str| c.get(k) != w.get(k);
    let one_key = a.get("secretsKey") == n.get("secretsKey");
    if !one_key && changed(&a, "secrets") && changed(&n, "secretsKey") {
        return Err("The key it was sealed to was replaced, so it has to be set again.".into());
    }
    if !one_key && changed(&a, "secretsKey") && changed(&n, "secrets") {
        return Err("Secrets changed that are sealed to the key it replaces.".into());
    }
    let whole = |c: &Map<String, Value>| {
        let rest = c.iter().filter(|(k, _)| *k != "grants" && !NAMED.contains(&k.as_str()));
        rest.map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let mut to = merged("", [&whole(&w), &whole(&a), &whole(&n)])?;
    for k in NAMED {
        let part = |c: &Map<String, Value>| c.get(k).and_then(Value::as_object).cloned().unwrap_or_default();
        let all = merged(k, [&part(&w), &part(&a), &part(&n)])?;
        // No limits at all are none, not an empty part.
        if !all.is_empty() || (n.contains_key(k) && k != limits::KEY) {
            to.insert(k.into(), Value::Object(all));
        }
    }
    // A permission is there or it isn't, so nobody's change of one contradicts another's.
    let mut grants: Vec<&String> = now.grants.iter().filter(|g| asked.grants.contains(g) || !was.grants.contains(g)).collect();
    grants.extend(asked.grants.iter().filter(|g| !was.grants.contains(g) && !now.grants.contains(g)));
    to.insert("grants".into(), json!(grants));
    let to: EnvConfig = serde_json::from_value(Value::Object(to)).map_err(|e| e.to_string())?;
    if same_json(&to, now) { Err(SAME.into()) } else { Ok(to) }
}

fn object(v: &impl Serialize) -> Map<String, Value> {
    serde_json::to_value(v).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// The changes from `was` to `asked`, made to `now`. Err when `now` has a change of its own in the
/// same place. `of` is the part of the configuration they are the entries of.
fn merged(of: &str, [was, asked, now]: [&Map<String, Value>; 3]) -> std::result::Result<Map<String, Value>, String> {
    let mut to = now.clone();
    for k in was.keys().chain(asked.keys()) {
        let (w, a, n) = (was.get(k), asked.get(k), now.get(k));
        if w == a || a == n {
            continue;
        }
        if n != w {
            return Err(format!("Something else changed {} first.", named(of, k)));
        }
        match a {
            Some(v) => to.insert(k.clone(), v.clone()),
            None => to.shift_remove(k),
        };
    }
    Ok(to)
}

/// An entry of a configuration in words.
fn named(of: &str, k: &str) -> String {
    match (of, schedule::split_key(k)) {
        ("routes", Some((name, _))) => format!("the schedule {name}"),
        ("routes", None) => format!("the route {k}"),
        ("secrets", _) => format!("the secret {k}"),
        ("settings", _) => format!("the setting {k}"),
        (limits::KEY, _) => limits::called(k),
        _ if k == "secretsKey" => "the key that secrets are sealed to".into(),
        _ => format!("the {k}"),
    }
}

impl Environments {
    /// An environment was `was` until now: whatever else waited for that is asked for again, or is
    /// over. For the service that keeps the store, since it writes what other people said.
    pub async fn renew_waiting(&mut self, was: &EnvRecord) {
        let now = match self.get(&was.env).await {
            Ok(Some((now, _))) if record_hash(&now) != record_hash(was) => now,
            _ => return,
        };
        let store = self.cb.store.clone();
        let keys = store.list(&format!("pending/{}/", now.env)).await.unwrap_or_default();
        let read = store.get_bodies(&keys).await.into_iter().filter_map(|b| known_request(nested::from_str(&b.ok()??).ok()?).ok());
        for req in read.filter(|r| record_hash_is(&r.prev, was)).collect::<Vec<_>>() {
            // One that can't be kept is closed all the same: its environment isn't what it was for.
            let _ = self.renew(was, &now, req).await;
        }
    }

    async fn renew(&mut self, was: &EnvRecord, now: &EnvRecord, req: PendingRequest) -> Result<()> {
        let store = self.cb.store.clone();
        let old = About::promotion(&now.env, &req.id);
        let said = comments::read(store.as_ref(), &old).await?;
        if comments::done(&said).is_some() || comments::last_word(&said).is_some() {
            return Ok(());
        }
        let why = match self.asked_again(was, now, req).await {
            Ok(Next::Asked(next)) => {
                let (next, evidence) = *next;
                self.put_evidence(next.kept.as_deref().unwrap_or_default(), &evidence).await?;
                self.put_pending(&next).await?;
                return comments::go_on(store.as_ref(), &old, &About::promotion(&next.env, &next.id), &now.signer).await;
            }
            Ok(Next::Over(why)) => why,
            Err(e) => format!("It would no longer go through: {}", e.message()),
        };
        comments::note(store.as_ref(), &old, Verdict::Overtaken, &now.signer, &why).await
    }

    /// `req`, asked for when its environment was `was`, as it is asked for now.
    async fn asked_again(&mut self, was: &EnvRecord, now: &EnvRecord, req: PendingRequest) -> Result<Next> {
        let over = |why: &str| Ok(Next::Over(why.into()));
        let env = &now.env;
        let mut next = PendingRequest { prev: record_hash(now), from: now.ns.clone(), config: now.config.clone(), ..req };
        let to = next.ns.clone().unwrap_or_default();
        let moved = now.ns != was.ns;
        let mut history = now.history.clone();
        let mut back = None;
        let evidence = match next.kind.as_str() {
            "configure" => {
                next.config = match reapply(&was.config, &req.config, &now.config) {
                    Ok(config) => config,
                    Err(why) => return Ok(Next::Over(why)),
                };
                (next.ns, next.entries) = (now.ns.clone(), now.entries.clone());
                config_evidence(now, &next.config)
            }
            "promote" => {
                if moved && next.ns != now.ns && History::default().between(&self.cb, now.ns.as_deref(), &to).await.is_none() {
                    return over(&format!("It would take back changes that {env} runs now."));
                }
                // Whoever asked for it said yes to what can't be taken back, to dropping jobs and to
                // what it grants, as far as nothing else granted that.
                let grant = req.config.grants.iter().filter(|g| !was.config.grants.contains(g)).cloned().collect();
                let asked = PromoteOptions { one_way: true, drop_pending: vec!["*".into()], grant, ..Default::default() };
                let (evidence, entries, ..) = self.evaluate(env, &to, &asked).await?;
                if let Some(g) = &evidence.grants {
                    next.config.grants = g.after.clone();
                } else if next.ns == now.ns && same_json(&entries, &now.entries) {
                    return over(&format!("{env} runs this version already."));
                }
                next.entries = entries;
                history.extend(now.ns.clone());
                evidence
            }
            "rollback" => {
                let Some(at) = now.history.iter().rposition(|h| *h == to).filter(|_| !moved) else {
                    return over(&format!("{env} runs another version now."));
                };
                history.truncate(at);
                back = Some(at);
                self.rollback_evidence(now, at, &next.entries).await?
            }
            _ => return over("It has to be asked for again."),
        };
        if !evidence.blocked.is_empty() {
            return over(&format!("It would no longer go through: {}", evidence.blocked.join("; ")));
        }
        let trust = self.trust().await?;
        let Some((trust, rule)) = trust.as_ref().and_then(|t| Some((t, t.rule(env)?.clone()))) else {
            return over(&format!("{env} asks for no approvals any more."));
        };
        let settings = settings_after(now, back, &evidence);
        let view = NextView { ns: next.ns.as_deref(), entries: &next.entries, config: &next.config, history: &history, settings: settings.as_ref() };
        let need = approval_needed_for(&mut self.cb, trust, &rule, now, &view).await?;
        next.id = request_id_of(env, &next.prev, next.ns.as_deref(), &next.entries, &next.config);
        next.evidence = evidence_core_hash(&evidence);
        next.kept = Some(evidence.hash());
        next.before = Some(entry_changes(&now.entries, &next.entries));
        // What came in between may have brought all that needed approval.
        next.needs = need.needs();
        Ok(Next::Asked(Box::new((next, evidence))))
    }
}

/// `trust` just got its newest entry. When that waited, this notes that it is done. Whatever else
/// waited to follow the entry before it is asked for again, to follow this one, or is over. For the
/// service that keeps the store.
pub async fn renew_trust(store: &dyn ObjectStore, trust: &Trust) -> Result<()> {
    let [.., before, landed] = &trust.log[..] else { return Ok(()) };
    // The last to sign it made it land.
    let signer = landed.sigs.iter().rev().find_map(|s| trust.keys.get(s.get("keyId")?.as_str()?));
    let by = signer.map(|k| k.principal.as_str()).or_else(|| landed.entry.get("by")?.as_str()).unwrap_or_default();
    for (id, waited) in waiting(store, &before.entry).await? {
        let old = About::Trust(id);
        if same_change(&waited.entry, &landed.entry) {
            comments::note(store, &old, Verdict::Done, by, "").await?;
            continue;
        }
        if comments::rejection(store, &old).await?.is_some() {
            continue;
        }
        match after(trust, &landed.entry, &waited.entry) {
            Ok(entry) => {
                let id = change_id(&entry);
                let body = serde_json::to_string(&SignedEntry { entry, sigs: vec![] }).expect("trust entry json");
                store.put_if_absent(&format!("pendingtrust/{id}"), &body).await.map_err(store_err)?;
                comments::go_on(store, &old, &About::Trust(id), by).await?;
            }
            Err(why) => comments::note(store, &old, Verdict::Overtaken, by, &why).await?,
        }
    }
    Ok(())
}

/// The trust changes that wait to follow this entry of the log, with their ids.
pub async fn waiting(store: &dyn ObjectStore, last: &Value) -> Result<Vec<(String, SignedEntry)>> {
    let mut out = vec![];
    for k in store.list("pendingtrust/").await.map_err(store_err)? {
        let id = k["pendingtrust/".len()..].to_string();
        let Some(o) = store.get(&k).await.map_err(store_err)? else { continue };
        let Ok(se) = serde_json::from_str::<SignedEntry>(&o.body) else { continue };
        let follows = se.entry.get("prev").and_then(Value::as_str).is_some_and(|prev| shadow_core::hash::hashes_to(prev, last));
        if follows && comments::renewed(&comments::read(store, &About::Trust(id.clone())).await?).is_none() {
            out.push((id, se));
        }
    }
    Ok(out)
}

/// The entry that people sign when they approve this one now. A rule vouches for what its environment
/// serves, as its servers refuse anything else, so one that waited while that changed vouches for what
/// it serves by now.
pub async fn as_of_now(store: &dyn ObjectStore, entry: &Value) -> Result<Value> {
    let (Some("env"), Some(env)) = (entry.get("op").and_then(Value::as_str), entry.get("env").and_then(Value::as_str)) else { return Ok(entry.clone()) };
    let Some(rule) = entry.get("rule").and_then(|r| serde_json::from_value::<EnvRule>(r.clone()).ok()) else { return Ok(entry.clone()) };
    let rec = store.get(&format!("refs/env/{env}")).await.map_err(store_err)?;
    let rec = rec.map(|o| known_record(env, serde_json::from_str(&o.body).unwrap_or_default())).transpose()?;
    let serves = rec.as_ref().and_then(adoption_of);
    let mut now = entry.clone();
    if let Some(r) = now.get_mut("rule").and_then(Value::as_object_mut).filter(|_| rule.adopt != serves) {
        match serves {
            Some(a) => r.insert("adopt".into(), json!(a)),
            None => r.shift_remove("adopt"),
        };
    }
    Ok(now)
}

/// Whether both are the same change at the same place in the log, whatever their environment serves.
pub fn same_change(a: &Value, b: &Value) -> bool {
    let change = |e: &Value| {
        let mut e = e.clone();
        if let Some(r) = e.get_mut("rule").and_then(Value::as_object_mut) {
            r.shift_remove("adopt");
        }
        e
    };
    change(a) == change(b)
}

/// Someone signed a rule as of now (`as_of_now`), and it waits for more people under this id: the one
/// that waited until then goes on as this one. For the service that keeps the store.
pub async fn signed_as_of_now(store: &dyn ObjectStore, trust: &Trust, id: &str) -> Result<()> {
    let Some(last) = trust.log.last() else { return Ok(()) };
    let all = waiting(store, &last.entry).await?;
    let Some(now) = all.iter().find(|(x, _)| x == id).map(|(_, se)| &se.entry) else { return Ok(()) };
    let env = now.get("env").and_then(Value::as_str).unwrap_or_default();
    let rec = store.get(&format!("refs/env/{env}")).await.map_err(store_err)?.and_then(|o| serde_json::from_str::<EnvRecord>(&o.body).ok());
    let Some(rec) = rec else { return Ok(()) };
    for (old, _) in all.iter().filter(|(x, se)| x != id && same_change(&se.entry, now)) {
        comments::go_on(store, &About::Trust(old.clone()), &About::Trust(id.into()), &rec.signer).await?;
    }
    Ok(())
}

/// `entry`, asked for when `landed` had yet to land, as it is asked for after that. Err: why it is
/// over.
fn after(trust: &Trust, landed: &Value, entry: &Value) -> std::result::Result<Value, String> {
    known_entry(entry).map_err(|e| e.message())?;
    let text = |k: &str| entry.get(k).and_then(Value::as_str).unwrap_or_default();
    let value = |k: &str| entry.get(k).cloned().unwrap_or(Value::Null);
    // What it changes, by which field another entry changes the same, and whether it is so by now.
    let (what, key, there) = match text("op") {
        "env" => {
            let rule = |r: Option<&EnvRule>| r.map(|r| EnvRule { adopt: None, ..r.clone() });
            let asked = serde_json::from_value::<Option<EnvRule>>(value("rule")).map_err(|e| e.to_string())?;
            (format!("the rules of {}", text("env")), "env", rule(trust.rule(text("env"))) == rule(asked.as_ref()))
        }
        "branch" => {
            let rule = serde_json::from_value::<Option<BranchRule>>(value("rule")).map_err(|e| e.to_string())?;
            (format!("the rules of the branch {}", text("branch")), "branch", trust.branch_rule(text("branch")) == rule.as_ref())
        }
        "revoke" => ("the key".into(), "keyId", !trust.keys.contains_key(text("keyId"))),
        "hub" => ("the Hub's key".into(), "op", trust.hub_key.as_deref() == entry.get("key").and_then(Value::as_str)),
        "policy" => {
            let policy = trust.policy.merged(&value("policy")).map_err(|e| e.message())?;
            ("who has to approve changes like it".into(), "op", same_json(&policy, &trust.policy))
        }
        // The new key signed for the place in the log that something else took.
        _ => return Err("A new key signs for its place in the trust log, so it has to be asked for again.".into()),
    };
    if there {
        return Err(SAME.into());
    }
    if landed.get("op") == entry.get("op") && landed.get(key) == entry.get(key) {
        return Err(format!("Something else changed {what} first."));
    }
    let mut next = entry.clone();
    next["seq"] = json!(trust.seq + 1);
    next["prev"] = json!(trust.head);
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(mut v: Value) -> EnvConfig {
        v["policy"] = json!(Policy::strict());
        serde_json::from_value(v).unwrap()
    }

    fn secret(hash: &str) -> Value {
        json!({ "hash": hash, "for": ["https://api.stripe.com"], "by": "human:morgan", "at": 1 })
    }

    /// What becomes of `asked`, asked for when it was `was`, now that it is `now`.
    fn again(was: Value, asked: Value, now: Value) -> std::result::Result<Value, String> {
        reapply(&config(was), &config(asked), &config(now)).map(|c| serde_json::to_value(c).unwrap())
    }

    #[test]
    fn a_change_is_made_to_what_there_is_now() {
        let was = json!({ "routes": { "GET /": "home" }, "grants": ["Log"], "secrets": { "A": secret("a1") } });
        // One permission more, while another one came and one went.
        let to = again(was.clone(), json!({ "routes": { "GET /": "home" }, "grants": ["Clock", "Log"], "secrets": { "A": secret("a1") } }), {
            json!({ "routes": { "GET /": "home", "GET /b": "b" }, "grants": ["Random"], "secrets": { "A": secret("a2"), "B": secret("b1") } })
        });
        let to = to.expect("a change of its own");
        assert_eq!(to["grants"], json!(["Random", "Clock"]), "{to}");
        assert_eq!((&to["routes"], &to["secrets"]), (&json!({ "GET /": "home", "GET /b": "b" }), &json!({ "A": secret("a2"), "B": secret("b1") })), "{to}");
        // One less.
        let to = again(
            was.clone(),
            json!({ "routes": {}, "grants": [], "secrets": {} }),
            json!({ "routes": { "GET /": "home" }, "grants": ["Log", "Clock"], "secrets": { "A": secret("a1") } }),
        );
        let to = to.expect("a change of its own");
        assert_eq!((&to["routes"], &to["grants"]), (&json!({}), &json!(["Clock"])), "{to}");
        assert!(to["secrets"].as_object().is_none_or(|s| s.is_empty()), "{to}");

        // One limit, while the other was set, and the only one that there was.
        let with = |grants: Value, limits: Value| json!({ "routes": {}, "grants": grants, "limits": limits });
        let one = with(json!([]), json!({ "requestSteps": 5 }));
        let to = again(one.clone(), with(json!([]), json!({ "requestSteps": 7 })), with(json!([]), json!({ "requestSteps": 5, "jobSteps": 9 })));
        assert_eq!(to.unwrap()["limits"], json!({ "requestSteps": 7, "jobSteps": 9 }));
        let to = again(one, json!({ "routes": {}, "grants": [] }), with(json!(["Log"]), json!({ "requestSteps": 5 }))).unwrap();
        assert_eq!((to.get("limits"), &to["grants"]), (None, &json!(["Log"])));
    }

    #[test]
    fn it_is_over_once_it_is_there_or_someone_else_changed_the_same() {
        let was = json!({ "routes": { "GET /": "home" }, "grants": ["Log"] });
        let with = |k: &str, v: Value| {
            let mut c = was.clone();
            c[k] = v;
            c
        };
        let over = |asked: Value, now: Value| again(was.clone(), asked, now).unwrap_err();
        let clock = with("grants", json!(["Log", "Clock"]));
        assert_eq!(over(clock.clone(), clock), "Something else did the same first.");
        let key = |h: &str| with("secrets", json!({ "A": secret(h) }));
        assert_eq!(over(key("a1"), key("a2")), "Something else changed the secret A first.");
        let home = |f: &str| with("routes", json!({ "GET /": f }));
        assert_eq!(over(home("b"), home("c")), "Something else changed the route GET / first.");
        let limit = |k: &str, n: i64| with("limits", json!({ k: n }));
        assert_eq!(over(limit("requestSteps", 5), limit("requestSteps", 7)), "Something else changed how many steps a request may take first.");
        assert!(again(was.clone(), limit("requestSteps", 5), limit("jobSteps", 7)).is_ok());
        // Another secret is another matter.
        assert!(again(was.clone(), key("a1"), with("secrets", json!({ "B": secret("b1") }))).is_ok());
        // A new key can't open what was sealed to the one before, nor the other way around.
        let sealed_to = |k: &str| with("secretsKey", json!(k));
        assert!(over(key("a1"), sealed_to("k2")).starts_with("The key it was sealed to was replaced"));
        assert!(over(sealed_to("k2"), key("a1")).starts_with("Secrets changed that are sealed to the key it replaces"));
        assert_eq!(over(sealed_to("k2"), sealed_to("k3")), "Something else changed the key that secrets are sealed to first.");
    }

    #[test]
    fn the_first_secrets_of_an_environment_can_share_their_key() {
        let was = json!({ "routes": {}, "grants": [] });
        let first = |key: &str, secrets: Value| json!({ "routes": {}, "grants": [], "secretsKey": key, "secrets": secrets });
        let now = first("k1", json!({ "A": secret("a1") }));
        let to = again(was.clone(), first("k1", json!({ "B": secret("b1") })), now.clone()).expect("a secret of its own");
        assert_eq!((&to["secretsKey"], &to["secrets"]), (&json!("k1"), &json!({ "A": secret("a1"), "B": secret("b1") })), "{to}");
        let over = |asked: Value| again(was.clone(), asked, now.clone()).unwrap_err();
        assert_eq!(over(first("k1", json!({ "A": secret("a2") }))), "Something else changed the secret A first.");
        assert!(over(first("k2", json!({ "B": secret("b1") }))).starts_with("The key it was sealed to was replaced"));
    }
}
