//! Changes to the trust log: asked for, waiting for the people whose signatures they need, and
//! landed once they have them.

use crate::keys::{Sign, sign_payload};
use crate::records::{EnvRecord, adoption_of};
use crate::renew::{as_of_now, waiting};
use crate::trust::{self, BranchRule, EnvRule, NS_TRUST, SignedEntry, Trust, append_trust, branch_name_ok, change_id};
use crate::util::{now_ms, parse_iso};
use crate::{Result, err, store_err};
use regex::Regex;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use shadow_store::ObjectStore;
use std::collections::HashSet;

pub async fn load_pending_trust(store: &dyn ObjectStore, id: &str) -> Result<Option<(SignedEntry, String)>> {
    let Some(o) = store.get(&format!("pendingtrust/{id}")).await.map_err(store_err)? else { return Ok(None) };
    let se: SignedEntry = serde_json::from_str(&o.body).map_err(|e| err("integrity", format!("pendingtrust/{id} is not readable: {e}")))?;
    Ok(Some((se, o.etag)))
}

#[derive(Serialize)]
pub struct Pending {
    pub id: String,
    pub se: SignedEntry,
}

pub async fn list_pending_trust(store: &dyn ObjectStore, trust: &Trust) -> Result<Vec<Pending>> {
    let Some(last) = trust.log.last() else { return Ok(vec![]) };
    Ok(waiting(store, &last.entry).await?.into_iter().map(|(id, se)| Pending { id, se }).collect())
}

#[derive(Serialize)]
pub struct Landed {
    pub landed: bool,
    pub id: String,
    pub message: String,
    /// The page where a person approves it with a passkey, while it waits in a Hub's store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// The same change, when it waits already: asking for it again doesn't add another one. Anyone who
/// writes to the store can leave one there, so it isn't one made later than this one: a key in it
/// would count for longer than whoever signs it asks for.
async fn asked_before(store: &dyn ObjectStore, log: &Trust, entry: &Value) -> Result<Option<Value>> {
    let (what, now) = (timeless(entry), made(entry));
    let same = |e: &Value| made(e).is_some_and(|m| Some(m) <= now) && timeless(e) == what;
    Ok(list_pending_trust(store, log).await?.into_iter().map(|p| p.se.entry).find(same))
}

fn made(entry: &Value) -> Option<i64> {
    entry.get("time").and_then(Value::as_str).and_then(parse_iso)
}

/// An entry without when it was made, and what the environment served then. An agent's key counts for
/// as long, not until the same moment.
fn timeless(entry: &Value) -> Value {
    let mut e = entry.clone();
    if let Some(r) = e.get_mut("rule").and_then(Value::as_object_mut) {
        r.remove("adopt");
    }
    let made = made(entry);
    if let Some(m) = e.as_object_mut() {
        m.remove("time");
    }
    if let Some(x) = e.pointer_mut("/key/expires") {
        *x = json!(x.as_str().and_then(parse_iso).zip(made).map(|(end, made)| (end - made + 30_000).div_euclid(60_000)));
    }
    e
}

/// What to say once an entry is in the log: what it does, and which entry it is. `log`: from before.
pub fn landed(log: &Trust, entry: &Value) -> String {
    let what = log.describe_change(entry).into_iter().next().unwrap_or_default();
    format!("{what}: trust entry {} is in the log", entry.get("seq").and_then(Value::as_i64).unwrap_or(0))
}

/// Add signatures to an entry and land it once enough humans signed; otherwise keep it in
/// pendingtrust/<id> for the others.
pub async fn sign_and_land(store: &dyn ObjectStore, log: &Trust, entry: Value, signers: &[&dyn Sign]) -> Result<Landed> {
    let vouches_for = |e: &Value| e.pointer("/rule/adopt").cloned();
    let shown = vouches_for(&entry);
    let mut entry = asked_before(store, log, &entry).await?.unwrap_or(entry);
    trust::known_entry(&entry)?;
    trust::refuse_over(store, &entry).await?;
    if !signers.is_empty() {
        entry = as_of_now(store, &entry).await?;
        if vouches_for(&entry) != shown {
            let env = entry.get("env").and_then(Value::as_str).unwrap_or_default();
            return Err(err("raced", format!("{env} changed while it was shown, and signing this vouches for what it serves: run the command again")));
        }
    }
    let id = change_id(&entry);
    let existing = load_pending_trust(store, &id).await?;
    let etag = existing.as_ref().map(|(_, e)| e.clone());
    let mut se = existing.map(|(s, _)| s).unwrap_or(SignedEntry { entry: entry.clone(), sigs: vec![] });
    for s in signers {
        if se.sigs.iter().any(|x| x.get("keyId").and_then(Value::as_str) == Some(s.key_id())) {
            continue;
        }
        se.sigs.push(sign_payload(*s, &entry, NS_TRUST)?.to_value());
    }
    let mut copy = Trust::load(store, Some(&log.root)).await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
    let mut probe = Trust::load(store, Some(&log.root)).await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
    let message = landed(log, &entry);
    if let Err(e) = probe.land(se.clone(), now_ms()) {
        if probe.has(&entry) {
            return Ok(Landed { landed: true, id, message, link: None });
        }
        let msg = e.message();
        let wait = Regex::new(r"needs \d+ human signature|must sign its own").unwrap();
        if !wait.is_match(&msg) {
            return Err(e);
        }
        let body = serde_json::to_string(&se).unwrap_or_default();
        if store.put_if_match(&format!("pendingtrust/{id}"), &body, etag.as_deref()).await.map_err(store_err)?.is_none() {
            return Err(err("raced", "someone signed at the same time; retry"));
        }
        return Ok(Landed {
            landed: false,
            id: id.clone(),
            message: format!("{msg}. Saved as pending trust change {id}; another enrolled human signs it with: shadow approve {id}"),
            link: None,
        });
    }
    append_trust(store, &mut copy, se).await?;
    Ok(Landed { landed: true, id, message, link: None })
}

/// Ask for another rule for an environment or a branch: `{"env": "prod", "rule": {"min": 2}}` or
/// `{"branch": "main", "rule": null}`. A rule keeps what it had of whatever is left out, and null is
/// none. It waits for an approver, whoever asks: the answer is the id it waits under.
pub async fn ask_for_rule(store: &dyn ObjectStore, log: &Trust, who: &str, what: &Value) -> Result<String> {
    let text = |k: &str| what.get(k).and_then(Value::as_str).unwrap_or_default();
    let asked = what.get("rule").unwrap_or(&Value::Null);
    let (kind, name, same, rule, takes) = match (text("env"), text("branch")) {
        (env, "") if !env.is_empty() => {
            let was = log.rule(env).map(|r| EnvRule { adopt: None, ..r.clone() });
            let mut rule = changed(was.as_ref(), asked)?;
            if let Some(r) = &mut rule {
                one_of("approve", &r.approve, ["always", "widening"])?;
                one_of("rollback", &r.rollback, ["anyone", "human"])?;
                if r.approve == "always" {
                    r.writes.clear();
                }
                r.adopt = None;
            }
            let same = rule == was;
            let takes =
                rule.as_ref().map(|r| (r.min.min(r.irreversible_min.unwrap_or(r.min)), r.min.max(r.irreversible_min.unwrap_or(r.min)), r.not_initiator));
            if let Some(r) = &mut rule
                && let Some(cur) = store.get(&format!("refs/env/{env}")).await.map_err(store_err)?
                && let Ok(rec) = serde_json::from_str::<EnvRecord>(&cur.body)
            {
                r.adopt = adoption_of(&rec);
            }
            ("env", env, same, json!(rule), takes)
        }
        ("", branch) if branch_name_ok(branch) => {
            let was = log.branch_rule(branch);
            let rule: Option<BranchRule> = changed(was, asked)?;
            if let Some(r) = &rule {
                one_of("when", &r.when, ["agent", "always"])?;
            }
            ("branch", branch, rule.as_ref() == was, json!(rule), rule.as_ref().map(|r| (r.min, r.min, r.not_initiator)))
        }
        _ => return Err(err("usage", "name the environment or the branch the rule is for")),
    };
    if same {
        return Err(err("usage", format!("{name} is like that already")));
    }
    if let Some((least, most, not_initiator)) = takes {
        if least < 1 {
            return Err(err("usage", "a rule asks for at least 1 approval"));
        }
        // Whoever asked for a change may be one of those who can approve.
        let people = if not_initiator == Some(true) { most.max(2) } else { most };
        let can = log.keys.values().filter(|k| k.kind == "human").map(|k| &k.principal).collect::<HashSet<_>>().len() as i64;
        if people > can {
            return Err(err("usage", format!("that takes {people} people who can approve, and only {can} can here: nothing could change {name} any more")));
        }
    }
    let mut op = Map::new();
    op.insert("op".into(), json!(kind));
    op.insert(kind.into(), json!(name));
    op.insert("rule".into(), rule);
    Ok(sign_and_land(store, log, log.next(op, who), &[]).await?.id)
}

/// A rule with these parts of it changed, or none for null.
fn changed<T: Serialize + DeserializeOwned + Default>(was: Option<&T>, asked: &Value) -> Result<Option<T>> {
    let Some(asked) = asked.as_object() else {
        return if asked.is_null() { Ok(None) } else { Err(err("usage", "rule is an object, or null for none")) };
    };
    let mut rule = was.map_or_else(|| json!(T::default()), |r| json!(r));
    if let Some(r) = rule.as_object_mut() {
        r.extend(asked.clone());
        r.retain(|_, v| !v.is_null());
    }
    serde_json::from_value(rule).map(Some).map_err(|e| err("usage", format!("not a rule: {e}")))
}

fn one_of(what: &str, v: &str, all: [&str; 2]) -> Result<()> {
    if all.contains(&v) { Ok(()) } else { Err(err("usage", format!("{what} is {} or {}, not {v}", all[0], all[1]))) }
}
