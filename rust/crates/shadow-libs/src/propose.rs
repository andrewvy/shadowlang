//! Releases that wait for a person: whoever wrote the library proposes one, with everything in it
//! that the registry lacks, and a person who may publish it signs it with a passkey.
//!
//! A proposal is one record. Nothing of it is in the registry proper, where anyone could read it,
//! until it is signed.

use crate::manage::{Draft, DraftOptions, check_free, check_step, draft_release, explain_own_code, get_json, name_docs};
use crate::*;

pub struct ProposeOptions<'a> {
    pub branch: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub registry: &'a Registry,
    pub notes: Option<String>,
}

/// A release without its publisher, and the store objects to publish with it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Proposal {
    pub release: Value,
    pub objects: BTreeMap<String, String>,
}

pub struct ProposeResult {
    pub proposal: Proposal,
    pub verified: Verified,
    pub diff: ApiDiff,
    pub previous: Option<(String, String)>,
    pub undocumented: Vec<String>,
    pub readme: bool,
}

/// Make a release of a branch for a person to sign: everything `publish_library` checks, without
/// a key and without writing to the registry.
pub async fn propose_library(cb: &mut Codebase, o: ProposeOptions<'_>) -> Result<ProposeResult> {
    check_free(o.registry, o.name, o.version).await?;
    let draft = DraftOptions { branch: o.branch, name: o.name, version: o.version, registry: o.registry, time: None, notes: o.notes };
    let Draft { release, previous, before, undocumented, readme, named } = draft_release(cb, &draft).await?;
    let verified = verify_unsigned(cb, &release).await.map_err(|e| explain_own_code(e, o.name, o.version))?;
    let diff = check_step(cb, before.as_ref(), &verified).await?;
    let mut keys = BTreeSet::new();
    let r = Release(release.clone());
    record_objects(cb, r.clone(), &mut keys).await?;
    // What a dependency brings is in the registry already, when the dependency is.
    for (_, (_, _, dep)) in r.deps() {
        if o.registry.store.get(&format!("releases/{dep}")).await.map_err(store_err)?.is_some() {
            let mut theirs = BTreeSet::new();
            release_objects(cb, dep, &mut theirs).await?;
            keys.retain(|k| !theirs.contains(k));
        }
    }
    let objects = bodies_of(cb.store.clone(), keys).await?.into_iter().collect();
    if !named {
        name_docs(cb, o.branch, o.name).await?;
    }
    Ok(ProposeResult { proposal: Proposal { release, objects }, verified, diff, previous, undocumented, readme })
}

/// What a person is asked to sign.
pub struct Reviewed {
    pub verified: Verified,
    pub diff: ApiDiff,
    /// (version, release hash) of the release it follows.
    pub previous: Option<(String, String)>,
}

/// Check a proposal as an installer would and against the newest release in the registry. `reg`
/// reads the proposal's objects as well as the registry's own.
pub async fn review_proposal(reg: &Registry, release: &Value) -> Result<Reviewed> {
    let r = Release(release.clone());
    check_free(reg, r.name(), r.version()).await?;
    let previous = check_newest(reg, release).await?;
    let mut cb = Codebase::new(reg.store.clone());
    let verified = verify_unsigned(&mut cb, release).await?;
    let before = match &previous {
        Some((_, h)) => Some(verified_before(&mut cb, h).await?),
        None => None,
    };
    let diff = check_step(&mut cb, before.as_ref(), &verified).await?;
    Ok(Reviewed { verified, diff, previous })
}

/// The newest release of a library, which must be the one `release` follows.
pub async fn check_newest(reg: &Registry, release: &Value) -> Result<Option<(String, String)>> {
    let r = Release(release.clone());
    let newest = match reg.versions(r.name()).await?.last() {
        Some(v) => {
            let h = get_json(reg.store.as_ref(), &format!("pkgs/{}/versions/{v}", r.name())).await?;
            Some((v.clone(), h.and_then(|h| h.as_str().map(str::to_string)).unwrap_or_default()))
        }
        None => None,
    };
    if release["previous"].as_str() != newest.as_ref().map(|(_, h)| h.as_str()) {
        return Err(lib_error(
            "S0905",
            match &newest {
                Some((v, _)) => format!("{} {} does not follow {v}, the newest release", r.name(), r.version()),
                None => format!("{} {} follows a release that this registry does not have", r.name(), r.version()),
            },
            &["make the release again from the newest one"],
            &[],
        ));
    }
    Ok(newest)
}

/// Refuse a signed release that doesn't come next: it follows the newest release, and its publisher
/// is that one's or was handed the library by it. A key that handed a library over is done with it.
pub async fn check_continues(reg: &Registry, signed: &Value) -> Result<()> {
    let r = Release(signed["release"].clone());
    let Some((v, h)) = check_newest(reg, &r.0).await? else { return Ok(()) };
    let newest = load_release(reg.store.as_ref(), &h).await?;
    if !follows(signed, &newest) {
        let now = Release(newest["release"].clone()).publisher();
        return Err(lib_error("S0902", format!("{} {v} was published by {now}, and nothing hands the library to {}", r.name(), r.publisher()), &[], &[]));
    }
    Ok(())
}

/// Write a release that a person signed into a registry: what it points at, the record, then the
/// version. The version is written last and once, so it never names a release that isn't there.
pub async fn publish_signed(reg: &Registry, signed: &Value, objects: &BTreeMap<String, String>) -> Result<String> {
    let release = &signed["release"];
    let r = Release(release.clone());
    check_release_signature(signed).map_err(|e| lib_error("S0902", format!("{} {}: {e}", r.name(), r.version()), &[], &[]))?;
    check_continues(reg, signed).await?;
    if let Some(now) = reg.owner(r.name()).await?
        && !handed_over(reg.store.as_ref(), signed, &now).await
    {
        return Err(lib_error("S0902", format!("{} belongs to {now}, and no handoff from it leads to {}", r.name(), r.publisher()), &[], &[]));
    }
    let hash = r.hash();
    let mut items: Vec<(String, String)> = objects.iter().map(|(k, b)| (k.clone(), b.clone())).collect();
    items.push((format!("releases/{hash}"), signed.to_string()));
    put_objects(reg.store.as_ref(), &items).await?;
    let put = |key: String, body: Value| async move { reg.store.put_if_absent(&key, &body.to_string()).await.map_err(store_err) };
    put(format!("pkgs/{}/owner", r.name()), json!(r.publisher())).await?;
    if !put(format!("pkgs/{}/versions/{}", r.name(), r.version()), json!(hash)).await? {
        return Err(lib_error("S0905", format!("{} {} was published by someone else at the same moment", r.name(), r.version()), &[], &[]));
    }
    Ok(hash)
}
