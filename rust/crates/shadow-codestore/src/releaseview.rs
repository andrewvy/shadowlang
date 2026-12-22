//! Releases that wait for a person to sign them, in a registry (`/v1/releases/*`):
//!
//! - `POST /v1/releases/propose {release, objects}`: keep a release that someone made and may not
//!   publish (an agent, with its project's token). One record per version, replaced by the next.
//! - `GET /v1/releases/pending`: what waits, in the orgs the caller publishes for.
//! - `POST /v1/releases/review {name, version, passkeys}`: check it as an installer would, say what
//!   it changes, and make the challenge for one of these passkeys.
//! - `POST /v1/releases/approve {name, version, assertion}`: publish it with that signature.
//! - `POST /v1/releases/withdraw {name, version}`: forget it.
//!
//! A review takes the word of its caller for whose passkeys these are, so the program that keeps
//! people's passkeys (Shadow Hub) asks for reviews itself and lets nobody else.
//!
//! Proposals may hold code of private projects. The store API neither lists nor reads them.

use crate::service::{Body, Fail, ProjectService, R, TokenRecord, err, get_options, json_res, store_fail};
use crate::tenancy::PUBLISH;
use hyper::Response;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_codebase::Codebase;
use shadow_core::StoredObject;
use shadow_core::hash::hash_of;
use shadow_deploy::webauthn::{Assertion, WebAuthnCredential, known_credential};
use shadow_libs::{NS_RELEASE, Proposal, Registry, Release, check_lib_name, check_version, publish_signed, release_by_passkeys, signed_with_passkey};
use shadow_store::{MemoryStore, ObjectStore, StoreError};
use std::sync::Arc;

/// Where proposals are kept: `pendingreleases/<org>/<name>/<version>`.
const PENDING: &str = "pendingreleases/";
/// How many versions of one library may wait at once.
const MOST_WAITING: usize = 20;

pub(crate) fn is_pending(key: &str) -> bool {
    key.starts_with(PENDING)
}

/// Whose libraries a registry holds.
#[derive(Clone, Debug)]
pub enum RegistryOf {
    Everyone,
    Org(String),
}

#[derive(Serialize, Deserialize)]
struct Waiting {
    by: String,
    at: String,
    #[serde(flatten)]
    proposal: Proposal,
}

/// The registry with a proposal's objects beside its own, to check the proposal in. Writes (a
/// check makes none that matter) stay in memory.
struct Beside {
    registry: Arc<dyn ObjectStore>,
    more: MemoryStore,
}

#[async_trait::async_trait]
impl ObjectStore for Beside {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>, StoreError> {
        match self.more.get(key).await? {
            Some(o) => Ok(Some(o)),
            None => self.registry.get(key).await,
        }
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool, StoreError> {
        self.more.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>, StoreError> {
        self.more.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.registry.list(prefix).await
    }
}

fn parse<T: serde::de::DeserializeOwned>(v: Value, what: &str) -> R<T> {
    serde_json::from_value(v).map_err(|e| err("usage", format!("bad {what}: {e}")))
}

/// The library and version a call names, when its caller publishes for the library's org and this
/// registry holds that org's libraries.
fn named(of: &RegistryOf, tok: &TokenRecord, name: &str, version: &str) -> R<String> {
    check_lib_name(name)?;
    check_version(version)?;
    let org = name.split('/').next().unwrap_or_default();
    if let RegistryOf::Org(o) = of
        && o != org
    {
        return Err(err("guard", format!("{o}'s registry holds only {o}/ libraries")));
    }
    if !tok.has(&format!("{PUBLISH}{org}")) {
        return Err(err("guard", format!("only members of {org}, and its projects' tokens, can propose or publish {org}/ libraries")));
    }
    Ok(format!("{PENDING}{name}/{version}"))
}

pub(crate) async fn handle(svc: &ProjectService, of: &RegistryOf, tok: &TokenRecord, method: &str, p: &str, body: &str) -> R<Option<Response<Body>>> {
    let what = p.strip_prefix("/v1/releases/").unwrap_or_default();
    if method == "GET" && what == "pending" {
        return pending(svc, of, tok).await.map(Some);
    }
    if method != "POST" || !["propose", "review", "approve", "withdraw"].contains(&what) {
        return Ok(None);
    }
    if !svc.leader() {
        return Err(err("unavailable", crate::coherent::UNAVAILABLE));
    }
    let b: Value = serde_json::from_str(body).map_err(|e| err("usage", e.to_string()))?;
    if what == "propose" {
        return propose(svc, of, tok, b).await.map(Some);
    }
    let text = |k: &str| b[k].as_str().unwrap_or_default().to_string();
    let (name, version) = (text("name"), text("version"));
    let key = named(of, tok, &name, &version)?;
    let store = svc.objects();
    let Some(kept) = store.get(&key).await.map_err(store_fail)? else {
        return Err(err("missing", format!("{name} {version} isn't waiting for an approval")));
    };
    if what == "withdraw" {
        store.delete(&key).await.map_err(store_fail)?;
        svc.say(&format!("{} withdrew the proposed release {name} {version}", tok.responsible()));
        return Ok(Some(json_res(200, &json!({ "ok": true }))));
    }
    if !tok.principal.starts_with("human:") {
        return Err(err("guard", "only a signed-in person approves a release"));
    }
    let waiting: Waiting = serde_json::from_str(&kept.body).map_err(|e| err("internal", format!("{key}: {e}")))?;
    if what == "review" {
        return review(svc, tok, waiting, b["passkeys"].clone()).await.map(Some);
    }
    let a: Assertion = parse(b["assertion"].clone(), "assertion")?;
    let release = svc.answered(&a, NS_RELEASE, |seen| seen["key"] == json!(key) && seen["who"] == json!(tok.principal))?;
    // What was signed must still be what waits: a proposal can be replaced while its page is open.
    if release["ns"] != waiting.proposal.release["ns"] || unsigned(&release) != unsigned(&waiting.proposal.release) {
        return Err(err("stale", "the proposed release changed while the page was open; reload it"));
    }
    let registry = Registry::new(svc.guarded_store(), "this registry");
    let hash = publish_signed(&registry, &signed_with_passkey(&release, &a), &waiting.proposal.objects).await?;
    store.delete(&key).await.map_err(store_fail)?;
    svc.say(&format!("{} published {name} {version} ({hash}), proposed by {}", tok.responsible(), waiting.by));
    Ok(Some(json_res(200, &json!({ "ok": true, "name": name, "version": version, "release": hash }))))
}

/// A release's record without who publishes it.
fn unsigned(release: &Value) -> String {
    let mut r = release.clone();
    if let Some(o) = r.as_object_mut() {
        o.retain(|k, _| k != "publisher" && k != "handoff");
    }
    hash_of(&r)
}

async fn pending(svc: &ProjectService, of: &RegistryOf, tok: &TokenRecord) -> R<Response<Body>> {
    let mut out = vec![];
    for key in svc.objects().list(PENDING).await.map_err(store_fail)? {
        if let Some((name, version)) = key[PENDING.len()..].rsplit_once('/')
            && named(of, tok, name, version).is_ok()
        {
            out.push(json!({ "name": name, "version": version }));
        }
    }
    Ok(json_res(200, &json!({ "pending": out })))
}

async fn propose(svc: &ProjectService, of: &RegistryOf, tok: &TokenRecord, b: Value) -> R<Response<Body>> {
    let proposal: Proposal = parse(b, "proposal")?;
    let r = Release(proposal.release.clone());
    let (name, version) = (r.name().to_string(), r.version().to_string());
    let key = named(of, tok, &name, &version)?;
    if r.0.get("publisher").is_some() || r.0.get("handoff").is_some() {
        return Err(err("usage", "a proposed release names no publisher: whoever approves it is the publisher"));
    }
    let store = svc.objects();
    if store.get(&format!("pkgs/{name}/versions/{version}")).await.map_err(store_fail)?.is_some() {
        return Err(err("exists", format!("{name} {version} is already published, and versions never change")));
    }
    let waiting = store.list(&format!("{PENDING}{name}/")).await.map_err(store_fail)?;
    if waiting.len() >= MOST_WAITING && !waiting.contains(&key) {
        return Err(err("limit", format!("{MOST_WAITING} releases of {name} wait for an approval already; withdraw some first")));
    }
    let guarded = svc.guarded_store();
    for (k, body) in &proposal.objects {
        // Only what a release points at, each named by its own content.
        if !["defs/", "ns/", "docs/", "docmaps/", "assets/", "releases/"].iter().any(|p| k.starts_with(p)) {
            return Err(err("guard", format!("{k}: a release holds code, docs and assets only")));
        }
        guarded.check(k, body, None, true, Some(tok.responsible())).await.map_err(store_fail)?;
    }
    let kept = json!(Waiting { by: tok.principal.clone(), at: shadow_deploy::util::iso_now(), proposal }).to_string();
    let was = store.get(&key).await.map_err(store_fail)?.map(|o| o.etag);
    if store.put_if_match(&key, &kept, was.as_deref()).await.map_err(store_fail)?.is_none() {
        return Err(err("conflict", format!("{name} {version} was proposed by someone else at the same moment; try again")));
    }
    svc.say(&format!("{} proposed the release {name} {version}", tok.responsible()));
    Ok(json_res(200, &json!({ "ok": true, "name": name, "version": version })))
}

/// The passkeys a person has, as their Hub keeps them: an id and the public key it registered with.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeldPasskey {
    credential_id: String,
    public_key: String,
}

async fn review(svc: &ProjectService, tok: &TokenRecord, w: Waiting, passkeys: Value) -> R<Response<Body>> {
    let held: Vec<HeldPasskey> = parse(passkeys, "passkeys")?;
    let mut mine: Vec<WebAuthnCredential> = vec![];
    for k in held {
        let cose = shadow_deploy::util::b64_decode_lenient(&k.public_key);
        mine.push(known_credential(&k.credential_id, &cose, &svc.rp_id(), &svc.origins()).map_err(|e| err("usage", format!("bad passkey: {e}")))?);
    }
    let release = &w.proposal.release;
    let r = Release(release.clone());
    let more = MemoryStore::new();
    for (k, b) in &w.proposal.objects {
        more.put_if_absent(k, b).await.map_err(store_fail)?;
    }
    let beside: Arc<dyn ObjectStore> = Arc::new(Beside { registry: svc.objects(), more });
    let seen = shadow_libs::review_proposal(&Registry::new(beside.clone(), "this registry"), release).await?;
    let notes = match r.notes() {
        Some(h) => notes_of(Codebase::new(beside).get_doc(h).await?),
        None => Value::Null,
    };
    let (diff, performs) = (seen.diff, seen.verified.footprint);
    let mut out = json!({
        "name": r.name(), "version": r.version(), "by": w.by, "at": w.at, "summary": r.summary(), "notes": notes,
        "follows": seen.previous.map(|(v, _)| v), "exports": r.exports().len(), "performs": performs, "newEffects": diff.footprint.added,
        "added": diff.added, "removed": diff.removed, "retyped": diff.retyped, "changed": diff.reimplemented,
        "uses": r.deps().into_iter().map(|(alias, (name, version, _))| json!({ "alias": alias, "name": name, "version": version })).collect::<Vec<_>>(),
    });
    match Registry::new(svc.objects(), "this registry").may_sign(r.name(), &mine).await {
        Ok((usable, _)) if usable.is_empty() => out["problem"] = json!("You have no passkey to sign it with."),
        Ok((usable, handoff)) => {
            let ids: Vec<String> = usable.iter().map(|c| c.credential_id.clone()).collect();
            let payload = release_by_passkeys(release, &mine, handoff);
            let key = format!("{PENDING}{}/{}", r.name(), r.version());
            let challenge = svc.issue(payload, NS_RELEASE, json!({ "key": key, "who": tok.principal }));
            out["request"] = get_options(&svc.rp_id(), &challenge, &ids);
        }
        Err(e) => out["problem"] = json!(explained(&e)),
    }
    Ok(json_res(200, &out))
}

/// Release notes as the Hub's pages take docs: blocks, with the names that they mention as text.
fn notes_of(doc: shadow_codebase::DocObj) -> Value {
    let named = |i: usize| shadow_docs::Resolved { name: doc.part.links.get(i).map(|l| l.name.clone()).unwrap_or_default(), ..Default::default() };
    shadow_docs::flat(&shadow_docs::parse(&doc.part.md), &named)
}

fn explained(e: &Fail) -> String {
    let help: Vec<&str> = e.help.iter().map(|h| h.message.as_str()).collect();
    if help.is_empty() { e.message() } else { format!("{}: {}", e.message(), help.join("; ")) }
}
