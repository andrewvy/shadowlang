//! The trust log: who counts as a human, and which environments are strict.
//!
//! A principal's kind comes from its enrollment here, never from its name:
//! "human:morgan" is display text. The log is a chain of entries at
//! trust/<seq>, each naming the hash of the one before. The first entry, the
//! root, lists the first human keys and signs itself; every later entry must be
//! signed by enrolled humans at the root's threshold, each signature made after
//! a touch. Verifiers pin the root's hash, so rewriting the log is detected.
//!
//! Entries are kept as the JSON they were read as, so their hashes are exactly
//! what their writer computed; typed views are read from them.

use crate::comments::{self, About, is_machine};
use crate::look::Look;
use crate::sshsig::parse_public_key;
use crate::util::{b64_decode_lenient, b64url, count, handle, iso_now, now_ms, parse_iso, people, sha256, unknown_field};
use crate::webauthn::{Assertion, WebAuthnCredential, verify_assertion};
use crate::{Result, err, store_err};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shadow_core::error::ShadowError;
use shadow_core::hash::{Status, VERSIONS, try_hash_with};
use shadow_core::text::start;
use shadow_core::{canonical, hash_of, short_hash};
use shadow_store::ObjectStore;
use std::ops::RangeInclusive;

pub const NS_TRUST: &str = "shadowlang-trust";
pub const NS_APPROVE: &str = "shadowlang-approve";
/// What a person signs to approve a merge request into a branch with a rule.
pub const NS_MERGE: &str = "shadowlang-merge";

/// A signature, saying how it was made (`format`) and with which algorithm (`alg`; older
/// signatures leave it out, and their key says it).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "format")]
pub enum Signature {
    #[serde(rename = "sshsig")]
    Sshsig {
        #[serde(rename = "keyId")]
        key_id: String,
        sig: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alg: Option<String>,
    },
    #[serde(rename = "webauthn")]
    Webauthn {
        #[serde(rename = "keyId")]
        key_id: String,
        #[serde(rename = "authenticatorData")]
        authenticator_data: String,
        #[serde(rename = "clientDataJSON")]
        client_data_json: String,
        signature: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alg: Option<String>,
    },
    /// ML-DSA (FIPS 204) over the message, the namespace as its context. `sig` is base64url.
    #[serde(rename = "mldsa")]
    Mldsa {
        #[serde(rename = "keyId")]
        key_id: String,
        alg: String,
        sig: String,
    },
    /// A hybrid key's signature: every part must verify (crate::sigs).
    #[serde(rename = "all")]
    All {
        #[serde(rename = "keyId")]
        key_id: String,
        alg: String,
        sigs: Vec<Signature>,
    },
}

impl Signature {
    pub fn key_id(&self) -> &str {
        match self {
            Signature::Sshsig { key_id, .. } | Signature::Webauthn { key_id, .. } | Signature::Mldsa { key_id, .. } | Signature::All { key_id, .. } => key_id,
        }
    }
    /// The algorithm the signature says it was made with, if it says.
    pub fn alg(&self) -> Option<&str> {
        match self {
            Signature::Sshsig { alg, .. } | Signature::Webauthn { alg, .. } => alg.as_deref(),
            Signature::Mldsa { alg, .. } | Signature::All { alg, .. } => Some(alg),
        }
    }
    pub fn format(&self) -> &'static str {
        match self {
            Signature::Sshsig { .. } => "sshsig",
            Signature::Webauthn { .. } => "webauthn",
            Signature::Mldsa { .. } => "mldsa",
            Signature::All { .. } => "all",
        }
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Read a signature that arrived from the network. Any format
/// other than the ones named here is read as a passkey signature.
pub fn parse_signature(v: &Value) -> std::result::Result<Signature, String> {
    parse_signature_at(v, 0)
}

fn parse_signature_at(v: &Value, depth: usize) -> std::result::Result<Signature, String> {
    let Value::Object(m) = v else { return Err("malformed signature".into()) };
    let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
    let key_id = s("keyId").unwrap_or_else(|| "undefined".into());
    match m.get("format").and_then(Value::as_str) {
        Some("sshsig") => Ok(Signature::Sshsig { key_id, sig: s("sig").ok_or("malformed signature: no sig")?, alg: s("alg") }),
        Some("mldsa") => {
            Ok(Signature::Mldsa { key_id, alg: s("alg").ok_or("malformed signature: no alg")?, sig: s("sig").ok_or("malformed signature: no sig")? })
        }
        Some("all") => {
            if depth > 0 {
                return Err("malformed signature: a hybrid's part cannot itself be a hybrid".into());
            }
            let Some(Value::Array(parts)) = m.get("sigs") else { return Err("malformed signature: no sigs".into()) };
            let sigs = parts.iter().map(|p| parse_signature_at(p, depth + 1)).collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(Signature::All { key_id, alg: s("alg").ok_or("malformed signature: no alg")?, sigs })
        }
        _ => Ok(Signature::Webauthn {
            key_id,
            authenticator_data: s("authenticatorData").ok_or("malformed signature: no authenticatorData")?,
            client_data_json: s("clientDataJSON").ok_or("malformed signature: no clientDataJSON")?,
            signature: s("signature").ok_or("malformed signature: no signature")?,
            alg: s("alg"),
        }),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrustKey {
    pub key_id: String,
    pub principal: String,
    /// "human" or "agent".
    pub kind: String,
    /// OpenSSH public key line, for ssh-keygen signers and agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<String>,
    /// The post-quantum part ("mldsa65:<base64url>"): with `ssh`, a hybrid key whose
    /// signatures need both parts; alone, an ML-DSA key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<String>,
    /// A passkey, used from the approval page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webauthn: Option<WebAuthnCredential>,
    /// "required": every signature must carry the authenticator's presence flag. "none": a software key.
    pub presence: String,
    /// Agent scopes, such as "env:staging", "rollback:prod".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    /// ISO time after which the key no longer counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl TrustKey {
    pub fn is_human(&self) -> bool {
        self.kind == "human"
    }
    /// What an agent may do with its key, as `may_sign` reads the scopes: "change staging and roll
    /// back prod". Where changes need approvals, any key may ask for one.
    pub fn may(&self) -> String {
        let Some(scopes) = &self.scopes else { return "change every environment that needs no approval".into() };
        let one = |s: &String| match s.split_once(':') {
            Some(("env", "*")) => "change every environment".into(),
            Some(("env", env)) => format!("change {env}"),
            Some(("rollback", env)) => format!("roll back {env}"),
            _ => s.clone(),
        };
        match scopes.iter().map(one).collect::<Vec<String>>().split_last() {
            None => "change no environment without an approval".into(),
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        }
    }

    /// The key's algorithm, by the registry's name ("ed25519", "ecdsa-p256", "mldsa65",
    /// "ed25519+mldsa65", ...). A passkey whose COSE number the registry lacks is "cose:<n>".
    pub fn alg(&self) -> String {
        if let Some(c) = &self.webauthn {
            return shadow_webauthn::algs::by_cose(c.alg).map(|a| a.name.to_string()).unwrap_or_else(|| format!("cose:{}", c.alg));
        }
        crate::sigs::public_key_of(self.ssh.as_deref(), self.pq.as_deref()).map(|p| p.alg.to_string()).unwrap_or_else(|_| "?".into())
    }
    fn expired_at(&self, now: Option<i64>) -> bool {
        match (self.expires.as_deref().and_then(parse_iso), now) {
            (Some(e), Some(n)) => e <= n,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Adopt {
    pub ns: String,
    pub entries: String,
    pub grants: Vec<String>,
    /// Its secrets and settings, as their hash; None when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
}

fn d_always() -> String {
    "always".into()
}
fn d_one() -> i64 {
    1
}
fn d_anyone() -> String {
    "anyone".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvRule {
    /// "always": every change to what is served needs approval. "widening": only what lets it do
    /// more, such as new effects, routes and grants, and what `writes` asks for.
    #[serde(default = "d_always")]
    pub approve: String,
    /// The tables, by the names they were made with, for which every change to the code that
    /// writes them needs approval. `acme/accounts.*` are all of a library's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    /// Distinct humans needed.
    #[serde(default = "d_one")]
    pub min: i64,
    /// Distinct humans needed when the served code can reach an irreversible effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irreversible_min: Option<i64>,
    /// The human who started a change cannot be the only approver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_initiator: Option<bool>,
    /// "anyone": rolling back to a version that was approved before needs no new approval. "human": it does.
    #[serde(default = "d_anyone")]
    pub rollback: String,
    /// Set when an environment that already serves code becomes strict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt: Option<Adopt>,
}

impl Default for EnvRule {
    fn default() -> Self {
        EnvRule { approve: d_always(), writes: vec![], min: 1, irreversible_min: None, not_initiator: None, rollback: d_anyone(), adopt: None }
    }
}

impl EnvRule {
    /// How many of the `humans` who can approve have to approve a change. `for_good`: what it can do
    /// can't be undone, which takes two of them unless the rule says another number.
    pub(crate) fn needs(&self, for_good: bool, humans: i64) -> i64 {
        if for_good { self.min.max(self.irreversible_min.unwrap_or(2).min(humans)) } else { self.min }
    }

    /// What changes need where `humans` can approve, as people read it: "1 approval for every
    /// change, 2 if it can't be undone".
    pub fn words(&self, humans: i64) -> String {
        let writes = if self.writes.is_empty() { String::new() } else { format!(", or changes the code that writes {}", self.writes.join(" or ")) };
        let when = if self.approve == "widening" { format!("when a change may do more than before{writes}") } else { "for every change".into() };
        let for_good = match self.needs(true, humans) {
            n if n > self.min => format!(", {n} if it can't be undone"),
            _ => String::new(),
        };
        let back = if self.rollback == "human" { ", for a rollback too" } else { "" };
        format!("{}{for_good}{back}", approvals(self.min, self.not_initiator, &when))
    }

    /// Why nobody can set this rule: it would ask no one, or more people than any change gets.
    fn validate(&self) -> std::result::Result<(), String> {
        match std::iter::once(self.min).chain(self.irreversible_min).all(|n| PEOPLE.contains(&n)) {
            true => Ok(()),
            false => Err(format!("an environment's rule needs {} to {} approvals", PEOPLE.start(), PEOPLE.end())),
        }
    }
}

/// So many approvals `when` they are needed, and whether whoever asks can be the only one to give them.
fn approvals(min: i64, not_initiator: Option<bool>, when: &str) -> String {
    match (min, not_initiator) {
        (1, Some(true)) => format!("1 approval by someone else {when}"),
        (n, Some(true)) => format!("{n} approvals {when}, not only by whoever asks"),
        (n, _) => format!("{} {when}", count(n, "approval")),
    }
}

/// How many people a rule can ask for.
const PEOPLE: RangeInclusive<i64> = 1..=20;

fn d_agent() -> String {
    "agent".into()
}

/// What a branch needs before a merge request lands on it. Set by a signed trust-log entry
/// (op "branch"); a trust root made today carries `main`'s rule (`BranchRule::default`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchRule {
    /// "agent": approval is needed when a change an agent wrote would land (its author is
    /// `agent:*`, whoever answers for it). "always": every change needs an approved request.
    #[serde(default = "d_agent")]
    pub when: String,
    /// Distinct humans needed.
    #[serde(default = "d_one")]
    pub min: i64,
    /// The person who answers for the request, or for its last revision, cannot be the only approver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_initiator: Option<bool>,
}

impl Default for BranchRule {
    fn default() -> Self {
        BranchRule { when: d_agent(), min: 1, not_initiator: None }
    }
}

impl BranchRule {
    fn validate(&self) -> std::result::Result<(), String> {
        if self.when != "agent" && self.when != "always" {
            return Err(format!("a branch rule's when is agent or always, not {}", self.when));
        }
        if !PEOPLE.contains(&self.min) {
            return Err(format!("a branch rule needs {} to {} approvals", PEOPLE.start(), PEOPLE.end()));
        }
        Ok(())
    }

    /// What changes need, as people read it: "1 approval for an agent's changes".
    pub fn words(&self) -> String {
        approvals(self.min, self.not_initiator, if self.when == "always" { "for every change" } else { "for an agent's changes" })
    }

    /// Whether what these authors wrote needs an approval to land.
    pub fn applies<'a>(&self, mut authors: impl Iterator<Item = &'a str>) -> bool {
        self.when == "always" || authors.any(is_machine)
    }
}

/// The rules a new trust root carries: `main` takes an agent's changes only with one
/// person's approval (merge requests design, decision 2).
pub fn default_branch_rules() -> Value {
    json!({ "main": BranchRule::default() })
}

pub fn branch_name_ok(b: &str) -> bool {
    !b.is_empty() && b.len() <= 100 && b.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_./".contains(&c)) && !b.contains("..") && !b.starts_with('/')
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrustPolicy {
    /// Distinct humans that must sign a trust-log entry.
    pub threshold: i64,
    /// Human signatures must also carry the user-verified flag (PIN or biometric).
    #[serde(rename = "requireUV")]
    pub require_uv: bool,
    /// "relaxed" or "deny": whether keys nobody enrolled may sign records for relaxed environments.
    pub unenrolled: String,
    /// How long an approval may wait before it is used.
    pub approval_ttl_minutes: f64,
    /// Which signature algorithms count. None: every algorithm the registry knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithms: Option<AlgPolicy>,
}

impl Default for TrustPolicy {
    fn default() -> Self {
        TrustPolicy { threshold: 1, require_uv: false, unenrolled: "relaxed".into(), approval_ttl_minutes: 60.0, algorithms: None }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Which signature algorithms a project's trust log accepts. Changing it is a signed
/// trust-log entry (op "policy"), so moving to new algorithms needs no new release.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlgPolicy {
    /// Algorithms people's keys and passkeys may use. None: any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<Vec<String>>,
    /// Algorithms agents' keys may use. None: any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Vec<String>>,
    /// Algorithms the Hub key may use. None: any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<Vec<String>>,
    /// No new keys or signatures with these; what they signed before stays valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<String>,
    /// Refused everywhere at once, for an algorithm that is broken.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub distrusted: Vec<String>,
    /// New keys and signatures must be post-quantum (ML-DSA or a hybrid with it).
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_post_quantum: bool,
}

impl AlgPolicy {
    /// Every algorithm this names must be in the registry, and the lists must leave something to sign with.
    pub fn validate(&self) -> std::result::Result<(), String> {
        let lists = [&self.human, &self.agent, &self.hub];
        for name in lists.iter().filter_map(|l| l.as_ref()).flatten().chain(&self.retired).chain(&self.distrusted) {
            if !crate::sigs::known_alg(name) {
                return Err(format!(
                    "unknown signature algorithm '{name}' (known: {})",
                    shadow_webauthn::algs::SIG_ALGS.iter().map(|a| a.name).collect::<Vec<_>>().join(", ")
                ));
            }
        }
        if self.human.as_ref().is_some_and(|l| l.is_empty()) {
            return Err("the human list leaves no algorithm for people's keys".into());
        }
        Ok(())
    }

    fn list(&self, kind: &str) -> Option<&Vec<String>> {
        match kind {
            "human" => self.human.as_ref(),
            "agent" => self.agent.as_ref(),
            "hub" => self.hub.as_ref(),
            _ => None,
        }
    }

    /// Is `alg` distrusted? A hybrid is only distrusted by its own name: it stays safe while
    /// any one of its parts holds, which is what it is for.
    pub fn distrusts(&self, alg: &str) -> bool {
        self.distrusted.iter().any(|d| d == alg)
    }

    /// May a `kind` ("human", "agent", "hub") key with `alg` be enrolled or make a new signature? Err says why not.
    pub fn allows_new(&self, kind: &str, alg: &str) -> std::result::Result<(), String> {
        if self.distrusts(alg) {
            return Err(format!("{alg} is distrusted by this project's trust policy"));
        }
        if self.retired.iter().any(|r| r == alg) {
            return Err(format!("{alg} is retired by this project's trust policy: enroll a key with another algorithm"));
        }
        if let Some(l) = self.list(kind).filter(|l| !l.iter().any(|x| x == alg)) {
            return Err(format!("{kind} keys must use {} under this project's trust policy, not {alg}", l.join(" or ")));
        }
        if self.require_post_quantum && !shadow_webauthn::algs::is_post_quantum(alg) {
            return Err(format!("this project's trust policy requires post-quantum keys, and {alg} is not"));
        }
        Ok(())
    }
}

impl TrustPolicy {
    /// `{ ...this, ...partial }`.
    pub(crate) fn merged(&self, partial: &Value) -> Result<TrustPolicy> {
        let mut base = match serde_json::to_value(self) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        if let Value::Object(p) = partial {
            for (k, v) in p {
                base.insert(k.clone(), v.clone());
            }
        }
        let p: TrustPolicy = serde_json::from_value(Value::Object(base)).map_err(|e| err("trust", format!("bad trust policy: {e}")))?;
        if let Some(a) = &p.algorithms {
            a.validate().map_err(|e| err("trust", format!("bad trust policy: {e}")))?;
        }
        Ok(p)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedEntry {
    pub entry: Value,
    pub sigs: Vec<Value>,
}

#[derive(Clone, Debug, Default)]
pub struct SigCheck {
    pub ok: bool,
    pub error: Option<String>,
    pub key: Option<TrustKey>,
    /// Counts as a human: an enrolled human key whose signature carries presence (or a development root).
    pub human: bool,
    pub present: bool,
    pub verified: bool,
    pub counter: Option<u32>,
}

/// The bytes a key signs for a payload in a namespace.
pub fn signed_bytes(payload: &Value) -> Vec<u8> {
    canonical(payload).into_bytes()
}

/// WebAuthn signs a challenge; Shadowlang's challenge is the hash of the namespace and payload.
pub fn webauthn_challenge(payload: &Value, namespace: &str) -> [u8; 32] {
    let mut b = format!("{namespace}\n").into_bytes();
    b.extend(signed_bytes(payload));
    sha256(&b)
}

pub fn trust_key(key: &str) -> String {
    format!("trust/{key}")
}

pub fn trust_seq_key(seq: i64) -> String {
    format!("trust/{seq:06}")
}

/// Parse "trust/000012" back to 12, or None.
pub fn parse_trust_key(key: &str) -> Option<i64> {
    let d = key.strip_prefix("trust/")?;
    if d.len() == 6 && d.bytes().all(|c| c.is_ascii_digit()) { d.parse().ok() } else { None }
}

pub struct SigOpts<'a> {
    pub require_uv: bool,
    pub dev: bool,
    /// Milliseconds; None is an invalid date, which never expires a key.
    pub now: Option<i64>,
    /// Which algorithms count (the trust policy's). Distrusted ones never do.
    pub algorithms: Option<&'a AlgPolicy>,
    /// A new signature, being given now: retired or no-longer-listed algorithms don't count.
    /// False for one already stored (a record signed before a retirement stays valid).
    pub fresh: bool,
}

/// Check one signature by a known key. Says whether it counts as a human's.
pub fn check_sig(key: &TrustKey, payload: &Value, namespace: &str, sig: &Value, opts: &SigOpts) -> SigCheck {
    // Signatures arrive from the network: anything malformed is a bad signature, never a crash.
    match parse_signature(sig) {
        Ok(s) => check_parsed(key, payload, namespace, &s, opts),
        Err(e) => SigCheck { error: Some(e), key: Some(key.clone()), ..Default::default() },
    }
}

pub fn check_parsed(key: &TrustKey, payload: &Value, namespace: &str, sig: &Signature, opts: &SigOpts) -> SigCheck {
    let no = |e: String| SigCheck { error: Some(e), key: Some(key.clone()), ..Default::default() };
    if sig.key_id() != key.key_id {
        return no("signature names a different key".into());
    }
    if key.expired_at(opts.now) {
        return no(format!("key {} expired at {}", key.key_id, key.expires.as_deref().unwrap_or("")));
    }
    let alg = key.alg();
    if let Some(p) = opts.algorithms {
        if p.distrusts(&alg) {
            return no(format!("key {} uses {alg}, which this project's trust policy distrusts", key.key_id));
        }
        if opts.fresh
            && let Err(e) = p.allows_new(&key.kind, &alg)
        {
            return no(format!("key {}: {e}", key.key_id));
        }
    }
    let (present, verified, counter) = match sig {
        Signature::Webauthn { authenticator_data, client_data_json, signature, alg: said, .. } => {
            let Some(cred) = &key.webauthn else { return no("this key is not a passkey".into()) };
            if let Some(a) = said.as_deref().filter(|a| *a != alg) {
                return no(format!("the signature says {a}, but key {} is {alg}", key.key_id));
            }
            let a = Assertion {
                credential_id: cred.credential_id.clone(),
                authenticator_data: authenticator_data.clone(),
                client_data_json: client_data_json.clone(),
                signature: signature.clone(),
            };
            let r = verify_assertion(&a, cred, &webauthn_challenge(payload, namespace));
            if !r.ok {
                return no(r.error.unwrap_or_else(|| "bad signature".into()));
            }
            (r.present, r.verified, Some(r.counter))
        }
        _ => {
            if key.ssh.is_none() && key.pq.is_none() {
                return no("this key has no SSH or ML-DSA public key".into());
            }
            let pk = match crate::sigs::public_key_of(key.ssh.as_deref(), key.pq.as_deref()) {
                Ok(p) => p,
                Err(e) => return no(format!("malformed signature: {e}")),
            };
            match crate::sigs::verify(&pk, sig, &signed_bytes(payload), namespace) {
                Ok(v) => (v.present, v.verified, v.counter),
                Err(e) => return no(e),
            }
        }
    };
    let human = if key.is_human() {
        if key.presence == "required" {
            present && (!opts.require_uv || verified)
        } else {
            opts.dev // software human keys only exist under a development root
        }
    } else {
        false
    };
    SigCheck { ok: true, error: None, key: Some(key.clone()), human, present, verified, counter }
}

fn principal_ok(p: &str) -> bool {
    let rest = p.strip_prefix("human:").or_else(|| p.strip_prefix("agent:"));
    rest.is_some_and(|r| !r.is_empty() && r.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.@-".contains(&c)))
}

pub(crate) fn principal_name_ok(p: &str) -> bool {
    principal_ok(p)
}

/// Rules a key must meet to be enrolled.
fn validate_key(k: &TrustKey, dev: bool, policy: &TrustPolicy) -> Result<()> {
    if !principal_ok(&k.principal) {
        return Err(err("trust", format!("bad principal name '{}'", k.principal)));
    }
    if k.ssh.is_none() && k.pq.is_none() && k.webauthn.is_none() {
        return Err(err("trust", format!("key for {} has neither an SSH key, an ML-DSA key nor a passkey", k.principal)));
    }
    if k.webauthn.is_some() && (k.ssh.is_some() || k.pq.is_some()) {
        return Err(err("trust", format!("key for {}: a passkey is a key of its own, not part of another", k.principal)));
    }
    let mut pk = None;
    if k.ssh.is_some() || k.pq.is_some() {
        let p = crate::sigs::public_key_of(k.ssh.as_deref(), k.pq.as_deref()).map_err(|e| err("trust", e))?;
        if p.key_id != k.key_id {
            let what = if k.pq.is_some() { "its public keys" } else { "the SSH key" };
            return Err(err("trust", format!("key id {} does not match {what} ({})", k.key_id, p.key_id)));
        }
        pk = Some(p);
    }
    if let Some(c) = &k.webauthn
        && !shadow_webauthn::algs::passkey_supported(c.alg)
    {
        return Err(err("trust", format!("{}: unsupported passkey algorithm {}", k.principal, c.alg)));
    }
    if let Some(a) = &policy.algorithms {
        a.allows_new(&k.kind, &k.alg()).map_err(|e| err("trust", format!("{}: {e}", k.principal)))?;
    }
    if k.is_human() {
        if let Some(p) = pk.as_ref().filter(|p| k.presence == "required" && !p.hardware) {
            return Err(err(
                "trust",
                format!(
                    "{}: a human key must be a security key (sk-ssh-ed25519 or sk-ecdsa), not {}. Make one with: ssh-keygen -t ed25519-sk -O verify-required",
                    k.principal,
                    p.ssh.as_ref().map(|s| s.key_type.as_str()).unwrap_or(p.alg)
                ),
            ));
        }
        if k.presence == "none" && !dev {
            return Err(err("trust", format!("{}: software human keys are only allowed under a development trust root", k.principal)));
        }
    } else if k.presence != "none" {
        return Err(err("trust", "agent keys are software keys (presence: none)"));
    }
    Ok(())
}

/// What a key has to be to get into the log, beyond what holds for each one that is in it: those stay what
/// they are.
fn can_be_added(k: &TrustKey) -> Result<()> {
    if let Some(c) = &k.webauthn
        && k.key_id != format!("webauthn:{}", b64url(&b64_decode_lenient(&c.credential_id)))
    {
        return Err(err("trust", format!("key id {} does not match the passkey (webauthn:{})", k.key_id, c.credential_id)));
    }
    match &k.expires {
        Some(x) if parse_iso(x).is_none() => Err(err("trust", format!("key {} stops counting at {x:?}, which is not a time", k.key_id))),
        _ => Ok(()),
    }
}

fn parse_key(v: &Value) -> Result<TrustKey> {
    serde_json::from_value(v.clone()).map_err(|e| err("trust", format!("bad trust key: {e}")))
}

/// Refuse an entry of the log that says more than this version reads (S0612). The people who
/// signed it agreed to all of it, and a rule that loses a part asks for less than they did.
pub fn known_entry(e: &Value) -> Result<()> {
    let op = e.get("op").and_then(Value::as_str).unwrap_or("undefined");
    let at = format!("trust entry {} ({op})", e.get("seq").unwrap_or(&Value::Null));
    let newer = |what: String| Err(Box::new(ShadowError::newer(what)));
    ShadowError::check_form(e, 1, &at)?;
    let parts: &[&str] = match op {
        "root" => &["keys", "policy", "dev", "branches"],
        "enroll" | "hub" => &["key"],
        "revoke" => &["keyId", "reason"],
        "env" => &["env", "rule"],
        "branch" => &["branch", "rule"],
        "policy" => &["policy"],
        _ => return newer(format!("{at} makes a kind of change that")),
    };
    let of_every_entry = ["v", "seq", "prev", "time", "by", "op"];
    let all = |k: &str| e.get(k).and_then(Value::as_object).into_iter().flat_map(Map::values);
    let unknown = match op {
        "root" => {
            let mut keys = e.get("keys").and_then(Value::as_array).into_iter().flatten();
            let key = keys.find_map(unknown_part::<TrustKey>);
            key.or_else(|| all("branches").find_map(unknown_part::<BranchRule>)).or_else(|| e.get("policy").and_then(unknown_part::<TrustPolicy>))
        }
        "enroll" => e.get("key").and_then(unknown_part::<TrustKey>),
        "env" => e.get("rule").and_then(unknown_part::<EnvRule>),
        "branch" => e.get("rule").and_then(unknown_part::<BranchRule>),
        "policy" => e.get("policy").and_then(unknown_part::<TrustPolicy>),
        _ => None,
    };
    let beside = e.as_object().into_iter().flat_map(Map::keys).find(|k| !of_every_entry.contains(&k.as_str()) && !parts.contains(&k.as_str()));
    if let Some(k) = unknown.or(beside.cloned()) {
        return newer(format!("{at} says `{k}`, which"));
    }
    // One of these words that isn't known would count as the one that asks for less.
    let words = [("approve", ["always", "widening"]), ("rollback", ["anyone", "human"])];
    for (part, known) in words.iter().filter(|_| op == "env") {
        if let Some(w) = e.pointer(&format!("/rule/{part}")).and_then(Value::as_str).filter(|w| !known.contains(w)) {
            return newer(format!("{at} says `{part}: {w}`, which"));
        }
    }
    Ok(())
}

/// A part of a rule or a key that this version doesn't know.
fn unknown_part<T: serde::de::DeserializeOwned>(v: &Value) -> Option<String> {
    unknown_field(&serde_json::from_value::<T>(v.clone()).err()?)
}

fn time_of(entry: &Value) -> Option<i64> {
    entry.get("time").and_then(Value::as_str).and_then(parse_iso)
}

pub struct Trust {
    pub root: String,
    pub head: String,
    pub seq: i64,
    pub dev: bool,
    pub policy: TrustPolicy,
    pub keys: IndexMap<String, TrustKey>,
    /// Revoked keys and why. Records approved before a revocation stay readable; new approvals by these keys never count.
    pub revoked: IndexMap<String, (TrustKey, String)>,
    pub envs: IndexMap<String, EnvRule>,
    /// Branches that take some changes only through an approved merge request.
    pub branches: IndexMap<String, BranchRule>,
    /// The hub key humans named ("ed25519:..."). Servers that pin the root learn it here.
    pub hub_key: Option<String>,
    pub log: Vec<SignedEntry>,
}

impl Trust {
    fn from_root_entry(root: SignedEntry) -> Result<Trust> {
        let e = &root.entry;
        if e.get("op").and_then(Value::as_str) != Some("root") {
            return Err(err("trust", "the first trust entry must be a root"));
        }
        known_entry(e)?;
        let Some(keys) = e.get("keys").and_then(Value::as_array) else { return Err(err("trust", "a trust root needs keys and signatures")) };
        let dev = e.get("dev").and_then(Value::as_bool).unwrap_or(false);
        let policy = TrustPolicy::default().merged(e.get("policy").unwrap_or(&Value::Null))?;
        let mut t = Trust {
            root: hash_of(e),
            head: String::new(),
            seq: 0,
            dev,
            policy,
            keys: IndexMap::new(),
            revoked: IndexMap::new(),
            envs: IndexMap::new(),
            branches: IndexMap::new(),
            hub_key: None,
            log: vec![],
        };
        t.head = t.root.clone();
        if let Some(b) = e.get("branches").filter(|b| !b.is_null()) {
            t.branches = parse_branches(b)?;
        }
        let mut parsed = vec![];
        for k in keys {
            let k = parse_key(k)?;
            validate_key(&k, dev, &t.policy)?;
            t.keys.insert(k.key_id.clone(), k.clone());
            parsed.push(k);
        }
        let humans = t.humans();
        if humans == 0 {
            return Err(err("trust", "a trust root needs at least one human key"));
        }
        if t.policy.threshold < 1 {
            return Err(err("trust", "a trust root needs a threshold of at least 1: without one, nobody has to sign a change"));
        }
        if t.policy.threshold > humans {
            return Err(err("trust", "threshold is higher than the number of humans"));
        }
        // Proof of possession: every root key signs the root.
        let algorithms = t.policy.algorithms.clone();
        let opts = SigOpts { require_uv: t.policy.require_uv, dev, now: time_of(e), algorithms: algorithms.as_ref(), fresh: true };
        for k in &parsed {
            let Some(s) = root.sigs.iter().find(|x| x.get("keyId").and_then(Value::as_str) == Some(&k.key_id)) else {
                return Err(err("trust", format!("root key {} ({}) did not sign the root", k.key_id, k.principal)));
            };
            let c = check_sig(k, e, NS_TRUST, s, &opts);
            if !c.ok {
                return Err(err("trust", format!("root signature by {} does not verify: {}", k.principal, c.error.unwrap_or_default())));
            }
            if k.is_human() && !c.human {
                return Err(err("trust", format!("root signature by {} carries no presence (touch the key when asked)", k.principal)));
            }
        }
        t.log.push(root);
        Ok(t)
    }

    pub fn from_root(root: SignedEntry) -> Result<Trust> {
        Trust::from_root_entry(root)
    }

    /// `from_root`, for a root that isn't in any log yet: its keys have to be ones that can be added.
    pub fn new_root(root: SignedEntry) -> Result<Trust> {
        let t = Trust::from_root_entry(root)?;
        t.keys.values().try_for_each(can_be_added)?;
        Ok(t)
    }

    /// Read the log from a store. None if there is none. `pinned` is the root hash this verifier trusts.
    pub async fn load(store: &dyn ObjectStore, pinned: Option<&str>) -> Result<Option<Trust>> {
        let Some(first) = get_entry(store, 0).await? else {
            if let Some(p) = pinned {
                return Err(err("trust", format!("this store has no trust log, but trust root {} is pinned", short_hash(p))));
            }
            return Ok(None);
        };
        let mut t = Trust::from_root_entry(first)?;
        if let Some(p) = pinned {
            // The pin may be in an older hash version; check it in its own and keep its spelling.
            if !shadow_core::hash::hashes_to(p, &t.log[0].entry) {
                return Err(err(
                    "trust",
                    format!("the store's trust root {} is not the pinned root {}; refusing to trust it", short_hash(&t.root), short_hash(p)),
                ));
            }
            t.root = p.to_string();
        }
        let mut seq = 1;
        while let Some(se) = get_entry(store, seq).await? {
            t.apply(se)?;
            seq += 1;
        }
        Ok(Some(t))
    }

    pub fn human_principals(&self) -> Vec<String> {
        let mut v: Vec<String> = self.keys.values().filter(|k| k.is_human()).map(|k| k.principal.clone()).collect();
        v.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        v.dedup();
        v
    }

    pub fn keys_of(&self, principal: &str) -> Vec<&TrustKey> {
        self.keys.values().filter(|k| k.principal == principal).collect()
    }

    /// Does the log have this key, whether or not it may still sign?
    pub fn knows(&self, key_id: &str) -> bool {
        self.keys.contains_key(key_id) || self.revoked.contains_key(key_id)
    }

    /// Why this key was revoked, if it was.
    pub fn revoked_for(&self, key_id: &str) -> Option<&str> {
        self.revoked.get(key_id).map(|(_, why)| why.as_str())
    }

    /// Has this key ended, or was it revoked? It signs nothing from then on, and isn't enrolled again.
    pub fn is_over(&self, key_id: &str) -> bool {
        self.revoked.contains_key(key_id) || self.keys.get(key_id).is_some_and(|k| k.expired_at(Some(now_ms())))
    }

    /// Check a new signature: its key is enrolled and hasn't ended, and may sign with its algorithm.
    pub fn check(&self, payload: &Value, namespace: &str, sig: &Value, now: Option<i64>) -> SigCheck {
        self.check_with(payload, namespace, sig, now, true)
    }

    /// Check a signature that was good when it was stored. That its key has ended or was revoked
    /// since, or that its algorithm was retired, takes nothing back: nobody could read what it
    /// signed any more, nor change it. An algorithm that is distrusted does.
    pub fn check_stored(&self, payload: &Value, namespace: &str, sig: &Value) -> SigCheck {
        self.check_with(payload, namespace, sig, None, false)
    }

    fn check_with(&self, payload: &Value, namespace: &str, sig: &Value, now: Option<i64>, fresh: bool) -> SigCheck {
        let kid = sig.get("keyId").and_then(Value::as_str).unwrap_or("undefined");
        let key = self.keys.get(kid).or_else(|| if fresh { None } else { self.revoked.get(kid).map(|r| &r.0) });
        let Some(key) = key else {
            let e = match self.revoked.get(kid) {
                Some((_, why)) => format!("key {kid} was revoked: {why}"),
                None => format!("key {kid} is not enrolled"),
            };
            return SigCheck { error: Some(e), ..Default::default() };
        };
        check_sig(
            key,
            payload,
            namespace,
            sig,
            &SigOpts { require_uv: self.policy.require_uv, dev: self.dev, now, algorithms: self.policy.algorithms.as_ref(), fresh },
        )
    }

    /// Distinct humans whose valid, present signatures are in `sigs`, and what was wrong with the rest.
    pub fn humans_who_signed(&self, payload: &Value, namespace: &str, sigs: &[Value], now: Option<i64>) -> (Vec<String>, Vec<String>) {
        let mut humans: Vec<String> = vec![];
        let mut problems = vec![];
        for s in sigs {
            let c = self.check(payload, namespace, s, now);
            match (&c.key, c.ok, c.human) {
                (Some(k), true, true) => {
                    if !humans.contains(&k.principal) {
                        humans.push(k.principal.clone());
                    }
                }
                (Some(k), true, false) => {
                    problems.push(format!("{}: {}", k.principal, if k.is_human() { "no presence flag (the key was not touched)" } else { "not a human key" }))
                }
                _ => problems.push(c.error.unwrap_or_else(|| "bad signature".into())),
            }
        }
        humans.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        (humans, problems)
    }

    /// The people whose signatures count for an entry that waits, were it to land now.
    pub fn signed_so_far(&self, entry: &Value, sigs: &[Value]) -> Vec<String> {
        self.humans_who_signed(entry, NS_TRUST, sigs, Some(now_ms())).0
    }

    /// The passkeys that can approve something now, but for those of these people.
    pub fn passkeys(&self, but: &[String]) -> Vec<String> {
        let now = Some(now_ms());
        let can = self.keys.values().filter(|k| k.is_human() && !k.expired_at(now) && !but.contains(&k.principal));
        can.filter_map(|k| k.webauthn.as_ref().map(|w| w.credential_id.clone())).collect()
    }

    /// Whether this very entry is in the log.
    pub fn has(&self, entry: &Value) -> bool {
        self.log.iter().any(|se| se.entry == *entry)
    }

    /// Validate and apply the next entry that is in the log. Errors if it does not follow or is not signed by enough humans.
    pub fn apply(&mut self, se: SignedEntry) -> Result<()> {
        self.take(se, None)
    }

    /// `apply`, for an entry that gets into the log `now`. Whoever makes one writes what time it says, so its
    /// signers' keys have to count now as well. A rule has to be one that can be set: one that is in the log
    /// already stays what it is.
    pub fn land(&mut self, se: SignedEntry, now: i64) -> Result<()> {
        self.take(se, Some(now))
    }

    fn take(&mut self, se: SignedEntry, lands: Option<i64>) -> Result<()> {
        let e = &se.entry;
        let seq = e.get("seq").and_then(Value::as_f64);
        let shown = |v: Option<&Value>| match v {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => "undefined".into(),
        };
        if seq != Some((self.seq + 1) as f64) {
            return Err(err("trust", format!("trust entry {} does not follow {}", shown(e.get("seq")), self.seq)));
        }
        let seq = self.seq + 1;
        // `prev` names the previous entry in whatever hash version its writer used.
        let last = self.log.last().map(|se| &se.entry);
        let chains = match (e.get("prev").and_then(Value::as_str), last) {
            (Some(prev), Some(last)) => shadow_core::hash::hashes_to(prev, last),
            _ => false,
        };
        if !chains {
            return Err(err("trust", format!("trust entry {seq} does not chain to the previous entry")));
        }
        let op = e.get("op").and_then(Value::as_str).unwrap_or("undefined").to_string();
        if op == "root" {
            return Err(err("trust", "only the first entry can be a root"));
        }
        known_entry(e)?;
        let at = time_of(e);
        for at in std::iter::once(at).chain(lands.map(Some)) {
            let (humans, problems) = self.humans_who_signed(e, NS_TRUST, &se.sigs, at);
            if (humans.len() as i64) < self.policy.threshold {
                let tail = if problems.is_empty() { String::new() } else { format!(": {}", problems.join("; ")) };
                return Err(err(
                    "trust",
                    format!("trust entry {seq} ({op}) needs {} with presence, has {}{tail}", count(self.policy.threshold, "human signature"), humans.len()),
                ));
            }
        }
        match op.as_str() {
            "enroll" => {
                let k = parse_key(e.get("key").unwrap_or(&Value::Null))?;
                validate_key(&k, self.dev, &self.policy)?;
                if self.keys.contains_key(&k.key_id) {
                    return Err(err("trust", format!("key {} is already enrolled", k.key_id)));
                }
                if self.revoked.contains_key(&k.key_id) {
                    return Err(err("trust", format!("key {} was revoked and cannot come back", k.key_id)));
                }
                if lands.is_some() {
                    can_be_added(&k)?;
                    // No signature covers the id that a passkey comes with, so what counts is its public key.
                    let same = |there: &TrustKey| there.webauthn.as_ref().zip(k.webauthn.as_ref()).is_some_and(|(a, b)| a.is_same_key(b));
                    if let Some(there) = self.keys.values().find(|there| same(there)) {
                        return Err(err("trust", format!("key {} is the passkey {}, which is already enrolled", k.key_id, there.key_id)));
                    }
                    if let Some((there, _)) = self.revoked.values().find(|(there, _)| same(there)) {
                        return Err(err("trust", format!("key {} is the passkey {}, which was revoked and cannot come back", k.key_id, there.key_id)));
                    }
                }
                // Proof of possession: the new key signs the entry that enrolls it.
                let Some(own) = se.sigs.iter().find(|s| s.get("keyId").and_then(Value::as_str) == Some(&k.key_id)) else {
                    return Err(err("trust", format!("the new key {} must sign its own enrollment", k.key_id)));
                };
                let c = check_sig(
                    &k,
                    e,
                    NS_TRUST,
                    own,
                    &SigOpts { require_uv: self.policy.require_uv, dev: self.dev, now: at, algorithms: self.policy.algorithms.as_ref(), fresh: true },
                );
                if !c.ok {
                    return Err(err("trust", format!("the new key's own signature does not verify: {}", c.error.unwrap_or_default())));
                }
                self.keys.insert(k.key_id.clone(), k);
            }
            "revoke" => {
                let kid = e.get("keyId").and_then(Value::as_str).unwrap_or("undefined").to_string();
                let Some(k) = self.keys.shift_remove(&kid) else { return Err(err("trust", format!("key {kid} is not enrolled"))) };
                let n = self.humans();
                if n < self.policy.threshold || n == 0 {
                    self.keys.insert(kid, k); // a JavaScript Map puts a re-added key last
                    let left = if n == 0 { "nobody".into() } else { format!("only {}", people(n)) };
                    return Err(err(
                        "trust",
                        format!("without this key {left} could approve a change to the trust log, which takes {}", self.policy.threshold),
                    ));
                }
                let reason = shown(e.get("reason"));
                self.revoked.insert(kid, (k, reason));
            }
            "env" => {
                let env = shown(e.get("env"));
                match e.get("rule") {
                    Some(r) if !r.is_null() => {
                        let rule: EnvRule = serde_json::from_value(r.clone()).map_err(|x| err("trust", format!("bad environment rule: {x}")))?;
                        if lands.is_some() {
                            rule.validate().map_err(|x| err("trust", x))?;
                        }
                        self.envs.insert(env, rule);
                    }
                    _ => {
                        self.envs.shift_remove(&env);
                    }
                }
            }
            "branch" => {
                let b = shown(e.get("branch"));
                if !branch_name_ok(&b) {
                    return Err(err("trust", format!("bad branch name {b}")));
                }
                match e.get("rule") {
                    Some(r) if !r.is_null() => {
                        let rule: BranchRule = serde_json::from_value(r.clone()).map_err(|x| err("trust", format!("bad branch rule: {x}")))?;
                        rule.validate().map_err(|x| err("trust", x))?;
                        self.branches.insert(b, rule);
                    }
                    _ => {
                        self.branches.shift_remove(&b);
                    }
                }
            }
            "hub" => match e.get("key") {
                Some(Value::String(k)) => {
                    if !is_hub_key(k) {
                        return Err(err("trust", format!("not a hub key: {k}")));
                    }
                    if let Some(a) = &self.policy.algorithms {
                        a.allows_new("hub", crate::hub::hub_key_alg(k)).map_err(|e| err("trust", format!("hub key: {e}")))?;
                    }
                    self.hub_key = Some(k.clone());
                }
                _ => self.hub_key = None,
            },
            "policy" => {
                let next = self.policy.merged(e.get("policy").unwrap_or(&Value::Null))?;
                let n = self.humans();
                if next.threshold < 1 || next.threshold > n {
                    return Err(err("trust", "bad threshold"));
                }
                // A policy that leaves too few people able to sign would lock the log.
                if let Some(a) = &next.algorithms {
                    let mut able: Vec<&str> =
                        self.keys.values().filter(|k| k.is_human() && a.allows_new("human", &k.alg()).is_ok()).map(|k| k.principal.as_str()).collect();
                    able.sort();
                    able.dedup();
                    if (able.len() as i64) < next.threshold {
                        return Err(err(
                            "trust",
                            format!(
                                "this algorithm policy leaves {} of the {} people needed to sign able to sign: enroll keys with an allowed algorithm first",
                                able.len(),
                                next.threshold
                            ),
                        ));
                    }
                }
                self.policy = next;
            }
            _ => {}
        }
        self.seq = seq;
        self.head = hash_of(e);
        self.log.push(se);
        Ok(())
    }

    /// The unsigned next entry, ready for humans to sign. `op` holds the op and its fields.
    pub fn next(&self, op: Map<String, Value>, by: &str) -> Value {
        let mut m = Map::new();
        m.insert("v".into(), json!(1));
        m.insert("seq".into(), json!(self.seq + 1));
        m.insert("prev".into(), json!(self.head));
        m.insert("time".into(), json!(iso_now()));
        m.insert("by".into(), json!(by));
        m.extend(op);
        Value::Object(m)
    }

    /// Strict environments and their rules.
    pub fn rule(&self, env: &str) -> Option<&EnvRule> {
        self.envs.get(env)
    }

    /// The rule a branch follows, if it has one. `Main` follows that of `main`: a store in a folder
    /// can have one file for both.
    pub fn branch_rule(&self, branch: &str) -> Option<&BranchRule> {
        let alike = || self.branches.iter().find(|(b, _)| b.eq_ignore_ascii_case(branch));
        self.branches.get(branch).or_else(|| Some(alike()?.1))
    }

    /// Is this key allowed to sign a new record for `env`? Err holds why not.
    pub fn may_sign(&self, key_id: &str, env: &str) -> std::result::Result<(), String> {
        let Some(k) = self.keys.get(key_id) else {
            if self.revoked.contains_key(key_id) {
                return Err(format!("key {key_id} was revoked"));
            }
            if self.rule(env).is_some() {
                return Ok(()); // strict changes are authorized by approvals, not by the signer
            }
            return if self.policy.unenrolled == "relaxed" {
                Ok(())
            } else {
                Err(format!("key {key_id} is not enrolled, and this trust root does not accept unenrolled keys"))
            };
        };
        if k.expired_at(Some(now_ms())) {
            return Err(format!("key {key_id} ({}) expired at {}", k.principal, k.expires.as_deref().unwrap_or("")));
        }
        if let Some(p) = &self.policy.algorithms {
            p.allows_new(&k.kind, &k.alg()).map_err(|e| format!("key {key_id} ({}): {e}", k.principal))?;
        }
        if k.kind == "agent"
            && self.rule(env).is_none()
            && let Some(scopes) = &k.scopes
        {
            let want = format!("env:{env}");
            if !scopes.iter().any(|s| s == "env:*" || *s == want) {
                let list = if scopes.is_empty() { "none".to_string() } else { scopes.join(", ") };
                return Err(format!("{} has no scope for env:{env} (scopes: {list})", k.principal));
            }
        }
        Ok(())
    }

    pub fn has_scope(&self, key_id: &str, scope: &str) -> bool {
        self.keys.get(key_id).is_some_and(|k| k.is_human() || k.scopes.as_ref().is_some_and(|s| s.iter().any(|x| x == scope)))
    }

    pub fn describe_key(&self, key_id: &str) -> String {
        let Some(k) = self.keys.get(key_id) else { return format!("{key_id} (not enrolled)") };
        let how = if k.webauthn.is_some() {
            format!("passkey, {}", k.alg())
        } else if k.pq.is_some() {
            k.alg()
        } else if let Some(s) = &k.ssh {
            parse_public_key(s).map(|p| p.key_type).unwrap_or_else(|_| "?".into())
        } else {
            "?".into()
        };
        format!("{} ({}, {how}{})", k.principal, k.kind, if k.presence == "none" { ", software key" } else { "" })
    }

    /// What is so once this next entry is in the log, for whoever made the change: "prod needs 1
    /// approval for every change".
    pub fn after(&self, e: &Value) -> String {
        let text = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or_default();
        let rule = e.get("rule").filter(|r| !r.is_null());
        let needs = |of: &str, words: Option<String>| words.map_or_else(|| format!("{of} needs no approvals"), |words| format!("{of} needs {words}"));
        match text("op") {
            "env" => needs(text("env"), rule.and_then(|r| EnvRule::deserialize(r).ok()).map(|r| r.words(self.humans()))),
            "branch" => needs(&format!("branch {}", text("branch")), rule.and_then(|r| BranchRule::deserialize(r).ok()).map(|r| r.words())),
            "enroll" => {
                let Some(k) = e.get("key").and_then(|k| TrustKey::deserialize(k).ok()) else { return "the key is added".into() };
                let who = handle(&k.principal);
                match &k.label {
                    _ if !k.is_human() => format!("{who} has its key"),
                    Some(label) if k.webauthn.is_some() => format!("{who} can approve with the passkey \"{label}\""),
                    _ => format!("{who} can approve"),
                }
            }
            "revoke" => {
                let whose = self.keys.get(text("keyId")).map(|k| format!(" of {}", handle(&k.principal))).unwrap_or_default();
                format!("the key {}{whose} no longer counts", start(text("keyId"), 20))
            }
            "hub" => match e.get("key").and_then(Value::as_str) {
                Some(k) => format!("records count when the Hub signs them with {}", start(k, 20)),
                None => "records count with the key that the Hub says is its own".into(),
            },
            _ => "the trust log has its new rules".into(),
        }
    }

    /// How many people can approve.
    pub fn humans(&self) -> i64 {
        self.human_principals().len() as i64
    }

    /// Whether enough people can approve for a rule that asks for `min` of them. With more than
    /// there are nothing could change `what` any more, this rule included.
    pub fn can_meet(&self, what: &str, min: i64, not_initiator: Option<bool>) -> Result<()> {
        // Whoever asked for a change may be one of those who can approve.
        let people = if not_initiator == Some(true) { min.max(2) } else { min };
        match self.humans() {
            can if people > can => {
                Err(err("usage", format!("that takes {people} people who can approve, and only {can} can here: nothing could change {what} any more")))
            }
            _ => Ok(()),
        }
    }

    /// What a proposed next entry would change, in plain lines, for the person asked to sign it
    /// (the passkey approval page, `shadow trust pending`). The first line is a one-line summary.
    /// It describes the entry only; `apply` still decides whether it can land.
    pub fn describe_change(&self, e: &Value) -> Vec<String> {
        if let Err(e) = known_entry(e) {
            return vec!["A change that can't be shown here".into(), format!("The {}.", e.text)];
        }
        let text = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let op = text("op");
        let approvals = |n: i64| if n == 1 { "an approval".to_string() } else { format!("{n} approvals from different people") };
        let short = |h: &str| start(h, 20).into_owned();
        let mut out: Vec<String> = vec![];
        match op.as_str() {
            "hub" => match e.get("key").and_then(Value::as_str) {
                Some(k) => {
                    let alg = crate::hub::hub_key_alg(k);
                    out.push(format!("Move the Hub key to a new {alg} key"));
                    out.push(format!("From now on the Hub signs this project's records with {}.", short(k)));
                    match &self.hub_key {
                        Some(old) if old == k => out.push("This is already the Hub key: nothing changes.".into()),
                        Some(old) => {
                            out.push(format!("It replaces the {} key {}, which stops counting for new records.", crate::hub::hub_key_alg(old), short(old)))
                        }
                        None => out.push("No Hub key was trusted before.".into()),
                    }
                    if alg == shadow_webauthn::algs::ED25519_MLDSA65 {
                        out.push("The new key is hybrid (Ed25519 and ML-DSA-65): its records stay safe if either algorithm breaks.".into());
                    }
                }
                None => {
                    out.push("Take the Hub key out of the trust log".into());
                    out.push("Records count then when they are signed with the key that the Hub says is its own.".into());
                }
            },
            "env" => {
                let env = text("env");
                match e.get("rule").filter(|r| !r.is_null()).and_then(|r| serde_json::from_value::<EnvRule>(r.clone()).ok()) {
                    Some(r) => {
                        out.push(if self.rule(&env).is_some() { format!("Change the approvals for {env}") } else { format!("Require approvals for {env}") });
                        out.push(if r.approve == "widening" {
                            format!("A change to {env} that widens effects, routes or grants, or what a route writes or sends, needs {}.", approvals(r.min))
                        } else {
                            format!("Every change to {env} needs {}.", approvals(r.min))
                        });
                        if r.approve == "widening" && !r.writes.is_empty() {
                            out.push(format!("So does every change to the code that writes the table {}.", r.writes.join(" or ")));
                        }
                        match r.irreversible_min {
                            Some(n) if n > r.min => out.push(format!("One that can do something that can't be undone needs {}.", approvals(n))),
                            // Without a number of its own it takes two people.
                            Some(_) if r.min < 2 => out.push("One that can do something that can't be undone needs no more than that.".into()),
                            _ => {}
                        }
                        match r.not_initiator {
                            Some(true) => out.push("The person who asked for a change can't be its only approver.".into()),
                            Some(false) => out.push("The person who asked for a change can be its only approver.".into()),
                            None => {}
                        }
                        out.push(if r.rollback == "human" {
                            "Rolling back needs an approval too.".into()
                        } else {
                            "Rolling back to a version that was approved before needs no new approval.".into()
                        });
                        if let Some(a) = &r.adopt {
                            let too = if a.config.is_some() { ", with its secrets and settings" } else { "" };
                            out.push(format!("It also approves what {env} serves now, {}, as it is{too}.", Look::default().version(&a.ns)));
                        }
                    }
                    None => {
                        out.push(format!("Stop requiring approvals for {env}"));
                        out.push(format!("Changes to {env} land without anyone approving them."));
                    }
                }
            }
            "branch" => {
                let b = text("branch");
                match e.get("rule").filter(|r| !r.is_null()).and_then(|r| serde_json::from_value::<BranchRule>(r.clone()).ok()) {
                    Some(r) => {
                        let does = if self.branch_rule(&b).is_some() { "Change the" } else { "Require" };
                        out.push(format!("{does} approvals for the branch {b}"));
                        out.push(if r.when == "always" {
                            format!("Every change gets into {b} through a merge request with {}.", approvals(r.min))
                        } else {
                            format!("What an agent wrote gets into {b} through a merge request with {}.", approvals(r.min))
                        });
                        if r.not_initiator == Some(true) {
                            out.push("The person who answers for a request, or for its last revision, can't be its only approver.".into());
                        }
                    }
                    None => {
                        out.push(format!("Stop requiring approvals for the branch {b}"));
                        out.push(format!("Anyone who can write here, agents too, can move {b} without an approved request."));
                    }
                }
            }
            "revoke" => {
                let kid = text("keyId");
                out.push(format!("Revoke a key of {}", self.keys.get(&kid).map(|k| k.principal.clone()).unwrap_or_else(|| "someone".into())));
                out.push(format!("Key: {}", self.describe_key(&kid)));
                if let Some(l) = self.keys.get(&kid).and_then(|k| k.label.clone()) {
                    out.push(format!("Named: {l}"));
                }
                out.push(format!("Why: {}", text("reason")));
                out.push("Signatures it makes from now on don't count. It can never be enrolled again.".into());
            }
            "enroll" => {
                let k = e.get("key").and_then(|k| serde_json::from_value::<TrustKey>(k.clone()).ok());
                match k {
                    Some(k) => {
                        out.push(format!("Add {} key for {}", if k.kind == "human" { "an approver's" } else { "an agent's" }, k.principal));
                        let how = if k.webauthn.is_some() {
                            "a passkey".to_string()
                        } else if k.presence == "none" {
                            format!("a software {} key", k.alg())
                        } else {
                            format!("a {} security key", k.alg())
                        };
                        out.push(format!("It signs with {how}{}.", k.label.as_ref().map(|l| format!(", named \"{l}\"")).unwrap_or_default()));
                        if k.kind == "human" {
                            out.push(format!("{} can then approve changes and sign trust entries.", k.principal));
                        } else {
                            out.push(format!("It may {}.", k.may()));
                        }
                        if let Some(x) = &k.expires {
                            out.push(match parse_iso(x) {
                                // The day is enough, unless it is over within days.
                                Some(end) if parse_iso(&text("time")).is_some_and(|made| end - made > 3 * 86_400_000) => {
                                    format!("It stops counting on {}.", crate::util::day(end))
                                }
                                Some(end) => format!("It stops counting on {} at {} UTC.", crate::util::day(end), &crate::util::iso(end)[11..16]),
                                None => format!("It stops counting at {x}."),
                            });
                        }
                    }
                    None => out.push("Add a key (unreadable)".into()),
                }
            }
            "policy" => {
                out.push("Change how trust entries are signed".into());
                let p = e.get("policy").cloned().unwrap_or(Value::Null);
                if let Some(t) = p.get("threshold").and_then(Value::as_i64) {
                    out.push(format!("Each trust entry needs {} (now {}).", count(t, "signature"), self.policy.threshold));
                }
                if let Some(uv) = p.get("requireUV").and_then(Value::as_bool).filter(|uv| *uv != self.policy.require_uv) {
                    out.push(if uv {
                        "A key counts only when it was unlocked with a PIN, a fingerprint or a face.".into()
                    } else {
                        "A touch of a key is enough: it need not be unlocked with a PIN, a fingerprint or a face any more.".into()
                    });
                }
                if let Some(ttl) = p.get("approvalTtlMinutes").and_then(Value::as_f64) {
                    out.push(format!("An approval counts for {} (now {}).", how_long(ttl), how_long(self.policy.approval_ttl_minutes)));
                }
                if let Some(u) = p.get("unenrolled").and_then(Value::as_str).filter(|u| *u != self.policy.unenrolled) {
                    out.push(if u == "relaxed" {
                        "Keys that nobody added may sign for environments without approvals.".into()
                    } else {
                        "Only keys that were added may sign, also for environments without approvals.".into()
                    });
                }
                if let Some(a) = p.get("algorithms") {
                    out.push(if a.is_null() { "Any supported algorithm may sign.".into() } else { format!("Algorithms: {a}") });
                }
            }
            other => out.push(format!("A trust change of an unknown kind ({other})")),
        }
        out.iter().map(|l| shadow_core::text::line(l)).collect()
    }
}

/// `60 minutes`, `36 hours`, `90 days`.
fn how_long(minutes: f64) -> String {
    let (n, of) = match minutes {
        m if m >= 2.0 * 1440.0 => (m / 1440.0, "day"),
        m if m >= 2.0 * 60.0 => (m / 60.0, "hour"),
        m => (m, "minute"),
    };
    let n = (n * 10.0).round() / 10.0;
    format!("{n} {of}{}", if n == 1.0 { "" } else { "s" })
}

fn parse_branches(v: &Value) -> Result<IndexMap<String, BranchRule>> {
    let Some(m) = v.as_object() else { return Err(err("trust", "branches must map a branch to its rule")) };
    let mut out = IndexMap::new();
    for (b, r) in m {
        if !branch_name_ok(b) {
            return Err(err("trust", format!("bad branch name {b}")));
        }
        let rule: BranchRule = serde_json::from_value(r.clone()).map_err(|x| err("trust", format!("bad branch rule for {b}: {x}")))?;
        rule.validate().map_err(|x| err("trust", format!("{b}: {x}")))?;
        out.insert(b.clone(), rule);
    }
    Ok(out)
}

/// "ed25519:<key>" or the hybrid "ed25519+mldsa65:<key>.<key>" (crate::hub).
pub fn is_hub_key(k: &str) -> bool {
    crate::hub::parse_hub_key(k).is_ok()
}

async fn get_entry(store: &dyn ObjectStore, seq: i64) -> Result<Option<SignedEntry>> {
    let Some(o) = store.get(&trust_seq_key(seq)).await.map_err(store_err)? else { return Ok(None) };
    let se: SignedEntry = serde_json::from_str(&o.body).map_err(|e| err("trust", format!("trust entry {seq} is not readable: {e}")))?;
    Ok(Some(se))
}

fn entry_text(se: &SignedEntry) -> String {
    serde_json::to_string(se).unwrap_or_default()
}

/// The id a trust change waits under for its signatures (`pendingtrust/<id>`).
pub fn change_id(entry: &Value) -> String {
    hash_of(entry)[4..28].to_string()
}

/// The ids it may wait under: one for each hash version this build reads.
pub fn change_ids(entry: &Value) -> Vec<String> {
    let read = VERSIONS.iter().filter(|v| v.status != Status::Refused);
    read.filter_map(|v| try_hash_with(v, entry).ok()).map(|h| h[4..28].to_string()).collect()
}

/// Err when someone rejected this entry while it waited, or it goes on as another one.
pub async fn refuse_over(store: &dyn ObjectStore, entry: &Value) -> Result<()> {
    for id in change_ids(entry) {
        comments::refuse_over(store, &About::Trust(id)).await?;
    }
    Ok(())
}

/// Append an entry after checking it locally. Create-only, so two writers cannot both extend the
/// log. One that someone rejected while it waited doesn't land. One that is there already is no
/// error: a command that waits for a signature lands the entry as soon as it has it, which may be
/// before the page where it was signed does.
pub async fn append_trust(store: &dyn ObjectStore, trust: &mut Trust, se: SignedEntry) -> Result<()> {
    let entry = se.entry.clone();
    let Err(e) = append(store, trust, se).await else { return Ok(()) };
    match Trust::load(store, Some(&trust.root)).await {
        Ok(Some(now)) if now.has(&entry) => {
            *trust = now;
            Ok(())
        }
        _ => Err(e),
    }
}

async fn append(store: &dyn ObjectStore, trust: &mut Trust, se: SignedEntry) -> Result<()> {
    let seq = se.entry.get("seq").and_then(Value::as_i64).unwrap_or(-1);
    let text = entry_text(&se);
    refuse_over(store, &se.entry).await?;
    trust.land(se, now_ms())?;
    if !store.put_if_absent(&trust_seq_key(seq), &text).await.map_err(store_err)? {
        return Err(err("raced", format!("trust entry {seq} was written by someone else first; reload and retry")));
    }
    Ok(())
}

pub async fn write_trust_root(store: &dyn ObjectStore, root: SignedEntry) -> Result<Trust> {
    let text = entry_text(&root);
    let t = Trust::new_root(root)?;
    if !store.put_if_absent(&trust_seq_key(0), &text).await.map_err(store_err)? {
        return Err(err("exists", "this store already has a trust root"));
    }
    Ok(t)
}
