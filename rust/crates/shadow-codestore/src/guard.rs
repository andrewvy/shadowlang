//! The Hub's checks.
//!
//! A GuardedStore wraps a plain store and refuses any write that is not
//! allowed, whoever sends it: a modified CLI, a direct HTTP call, or an agent.
//! It runs in the process that owns the bytes (`shadow store serve`), so the
//! checks hold even when every client is hostile.
//!
//! What it checks:
//!  - Content-addressed objects (definitions, namespaces, patches, evidence,
//!    published keys) are create-only and must hash to their key.
//!  - The trust log only grows by entries signed by enough enrolled humans,
//!    and its root is pinned.
//!  - Environment records are the Hub's own, chain, are signed by a key allowed
//!    to sign them, and, on strict environments, every change to what is served
//!    carries fresh human approvals that bind exactly that change.
//!  - Approvals are stored only if they verify as a human's.

use crate::codeview::branch_name_ok;
use crate::prefixed::check_key;
use crate::releaseview::RegistryOf;
use async_trait::async_trait;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, GONE_REF};
use shadow_core::error::ShadowError;
use shadow_core::hash::{canonical, hash_of, hashes_to, short_hash};
use shadow_core::{StoredObject, check_object};
use shadow_deploy::comments::{self, About, Verdict};
use shadow_deploy::env::{NextView, approval_needed_for, known_record, known_request, verify_record_sig};
use shadow_deploy::records::{
    Approval, CoverOpts, EnvRecord, PendingRequest, Served, approvals_cover, check_vouched_for, entry_changes, record_hash, record_hash_is, request_id_matches,
    request_id_of,
};
use shadow_deploy::renew::{renew_trust, signed_as_of_now};
use shadow_deploy::requests::{self, Comment, Request, Revision};
use shadow_deploy::trust::{self, EnvRule, change_ids, parse_trust_key};
use shadow_deploy::util::{count, now_ms};
use shadow_deploy::{HubKey, NS_APPROVE, SignedEntry, Trust, pub_key_path, verify_hub};
use shadow_libs::{Registry, Release, check_continues, check_kept_handoff, check_release_signature, handed_over};
use shadow_store::{ObjectStore, StoreError, StoreInfo};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

type R<T> = std::result::Result<T, StoreError>;

fn guard(m: impl Into<String>) -> StoreError {
    StoreError::Guard(m.into())
}

/// The newest record this hub has written or accepted, per environment.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct HighWater {
    pub seq: i64,
    pub hash: String,
}

impl HighWater {
    /// Whether this record is from before it, or another one with its number.
    fn is_past(&self, rec: &EnvRecord) -> bool {
        rec.seq < self.seq || (rec.seq == self.seq && !record_hash_is(&self.hash, rec))
    }
}

/// The hash a high-water mark holds once the environment was deleted through the hub: no
/// record up to its seq may come back, and the next record this hub writes (a new seq 0) replaces it.
pub const DELETED: &str = "deleted";

/// State two guards over the same store share (the setup guard and the ordinary one).
#[derive(Default)]
pub struct Shared {
    /// The trust root both pin: the one they were given, or the first one written.
    pub root: Mutex<Option<String>>,
    pub high: Mutex<HashMap<String, HighWater>>,
    /// The trust log as far as this hub has seen it: the hash of each entry, by seq.
    pub seen: Mutex<Vec<String>>,
    /// The hub's key, and the one it is moving to.
    pub keys: Mutex<HubKeys>,
}

/// The keys a hub signs records with: the one it uses now, the hybrid it is ready to move to
/// (H5: an Ed25519-only key's successor, adopted when the trust log names it), and the one it
/// used before that move (records it signed still read while they are signed again).
#[derive(Default, Clone)]
pub struct HubKeys {
    pub current: Option<Arc<HubKey>>,
    pub next: Option<Arc<HubKey>>,
    pub previous: Option<Arc<HubKey>>,
}

pub type OnWrite = Arc<dyn Fn(&str) + Send + Sync>;
pub type OnPin = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default, Clone)]
pub struct GuardOptions {
    /// The trust root to pin. Without one, the first root written is pinned (only when allow_trust_init).
    pub trust_root: Option<String>,
    /// Accept trust/000000 when no root is pinned yet. The server turns this on only for its setup token.
    pub allow_trust_init: bool,
    pub on_pin: Option<OnPin>,
    /// The hub's key: every environment record this store accepts is signed by it.
    pub hub: Option<Arc<HubKey>>,
    /// The hybrid key an Ed25519-only `hub` moves to once a trust entry names it.
    pub next_hub: Option<Arc<HubKey>>,
    /// Told the new public key when the hub moves to `next_hub` (the server keeps its file).
    pub on_hub_key: Option<OnPin>,
    /// Where to keep the newest record seen per environment, so a restart still refuses replays.
    pub state_file: Option<PathBuf>,
    /// Told the key of every write that landed (the hub's watch stream fans these out).
    pub on_write: Option<OnWrite>,
    /// Share the pinned root, the high-water marks and the trust log's with another guard over the same store.
    pub shared: Option<Arc<Shared>>,
    /// Accept a development root. Only local stores and tests want one.
    pub allow_dev_root: bool,
    /// This store writes the requests that wait for approval itself, and notes in each who is
    /// answerable for it. So one that isn't there was never asked for.
    pub stamps: bool,
    /// Whose libraries this store holds, when it is a library registry.
    pub registry: Option<RegistryOf>,
    pub now: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
}

/// Prefixes clients may write without content checks. Everything else is checked or refused.
const FREE_PREFIXES: [&str; 7] = ["refs/ns/", "refs/docs/", GONE_REF, "testcache/", "docresults/", "outbox/", "data/"];

/// Prefixes under which a body only has to hash to its key, and what to call what is there.
const ADDRESSED: [(&str, &str); 5] =
    [("defs/", "definitions"), ("bundles/", "bundles"), ("ns/", "namespaces"), ("patches/", "patches"), ("evidence/", "evidence")];

/// Refuse a key that may be another name of something. Who may read or write what goes by how a key
/// begins, and the store can be a folder: there `refs//env/prod` is a path to `refs/env/prod`, and so
/// is `Refs/env/prod` where big and small letters are the same.
fn check_name(key: &str, prefix: bool) -> R<()> {
    check_key(key, prefix).map_err(|e| guard(e.message()))?;
    let kind = if key.starts_with("refs/") || key.starts_with("comments/") { 2 } else { 1 };
    match key.split('/').take(kind).find(|part| part.bytes().any(|b| !(b.is_ascii_lowercase() || b.is_ascii_digit()))) {
        Some(part) => Err(guard(format!("bad key {key:?}: a store keeps nothing under {part:?}"))),
        None => Ok(()),
    }
}

/// The trust log in the store has every entry that this hub knew of before it read it.
fn check_seen(entries: &[&Value], known: &[String]) -> R<()> {
    for (i, k) in known.iter().enumerate() {
        if !entries.get(i).is_some_and(|e| hashes_to(k, e)) {
            return Err(guard(if i >= entries.len() {
                format!(
                    "the trust log was rolled back outside the hub: it ends at entry {}, but this hub has seen entry {}. Restore trust/{i:06} from a backup",
                    entries.len() as i64 - 1,
                    known.len() - 1
                )
            } else {
                format!("trust entry {i} was replaced outside the hub; refusing the store's trust log")
            }));
        }
    }
    Ok(())
}

pub struct GuardedStore {
    pub inner: Arc<dyn ObjectStore>,
    opts: GuardOptions,
    shared: Arc<Shared>,
    trust_cache: Mutex<Option<Arc<Trust>>>,
    cb: tokio::sync::Mutex<Codebase>,
}

fn re(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).expect("a valid pattern"))
}

impl GuardedStore {
    pub fn new(inner: Arc<dyn ObjectStore>, opts: GuardOptions) -> GuardedStore {
        let shared = opts.shared.clone().unwrap_or_default();
        if opts.shared.is_none() {
            *shared.keys.lock().unwrap() = HubKeys { current: opts.hub.clone(), next: opts.next_hub.clone(), previous: None };
            *shared.root.lock().unwrap() = opts.trust_root.clone();
        }
        if opts.shared.is_none()
            && let Some(f) = &opts.state_file
            && let Ok(text) = std::fs::read_to_string(f)
            && let Ok(st) = serde_json::from_str::<Value>(&text)
        {
            if let Some(h) = st.get("high").and_then(Value::as_object) {
                let mut high = shared.high.lock().unwrap();
                for (e, v) in h {
                    if let Ok(hw) = serde_json::from_value::<HighWater>(v.clone()) {
                        high.insert(e.clone(), hw);
                    }
                }
            }
            if let Some(t) = st.get("trust").and_then(Value::as_array) {
                *shared.seen.lock().unwrap() = t.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
            }
        }
        let mut cb = Codebase::new(inner.clone());
        cb.check_pins_with(shadow_libs::wrong_pins);
        GuardedStore { cb: tokio::sync::Mutex::new(cb), inner, opts, shared, trust_cache: Mutex::new(None) }
    }

    /// The key this hub signs records with now.
    pub fn hub(&self) -> Option<Arc<HubKey>> {
        self.shared.keys.lock().unwrap().current.clone()
    }

    /// The hybrid key this hub is ready to move to, if its key is Ed25519 only.
    pub fn next_hub(&self) -> Option<Arc<HubKey>> {
        self.shared.keys.lock().unwrap().next.clone()
    }

    /// Move to the next key if the trust log names it already (a move that landed before a
    /// restart, or on another machine). Returns the environments whose records were signed again.
    pub async fn settle_hub_key(&self) -> R<Vec<String>> {
        let Some(next) = self.next_hub() else { return Ok(vec![]) };
        let named = self.trust().await?.and_then(|t| t.hub_key.clone());
        if named.as_deref() != Some(next.public.as_str()) {
            return Ok(vec![]);
        }
        self.move_to_next_key().await
    }

    /// The trust log now names the next key: sign with it from here on, and sign again every
    /// environment record the old key signed, so readers that check against the trust log's key
    /// accept them.
    async fn move_to_next_key(&self) -> R<Vec<String>> {
        let moved = {
            let mut k = self.shared.keys.lock().unwrap();
            match k.next.take() {
                Some(n) => {
                    k.previous = k.current.replace(n.clone());
                    Some(n)
                }
                None => None,
            }
        };
        if let (Some(n), Some(f)) = (&moved, &self.opts.on_hub_key) {
            f(&n.public);
        }
        self.sign_again().await
    }

    /// Environment records signed by the previous key, signed with the current one, in place.
    pub async fn sign_again(&self) -> R<Vec<String>> {
        let (Some(_), Some(old)) = ({ self.hub() }, { self.shared.keys.lock().unwrap().previous.clone() }) else { return Ok(vec![]) };
        let mut done = vec![];
        for key in self.inner.list("refs/env/").await? {
            let Some(o) = self.inner.get(&key).await? else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&o.body) else { continue };
            if verify_hub(&v, &old.public).is_err() {
                continue;
            }
            let body = self.hub_signed(&o.body)?;
            if self.inner.put_if_match(&key, &body, Some(&o.etag)).await?.is_some() {
                done.push(key["refs/env/".len()..].to_string());
                if let Some(f) = &self.opts.on_write {
                    f(&key);
                }
            }
        }
        Ok(done)
    }

    /// The state to share with a second guard over the same store.
    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    pub fn pinned_root(&self) -> Option<String> {
        self.shared.root.lock().unwrap().clone()
    }

    fn save_state(&self) {
        let Some(f) = &self.opts.state_file else { return };
        let high: serde_json::Map<String, Value> = self.shared.high.lock().unwrap().iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        let st = json!({ "high": high, "trust": *self.shared.seen.lock().unwrap() });
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = shadow_deploy::keys::write_private(f, &serde_json::to_string_pretty(&st).unwrap_or_default());
    }

    fn now(&self) -> i64 {
        self.opts.now.as_ref().map(|f| f()).unwrap_or_else(now_ms)
    }

    /// `known` is what this hub had seen of the trust log before it read this one.
    fn note_trust(&self, t: &Trust, known: &[String]) -> R<()> {
        let entries: Vec<&Value> = t.log.iter().map(|se| &se.entry).collect();
        check_seen(&entries, known)?;
        let grew = {
            let mut seen = self.shared.seen.lock().unwrap();
            if entries.len() > seen.len() {
                // Keep the hashes already seen as they were written (maybe an older version).
                let more: Vec<String> = entries[seen.len()..].iter().map(|e| hash_of(e)).collect();
                seen.extend(more);
                true
            } else {
                false
            }
        };
        if grew {
            self.save_state();
        }
        Ok(())
    }

    /// A trust entry this guard just checked and wrote: the log now reaches it.
    fn note_written_trust(&self, key: &str, body: &str) {
        let Some(seq) = parse_trust_key(key) else { return };
        {
            let mut seen = self.shared.seen.lock().unwrap();
            if seq as usize != seen.len() {
                return;
            }
            let Ok(se) = serde_json::from_str::<Value>(body) else { return };
            seen.push(hash_of(&se["entry"]));
        }
        self.save_state();
    }

    // What the store holds is read against what this hub knew before it began to: more can be written
    // while the answer is on its way.

    /// The hashes of the trust entries that this hub knows of.
    fn seen(&self) -> Vec<String> {
        self.shared.seen.lock().unwrap().clone()
    }

    /// The newest record of an environment that this hub knows of.
    fn high(&self, env: &str) -> Option<HighWater> {
        self.shared.high.lock().unwrap().get(env).cloned()
    }

    fn note_high(&self, env: &str, rec: &EnvRecord) {
        self.note(env, rec, |cur| cur.is_none_or(|cur| cur.seq <= rec.seq || cur.hash == DELETED));
    }

    /// Notes a record as the newest of its environment, if that goes with the one noted now.
    fn note(&self, env: &str, rec: &EnvRecord, goes: impl FnOnce(Option<&HighWater>) -> bool) {
        {
            let mut high = self.shared.high.lock().unwrap();
            if !goes(high.get(env)) {
                return;
            }
            high.insert(env.into(), HighWater { seq: rec.seq, hash: record_hash(rec) });
        }
        self.save_state();
    }

    /// Sign a record body with the hub key (replacing any hub field a client sent).
    fn hub_signed(&self, body: &str) -> R<String> {
        let Some(hub) = self.hub() else { return Ok(body.into()) };
        let mut rec: Value = serde_json::from_str(body).map_err(|_| guard("not an environment record"))?;
        if let Value::Object(m) = &mut rec {
            m.shift_remove("hub");
        }
        let sig = hub.sign(&rec);
        rec["hub"] = sig;
        Ok(rec.to_string())
    }

    /// Records written before this hub had a key carry no hub signature: sign them once, in place.
    /// Run only on the hub's first start; later, an unsigned record can only have come from outside.
    pub async fn adopt_records(&self) -> R<Vec<String>> {
        let Some(hub) = self.hub() else { return Ok(vec![]) };
        let mut done = vec![];
        for key in self.inner.list("refs/env/").await? {
            let Some(o) = self.inner.get(&key).await? else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&o.body) else { continue };
            let env = key["refs/env/".len()..].to_string();
            if v.get("hub").is_some_and(|h| !h.is_null()) {
                if verify_hub(&v, &hub.public).is_ok()
                    && let Ok(rec) = serde_json::from_value::<EnvRecord>(v)
                {
                    self.note_high(&env, &rec);
                }
                continue; // signed by another key: leave it, reads will refuse it
            }
            if self.shared.high.lock().unwrap().contains_key(&env) {
                continue; // this hub wrote here before: an unsigned record now came from outside
            }
            let body = self.hub_signed(&o.body)?;
            if self.inner.put_if_match(&key, &body, Some(&o.etag)).await?.is_some() {
                if let Ok(rec) = serde_json::from_str::<EnvRecord>(&body) {
                    self.note_high(&env, &rec);
                }
                done.push(env);
            }
        }
        Ok(done)
    }

    /// Delete an environment's pointer. Strict environments never: the trust log names them.
    /// The high-water mark stays, marked deleted, so no record up to the last one can be put
    /// back from outside; the hub's next write for the name (a new seq 0) replaces it.
    async fn delete_pointer(&self, env: &str) -> R<bool> {
        static NAME: OnceLock<Regex> = OnceLock::new();
        if !re(&NAME, r"^[A-Za-z0-9_.-]+$").is_match(env) {
            return Err(guard(format!("refs/env/{env}: not an environment name")));
        }
        if self.trust().await?.is_some_and(|t| t.rule(env).is_some()) {
            let off = format!("shadow env set {env} --approvals 0");
            return Err(guard(format!("changes to {env} need approvals, so it can't be deleted as it is. `{off}` takes that off first")));
        }
        let key = format!("refs/env/{env}");
        let known = self.high(env);
        let Some(cur) = self.inner.get(&key).await? else { return Ok(false) };
        self.check_read(env, &cur.body, known)?;
        let seq = serde_json::from_str::<EnvRecord>(&cur.body).map(|r| r.seq).unwrap_or(0);
        let ok = self.inner.delete(&key).await?;
        {
            let mut high = self.shared.high.lock().unwrap();
            let seq = high.get(env).map_or(seq, |h| h.seq.max(seq));
            high.insert(env.into(), HighWater { seq, hash: DELETED.into() });
        }
        self.save_state();
        if let Some(f) = &self.opts.on_write {
            f(&key);
        }
        Ok(ok)
    }

    /// A pointer read back must be one this hub signed, and never older than the newest it has seen.
    /// `known` is that one as of before the read.
    fn check_read(&self, env: &str, body: &str, known: Option<HighWater>) -> R<()> {
        let Some(hub) = self.hub() else { return Ok(()) };
        let v: Value = serde_json::from_str(body).map_err(|_| guard(format!("the pointer for {env} is not a record")))?;
        let outside = format!("the pointer for {env} was changed outside the hub");
        // A record the key before a move signed, not signed again yet (sign_again) still reads here.
        let previous = self.shared.keys.lock().unwrap().previous.clone();
        if let Err(why) = verify_hub(&v, &hub.public)
            && !previous.is_some_and(|p| verify_hub(&v, &p.public).is_ok())
        {
            return Err(guard(format!("{outside}: {why}. Restore it from a backup, or promote again through the hub")));
        }
        let rec: EnvRecord = serde_json::from_value(v).map_err(|_| guard(format!("the pointer for {env} is not a record")))?;
        if rec.env != env {
            return Err(guard(format!("{outside}: it holds a record of {}", rec.env)));
        }
        // Another record, or the first one after a delete, can have been written since.
        if let Some(h) = self.high(env).filter(|h| h.is_past(&rec))
            && known.as_ref().is_some_and(|known| known.is_past(&rec))
        {
            return Err(guard(format!("{outside}: it holds record {}, older than record {}, which this hub wrote (a replayed record)", rec.seq, h.seq)));
        }
        if known.as_ref().is_none_or(|known| rec.seq > known.seq) {
            // Unless this hub wrote or deleted one since: then the one read can be gone for good.
            self.note(env, &rec, |cur| cur == known.as_ref());
        }
        Ok(())
    }

    /// A new merge request, each new revision of one and a comment carry the person the Hub says
    /// wrote them, whatever the client put there. What is there keeps the person it has: `check`
    /// refuses an update that changes who opened a request, and its revisions get theirs back here,
    /// and the docs they offer, as an older client leaves them out.
    fn stamped(&self, key: &str, body: String, r#as: Option<&str>, cur: Option<&StoredObject>) -> R<String> {
        let request = requests::number_of_key(key).is_some();
        if !request && (cur.is_some() || comments::place(key).is_none()) {
            return Ok(body);
        }
        fn set(of: &mut Value, who: Option<&Value>) {
            if let Value::Object(m) = of {
                m.shift_remove("responsible");
                m.extend(who.map(|who| ("responsible".to_string(), who.clone())));
            }
        }
        let mut v: Value = serde_json::from_str(&body).map_err(|_| guard(format!("{key}: body is not JSON")))?;
        let who = r#as.map(|who| json!(who));
        let Some(cur) = cur else {
            if who.is_some() {
                set(&mut v, who.as_ref());
            }
            return Ok(v.to_string());
        };
        let old: Value = serde_json::from_str(&cur.body).map_err(|_| guard(format!("{key}: the request there is unreadable")))?;
        let there = old["revisions"].as_array().map_or(&[][..], Vec::as_slice);
        for (i, r) in v["revisions"].as_array_mut().into_iter().flatten().enumerate() {
            match there.get(i) {
                Some(old) => {
                    set(r, old.get("responsible"));
                    if let (Value::Object(r), Some(docs)) = (r, old.get("docs")) {
                        r.entry("docs").or_insert_with(|| docs.clone());
                    }
                }
                None if who.is_some() => set(r, who.as_ref()),
                None => {}
            }
        }
        Ok(v.to_string())
    }

    fn landed(&self, key: &str, body: &str) {
        if let Some(env) = key.strip_prefix("refs/env/") {
            if let Ok(rec) = serde_json::from_str::<EnvRecord>(body) {
                self.note_high(env, &rec);
            }
        } else {
            self.note_written_trust(key, body);
        }
        if let Some(f) = &self.opts.on_write {
            f(key);
        }
    }

    /// `as`: on a Hub, the person answerable for the caller making this write.
    pub async fn put_if_absent_as(&self, key: &str, body: &str, r#as: Option<&str>) -> R<bool> {
        self.check(key, body, None, true, r#as).await?;
        let mut body = self.stamped(key, body.to_string(), r#as, None)?;
        if key.starts_with("refs/env/") {
            body = self.hub_signed(&body)?;
        }
        let ok = self.inner.put_if_absent(key, &body).await?;
        if ok {
            self.landed(key, &body);
            self.after_trust_entry(key, &body).await?;
        }
        Ok(ok)
    }

    /// The first trust entry is the root this hub pins from now on. One that names the next key moves
    /// this hub to it. What waited to land beside it goes on after it.
    async fn after_trust_entry(&self, key: &str, body: &str) -> R<()> {
        if let Some(id) = key.strip_prefix("pendingtrust/")
            && let Ok(Some(trust)) = self.trust().await
        {
            // It waits, whether the one it was says so or not.
            let _ = signed_as_of_now(self, &trust, id).await;
        }
        let Some(seq) = parse_trust_key(key) else { return Ok(()) };
        if seq == 0
            && let Some(t) = serde_json::from_str::<SignedEntry>(body).ok().and_then(|se| Trust::from_root(se).ok())
        {
            *self.shared.root.lock().unwrap() = Some(t.root.clone());
            if let Some(f) = &self.opts.on_pin {
                f(&t.root);
            }
        }
        // The entry is in, whether they go on or not.
        if let Ok(Some(trust)) = self.trust().await {
            let _ = renew_trust(self, &trust).await;
        }
        let Some(next) = self.next_hub() else { return Ok(()) };
        let Ok(v) = serde_json::from_str::<Value>(body) else { return Ok(()) };
        if v["entry"]["op"].as_str() == Some("hub") && v["entry"]["key"].as_str() == Some(next.public.as_str()) {
            self.move_to_next_key().await?;
        }
        Ok(())
    }

    pub async fn put_if_match_as(&self, key: &str, body: &str, etag: Option<&str>, r#as: Option<&str>) -> R<Option<String>> {
        let env = key.strip_prefix("refs/env/");
        let known = env.and_then(|env| self.high(env));
        // Create-only needs no read: if something is there, the store's own compare-and-swap refuses.
        let cur = match etag {
            None => None,
            Some(_) => self.inner.get(key).await?,
        };
        if cur.as_ref().map(|c| c.etag.as_str()) != etag {
            return Ok(None);
        }
        if let (Some(c), Some(env)) = (&cur, env) {
            self.check_read(env, &c.body, known)?;
        }
        self.check(key, body, cur.as_ref(), etag.is_none(), r#as).await?;
        let mut body = self.stamped(key, body.to_string(), r#as, cur.as_ref())?;
        if env.is_some() {
            body = self.hub_signed(&body)?;
        }
        let t = self.inner.put_if_match(key, &body, etag).await?;
        if t.is_some() {
            self.landed(key, &body);
            self.after_trust_entry(key, &body).await?;
            if let (Some(env), Some(old)) = (env, &cur) {
                self.after_env_record(env, &old.body, &body, r#as).await;
            }
        }
        Ok(t)
    }

    /// The request that a record carries out is noted as done, since nothing else tells once its
    /// environment moves on. The record is in, whether it can be or not.
    async fn after_env_record(&self, env: &str, old: &str, new: &str, r#as: Option<&str>) {
        let (Ok(old), Ok(new)) = (serde_json::from_str::<EnvRecord>(old), serde_json::from_str::<EnvRecord>(new)) else { return };
        // Approvals that a record only keeps are for an earlier one.
        let for_this = |a: &&Approval| a.field("prev").is_some_and(|p| record_hash_is(p, &old));
        let approved = new.approvals.iter().flatten().find(for_this).and_then(|a| a.field("request")).map(str::to_string);
        // One that needed no approval any more is known by what it asks for.
        let id = approved.unwrap_or_else(|| request_id_of(env, &record_hash(&old), new.ns.as_deref(), &new.entries, &new.config));
        if matches!(self.inner.get(&format!("pending/{env}/{id}")).await, Ok(Some(_))) {
            let done = Comment { verdict: Some(Verdict::Done), ..Comment::by(&new.signer, r#as, "") };
            let _ = comments::add(self, &About::promotion(env, &id), done).await;
        }
    }

    pub(crate) async fn trust(&self) -> R<Option<Arc<Trust>>> {
        let cached = self.trust_cache.lock().unwrap().clone();
        if let Some(t) = &cached
            && self.inner.get(&format!("trust/{:06}", t.seq + 1)).await?.is_none()
        {
            return Ok(cached);
        }
        let (root, known) = (self.pinned_root(), self.seen());
        let t = Trust::load(self.inner.as_ref(), root.as_deref()).await.map_err(|e| guard(e.message()))?;
        match &t {
            Some(t) => self.note_trust(t, &known)?,
            None => check_seen(&[], &known)?,
        }
        let t = t.map(Arc::new);
        *self.trust_cache.lock().unwrap() = t.clone();
        Ok(t)
    }

    /// Err(Guard) if this write is not allowed.
    pub async fn check(&self, key: &str, body: &str, cur: Option<&StoredObject>, create_only: bool, r#as: Option<&str>) -> R<()> {
        check_name(key, false)?;
        if let Some(branch) = ["refs/ns/", "refs/docs/"].iter().find_map(|p| key.strip_prefix(p)).filter(|b| !branch_name_ok(b)) {
            return Err(guard(format!("a branch can't be called `{branch}`")));
        }
        if FREE_PREFIXES.iter().any(|p| key.starts_with(p)) {
            return Ok(());
        }
        // `check_object` has the stack for code that nests thousands of levels.
        if let Some((_, what)) = ADDRESSED.iter().find(|(prefix, _)| key.starts_with(prefix)) {
            if !create_only {
                return Err(guard(format!("{what} are immutable")));
            }
            return check_object(key, body).map_err(guard);
        }
        let value: Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(_) if key.starts_with("keys/") => Value::Null,
            Err(_) => return Err(guard(format!("{key}: body is not JSON"))),
        };
        // A content-addressed key names its hash version; check the body in that one.
        let key_version = {
            let tail = &key[key.find('/').map(|i| i + 1).unwrap_or(0)..];
            shadow_core::hash::split_hash(tail)
                .map(|(v, _)| v)
                .filter(|v| v.status != shadow_core::hash::Status::Refused)
                .unwrap_or_else(shadow_core::hash::write_version)
        };
        let hash_of = |v: &Value| shadow_core::hash::try_hash_with(key_version, v).unwrap_or_default();
        let content_addressed = |expected: &str, what: &str| -> R<()> {
            if !create_only {
                return Err(guard(format!("{what} are immutable")));
            }
            let tail = &key[key.find('/').map(|i| i + 1).unwrap_or(0)..];
            if expected != tail {
                return Err(guard(format!("{key}: content hashes to {}, not to its key", short_hash(expected))));
            }
            Ok(())
        };

        if key.starts_with("assets/") || key.starts_with("cache/outputs/") {
            // A source asset's bytes: they must hash to the key (and fit the size limit).
            if !create_only {
                return Err(guard("assets are immutable"));
            }
            return shadow_core::asset::read_asset_body(key, body).map(|_| ()).map_err(guard);
        }
        // Docs and doc maps sit beside the code: content-addressed, and never part of a hash.
        if key.starts_with("docs/") {
            return content_addressed(&hash_of(&value), "docs");
        }
        if key.starts_with("docmaps/") {
            return content_addressed(&hash_of(&value), "doc maps");
        }
        // Registries: releases are signed and content-addressed; a version or a name is claimed once.
        if key.starts_with("releases/") {
            check_release_signature(&value).map_err(|e| guard(format!("{key}: {e}")))?;
            return content_addressed(&hash_of(&value["release"]), "releases");
        }
        static PKG: OnceLock<Regex> = OnceLock::new();
        if let Some(m) = re(&PKG, r"^pkgs/([a-z0-9-]+/[a-z0-9-]+)/(owner|versions/(\d+\.\d+\.\d+))$").captures(key) {
            if !create_only {
                return Err(guard(format!("{key} is written once")));
            }
            let Some(h) = value.as_str() else { return Err(guard(format!("{key}: expected a string"))) };
            if &m[2] == "owner" {
                return Ok(());
            }
            let name = &m[1];
            let rel = self.inner.get(&format!("releases/{h}")).await?.and_then(|o| serde_json::from_str::<Value>(&o.body).ok());
            let Some(rel) = rel else { return Err(guard(format!("{key}: release {} is not in this store", short_hash(h)))) };
            let r = Release(rel["release"].clone());
            if r.name() != name || r.version() != &m[3] {
                return Err(guard(format!("{key}: release {} is {} {}", short_hash(h), r.name(), r.version())));
            }
            let owner = self
                .inner
                .get(&format!("pkgs/{name}/owner"))
                .await?
                .and_then(|o| serde_json::from_str::<Value>(&o.body).ok())
                .and_then(|v| v.as_str().map(str::to_string));
            let Some(owner) = owner else { return Err(guard(format!("{key}: {name} has no owner yet"))) };
            if !handed_over(self.inner.as_ref(), &rel, &owner).await {
                return Err(guard(format!("{key}: {name} belongs to {owner}, and no handoff from it leads to this release's key")));
            }
            // A version that is there already stays as it is: the write finds it and changes nothing.
            if cur.is_none() {
                let reg = Registry::new(self.inner.clone(), "this registry");
                let refused = |e: Box<ShadowError>| guard(format!("{key}: {}", e.message()));
                check_continues(&reg, &rel).await.map_err(refused)?;
                // The libraries it brings along go by their owners' names too.
                let unlisted = reg.check_names(self.inner.as_ref(), r.brings(), &IndexMap::new()).await.map_err(refused)?;
                if let (Some(RegistryOf::Everyone), Some(n)) = (&self.opts.registry, unlisted.first()) {
                    return Err(guard(format!("{key}: {name} needs {n}, which this registry does not have: publish that here first")));
                }
            }
            return Ok(());
        }
        // A library's key signs it over to a person's passkeys ahead of their first release of it.
        if key.starts_with("handoffs/") {
            if !create_only {
                return Err(guard("handoffs are immutable"));
            }
            return check_kept_handoff(key, &value).map_err(|e| guard(format!("{key}: {e}")));
        }
        if key.starts_with("keys/") {
            if !create_only {
                return Err(guard("published keys are immutable"));
            }
            let p = shadow_deploy::sigs::parse_public(body).map_err(|e| guard(format!("{key}: {e}")))?;
            if pub_key_path(&p.key_id) != key {
                return Err(guard(format!("{key}: key fingerprint does not match its name")));
            }
            return Ok(());
        }
        if key.starts_with("requests/") || key.starts_with("comments/") {
            return check_request(key, &value, cur, create_only);
        }
        if let Some(seq) = parse_trust_key(key) {
            return self.check_trust(seq, &value, create_only).await;
        }
        if key.starts_with("trust/") {
            return Err(guard(format!("bad trust key {key}")));
        }
        if let Some(env) = key.strip_prefix("refs/env/") {
            // What an environment serves, and may go back to, is what this Hub worked out itself (`/v1/envs`): a
            // rule that lands later approves all of it.
            if r#as.is_some() {
                return Err(guard(format!("only the Hub writes the records of environments: ask it to promote, configure or roll back {env}")));
            }
            let old = match cur {
                Some(c) => Some(serde_json::from_str::<EnvRecord>(&c.body).map_err(|_| guard(format!("the pointer for {env} is not a record")))?),
                None => None,
            };
            let next = known_record(env, value).map_err(|e| guard(e.message()))?;
            return self.check_env(env, old.as_ref(), &next).await;
        }
        // A secret sealed to an environment's key: create-only and named by its digest, so a
        // record that pins it pins these bytes. Nobody but that environment's servers can open
        // it, so anyone who may write may store one; only a record (approved, on a strict
        // environment) makes it count.
        if key.starts_with("secrets/") {
            let Some((_, digest)) = shadow_deploy::secrets::parse_object_key(key) else { return Err(guard(format!("bad secret key {key}"))) };
            if !create_only {
                return Err(guard("sealed secrets are immutable"));
            }
            if !shadow_deploy::secrets::digest_is(digest, body.as_bytes()) {
                return Err(guard(format!("{key}: does not match its digest")));
            }
            if value.get("alg").and_then(Value::as_str).is_none() || value.get("ct").and_then(Value::as_str).is_none() {
                return Err(guard(format!("{key}: not a sealed secret")));
            }
            return Ok(());
        }
        if key.starts_with("pending/") {
            if !create_only {
                return Err(guard("pending requests are immutable"));
            }
            // People approve what a request says, so it is this Hub that says it.
            if r#as.is_some() {
                return Err(guard("only the Hub writes the requests that wait for approval: ask it for the change, and it makes one if the change needs one"));
            }
            let r = known_request(value).map_err(|e| guard(format!("{key}: {}", e.message())))?;
            if key != format!("pending/{}/{}", r.env, r.id) || !request_id_matches(&r.id, &r.env, &r.prev, r.ns.as_deref(), &r.entries, &r.config) {
                return Err(guard(format!("{key}: request id does not match its contents")));
            }
            // What ran before it is what people read of it once its environment moved on.
            let cur = self.inner.get(&format!("refs/env/{}", r.env)).await?.and_then(|o| serde_json::from_str::<EnvRecord>(&o.body).ok());
            if let Some(cur) = cur.filter(|c| record_hash_is(&r.prev, c))
                && (r.from != cur.ns || r.before.as_ref().is_some_and(|before| *before != entry_changes(&cur.entries, &r.entries)))
            {
                return Err(guard(format!("{key}: {} ran something else before it", r.env)));
            }
            return Ok(());
        }
        // `shadow store rehash`'s map, old hash -> new: a lookup aid for old #hashes. A rehash
        // never trusts it (it re-derives from content), so it only has to be well formed.
        if let Some(old) = key.strip_prefix(shadow_codebase::rehash::MAP_PREFIX) {
            if !create_only {
                return Err(guard("rehash map entries are written once"));
            }
            let to = value.get("to").and_then(Value::as_str).unwrap_or_default();
            let (Some((ov, _)), Some((nv, _))) = (shadow_core::hash::split_hash(old), shadow_core::hash::split_hash(to)) else {
                return Err(guard(format!("{key}: expected {{\"v\": 1, \"to\": <hash>}} under an old hash")));
            };
            if !shadow_core::hash::is_hash(old) || !shadow_core::hash::is_hash(to) || ov.name == nv.name {
                return Err(guard(format!("{key}: maps a hash to one in another version")));
            }
            return Ok(());
        }
        if key.starts_with("pendingtrust/") {
            // Named by 24 hex digits of the entry's hash, in any version this build reads.
            if !change_ids(&value["entry"]).iter().any(|id| key == format!("pendingtrust/{id}")) {
                return Err(guard(format!("{key}: does not match the entry it holds")));
            }
            if !value.get("sigs").is_some_and(Value::is_array) {
                return Err(guard(format!("{key}: no signatures")));
            }
            return Ok(());
        }
        if key.starts_with("mergeapprovals/") {
            if !create_only {
                return Err(guard("approvals are immutable"));
            }
            let a: Approval = serde_json::from_value(value).map_err(|_| guard(format!("{key}: not an approval")))?;
            let Some(trust) = self.trust().await? else { return Err(guard("no trust log: nothing can be approved")) };
            return requests::check_approval(&trust, key, &a, self.now()).map_err(|e| guard(format!("{key}: {e}")));
        }
        if key.starts_with("approvals/") {
            if !create_only {
                return Err(guard("approvals are immutable"));
            }
            let s = |v: &Value| match v {
                Value::String(s) => s.clone(),
                Value::Null => "undefined".into(),
                v => v.to_string(),
            };
            let prefix = format!("approvals/{}/{}/", s(&value["payload"]["env"]), s(&value["payload"]["request"]));
            if !key.starts_with(&prefix) {
                return Err(guard(format!("{key}: approval is filed under the wrong request")));
            }
            let a: Approval = serde_json::from_value(value).map_err(|_| guard(format!("{key}: not an approval")))?;
            let Some(trust) = self.trust().await? else { return Err(guard("no trust log: nothing can be approved")) };
            let c = trust.check(&a.payload, NS_APPROVE, &a.sig, Some(self.now()));
            if !c.ok {
                return Err(guard(format!("approval does not verify: {}", c.error.unwrap_or_default())));
            }
            let k = c.key.as_ref().map(|k| k.principal.clone()).unwrap_or_default();
            if !c.human {
                return Err(guard(format!("approval by {k} is not a human's with presence")));
            }
            if k != a.principal {
                return Err(guard("approval names a different principal than its key"));
            }
            return Ok(());
        }
        Err(guard(format!("writes to {key} are not allowed")))
    }

    async fn check_trust(&self, seq: i64, value: &Value, create_only: bool) -> R<()> {
        if !create_only {
            return Err(guard("the trust log is append-only"));
        }
        if seq == 0
            && let Some(r) = self.pinned_root()
        {
            return Err(guard(format!("this hub pins trust root {}; refusing another root", short_hash(&r))));
        }
        let well_formed = value.is_object() && value.get("entry").is_some_and(Value::is_object) && value.get("sigs").is_some_and(Value::is_array);
        let se: Option<SignedEntry> = if well_formed { serde_json::from_value(value.clone()).ok() } else { None };
        let Some(se) = se else {
            return Err(guard(format!("trust entry {seq} is malformed: expected {{entry, sigs}}{}", if seq == 0 { " for a root" } else { "" })));
        };
        if seq == 0 {
            let t = Trust::new_root(se).map_err(|e| guard(format!("trust root refused: {}", e.message())))?;
            if !self.opts.allow_trust_init {
                return Err(guard("no trust root is pinned, and this connection may not create one (use the setup link the server printed)"));
            }
            if t.dev && !self.opts.allow_dev_root {
                return Err(guard(
                    "a Hub takes no key that is only a file for someone who approves: `shadow trust init` uses a passkey, and `--key <file>` a security key",
                ));
            }
            return Ok(());
        }
        let Some(trust) = self.trust().await? else { return Err(guard("no trust root yet")) };
        if seq != trust.seq + 1 || se.entry.get("seq").and_then(Value::as_i64) != Some(seq) {
            return Err(guard(format!("trust entry {seq} does not follow {}", trust.seq)));
        }
        // A hub refuses to be replaced by a key it does not hold: its own records would stop verifying.
        // It holds two when it is moving to a hybrid key: the one it signs with, and that one.
        let next = self.next_hub();
        if se.entry.get("op").and_then(Value::as_str) == Some("hub")
            && let Some(hub) = self.hub()
            && se.entry.get("key").and_then(Value::as_str) != Some(hub.public.as_str())
            && !next.as_ref().is_some_and(|n| se.entry.get("key").and_then(Value::as_str) == Some(n.public.as_str()))
        {
            return Err(guard(format!(
                "this hub's key is {}; a trust entry naming {} would make every record it writes unreadable. Move the bucket to the new hub first",
                hub.public,
                se.entry.get("key").and_then(Value::as_str).unwrap_or("no key")
            )));
        }
        trust::refuse_over(self.inner.as_ref(), &se.entry).await.map_err(|e| guard(e.message()))?;
        let root = self.pinned_root();
        let mut copy = Trust::load(self.inner.as_ref(), root.as_deref()).await.map_err(|e| guard(e.message()))?.ok_or_else(|| guard("no trust root yet"))?;
        copy.land(se, self.now()).map_err(|e| guard(e.message()))?;
        // Whatever a rule asks of later changes, it also approves what its environment serves now: that has to be what
        // the people who signed it saw.
        if let Some(env) = copy.log.last().and_then(|l| l.entry.get("env")).and_then(Value::as_str)
            && let Some(rule) = copy.rule(env)
            && let Some(cur) = self.inner.get(&format!("refs/env/{env}")).await?
            && let Ok(rec) = serde_json::from_str::<EnvRecord>(&cur.body)
            && check_vouched_for(&copy, &EnvRule { approve: "always".into(), ..rule.clone() }, &rec).is_err()
        {
            return Err(guard(format!("{env} serves something else now than what this rule approves: ask for the rule again")));
        }
        Ok(())
    }

    async fn check_env(&self, env: &str, old: Option<&EnvRecord>, next: &EnvRecord) -> R<()> {
        let trust = self.trust().await?;
        let mut cb = self.cb.lock().await;
        verify_record_sig(&cb, trust.as_deref(), next).await.map_err(|why| guard(format!("record signature: {why}")))?;
        match old {
            Some(old) => {
                if next.seq != old.seq + 1 {
                    return Err(guard(format!("record seq {} does not follow {}", next.seq, old.seq)));
                }
                if !next.prev.as_deref().is_some_and(|p| record_hash_is(p, old)) {
                    return Err(guard("record does not chain to the one it replaces"));
                }
            }
            None => {
                if next.seq != 0 || next.prev.is_some() {
                    return Err(guard("a new environment starts at seq 0"));
                }
            }
        }
        let Some(trust) = trust else { return Ok(()) };
        if next.v == 2
            && let Some(kid) = &next.key_id
        {
            trust.may_sign(kid, env).map_err(guard)?;
        }
        let Some(rule) = trust.rule(env) else { return Ok(()) };
        if next.v != 2 {
            return Err(guard(format!("changes to {env} need approvals, so its record must carry them (v2)")));
        }
        let Some(old) = old else {
            if next.ns.is_some() || !next.entries.is_empty() {
                return Err(guard(format!("changes to {env} need approvals, so it starts empty and its first promote waits for them")));
            }
            return Ok(());
        };
        check_history(old, next)?;
        let need = approval_needed_for(&mut cb, &trust, rule, old, &NextView::of(next)).await.map_err(|e| guard(e.message()))?;
        drop(cb);
        if !need.needed {
            let a = serde_json::to_value(&next.approvals).unwrap_or(Value::Null);
            let c = serde_json::to_value(&need.carry).unwrap_or(Value::Null);
            if canonical(&a) != canonical(&c) {
                return Err(guard("approvals cannot change without a change to approve"));
            }
            return Ok(());
        }
        // Who asked comes from the stored request, which the Hub stamped, never from the approver's own payload.
        let mut responsible: IndexMap<String, Option<String>> = IndexMap::new();
        for a in next.approvals.as_deref().unwrap_or(&[]) {
            let Some(id) = a.payload.get("request").and_then(Value::as_str) else { continue };
            if responsible.contains_key(id) {
                continue;
            }
            // What someone rejected isn't carried out, whatever approvals it has.
            comments::refuse_over(self.inner.as_ref(), &About::promotion(env, id)).await.map_err(|e| guard(e.message()))?;
            let req = match self.inner.get(&format!("pending/{env}/{id}")).await {
                Ok(Some(o)) => serde_json::from_str::<PendingRequest>(&o.body).ok(),
                _ => None,
            };
            match req {
                Some(r) => {
                    responsible.insert(id.into(), r.responsible);
                }
                None if self.opts.stamps => {
                    responsible.insert(id.into(), None);
                }
                None => {}
            }
        }
        let prev = record_hash(old);
        let cover = approvals_cover(
            &trust,
            rule,
            &Served { env, ns: next.ns.as_deref(), entries: &next.entries, config: &next.config },
            next.approvals.as_deref(),
            &CoverOpts {
                now: Some(self.now()),
                prev: Some(&prev),
                min: Some(need.min),
                not_initiator: need.not_initiator,
                fresh: true,
                responsible: Some(&responsible),
                also_not: None,
            },
        );
        if !cover.ok {
            return Err(guard(format!(
                "this change to {env} needs {} ({}); it carries {}{}",
                count(need.min, "human approval"),
                need.reasons.join("; "),
                cover.humans.len(),
                if cover.problems.is_empty() { String::new() } else { format!(": {}", cover.problems.join("; ")) }
            )));
        }
        Ok(())
    }
}

/// On strict environments the rollback window only moves the way promote and rollback move it.
fn check_history(old: &EnvRecord, next: &EnvRecord) -> R<()> {
    let v = |x: &dyn erased::Ser| x.value();
    let n = old.history.len();
    // The last `len` items of a list, padded with nulls in front to `len`.
    fn al(h: &Value, len: usize) -> Vec<Value> {
        let h = h.as_array().cloned().unwrap_or_default();
        let eh: Vec<Value> = h[h.len().saturating_sub(len)..].to_vec();
        let mut out = vec![Value::Null; len - eh.len()];
        out.extend(eh);
        out
    }
    fn tail(mut v: Vec<Value>, max: usize) -> Vec<Value> {
        if v.len() > max {
            v.drain(..v.len() - max);
        }
        v
    }
    let same = |a: &Value, b: &Value| canonical(a) == canonical(b);
    let arr = |v: Vec<Value>| Value::Array(v);
    let (oh, nh) = (v(&old.history), v(&next.history));
    let (oe, ne) = (v(&old.entry_history), v(&next.entry_history));
    let (oa, na) = (v(&old.approval_history), v(&next.approval_history));
    let nl = next.history.len();
    let kept = same(&nh, &oh) && same(&arr(al(&ne, nl)), &arr(al(&oe, n))) && same(&arr(al(&na, nl)), &arr(al(&oa, n)));
    let pushed = old.ns.is_some()
        && same(&nh, &arr(tail(old.history.iter().cloned().chain(old.ns.clone()).map(Value::String).collect(), 10)))
        && same(&arr(al(&ne, nl)), &arr(tail(al(&oe, n).into_iter().chain([v(&old.entries)]).collect(), 10)))
        && same(&arr(al(&na, nl)), &arr(tail(al(&oa, n).into_iter().chain([v(&old.approvals)]).collect(), 10)));
    // A rollback to the version at `nl` keeps what came before it.
    let popped = nl < n
        && same(&nh, &arr(old.history[..nl].iter().cloned().map(Value::String).collect()))
        && same(&arr(al(&ne, nl)), &arr(al(&oe, n)[..nl].to_vec()))
        && same(&arr(al(&na, nl)), &arr(al(&oa, n)[..nl].to_vec()));
    if !kept && !pushed && !popped {
        return Err(guard("the rollback window can only grow by the version being replaced, or shrink by a rollback"));
    }
    // People are offered these to go forward to, so each must be one this environment served.
    if let Some(h) = next.rolled_back.iter().find(|h| !old.rolled_back.contains(h) && !old.history.contains(h) && old.ns.as_ref() != Some(h)) {
        return Err(guard(format!("the record says it was rolled back from {}, which it did not serve", shadow_core::short_hash(h))));
    }
    Ok(())
}

mod erased {
    pub trait Ser {
        fn value(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn value(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
        }
    }
}

#[async_trait]
impl ObjectStore for GuardedStore {
    async fn get(&self, key: &str) -> R<Option<StoredObject>> {
        check_name(key, false)?;
        let (env, entry) = (key.strip_prefix("refs/env/"), parse_trust_key(key));
        let known = env.and_then(|env| self.high(env));
        let seen = entry.map(|_| self.seen()).unwrap_or_default();
        let o = self.inner.get(key).await?;
        if let (Some(o), Some(env)) = (&o, env) {
            self.check_read(env, &o.body, known)?;
        }
        // Everyone who reads the trust log through the hub gets the log the hub has seen, or an error.
        if let Some(seq) = entry
            && let Some(was) = seen.get(seq as usize)
        {
            let entry = o.as_ref().and_then(|o| serde_json::from_str::<Value>(&o.body).ok()).map(|v| v["entry"].clone());
            if !entry.as_ref().is_some_and(|e| hashes_to(was, e)) {
                return Err(guard(match entry {
                    None => format!(
                        "the trust log was rolled back outside the hub: it ends at entry {}, but this hub has seen entry {}. Restore trust/{seq:06} from a backup",
                        seq - 1,
                        seen.len() - 1
                    ),
                    Some(_) => format!("trust entry {seq} was replaced outside the hub; refusing the store's trust log"),
                }));
            }
        }
        Ok(o)
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> R<bool> {
        self.put_if_absent_as(key, body, None).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> R<Option<String>> {
        self.put_if_match_as(key, body, etag, None).await
    }
    /// Code goes to the store in one go, all of it checked before any of it is written: a merge
    /// makes every caller of what it changes anew, thousands at times, and a write of its own for
    /// each is a wait for each.
    async fn put_many(&self, items: &[(String, String)]) -> R<Vec<bool>> {
        let addressed = |key: &str| ADDRESSED.iter().any(|(prefix, _)| key.starts_with(prefix));
        let (code, rest): (Vec<usize>, Vec<usize>) = (0..items.len()).partition(|i| addressed(&items[*i].0));
        let mut together = Vec::with_capacity(code.len());
        for i in &code {
            let (key, body) = &items[*i];
            self.check(key, body, None, true, None).await?;
            together.push((key.clone(), body.clone()));
        }
        let mut out = vec![false; items.len()];
        for (i, written) in code.into_iter().zip(self.inner.put_many(&together).await?) {
            if written {
                self.landed(&items[i].0, &items[i].1);
            }
            out[i] = written;
        }
        for i in rest {
            out[i] = self.put_if_absent(&items[i].0, &items[i].1).await?;
        }
        Ok(out)
    }
    async fn list(&self, prefix: &str) -> R<Vec<String>> {
        check_name(prefix, true)?;
        self.inner.list(prefix).await
    }
    async fn describe(&self) -> R<StoreInfo> {
        Ok(StoreInfo {
            guarded: true,
            trust_root: self.pinned_root(),
            url: None,
            hub_key: self.hub().map(|h| h.public.clone()),
            next_hub_key: self.next_hub().map(|h| h.public.clone()),
        })
    }
    /// Only app data can be deleted: event logs and files (shadow gc). And the pointer of an
    /// environment that isn't strict, and those of a branch that isn't `main`, which the hub's own
    /// calls remove (clients never delete through the store API).
    async fn delete(&self, key: &str) -> R<bool> {
        static DEL: OnceLock<Regex> = OnceLock::new();
        check_name(key, false)?;
        if let Some(env) = key.strip_prefix("refs/env/") {
            return self.delete_pointer(env).await;
        }
        let branch = ["refs/ns/", "refs/docs/", GONE_REF].iter().find_map(|p| key.strip_prefix(p));
        let data = || re(&DEL, r"^data/[^/]+/(blobs/|filemeta/|events/)").is_match(key);
        if !branch.map_or_else(data, |b| b != "main") {
            return Err(guard(format!("{key}: only event logs and stored files (data/<env>/events, blobs, filemeta) can be deleted")));
        }
        let ok = self.inner.delete(key).await?;
        if ok && let Some(f) = &self.opts.on_write {
            f(key);
        }
        Ok(ok)
    }
}

/// Merge requests (shadow_deploy::requests): the counter only goes up; a request keeps its
/// number, kind, branches, author, the person who opened it and its revisions, moves only
/// open -> closed -> open or open -> merged, and is never changed once merged; a comment
/// (shadow_deploy::comments) is written once.
fn check_request(key: &str, value: &Value, cur: Option<&StoredObject>, create_only: bool) -> R<()> {
    if key == "requests/seq" {
        let Some(n) = value.as_u64() else { return Err(guard("requests/seq: expected a number")) };
        let old = cur.and_then(|c| c.body.trim().parse::<u64>().ok()).unwrap_or(0);
        if cur.is_some() && n <= old {
            return Err(guard("requests/seq only goes up"));
        }
        return Ok(());
    }
    if comments::place(key).is_some() {
        if !create_only {
            return Err(guard(format!("{key}: comments are written once")));
        }
        let c: Comment = serde_json::from_value(value.clone()).map_err(|e| guard(format!("{key}: not a comment: {e}")))?;
        return c.problem().map_or(Ok(()), |why| Err(guard(format!("{key}: {why}"))));
    }
    let Some(n) = requests::number_of_key(key) else { return Err(guard(format!("bad request key {key}"))) };
    let r: Request = serde_json::from_value(value.clone()).map_err(|e| guard(format!("{key}: not a request: {e}")))?;
    let ok_shape = r.n == n
        && r.kind == "merge"
        && matches!(r.state.as_str(), "open" | "merged" | "closed")
        && !r.title.trim().is_empty()
        && r.title.chars().count() <= requests::MAX_TITLE
        && r.description.chars().count() <= requests::MAX_TEXT
        && !r.revisions.is_empty()
        && r.source != r.target
        && (r.state == "merged") == r.merged.is_some()
        && (r.state == "closed") == r.closed.is_some();
    if !ok_shape {
        return Err(guard(format!("{key}: not a well-formed request")));
    }
    let Some(cur) = cur else {
        if r.state != "open" || r.revisions.len() != 1 || !r.looks_good.is_empty() || !r.asks.is_empty() {
            return Err(guard(format!("{key}: a new request is open, with one revision and no marks")));
        }
        return Ok(());
    };
    let old: Request = serde_json::from_str(&cur.body).map_err(|_| guard(format!("{key}: the request there is unreadable")))?;
    if old.state == "merged" {
        return Err(guard(format!("request #{n} is merged")));
    }
    let same = r.n == old.n
        && r.kind == old.kind
        && r.author == old.author
        && r.responsible == old.responsible
        && r.source == old.source
        && r.target == old.target
        && r.created == old.created;
    // An older client leaves the patch out when it writes a record back, and the docs and who
    // answers for the revision, which `stamped` puts back.
    let kept = |r: &Revision, old: &Revision| {
        let docs = r.docs.clone().or_else(|| old.docs.clone());
        let r = Revision { responsible: old.responsible.clone(), docs, ..r.clone() };
        r == *old || r == Revision { patch: None, ..old.clone() }
    };
    if !same || r.revisions.len() < old.revisions.len() || !r.revisions.iter().zip(&old.revisions).all(|(r, old)| kept(r, old)) {
        return Err(guard(format!("request #{n}: who opened it, its branches and its revisions don't change")));
    }
    let moves = matches!(
        (old.state.as_str(), r.state.as_str()),
        ("open", "open") | ("open", "closed") | ("closed", "open") | ("open", "merged") | ("closed", "closed")
    );
    if !moves {
        return Err(guard(format!("request #{n} can't go from {} to {}", old.state, r.state)));
    }
    Ok(())
}
