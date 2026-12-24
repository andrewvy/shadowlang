//! Environment records, approvals, pending requests and evidence: the JSON
//! shapes as stored, with every field they may carry kept as read, so
//! hashes and signatures stay exactly the same.

use crate::err;
use crate::settings::SettingsChange;
use crate::trust::{Adopt, EnvRule, NS_APPROVE, Trust, signed_bytes};
use crate::util::parse_iso;
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shadow_core::ast::Label;
use shadow_core::version::is_meant;
use shadow_core::{canonical, hash_of, short_hash};
use shadow_lang::core::grant_includes;

pub const NS_RECORD: &str = "shadowlang-env";

pub type Entries = IndexMap<String, String>;
/// Entry points that differ between two versions, with what they ran in the earlier one.
pub type EntryChanges = IndexMap<String, Option<String>>;
/// What jobs run that an earlier version queued, by the function each was queued with, where that
/// is another one. None: the version served has no function of that name.
pub type Jobs = IndexMap<String, Option<String>>;
/// Route key to its settings (`{"POST /import": {"body": 8388608}}`).
pub type RouteSettingsMap = IndexMap<String, shadow_runtime::router::RouteSettings>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub require_tests: bool,
    pub block_holes: bool,
    /// Fields old records carry (replay, approvalForWidening), kept so signatures still match.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Policy {
    pub fn strict() -> Policy {
        Policy { require_tests: true, block_holes: true, extra: Map::new() }
    }
    pub fn relaxed() -> Policy {
        Policy { require_tests: false, block_holes: false, extra: Map::new() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EnvConfig {
    /// "GET /users/:id" -> definition name, resolved to a hash at promote time.
    pub routes: Entries,
    pub grants: Vec<String>,
    pub policy: Policy,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A human's approval of one change: the payload they signed, and the signature.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Approval {
    pub principal: String,
    /// An ApprovalPayload, kept as signed.
    pub payload: Value,
    pub sig: Value,
}

impl Approval {
    pub fn field(&self, k: &str) -> Option<&str> {
        self.payload.get(k).and_then(Value::as_str)
    }
    pub fn key_id(&self) -> String {
        self.sig.get("keyId").and_then(Value::as_str).unwrap_or("undefined").to_string()
    }
    /// What it lets the environment do.
    pub fn grants(&self) -> Vec<String> {
        str_list(self.payload.get("grants"))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnvRecord {
    pub v: u8,
    pub env: String,
    pub seq: i64,
    pub ns: Option<String>,
    pub entries: Entries,
    pub config: EnvConfig,
    pub history: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_history: Option<Vec<Option<Entries>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_history: Option<Vec<Option<Vec<Approval>>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<Vec<Approval>>,
    pub evidence: Option<String>,
    pub prev: Option<String>,
    /// What the server applies to routes of the router whatever their code does (`Router.limit`,
    /// `Router.cors`, `Router.images`), by route key. Left out when no route has any, so such
    /// records hash as they did before route settings existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_settings: Option<RouteSettingsMap>,
    /// `history`-aligned: the route settings served with each earlier namespace, for rollback.
    /// Kept only once some version had settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_settings_history: Option<Vec<Option<RouteSettingsMap>>>,
    /// Versions this environment was rolled back from, the one left last at the end, so it can go
    /// forward to them again (`Environments::forward_version`). Left out when there are none, so such
    /// records hash as they did before this was kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rolled_back: Vec<String>,
    /// What waiting jobs run: one whose function is not here runs that, as it was queued. None:
    /// there is no history that one could wait from, or an older build wrote the record, and a
    /// server goes by the names in the history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<Jobs>,
    pub signer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// v1: base64 ed25519 over the unsigned record. v2: a Signature by keyId.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub sig: Value,
    /// Added by the Hub that accepted the record. Not covered by `sig`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl EnvRecord {
    /// The route settings that the version at `at` in the history was served with.
    pub fn settings_at(&self, at: usize) -> Option<RouteSettingsMap> {
        align_history(self.history.len(), self.route_settings_history.as_ref()).swap_remove(at)
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
    /// The record without `sig` and `hub`: what its signer signed.
    pub fn unsigned(&self) -> Value {
        let mut v = self.to_value();
        if let Value::Object(m) = &mut v {
            m.remove("sig");
            m.remove("hub");
        }
        v
    }
}

/// A record's identity. The Hub's signature is left out: it attests the record, it is not part of it.
pub fn record_hash(r: &EnvRecord) -> String {
    let mut v = r.to_value();
    if let Value::Object(m) = &mut v {
        m.remove("hub");
    }
    hash_of(&v)
}

pub fn sorted(v: &[String]) -> Vec<String> {
    let mut s = v.to_vec();
    s.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
    s
}

fn entries_value(e: &Entries) -> Value {
    serde_json::to_value(e).unwrap_or(Value::Null)
}

pub fn hash_entries(e: &Entries) -> String {
    hash_of(&entries_value(e))
}

pub fn hash_policy(p: &Policy) -> String {
    hash_of(&serde_json::to_value(p).unwrap_or(Value::Null))
}

/// The keys of an environment's config beyond routes, grants and policy: the sealed secrets
/// (`secrets`), the key they are sealed to (`secretsKey`) and typed settings (`settings`).
/// Approvals bind them as one hash; an environment with none binds nothing, so approvals made
/// before these keys existed keep verifying.
pub fn hash_config_extra(extra: &Map<String, Value>) -> Option<String> {
    if extra.is_empty() { None } else { Some(hash_of(&Value::Object(extra.clone()))) }
}

pub fn config_extra_hash_is(h: &str, extra: &Map<String, Value>) -> bool {
    shadow_core::hash::hashes_to(h, &Value::Object(extra.clone()))
}

// Checks of hashes that are already stored or signed (record chains, approvals,
// adoptions, request ids): each is checked in the hash version it was written
// in, so records and approvals made before a version change stay valid.

/// Whether `h` is this record's hash, in whatever version `h` is in.
pub fn record_hash_is(h: &str, r: &EnvRecord) -> bool {
    let mut v = r.to_value();
    if let Value::Object(m) = &mut v {
        m.remove("hub");
    }
    shadow_core::hash::hashes_to(h, &v)
}

pub fn entries_hash_is(h: &str, e: &Entries) -> bool {
    shadow_core::hash::hashes_to(h, &entries_value(e))
}

pub fn policy_hash_is(h: &str, p: &Policy) -> bool {
    shadow_core::hash::hashes_to(h, &serde_json::to_value(p).unwrap_or(Value::Null))
}

pub fn evidence_core_hash_is(h: &str, e: &Evidence) -> bool {
    shadow_core::hash::hashes_to(h, &evidence_core(e))
}

/// Whether `id` names this request, in any hash version this build reads.
pub fn request_id_matches(id: &str, env: &str, prev: &str, ns: Option<&str>, entries: &Entries, config: &EnvConfig) -> bool {
    let v = request_value(env, prev, ns, entries, config);
    shadow_core::hash::VERSIONS
        .iter()
        .filter(|ver| ver.status != shadow_core::hash::Status::Refused)
        .any(|ver| shadow_core::hash::try_hash_with(ver, &v).is_ok_and(|h| id == format!("req_{}", &h[4..20])))
}

fn request_value(env: &str, prev: &str, ns: Option<&str>, entries: &Entries, config: &EnvConfig) -> Value {
    let mut v = json!({
        "env": env, "prev": prev, "ns": ns, "entries": entries_value(entries),
        "grants": sorted(&config.grants), "policy": serde_json::to_value(&config.policy).unwrap_or(Value::Null),
    });
    // Two requests that differ only in secrets or settings are two requests (ids of requests
    // without them are as before).
    if !config.extra.is_empty() {
        v["config"] = Value::Object(config.extra.clone());
    }
    v
}

/// The entry points that differ in `new`, with what they run in `old` (None: nothing).
pub fn entry_changes(old: &Entries, new: &Entries) -> EntryChanges {
    let gone = old.iter().filter(|(k, h)| new.get(*k) != Some(h)).map(|(k, h)| (k.clone(), Some(h.clone())));
    gone.chain(new.keys().filter(|k| !old.contains_key(*k)).map(|k| (k.clone(), None))).collect()
}

pub fn request_id_of(env: &str, prev: &str, ns: Option<&str>, entries: &Entries, config: &EnvConfig) -> String {
    let h = hash_of(&request_value(env, prev, ns, entries, config));
    format!("req_{}", &h[4..20])
}

pub fn safe_key_id(key_id: &str) -> String {
    key_id.strip_prefix("SHA256:").unwrap_or(key_id).replace('/', "_").replace('+', "-")
}

/// The binding an approval must match for a record.
pub struct Binding {
    pub env: String,
    pub ns: Option<String>,
    pub entries: String,
    pub grants: Vec<String>,
    pub policy: String,
    /// The secrets and settings ([hash_config_extra]); None when the environment has none.
    pub config: Option<String>,
}

pub fn binding_of(env: &str, ns: Option<&str>, entries: &Entries, config: &EnvConfig) -> Binding {
    Binding {
        env: env.into(),
        ns: ns.map(str::to_string),
        entries: hash_entries(entries),
        grants: sorted(&config.grants),
        policy: hash_policy(&config.policy),
        config: hash_config_extra(&config.extra),
    }
}

/// What a change to an environment serves, for checking approvals against it.
pub struct Served<'a> {
    pub env: &'a str,
    pub ns: Option<&'a str>,
    pub entries: &'a Entries,
    pub config: &'a EnvConfig,
}

#[derive(Default)]
pub struct CoverOpts<'a> {
    pub now: Option<i64>,
    pub prev: Option<&'a str>,
    pub min: Option<i64>,
    pub not_initiator: bool,
    pub fresh: bool,
    /// Request id -> the person answerable for it (Some(None): never asked on this Hub).
    pub responsible: Option<&'a IndexMap<String, Option<String>>>,
    pub also_not: Option<&'a str>,
}

pub struct Cover {
    pub ok: bool,
    pub humans: Vec<String>,
    pub problems: Vec<String>,
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// Do these approvals cover what this record serves? Checks the human signatures
/// against the trust log and the binding to (env, ns, entries, grants, policy, and the
/// secrets and settings when there are any).
pub fn approvals_cover(trust: &Trust, rule: &EnvRule, rec: &Served, approvals: Option<&[Approval]>, opts: &CoverOpts) -> Cover {
    let want = binding_of(rec.env, rec.ns, rec.entries, rec.config);
    let mut humans: Vec<String> = vec![];
    let mut problems = vec![];
    for a in approvals.unwrap_or(&[]) {
        let p = &a.payload;
        let s = |k: &str| p.get(k).and_then(Value::as_str);
        let ns_matches = match (p.get("ns"), &want.ns) {
            (Some(Value::Null), None) => true,
            (Some(Value::String(x)), Some(w)) => x == w,
            _ => false,
        };
        // Secrets and settings: an approval names their hash, and one that names none is only
        // for an environment that has none.
        let config_matches = match p.get("config") {
            None | Some(Value::Null) => rec.config.extra.is_empty(),
            Some(Value::String(h)) => config_extra_hash_is(h, &rec.config.extra),
            Some(_) => false,
        };
        if s("kind") != Some("approve")
            || s("env") != Some(want.env.as_str())
            || !ns_matches
            || !s("entries").is_some_and(|h| entries_hash_is(h, rec.entries))
            || !s("policy").is_some_and(|h| policy_hash_is(h, &rec.config.policy))
            || !config_matches
        {
            problems.push(format!("approval by {} is for a different change", a.principal));
            continue;
        }
        let pg = a.grants();
        let missing: Vec<&String> = want.grants.iter().filter(|g| !grant_includes(&pg, g)).collect();
        if !missing.is_empty() {
            problems.push(format!(
                "approval by {} did not cover grants {{{}}}",
                a.principal,
                missing.iter().map(|g| g.as_str()).collect::<Vec<_>>().join(", ")
            ));
            continue;
        }
        if let Some(prev) = opts.prev
            && s("prev") != Some(prev)
        {
            problems.push(format!("approval by {} was for an earlier state of {}", a.principal, rec.env));
            continue;
        }
        if let Some(now) = opts.now
            && s("expires").and_then(parse_iso).is_some_and(|e| e <= now)
        {
            problems.push(format!("approval by {} expired at {}", a.principal, s("expires").unwrap_or("")));
            continue;
        }
        let request = s("request").unwrap_or("undefined");
        let resp = opts.responsible.and_then(|r| r.get(request));
        if opts.not_initiator && matches!(resp, Some(None)) {
            problems.push(format!("approval by {} is for request {request}, which was never asked on this Hub", a.principal));
            continue;
        }
        let initiator = s("initiator");
        if opts.not_initiator
            && (Some(a.principal.as_str()) == initiator
                || resp.is_some_and(|r| r.as_deref() == Some(a.principal.as_str()))
                || opts.also_not == Some(a.principal.as_str()))
        {
            let how = if Some(a.principal.as_str()) == initiator { "" } else { " (through a token they made)" };
            problems.push(format!("{} started this change{how}, so another human must approve it", a.principal));
            continue;
        }
        // Fresh approvals (the Hub, at write time) must come from keys enrolled now.
        let c = match opts.fresh {
            true => trust.check(p, NS_APPROVE, &a.sig, Some(opts.now.unwrap_or_else(crate::util::now_ms))),
            false => trust.check_stored(p, NS_APPROVE, &a.sig),
        };
        if !c.ok {
            problems.push(format!("approval by {}: {}", a.principal, c.error.unwrap_or_default()));
        } else if !c.human {
            problems.push(format!("approval by {} does not count as a human's (no touch, or not an enrolled human key)", a.principal));
        } else if c.key.as_ref().map(|k| k.principal.as_str()) != Some(a.principal.as_str()) {
            problems.push(format!("approval claims {} but was signed by {}", a.principal, c.key.map(|k| k.principal).unwrap_or_default()));
        } else if !humans.contains(&a.principal) {
            humans.push(a.principal.clone());
        }
    }
    let min = opts.min.unwrap_or(rule.min);
    humans.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
    Cover { ok: humans.len() as i64 >= min, humans, problems }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Needs {
    pub min: i64,
    pub not_initiator: bool,
    pub reasons: Vec<String>,
}

/// A change waiting for human approval.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PendingRequest {
    pub v: u8,
    pub id: String,
    pub env: String,
    /// "promote", "configure" or "rollback".
    pub kind: String,
    pub prev: String,
    pub from: Option<String>,
    pub ns: Option<String>,
    pub entries: Entries,
    pub config: EnvConfig,
    /// Hash of the evidence core computed when the request was made.
    pub evidence: String,
    /// That evidence whole, at `evidence/<hash>`. Once its environment moved on, it can't be worked
    /// out again what the request would do, or did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    /// What ran before behind each entry point that it adds (null), changes or takes away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<EntryChanges>,
    pub initiator: String,
    pub initiator_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible: Option<String>,
    pub created: String,
    pub needs: Needs,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl PendingRequest {
    /// The entry points its environment had when it was asked for. None: it doesn't say.
    pub fn entries_before(&self) -> Option<Entries> {
        let before = self.before.as_ref()?;
        let same = self.entries.iter().filter(|(k, _)| !before.contains_key(*k)).map(|(k, h)| (k.clone(), h.clone()));
        Some(same.chain(before.iter().filter_map(|(k, h)| Some((k.clone(), h.clone()?)))).collect())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TestResult {
    pub name: String,
    pub hash: String,
    pub pass: bool,
    pub cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// There was no time left for it (`EnvOptions::test_budget_ms`): nobody knows yet if it passes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub late: bool,
}

impl TestResult {
    pub fn fails(&self) -> bool {
        !self.pass && !self.late
    }

    /// Its name, and what is wrong with it. The lines after the first are indented.
    pub fn says(&self) -> String {
        match self.error.as_deref() {
            None | Some("") => self.name.clone(),
            Some(e) => format!("{}: {}", self.name, e.replace('\n', "\n    ")),
        }
    }
}

/// `2 of 4 tests had no time to run`, if that is so.
pub fn no_time(tests: &[TestResult]) -> Option<String> {
    let late = tests.iter().filter(|t| t.late).count();
    (late > 0).then(|| format!("{late} of {} had no time to run", crate::util::count(tests.len() as i64, "test")))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EffectDelta {
    pub route: String,
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

impl EffectDelta {
    pub fn between(route: &str, before: Vec<String>, after: Vec<String>) -> EffectDelta {
        let added = after.iter().filter(|e| !before.contains(e)).cloned().collect();
        let removed = before.iter().filter(|e| !after.contains(e)).cloned().collect();
        EffectDelta { route: route.into(), before, after, added, removed }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct RouteChanges {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

impl RouteChanges {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GrantChange {
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

impl GrantChange {
    pub fn between(before: &[String], after: &[String]) -> GrantChange {
        let added = after.iter().filter(|g| !grant_includes(before, g)).cloned().collect();
        let removed = before.iter().filter(|g| !after.contains(g)).cloned().collect();
        GrantChange { before: before.to_vec(), after: after.to_vec(), added, removed }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PolicyChange {
    pub before: Policy,
    pub after: Policy,
}

/// A change to the config keys beyond routes, grants and policy (secrets, the key they are
/// sealed to, settings): each key that differs, before and after (null: absent). Secrets appear
/// as the hashes of their sealed values, never the values.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ConfigChange {
    pub before: Map<String, Value>,
    pub after: Map<String, Value>,
}

impl ConfigChange {
    /// The change between two configs' extra keys, or None if they are the same.
    pub fn between(before: &Map<String, Value>, after: &Map<String, Value>) -> Option<ConfigChange> {
        let mut b = Map::new();
        let mut a = Map::new();
        for k in before.keys().chain(after.keys()) {
            let (x, y) = (before.get(k), after.get(k));
            if x.map(shadow_core::canonical) != y.map(shadow_core::canonical) && !b.contains_key(k) {
                b.insert(k.clone(), x.cloned().unwrap_or(Value::Null));
                a.insert(k.clone(), y.cloned().unwrap_or(Value::Null));
            }
        }
        if a.is_empty() { None } else { Some(ConfigChange { before: b, after: a }) }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryChange {
    pub alias: String,
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub publisher: String,
    pub new_publisher: bool,
    pub allow: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalNeed {
    pub needed: bool,
    pub min: i64,
    pub not_initiator: bool,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Hole {
    pub hash: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UsedApproval {
    pub principal: String,
    #[serde(rename = "keyId")]
    pub key_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    pub v: u8,
    pub env: String,
    pub from: Option<String>,
    pub to: String,
    pub kind: String,
    pub tests: Vec<TestResult>,
    pub effect_delta: Vec<EffectDelta>,
    pub irreversible: Vec<String>,
    pub holes: Vec<Hole>,
    pub approvals: Vec<UsedApproval>,
    pub blocked: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routes: Option<RouteChanges>,
    /// Entry points that the version served now has too, and that run other code in this one. It
    /// follows from the two versions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_code: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Entries>,
    /// What the environment may do from then on, when that changes. A promote only ever adds to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grants: Option<GrantChange>,
    /// What the version performs that the environment doesn't grant, which blocks it: it can be
    /// promoted with these (`PromoteOptions::grant`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ungranted: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_change: Option<PolicyChange>,
    /// Secrets and settings that change (configure only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_change: Option<ConfigChange>,
    /// What becomes of each table, as `shadow_runtime::tablecheck::TableEvidence` writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tables: Option<Vec<Value>>,
    /// Tables the version served now uses and this one doesn't, with rows in the database that
    /// stay there. Shown, not signed: what the database holds can change while a request waits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<LeftTable>,
    /// Who may look inside an opaque type that could not in the version served now, among the
    /// definitions that entry points reach. It follows from the two versions, which are signed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inside: Vec<Inside>,
    /// What each entry point that is new or changes does with the program's data. That follows
    /// from the two versions too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<RouteData>,
    /// Data that has lost its label, among what the entry points of both versions reach.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lowered: Vec<Lowered>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub libraries: Option<Vec<LibraryChange>>,
    /// Code that is new to the environment and may do something else than all this says. Only
    /// looked for where people approve changes. Not signed: a library that one build of Shadowlang
    /// knows may be new to another.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed: Vec<Unconfirmed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalNeed>,
    /// Routes that came from the environment's router function, with what runs for each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed: Option<Vec<Routed>>,
    /// Routes whose handler's value is answered through the program's `impl Respond`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responds: Option<Vec<Responds>>,
    /// Static recipes' outputs, made by promote: `{key, value}` for each recipe the version's
    /// pages link with inputs fixed in the code. Signed with the rest, so a server serves these
    /// outputs (kept by hash under `cache/outputs/`) without making them again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Vec<Value>>,
    /// The route settings the record will carry (`Router.limit`, `Router.cors`, `Router.images`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_settings: Option<RouteSettingsMap>,
    /// What of them differs from the version served now. It follows from the two versions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings_change: Vec<SettingsChange>,
    pub time: String,
}

/// A table an environment stops using.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LeftTable {
    /// The name it was made with, which its rows are kept under.
    pub table: String,
    /// What the version served now calls it, if that is another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub called: Option<String>,
}

/// Definitions a version lets look inside an opaque type.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Inside {
    #[serde(rename = "type")]
    pub ty: String,
    pub by: Vec<String>,
}

/// Data that has a label in the version served now, and in this one none, or a lesser one. The
/// checks and the evidence say nothing any more of where it goes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Lowered {
    /// `Member.key`, or `token()` for what a function gives back.
    pub what: String,
    /// What a field was called that has another name now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    pub was: Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<Label>,
}

/// A definition or a library whose stored form does not bear out what it says of itself.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Unconfirmed {
    pub name: String,
    pub why: String,
}

/// What code does with the data of a program, by the names that a version has: which tables it may
/// read and write, and which labelled data leaves the server.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DataUse {
    /// Tables by their names, or what no table can be called: `any table`, `a table it is given`,
    /// `the key-value store`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// The same, and `uploaded files`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<Sent>,
}

impl DataUse {
    /// What it does that `was` doesn't say.
    pub fn beyond(&self, was: &DataUse) -> DataUse {
        let tables = |now: &[String], was: &[String]| {
            let any = was.iter().any(|t| t == "any table");
            now.iter().filter(|t| !was.contains(t) && !(any && !t.contains(' '))).cloned().collect()
        };
        DataUse {
            reads: tables(&self.reads, &was.reads),
            writes: tables(&self.writes, &was.writes),
            sends: self.sends.iter().filter(|s| !was.sends.contains(s)).cloned().collect(),
        }
    }

    /// Whether both do some of the same.
    pub fn shares(&self, other: &DataUse) -> bool {
        let table = |a: &[String], b: &[String]| a.iter().any(|t| b.contains(t));
        table(&self.reads, &other.reads) || table(&self.writes, &other.writes) || self.sends.iter().any(|s| other.sends.contains(s))
    }

    pub fn is_empty(&self) -> bool {
        *self == DataUse::default()
    }
}

/// Labelled data that leaves the server.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Sent {
    /// None: the code calls it public, and no type or signature has a label for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<Label>,
    /// What has the label: `Member.email`, or `mail(to)` for a parameter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    /// Another server's origin, `any server` for one that is known as the code runs, `response` for
    /// whoever asked, or `public` for what the code calls that.
    pub to: String,
    /// Why it is public, in the code's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What an entry point does with the program's data.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RouteData {
    pub route: String,
    #[serde(flatten)]
    pub now: DataUse,
    /// What it does in the version served now. None: that doesn't have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<DataUse>,
}

impl RouteData {
    /// What it doesn't do in the version served now.
    pub fn news(&self) -> DataUse {
        self.was.as_ref().map_or_else(|| self.now.clone(), |was| self.now.beyond(was))
    }
}

/// A route whose handler's return type (or its `Result`'s `Ok` or `Err`) answers through an
/// impl of `Respond`: which part, and the impl, by name (`["err Respond.OAuthError"]`). The
/// route is served by a definition promote made for it, which names the impl by hash.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Responds {
    pub route: String,
    pub handler: String,
    pub impls: Vec<String>,
}

/// One route a router function gave: the router, the handler, and the guards and layers in
/// front of it, outermost first (`guard app.caller`, `layer app.logged`), by name. A route with
/// guards or layers is served by a definition promote made for it, whose hash the entries hold.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Routed {
    pub route: String,
    pub router: String,
    pub handler: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<String>,
    /// What the handler's extractors read from the request (`body app.NewNote`, `path app.At`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Its route settings (`reads up to 8 MiB`, `cors https://app.example`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<String>,
}

impl Routed {
    /// What answers the route, as `env show` and the approval screen print it:
    /// `from app.router: layer app.logged -> guard app.caller -> app.me`.
    pub fn describe(&self) -> String {
        let chain = if self.chain.is_empty() { String::new() } else { format!("{} -> ", self.chain.join(" -> ")) };
        let reads = if self.reads.is_empty() { String::new() } else { format!(" (reads {})", self.reads.join(", ")) };
        let settings = if self.settings.is_empty() { String::new() } else { format!("; {}", self.settings.join(", ")) };
        format!("from {}: {chain}{}{reads}{settings}", self.router, self.handler)
    }
}

impl Evidence {
    pub fn new(env: &str, from: Option<String>, to: String, kind: &str, entries: Option<Entries>) -> Evidence {
        Evidence {
            v: 1,
            env: env.into(),
            from,
            to,
            kind: kind.into(),
            tests: vec![],
            effect_delta: vec![],
            irreversible: vec![],
            holes: vec![],
            approvals: vec![],
            blocked: vec![],
            routes: None,
            changed_code: vec![],
            entries,
            grants: None,
            ungranted: vec![],
            policy_change: None,
            config_change: None,
            tables: None,
            left: vec![],
            inside: vec![],
            data: vec![],
            lowered: vec![],
            libraries: None,
            unconfirmed: vec![],
            approval: None,
            routed: None,
            responds: None,
            outputs: None,
            route_settings: None,
            settings_change: vec![],
            time: crate::util::iso_now(),
        }
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
    pub fn hash(&self) -> String {
        hash_of(&self.to_value())
    }
    /// What answers a route besides its handler, for the approval screen: the guards and
    /// layers of its router, and the impls it answers through. Empty for a plain route.
    pub fn route_note(&self, route: &str) -> String {
        let mut parts = vec![];
        if let Some(r) = self.routed.iter().flatten().find(|r| r.route == route) {
            parts.push(r.describe());
        }
        if let Some(r) = self.responds.iter().flatten().find(|r| r.route == route) {
            parts.push(format!("answers through {}", r.impls.join(", ")));
        }
        if parts.is_empty() { String::new() } else { format!("  ({})", parts.join("; ")) }
    }
}

/// The parts of evidence a human decides on. Times, cache flags and approvals are left out, so a rebuild hashes the same.
pub fn evidence_core(e: &Evidence) -> Value {
    let mut irreversible = e.irreversible.clone();
    irreversible.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
    let mut holes: Vec<String> = e.holes.iter().map(|h| h.hash.clone()).collect();
    holes.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
    let mut m = Map::new();
    m.insert("env".into(), json!(e.env));
    m.insert("kind".into(), json!(e.kind));
    m.insert("from".into(), json!(e.from));
    m.insert("to".into(), json!(e.to));
    m.insert("entries".into(), e.entries.as_ref().map(entries_value).unwrap_or(Value::Null));
    m.insert("tests".into(), Value::Array(e.tests.iter().map(|t| json!({"name": t.name, "hash": t.hash, "pass": t.pass})).collect()));
    m.insert("effectDelta".into(), serde_json::to_value(&e.effect_delta).unwrap_or(Value::Null));
    m.insert("irreversible".into(), json!(irreversible));
    m.insert("holes".into(), json!(holes));
    m.insert("routes".into(), e.routes.as_ref().map(|r| serde_json::to_value(r).unwrap_or(Value::Null)).unwrap_or(Value::Null));
    m.insert("grants".into(), e.grants.as_ref().map(|r| serde_json::to_value(r).unwrap_or(Value::Null)).unwrap_or(Value::Null));
    m.insert("policyChange".into(), e.policy_change.as_ref().map(|r| serde_json::to_value(r).unwrap_or(Value::Null)).unwrap_or(Value::Null));
    if let Some(c) = &e.config_change {
        m.insert("configChange".into(), serde_json::to_value(c).unwrap_or(Value::Null));
    }
    // Stored shapes can grow while a request waits, so they are shown but not signed. What a
    // rollback does to tables follows from its two versions, and is only shown.
    if let Some(t) = e.tables.as_ref().filter(|t| !t.is_empty() && e.kind != "rollback") {
        let list: Vec<Value> = t
            .iter()
            .map(|t| {
                json!({
                    "name": t.get("name").cloned().unwrap_or(Value::Null),
                    "row": t.get("row").cloned().unwrap_or(Value::Null),
                    "served": t.get("served").cloned().unwrap_or(Value::Null),
                    "oneWay": t.get("oneWay").and_then(Value::as_bool).unwrap_or(false),
                })
            })
            .collect();
        m.insert("tables".into(), Value::Array(list));
    }
    if let Some(l) = e.libraries.as_ref().filter(|l| !l.is_empty()) {
        m.insert("libraries".into(), serde_json::to_value(l).unwrap_or(Value::Null));
    }
    if let Some(r) = e.routed.as_ref().filter(|r| !r.is_empty()) {
        m.insert("routed".into(), serde_json::to_value(r).unwrap_or(Value::Null));
    }
    if let Some(r) = e.responds.as_ref().filter(|r| !r.is_empty()) {
        m.insert("responds".into(), serde_json::to_value(r).unwrap_or(Value::Null));
    }
    if let Some(r) = e.route_settings.as_ref().filter(|r| !r.is_empty()) {
        m.insert("routeSettings".into(), serde_json::to_value(r).unwrap_or(Value::Null));
    }
    Value::Object(m)
}

pub fn evidence_core_hash(e: &Evidence) -> String {
    hash_of(&evidence_core(e))
}

pub fn same_json<T: Serialize>(a: &T, b: &T) -> bool {
    canonical(&serde_json::to_value(a).unwrap_or(Value::Null)) == canonical(&serde_json::to_value(b).unwrap_or(Value::Null))
}

/// `history`-aligned list: one slot per namespace in history, null where an older record kept nothing.
pub fn align_history<T: Clone>(n: usize, h: Option<&Vec<Option<T>>>) -> Vec<Option<T>> {
    let h = h.cloned().unwrap_or_default();
    let eh: Vec<Option<T>> = h[h.len().saturating_sub(n)..].to_vec();
    let mut out: Vec<Option<T>> = std::iter::repeat_n(None, n - eh.len()).collect();
    out.extend(eh);
    out
}

/// The place in `list` (versions, oldest first) of the one that `said` means: by its whole hash,
/// the first digits of it or its name. A version there twice is the later one.
pub fn find_version(list: &[String], said: &str) -> Result<Option<usize>, String> {
    let found: Vec<usize> = (0..list.len()).filter(|i| is_meant(&list[*i], said)).collect();
    let all: IndexSet<&String> = found.iter().map(|i| &list[*i]).collect();
    if all.len() < 2 {
        return Ok(found.last().copied());
    }
    let digits: Vec<String> = all.into_iter().map(|h| short_hash(h).trim_start_matches('#').to_string()).collect();
    Err(format!("{said} may be {}: say which one by its digits", digits.join(" or ")))
}

/// `list` (versions rolled back from) after an environment leaves `left`, oldest first, for `now`.
pub fn left_versions(list: &[String], left: &[String], now: &str) -> Vec<String> {
    let mut out: Vec<String> = list.iter().filter(|h| !left.contains(h)).cloned().collect();
    for (i, h) in left.iter().enumerate() {
        if !left[i + 1..].contains(h) {
            out.push(h.clone());
        }
    }
    out.retain(|h| h != now);
    out.drain(..out.len().saturating_sub(10));
    out
}

/// The version an environment served when it became strict, with its secrets and settings, which the
/// humans who made it strict vouched for.
pub fn adoption_of(rec: &EnvRecord) -> Option<Adopt> {
    let (entries, grants) = (hash_entries(&rec.entries), sorted(&rec.config.grants));
    rec.ns.clone().map(|ns| Adopt { ns, entries, grants, config: hash_config_extra(&rec.config.extra) })
}

/// Is this the version the environment served when it became strict, which its humans vouched for by
/// making it strict? A rule that names no secrets or settings is for an environment without any.
pub fn adopted(rule: &EnvRule, ns: Option<&str>, entries: &Entries, config: &EnvConfig) -> bool {
    let Some(a) = &rule.adopt else { return false };
    let same_config = a.config.as_ref().map_or(config.extra.is_empty(), |h| config_extra_hash_is(h, &config.extra));
    ns == Some(a.ns.as_str()) && entries_hash_is(&a.entries, entries) && config.grants.iter().all(|g| grant_includes(&a.grants, g)) && same_config
}

/// Err unless people approved what this strict environment serves, or vouched for it when they made
/// it strict. Nothing serves it otherwise.
pub fn check_vouched_for(trust: &Trust, rule: &EnvRule, rec: &EnvRecord) -> crate::Result<()> {
    let env = &rec.env;
    if adopted(rule, rec.ns.as_deref(), &rec.entries, &rec.config) {
        return Ok(());
    }
    if rec.v != 2 {
        let again = "it is from before there were any, so promote it again through its Hub";
        return Err(err("auth", format!("changes to {env} need approvals, and what it serves has none: {again}")));
    }
    if rec.ns.is_none() || rule.approve != "always" {
        return Ok(());
    }
    let served = Served { env, ns: rec.ns.as_deref(), entries: &rec.entries, config: &rec.config };
    let c = approvals_cover(trust, rule, &served, rec.approvals.as_deref(), &CoverOpts::default());
    if c.ok {
        return Ok(());
    }
    let why = if c.problems.is_empty() { String::new() } else { format!(": {}", c.problems.join("; ")) };
    Err(err("auth", format!("changes to {env} need approvals, and what it serves isn't covered by them{why}")))
}

/// The payload bytes an approval signs.
pub fn approval_bytes(payload: &Value) -> Vec<u8> {
    signed_bytes(payload)
}
