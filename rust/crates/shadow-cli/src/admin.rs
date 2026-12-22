//! Trust administration: the root, enrolling and
//! revoking keys, strict environments. Every change is a trust-log entry that
//! enrolled humans sign; the Hub checks the same rules again.

use crate::workspace::{R, err};
use regex::Regex;
use serde_json::json;
pub use shadow_deploy::propose::{Landed, list_pending_trust, load_pending_trust, sign_and_land};
use shadow_deploy::sigs::parse_public;
use shadow_deploy::trust::Trust;
use shadow_deploy::util::iso_now;
use shadow_deploy::{EnvRule, NS_TRUST, Sign, SignedEntry, TrustKey, sign_payload, write_trust_root};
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
