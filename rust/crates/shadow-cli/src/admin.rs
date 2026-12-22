//! Trust administration: the root, enrolling and
//! revoking keys, strict environments. Every change is a trust-log entry that
//! enrolled humans sign; the Hub checks the same rules again.

use crate::workspace::{R, err};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use shadow_deploy::sigs::parse_public;
use shadow_deploy::trust::{self, Trust, change_id};
use shadow_deploy::util::{iso_now, parse_iso};
use shadow_deploy::{EnvRule, NS_TRUST, Sign, SignedEntry, TrustKey, append_trust, sign_payload, write_trust_root};
use shadow_store::ObjectStore;

pub fn key_for(h: &dyn Sign, kind: &str, scopes: Option<Vec<String>>, expires: Option<String>) -> R<TrustKey> {
    let p = parse_public(h.public_key()).map_err(|e| err("auth", e))?;
    Ok(TrustKey {
        key_id: p.key_id,
        principal: h.principal().to_string(),
        kind: kind.to_string(),
        ssh: p.ssh.map(|s| s.text),
        pq: p.pq.map(|q| q.text),
        webauthn: None,
        presence: if kind == "human" && p.hardware { "required".into() } else { "none".into() },
        scopes,
        expires,
        label: None,
    })
}

/// Create the trust root. Every listed key signs it. `dev` allows software human keys and says so forever.
pub async fn trust_init(store: &dyn ObjectStore, holders: &[&dyn Sign], dev: bool, threshold: Option<i64>) -> R<Trust> {
    if holders.is_empty() {
        return Err(err("usage", "a trust root needs at least one human key"));
    }
    let keys = holders.iter().map(|h| key_for(*h, "human", None, None)).collect::<R<Vec<_>>>()?;
    if !dev {
        let soft: Vec<&str> = keys.iter().filter(|k| k.presence != "required").map(|k| k.principal.as_str()).collect();
        if !soft.is_empty() {
            return Err(err(
                "trust",
                format!(
                    "{}: not a security key. Use ssh-keygen -t ed25519-sk, a passkey on the setup page, or --dev for a local, unprotected trial.",
                    soft.join(", ")
                ),
            ));
        }
    }
    let entry = json!({
        "v": 1,
        "seq": 0,
        "prev": null,
        "time": iso_now(),
        "by": holders[0].principal(),
        "op": "root",
        "keys": keys,
        "policy": { "threshold": threshold.unwrap_or(1), "requireUV": false, "unenrolled": "relaxed", "approvalTtlMinutes": 60 },
        "dev": dev,
        "branches": shadow_deploy::default_branch_rules(),
    });
    let mut sigs = vec![];
    for h in holders {
        sigs.push(sign_payload(*h, &entry, NS_TRUST)?.to_value());
    }
    write_trust_root(store, SignedEntry { entry, sigs }).await
}

pub async fn load_pending_trust(store: &dyn ObjectStore, id: &str) -> R<Option<(SignedEntry, String)>> {
    let Some(o) = store.get(&format!("pendingtrust/{id}")).await.map_err(|e| err("store", e.to_string()))? else { return Ok(None) };
    let se: SignedEntry = serde_json::from_str(&o.body).map_err(|e| err("integrity", format!("pendingtrust/{id} is not readable: {e}")))?;
    Ok(Some((se, o.etag)))
}

#[derive(Serialize)]
pub struct Pending {
    pub id: String,
    pub se: SignedEntry,
}

pub async fn list_pending_trust(store: &dyn ObjectStore, trust: &Trust) -> R<Vec<Pending>> {
    let mut out = vec![];
    for k in store.list("pendingtrust/").await.map_err(|e| err("store", e.to_string()))? {
        let id = k["pendingtrust/".len()..].to_string();
        if let Some((se, _)) = load_pending_trust(store, &id).await?
            && se.entry.get("seq").and_then(Value::as_i64) == Some(trust.seq + 1)
            && se.entry.get("prev").and_then(Value::as_str) == Some(trust.head.as_str())
        {
            out.push(Pending { id, se });
        }
    }
    Ok(out)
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

/// The same change, when it waits already: asking for it again doesn't add another one.
async fn asked_before(store: &dyn ObjectStore, log: &Trust, entry: &Value) -> R<Option<Value>> {
    let what = timeless(entry);
    Ok(list_pending_trust(store, log).await?.into_iter().map(|p| p.se.entry).find(|e| timeless(e) == what))
}

/// An entry without when it was made. An agent's key counts for as long, not until the same moment.
fn timeless(entry: &Value) -> Value {
    let mut e = entry.clone();
    let made = e.get("time").and_then(Value::as_str).and_then(parse_iso);
    if let Some(m) = e.as_object_mut() {
        m.remove("time");
    }
    if let Some(x) = e.pointer_mut("/key/expires") {
        *x = json!(x.as_str().and_then(parse_iso).zip(made).map(|(end, made)| (end - made + 30_000).div_euclid(60_000)));
    }
    e
}

/// Add signatures to an entry and land it once enough humans signed; otherwise keep it in
/// pendingtrust/<id> for the others.
pub async fn sign_and_land(store: &dyn ObjectStore, log: &Trust, entry: Value, signers: &[&dyn Sign]) -> R<Landed> {
    let entry = asked_before(store, log, &entry).await?.unwrap_or(entry);
    trust::refuse_rejected(store, &entry).await?;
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
    if let Err(e) = probe.apply(se.clone()) {
        let msg = e.message();
        let wait = Regex::new(r"needs \d+ human signature|must sign its own").unwrap();
        if !wait.is_match(&msg) {
            return Err(e);
        }
        let body = serde_json::to_string(&se).unwrap_or_default();
        if store.put_if_match(&format!("pendingtrust/{id}"), &body, etag.as_deref()).await.map_err(|e| err("store", e.to_string()))?.is_none() {
            return Err(err("raced", "someone signed at the same time; retry"));
        }
        return Ok(Landed {
            landed: false,
            id: id.clone(),
            message: format!("{msg}. Saved as pending trust change {id}; another enrolled human signs it with: shadow trust sign {id}"),
            link: None,
        });
    }
    let seq = entry.get("seq").and_then(Value::as_i64).unwrap_or(0);
    let op = entry.get("op").and_then(Value::as_str).unwrap_or("").to_string();
    append_trust(store, &mut copy, se).await?;
    Ok(Landed { landed: true, id, message: format!("trust entry {seq} ({op}) is in the log"), link: None })
}

pub struct RuleFlags {
    pub approve: Option<String>,
    pub writes: Vec<String>,
    pub min: Option<i64>,
    pub irreversible_min: Option<i64>,
    pub not_initiator: Option<bool>,
    pub rollback: Option<String>,
}

pub fn env_rule(o: RuleFlags) -> R<EnvRule> {
    let mut r = EnvRule::default();
    let one_of = |flag: &str, v: String, all: [&str; 2]| match all.contains(&v.as_str()) {
        true => Ok(v),
        false => Err(err("usage", format!("--{flag} is {} or {}, not {v}", all[0], all[1]))),
    };
    if let Some(a) = o.approve {
        r.approve = one_of("approve", a, ["always", "widening"])?;
    }
    if !o.writes.is_empty() && r.approve != "widening" {
        return Err(err("usage", "--writes goes with --approve widening: without that, every change needs approval, whatever it writes"));
    }
    r.writes = o.writes;
    if let Some(m) = o.min {
        r.min = m;
    }
    r.irreversible_min = o.irreversible_min;
    r.not_initiator = o.not_initiator;
    if let Some(rb) = o.rollback {
        r.rollback = one_of("rollback", rb, ["anyone", "human"])?;
    }
    if r.min < 1 {
        return Err(err("usage", "min must be at least 1"));
    }
    Ok(r)
}

pub fn parse_ttl(s: &str) -> R<i64> {
    let re = Regex::new(r"^(\d+)\s*(s|m|h|d)$").unwrap();
    let Some(m) = re.captures(s.trim()) else { return Err(err("usage", format!("bad duration '{s}' (use 30m, 12h or 7d)"))) };
    let n: i64 = m[1].parse().map_err(|_| err("usage", format!("bad duration '{s}'")))?;
    Ok(n * match &m[2] {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => 86_400_000,
    })
}
