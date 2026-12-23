//! Registries, publishing, and adding, upgrading, removing and verifying pinned
//! libraries, for `shadow lib`.

use crate::names::text_at;
use crate::*;
use shadow_deploy::keys::Sign;
use shadow_deploy::look::Look;

static VERSION: OnceLock<Regex> = OnceLock::new();

fn version_re() -> &'static Regex {
    VERSION.get_or_init(|| re(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$"))
}

/// Where the project publishes its own libraries: `shadowlang/db` and the others.
pub const PUBLIC_REGISTRY: &str = "https://shadowlang-hub.fly.dev/r/public";

/// The registry that a library comes from when none is set. Only the project's own have one: what
/// is published there under another name may be anyone's. std is built by the toolchain.
pub fn default_registry(name: &str) -> Option<&'static str> {
    (name.starts_with("shadowlang/") && name != STD_NAME).then_some(PUBLIC_REGISTRY)
}

/// A Shadow Hub registry address, `https://hub.example/r/<org>`: the Hub's address and the
/// registry's name (`public`, or an org).
pub fn hub_registry(address: &str) -> Option<(String, String)> {
    let c = re(r"^(https?://[^/]+(?:/[^/]+)*?)/r/([a-z0-9][a-z0-9-]*)/?$").captures(address)?;
    Some((c[1].to_string(), c[2].to_string()))
}

/// Where to look for a library on a Hub, best first: its owner's org registry (org names are
/// unique on a Hub, so nobody else can publish there), then the public one, then the one
/// configured. Other registries are looked up as they are.
pub fn registry_candidates(configured: &str, name: &str) -> Vec<String> {
    let Some((hub, _)) = hub_registry(configured) else { return vec![configured.to_string()] };
    let owner = name.split('/').next().unwrap_or_default();
    let mut out: Vec<String> = vec![];
    for c in [format!("{hub}/r/{owner}"), format!("{hub}/r/public"), configured.trim_end_matches('/').to_string()] {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

pub fn check_version(v: &str) -> Result<()> {
    if version_re().is_match(v) {
        Ok(())
    } else {
        Err(lib_error("S0905", format!("`{v}` is not a version number"), &["versions are MAJOR.MINOR.PATCH, such as `1.2.0`"], &[]))
    }
}

pub fn parse_version(v: &str) -> Result<[u64; 3]> {
    let Some(m) = version_re().captures(v) else { return Err(lib_error("S0905", format!("`{v}` is not a version number"), &[], &[])) };
    let n = |i: usize| m[i].parse::<u64>().unwrap_or(u64::MAX);
    Ok([n(1), n(2), n(3)])
}

pub fn compare_versions(a: &str, b: &str) -> Result<std::cmp::Ordering> {
    Ok(parse_version(a)?.cmp(&parse_version(b)?))
}

/// Opens the registry at an address, if it can.
type Open = dyn Fn(&str) -> Option<Registry> + Send + Sync;

/// A library registry: releases and the objects they need, under `pkgs/<owner>/<name>/`.
#[derive(Clone)]
pub struct Registry {
    pub store: Arc<dyn ObjectStore>,
    pub r#where: String,
    open: Option<Arc<Open>>,
}

pub(crate) async fn get_json(store: &dyn ObjectStore, key: &str) -> Result<Option<Value>> {
    Ok(store.get(key).await.map_err(store_err)?.and_then(|o| serde_json::from_str(&o.body).ok()))
}

impl Registry {
    pub fn new(store: Arc<dyn ObjectStore>, r#where: impl Into<String>) -> Registry {
        Registry { store, r#where: r#where.into(), open: None }
    }

    /// With a way to open the other registries of its Hub, where a library or what it needs may be.
    pub fn opening(self, open: impl Fn(&str) -> Option<Registry> + Send + Sync + 'static) -> Registry {
        Registry { open: Some(Arc::new(open)), ..self }
    }

    /// The registries to look for `name` in, best first: this one, and the others of its Hub.
    pub(crate) fn homes(&self, name: &str) -> Vec<Registry> {
        let this = self.r#where.trim_end_matches('/');
        let at = |url: &String| if url == this { Some(self.clone()) } else { self.open.as_ref()?(url) };
        registry_candidates(this, name).iter().filter_map(at).collect()
    }

    /// The registry to install `name` from: on a Hub, the first of its owner's registry, the public
    /// one and this one that has it.
    pub async fn home_of(&self, name: &str) -> Registry {
        let mut homes = self.homes(name);
        let last = homes.pop();
        for reg in homes {
            if reg.versions(name).await.is_ok_and(|v| !v.is_empty()) {
                return reg;
            }
        }
        last.unwrap_or_else(|| self.clone())
    }

    pub async fn versions(&self, name: &str) -> Result<Vec<String>> {
        let prefix = format!("pkgs/{name}/versions/");
        let mut v: Vec<String> = self
            .store
            .list(&prefix)
            .await
            .map_err(store_err)?
            .into_iter()
            .map(|k| k[prefix.len()..].to_string())
            .filter(|v| version_re().is_match(v))
            .collect();
        v.sort_by(|a, b| compare_versions(a, b).unwrap_or(std::cmp::Ordering::Equal));
        Ok(v)
    }

    pub async fn names(&self) -> Result<Vec<String>> {
        let r = re(r"^pkgs/([^/]+/[^/]+)/");
        let mut out = BTreeSet::new();
        for k in self.store.list("pkgs/").await.map_err(store_err)? {
            if let Some(m) = r.captures(&k) {
                out.insert(m[1].to_string());
            }
        }
        let mut v: Vec<String> = out.into_iter().collect();
        v.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        Ok(v)
    }

    /// A version's release hash; the newest version when none is given.
    pub async fn release_of(&self, name: &str, version: Option<&str>) -> Result<(String, String)> {
        let versions = self.versions(name).await?;
        if versions.is_empty() {
            let all = self.names().await?;
            let last = name.rsplit('/').next().unwrap_or(name);
            let close: Vec<&String> = all.iter().filter(|n| n.split('/').nth(1) == Some(last) || n.contains(name)).collect();
            let help = match close.first() {
                Some(c) => format!("a library with a similar name exists: `{c}`"),
                None => "`shadow lib search` lists the libraries a registry has".into(),
            };
            return Err(lib_error("S0906", format!("no library `{name}` in the registry at {}", self.r#where), &[&help], &[]));
        }
        let v = version.map(str::to_string).unwrap_or_else(|| versions.last().cloned().unwrap_or_default());
        let Some(Value::String(h)) = get_json(self.store.as_ref(), &format!("pkgs/{name}/versions/{v}")).await? else {
            return Err(lib_error(
                "S0906",
                format!("`{name}` has no version {v} in the registry at {}", self.r#where),
                &[],
                &[&format!("versions: {}", versions.join(", "))],
            ));
        };
        Ok((v, h))
    }

    pub async fn owner(&self, name: &str) -> Result<Option<String>> {
        text_at(self.store.as_ref(), &format!("pkgs/{name}/owner")).await.map_err(store_err)
    }
}

// ---------- API differences and version numbers ----------

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Footprint {
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub added: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct ApiDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Same name, a different type (or, for a function, signature, labels or bounds).
    pub retyped: Vec<String>,
    /// Same type, new code.
    pub reimplemented: Vec<String>,
    pub footprint: Footprint,
}

fn api_of(d: &Def) -> String {
    let s = strip_names(&serde_json::to_value(d).unwrap_or(Value::Null));
    match d {
        Def::Fn(t) | Def::Test(t) => {
            let mut o = serde_json::Map::new();
            o.insert("sig".into(), s["sig"].clone());
            if let Some(tp) = s.get("tparams") {
                o.insert("tparams".into(), tp.clone());
            }
            if let Some(l) = &t.labels {
                let l = serde_json::to_value(l).unwrap_or(Value::Null);
                let mut lo = serde_json::Map::new();
                for k in ["params", "ret", "inside", "sinks", "flows", "later", "under"] {
                    if let Some(v) = l.get(k).filter(|v| !v.is_null()) {
                        lo.insert(k.into(), v.clone());
                    }
                }
                o.insert("labels".into(), Value::Object(lo));
            }
            if let Some(i) = s.get("impl") {
                o.insert("impl".into(), i.clone());
            }
            canonical(&Value::Object(o))
        }
        // Its migrations are code.
        Def::Table(_) => canonical(&json!({ "key": s["key"], "row": s["row"] })),
        _ => canonical(&s),
    }
}

pub async fn diff_api(cb: &mut Codebase, before: Option<&Verified>, after: &Verified) -> Result<ApiDiff> {
    let a = before.map(|b| b.release.exports()).unwrap_or_default();
    let b = after.release.exports();
    cb.preload(a.values().chain(b.values())).await?;
    let fb: Vec<String> = before.map(|b| b.footprint.clone()).unwrap_or_default();
    let mut out = ApiDiff {
        footprint: Footprint { added: after.footprint.iter().filter(|e| !fb.contains(e)).cloned().collect(), before: fb, after: after.footprint.clone() },
        ..Default::default()
    };
    let mut names: Vec<&String> = a.keys().chain(b.keys()).collect::<BTreeSet<_>>().into_iter().collect();
    names.sort_by(|x, y| shadow_core::hash::utf16_cmp(x, y));
    for n in names {
        match (a.get(n), b.get(n)) {
            (None, Some(_)) => out.added.push(n.clone()),
            (Some(_), None) => out.removed.push(n.clone()),
            (Some(x), Some(y)) if x != y => {
                if api_of(&cb.def(x)) == api_of(&cb.def(y)) {
                    out.reimplemented.push(n.clone())
                } else {
                    out.retyped.push(n.clone())
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// S0918: apps that use the release before have rows of the types its tables had then. If a table
/// has another row type now, its migrations must lead from the old one to it, unless the new one
/// says all there is to say ([`shadow_runtime::grown`]). An app could not add them itself.
fn check_rows_move(cb: &Codebase, before: &Verified, after: &Verified) -> Result<()> {
    use shadow_runtime::tables::{def_edges, row_tag};
    let name = after.release.name();
    for (made, old) in &before.tables {
        let Some((_, n)) = table_library(made).filter(|(lib, _)| *lib == name) else { continue };
        let Some(new) = after.tables.get(made) else { continue };
        let (was, now) = (cb.def(old), cb.def(new));
        let (Def::Table(was), Def::Table(now)) = (&*was, &*now) else { continue };
        let edges = def_edges(now);
        let mut reached = BTreeSet::from([row_tag(&was.row)]);
        while let Some(e) = edges.iter().find(|e| reached.contains(&e.from) && !reached.contains(&e.to)) {
            reached.insert(e.to.clone());
        }
        let find = |h: &str| cb.try_def(h);
        let grew = || shadow_runtime::grown::grown_edges(&find, &was.row, &now.row).is_some();
        if reached.contains(&row_tag(&now.row)) || grew() {
            continue;
        }
        let hint = shadow_runtime::tablecheck::free_if(&find, &was.row, &now.row);
        let row = match &was.row {
            shadow_core::ast::Type::Named { h, .. } => match cb.try_def(h).as_deref() {
                Some(Def::Type(t)) => (shadow_core::ast::plain_name(&t.name).to_string(), h.clone()),
                _ => ("Row".into(), h.clone()),
            },
            _ => ("Row".into(), String::new()),
        };
        let keep = match row.1.is_empty() {
            true => format!("{hint}give `{n}` a migration from the type its rows had in {}", before.release.version()),
            false => format!(
                "{hint}name the old row type (`shadow rename '{}' {}V{}`), and give `{n}` a migration from it: `from {}V{} up .. down ..`",
                short_hash(&row.1),
                row.0,
                before.release.version().split('.').next().unwrap_or("1"),
                row.0,
                before.release.version().split('.').next().unwrap_or("1"),
            ),
        };
        return Err(lib_error(
            "S0918",
            format!("`{n}` holds other rows than in {name} {}, and no migration leads from those to these", before.release.version()),
            &[&keep],
            &["every app that upgrades has rows of the old type, and can't add a migration to a library's table"],
        ));
    }
    Ok(())
}

/// Whether two definitions of an export have the same API (type, or signature, labels and bounds).
pub fn same_api(a: &Def, b: &Def) -> bool {
    api_of(a) == api_of(b)
}

/// The smallest version step a difference needs: removing or retyping an export is major, adding one minor.
pub fn required_bump(d: &ApiDiff) -> &'static str {
    if !d.removed.is_empty() || !d.retyped.is_empty() {
        "major"
    } else if !d.added.is_empty() {
        "minor"
    } else {
        "patch"
    }
}

/// What changed between two releases, for people: a line per name (`whole`), or one per kind of
/// change with as many names as fit.
pub fn said_diff(d: &ApiDiff, look: &Look, whole: bool) -> Vec<String> {
    let kinds = [
        ('+', &d.added, ["", ""]),
        ('-', &d.removed, ["  (removed: code using it gets a to-do)", "  (removed: code using them gets a to-do)"]),
        ('!', &d.retyped, ["  (type changed: callers are re-checked)"; 2]),
        ('~', &d.reimplemented, ["  (new code, same type)"; 2]),
    ];
    let mut out = vec![];
    for (sign, names, [of_one, of_more]) in kinds {
        for some in names.chunks(if whole { 1 } else { names.len().max(1) }) {
            let note = if some.len() == 1 { of_one } else { of_more };
            out.push(format!("  {}{}", look.signed(sign, &look.names(some, 4 + note.len())), look.dim(note)));
        }
    }
    if !d.footprint.added.is_empty() {
        out.push(format!("  {}", look.signed('!', &format!("performs new effects: {{{}}}", d.footprint.added.join(", ")))));
    }
    if out.is_empty() {
        out.push("  no change to the API".into());
    }
    out.push(format!("  this is a {} change", required_bump(d)));
    out
}

fn bump_of(prev: &str, next: &str) -> Result<&'static str> {
    let [a, b, c] = parse_version(prev)?;
    let [x, y, z] = parse_version(next)?;
    Ok(if x > a {
        "major"
    } else if x == a && y > b {
        "minor"
    } else if x == a && y == b && z > c {
        "patch"
    } else {
        "none"
    })
}

/// Refuse a version number that is not newer, or that understates the change (0.x: breaking needs a minor).
pub fn check_bump(prev: &str, next: &str, d: &ApiDiff, name: &str) -> Result<()> {
    let step = bump_of(prev, next)?;
    if step == "none" {
        return Err(lib_error("S0905", format!("{name} {next} is not newer than {prev}"), &["publish a higher version number"], &[]));
    }
    let mut need = required_bump(d);
    if parse_version(prev)?[0] == 0 && need == "major" {
        need = "minor";
    }
    let rank = |s: &str| match s {
        "patch" => 0,
        "minor" => 1,
        "major" => 2,
        _ => -1,
    };
    if rank(step) < rank(need) {
        let list = |v: &[String]| v.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ");
        let why: Vec<String> = [
            if d.removed.is_empty() { String::new() } else { format!("removes {}", list(&d.removed)) },
            if d.retyped.is_empty() { String::new() } else { format!("changes the type of {}", list(&d.retyped)) },
            if d.added.is_empty() { String::new() } else { format!("adds {}", list(&d.added)) },
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
        let [a, b, c] = parse_version(prev)?;
        let suggest = match need {
            "major" => format!("{}.0.0", a + 1),
            "minor" => format!("{a}.{}.0", b + 1),
            _ => format!("{a}.{b}.{}", c + 1),
        };
        return Err(lib_error(
            "S0905",
            format!("{name} {next} is a {step} step from {prev}, but this release {}, which needs a {need} step", why.join(" and ")),
            &[&format!("publish it as {suggest}")],
            &["callers that compiled against the old version may stop checking; the version number is how they find out"],
        ));
    }
    Ok(())
}

// ---------- publishing ----------

pub struct PublishResult {
    pub hash: String,
    pub release: Release,
    pub verified: Verified,
    pub diff: ApiDiff,
    /// (version, release hash) of the release this one follows.
    pub previous: Option<(String, String)>,
    /// Exports with no `///` doc. Publishing never needs docs; this is for the summary.
    pub undocumented: Vec<String>,
    /// Whether the release has a README (publishing never needs one; the summary says when not).
    pub readme: bool,
}

pub struct PublishOptions<'a> {
    pub branch: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub registry: &'a Registry,
    pub signer: &'a dyn Sign,
    pub handoff: Option<&'a dyn Sign>,
    pub time: Option<String>,
    /// Release notes (Markdown, checked like a guide), signed into the release.
    pub notes: Option<String>,
}

/// Publish a branch as a library release: check the version number against the API change,
/// sign the record, verify it as an installer would, then copy everything into the registry.
/// The version record is written last and create-only, so a version can never be replaced.
pub async fn publish_library(cb: &mut Codebase, o: PublishOptions<'_>) -> Result<PublishResult> {
    let reg = o.registry;
    check_free(reg, o.name, o.version).await?;
    let owner = reg.owner(o.name).await?;
    if let Some(now @ PublisherNow::Passkeys(..)) = reg.publisher_now(o.name).await? {
        return Err(lib_error(
            "S0902",
            format!("{} is published with passkeys ({}), not with a key on a computer", o.name, now.key_id()),
            &[&format!("propose the release, and a person approves it with their passkey: `shadow lib propose {} {}`", o.name, o.version)],
            &[],
        ));
    }
    if let Some(ow) = &owner
        && ow != o.signer.key_id()
        && o.handoff.map(|h| h.key_id()) != Some(ow.as_str())
    {
        return Err(lib_error(
            "S0902",
            format!("{} belongs to the key {ow} in this registry, not to {}", o.name, o.signer.key_id()),
            &["publish under another name, or have the owner hand it over: `--handoff-key <their key>`"],
            &[],
        ));
    }
    let d =
        draft_release(cb, &DraftOptions { branch: o.branch, name: o.name, version: o.version, registry: reg, time: o.time.clone(), notes: o.notes.clone() })
            .await?;
    let mut release = d.release;
    release["publisher"] = json!({ "keyId": o.signer.key_id(), "publicKey": o.signer.public_key() });
    if let Some(h) = o.handoff
        && h.key_id() != o.signer.key_id()
    {
        release["handoff"] = make_handoff(o.name, o.signer.key_id(), h)?;
    }
    let sig = o.signer.sign(&signed_bytes(&release), NS_RELEASE).map_err(|e| lib_error("S0902", e.message(), &[], &[]))?;
    let hash = hash_of(&release);
    cb.store.put_if_absent(&format!("releases/{hash}"), &json!({ "release": release, "sig": sig.to_value() }).to_string()).await.map_err(store_err)?;
    let verified = verify_release(cb, &hash, &mut HashMap::new()).await.map_err(|e| explain_own_code(e, o.name, o.version))?;
    let diff = check_step(cb, d.before.as_ref(), &verified).await?;
    fetch_release_with(cb, reg.store.as_ref(), &hash).await?;
    // A handoff moves the name: the registry's owner record stays as the first key, and the chain of handoffs says who publishes now.
    reg.store.put_if_absent(&format!("pkgs/{}/owner", o.name), &json!(o.signer.key_id()).to_string()).await.map_err(store_err)?;
    if !reg.store.put_if_absent(&format!("pkgs/{}/versions/{}", o.name, o.version), &json!(hash).to_string()).await.map_err(store_err)? {
        return Err(lib_error("S0905", format!("{} {} was published by someone else at the same moment", o.name, o.version), &[], &[]));
    }
    if !d.named {
        name_docs(cb, o.branch, o.name).await?;
    }
    Ok(PublishResult { hash, release: Release(release), verified, diff, previous: d.previous, undocumented: d.undocumented, readme: d.readme })
}

/// Refuse a name or version that can't be published, before anything is made.
pub(crate) async fn check_free(reg: &Registry, name: &str, version: &str) -> Result<()> {
    check_lib_name(name)?;
    check_version(version)?;
    if reg.store.get(&format!("pkgs/{}/versions/{}", name, version)).await.map_err(store_err)?.is_some() {
        return Err(lib_error(
            "S0905",
            format!("{} {} is already published, and versions never change", name, version),
            &["publish a higher version number"],
            &[],
        ));
    }
    Ok(())
}

pub(crate) struct DraftOptions<'a> {
    pub branch: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub registry: &'a Registry,
    pub time: Option<String>,
    pub notes: Option<String>,
}

/// A release of a branch as its publisher will sign it, without the publisher.
pub(crate) struct Draft {
    pub release: Value,
    /// (version, release hash) of the release it follows.
    pub previous: Option<(String, String)>,
    pub before: Option<Verified>,
    pub undocumented: Vec<String>,
    pub readme: bool,
    /// Whether the branch's docs say which library this is.
    pub named: bool,
}

/// Make the record of a release, with everything it points at in the codebase's own store.
pub(crate) async fn draft_release(cb: &mut Codebase, o: &DraftOptions<'_>) -> Result<Draft> {
    let reg = o.registry;
    let ns = cb.get_ns(&cb.ns_hash_of(o.branch).await?).await?;
    let ns_hash = cb.put_ns(&ns.for_release());
    cb.flush().await?;
    cb.load_ns(&ns).await?;
    let public = cb.doc_map(o.branch).await?.public;
    let exports = exports_of(cb, &ns, Some(&public))?;
    let pinned = shadow_codebase::libs_of(&ns, cb);
    for (n, h) in ns.iter().filter(|(n, _)| !pinned.contains_key(n.split('.').next().unwrap_or(n))) {
        if let Some(Def::Table(t)) = cb.try_def(h).as_deref()
            && table_library(&t.name).is_none_or(|(lib, _)| lib != o.name)
        {
            return Err(lib_error(
                "S0909",
                format!("the table `{n}` was made before this branch was the library {}, so its rows could be mixed up with an app's", o.name),
                &[&format!("run `shadow lib name {}`: it makes the tables here again as the library's", o.name)],
                &["a library's tables carry its name, so that no app or other library has a table of that name"],
            ));
        }
    }
    if exports.is_empty() {
        let pins = shadow_codebase::libs_of(&ns, cb);
        let candidates: Vec<&String> = ns
            .keys()
            .filter(|n| !pins.keys().any(|a| *n == a || n.starts_with(&format!("{a}."))))
            .filter(|n| matches!(&*cb.def(&ns[*n]), Def::Fn(_) | Def::Type(_)))
            .take(5)
            .collect();
        let list = candidates.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", ");
        return Err(lib_error(
            "S0903",
            format!("branch `{}` has nothing to export: no name on it is written `pub`", o.branch),
            &[&format!(
                "mark what the library offers with `pub`, as in `pub fn ...`{}",
                if list.is_empty() { String::new() } else { format!(" (names here: {list})") }
            )],
            &["only `pub` names are exported; everything else stays private to the library"],
        ));
    }
    // S0916: a release in a public registry can't need one only an org can read.
    if hub_registry(&reg.r#where).is_some_and(|(_, org)| org == "public") {
        for (alias, pin) in shadow_codebase::libs_of(&ns, cb) {
            if let Some((_, org)) = pin.source.as_deref().and_then(hub_registry)
                && org != "public"
            {
                return Err(lib_error(
                    "S0916",
                    format!("{} would be public, but it depends on `{alias}` ({}), which comes from {org}'s private registry", o.name, pin.name),
                    &[
                        &format!("publish it to {org}'s registry instead (`--registry {}`)", pin.source.as_deref().unwrap_or_default()),
                        &format!("or publish {} publicly first and pin that", pin.name),
                    ],
                    &["people who can install a public library must be able to install everything it needs"],
                ));
            }
        }
    }
    let mut deps = serde_json::Map::new();
    let mut needs = vec![];
    for (alias, pin) in shadow_codebase::libs_of(&ns, cb) {
        needs.push((pin.release.clone(), Some(format!("{} {}", o.name, o.version))));
        deps.insert(alias, json!({ "name": pin.name, "version": pin.version, "release": pin.release }));
    }
    reg.check_names(cb.store.as_ref(), needs, &IndexMap::new()).await.map_err(|mut e| {
        let help = match e.id.as_deref() {
            Some("S0906") => "nobody could add it from this registry: publish that version there first",
            _ => "nobody could add it from this registry: pin the library that the name's owner published there",
        };
        e.help = vec![shadow_core::error::Help::msg(help)];
        e
    })?;
    let prev_versions = reg.versions(o.name).await?;
    let mut previous = None;
    let mut before = None;
    if let Some(latest) = prev_versions.last() {
        if compare_versions(o.version, latest)? != std::cmp::Ordering::Greater {
            return Err(lib_error(
                "S0905",
                format!("{} {} is not newer than the latest release, {latest}", o.name, o.version),
                &["publish a higher version number"],
                &[],
            ));
        }
        let (v, h) = reg.release_of(o.name, Some(latest)).await?;
        fetch_release(reg.store.clone(), cb.store.as_ref(), &h).await?;
        before = Some(verified_before(cb, &h).await?);
        previous = Some((v, h));
    }
    let docs = match cb.docs_ptr(o.branch).await? {
        Some((p, _)) => {
            let m = cb.get_doc_map(&p.map).await?;
            if let Some(n) = m.lib.as_deref().filter(|n| *n != o.name) {
                return Err(Box::new(ShadowError::simple(
                    "usage",
                    format!(
                        "this branch is the library {n}, and its docs write its names as `{}.x`; publishing it as {} would show readers code that doesn't compile. Run `shadow lib name {}` and save the docs again, or publish as {n}",
                        default_alias(n),
                        o.name,
                        o.name
                    ),
                )));
            }
            (!m.names.is_empty() || !m.pages.is_empty() || !m.guides.is_empty() || m.readme.is_some()).then_some(p.map)
        }
        None => None,
    };
    let map = match &docs {
        Some(d) => cb.get_doc_map(d).await?,
        None => Default::default(),
    };
    // Trait impls (`Order.Dec`) are documented by their trait and type.
    let undocumented: Vec<String> = exports
        .iter()
        .filter(|(n, h)| !map.names.contains_key(*n) && !h.as_str().is_some_and(|h| cb.def(h).as_term().is_some_and(|t| t.impl_.is_some())))
        .map(|(n, _)| n.clone())
        .collect();
    // The README's first paragraph says what the library is for, wherever it is listed.
    let summary = match &map.readme {
        Some(h) => {
            let r = cb.get_doc(h).await?;
            let blocks = shadow_docs::parse(&r.part.md);
            let names: Vec<String> = r.part.links.iter().map(|l| l.name.rsplit_once(':').map(|x| x.1.to_string()).unwrap_or_else(|| l.name.clone())).collect();
            let s = shadow_docs::summary(&blocks, &|i| shadow_docs::Resolved { name: names.get(i).cloned().unwrap_or_default(), ..Default::default() });
            if s.chars().count() > 280 { format!("{}…", s.chars().take(279).collect::<String>().trim_end()) } else { s }
        }
        None => String::new(),
    };
    // Release notes: checked against the branch like a guide, stored as a doc.
    let notes = match o.notes.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(text) => {
            let ctx = shadow_codebase::DocCtx { alias: map.lib.as_deref().map(default_alias) };
            let written = [shadow_lang::surface::SourceDoc {
                target: shadow_lang::surface::DocTarget::Guide { name: "notes".into() },
                text: text.to_string(),
                pos: shadow_core::error::Pos::new(1, 1),
            }];
            let built = cb.build_docs(&ns, &written, &ctx).await?;
            let h = built.guides.get("notes").cloned().flatten().map(|d| cb.put_doc(&d));
            cb.flush().await?;
            h
        }
        None => None,
    };
    let mut release = json!({
        "v": 1,
        "name": o.name,
        "version": o.version,
        "ns": ns_hash,
        "exports": Value::Object(exports),
        "deps": Value::Object(deps),
        "previous": previous.as_ref().map(|p| p.1.clone()),
        "time": o.time.clone().unwrap_or_else(shadow_deploy::util::iso_now),
    });
    if let Some(d) = &docs {
        release["docs"] = json!(d);
    }
    if !summary.is_empty() {
        release["summary"] = json!(summary);
    }
    if let Some(n) = &notes {
        release["notes"] = json!(n);
    }
    Ok(Draft { release, previous, before, undocumented, readme: map.readme.is_some(), named: map.lib.is_some() })
}

/// What to do about code of the library's own that a release can't hold.
pub(crate) fn explain_own_code(mut e: Error, name: &str, version: &str) -> Error {
    // Its own code, which is in the branch as an earlier Shadowlang saved it.
    if e.detail.contains_key("definition") && e.message().starts_with(&format!("{name} {version}: ")) {
        let (note, help) = match e.detail.get("how").and_then(Value::as_str) {
            Some("left") => ("it was left as it was when something that it uses changed", "change it with `shadow save` to fit what it uses now, then publish"),
            Some("moved") => (
                "its text means something else than when it was saved, as when an `impl` was written since for a type that it uses",
                "save it again as it is with `shadow save`, then publish",
            ),
            _ => ("an earlier version of Shadowlang saved this, and allowed it", "change it with `shadow save` to what this version accepts, then publish"),
        };
        e.notes = vec![note.into()];
        e.help = vec![shadow_core::error::Help::msg(help)];
    }
    e
}

/// Refuse a release whose version number or tables don't fit the one it follows, and say what changed.
pub(crate) async fn check_step(cb: &mut Codebase, before: Option<&Verified>, after: &Verified) -> Result<ApiDiff> {
    let diff = diff_api(cb, before, after).await?;
    if let Some(b) = before {
        check_rows_move(cb, b, after)?;
        check_bump(b.release.version(), after.release.version(), &diff, after.release.name())?;
    }
    Ok(diff)
}

/// From now on the docs of a branch that was published may write its names as its users do (`ui.page`).
pub(crate) async fn name_docs(cb: &mut Codebase, branch: &str, name: &str) -> Result<()> {
    let name = name.to_string();
    cb.update_docs(branch, &mut |_, base| {
        let mut m = base.clone();
        m.lib = Some(name.clone());
        Ok(m)
    })
    .await?;
    Ok(())
}

// ---------- adding, upgrading, removing ----------

pub struct AddOptions<'a> {
    pub branch: &'a str,
    pub author: &'a str,
    pub name: &'a str,
    pub version: Option<&'a str>,
    pub registry: Option<&'a Registry>,
    pub alias: Option<&'a str>,
    pub allow: Vec<String>,
    pub require_human: bool,
}

pub(crate) fn no_registry(what: &str) -> Error {
    lib_error("S0906", format!("no registry to {what}"), &["pass `--registry <folder>`, or set \"registry\" in .shadow/config.json"], &[])
}

/// The one release of std that this toolchain has, put into the store. `version`: the one asked for.
pub(crate) async fn toolchain_std(cb: &Codebase, version: Option<&str>) -> Result<String> {
    let std = std_release().await?;
    if let Some(v) = version.filter(|v| *v != std.release.version()) {
        return Err(lib_error("S0906", format!("this toolchain ships {STD_NAME} {}, not {v}", std.release.version()), &[], &[]));
    }
    std.fetch_into(cb.store.as_ref()).await?;
    Ok(std.hash.clone())
}

/// Install a release from a registry (or the toolchain's standard library) and pin it on a branch.
pub async fn add_library(cb: &mut Codebase, o: AddOptions<'_>) -> Result<AddResult> {
    let is_std = o.name == STD_NAME || o.name == STD_ALIAS;
    let name = if is_std { STD_NAME } else { o.name };
    check_lib_name(name)?;
    let alias = o.alias.map(str::to_string).unwrap_or_else(|| if is_std { STD_ALIAS.into() } else { default_alias(name) });
    check_alias(&alias)?;
    let hash = if is_std {
        toolchain_std(cb, o.version).await?
    } else {
        let Some(reg) = o.registry else { return Err(no_registry(&format!("install {name} from"))) };
        let (_, hash) = reg.release_of(name, o.version).await?;
        fetch_release(reg.store.clone(), cb.store.as_ref(), &hash).await?;
        let r = Release(load_release(cb.store.as_ref(), &hash).await?["release"].clone());
        if r.name() != name {
            return Err(lib_error("S0902", format!("the registry answered {name} with {}", r.name()), &["do not install it"], &[]));
        }
        hash
    };
    let ns = cb.get_ns(&cb.ns_hash_of(o.branch).await?).await?;
    cb.load_ns(&ns).await?;
    let unlisted = match o.registry {
        Some(reg) if !is_std => reg.check_names(cb.store.as_ref(), vec![(hash.clone(), None)], &shadow_codebase::libs_of(&ns, cb)).await?,
        _ => Default::default(),
    };
    if let Some(h) = ns.get(&alias) {
        let d = cb.def(h);
        return Err(match &*d {
            Def::Lib(l) => lib_error(
                "S0910",
                format!("`{alias}` is already pinned to {} {}", l.name, l.version),
                &[&format!("to move to another release: `shadow lib upgrade {alias}`")],
                &[],
            ),
            _ => lib_error("S0910", format!("`{alias}` is already a name in this codebase"), &["pick another alias with `--as`"], &[]),
        });
    }
    let mut memo = HashMap::new();
    let v = verify_release(cb, &hash, &mut memo).await?;
    let source = if is_std { None } else { o.registry.map(|r| r.r#where.as_str()) };
    let def = make_pin(cb, &v, &o.allow, o.require_human, source)?;
    // Libraries whose types the new pin's API uses come with it, and every pin must agree on them.
    let mut pins = shadow_codebase::libs_of(&ns, cb);
    let Def::Lib(l) = &*cb.def(&def) else { unreachable!("make_pin stores a lib") };
    pins.insert(alias.clone(), l.clone());
    let (more, mut also) = pin_public_deps(cb, &ns, &mut pins, &alias, &o.allow, o.require_human).await?;
    also.iter_mut().for_each(|a| a.listed = !unlisted.contains(&a.name));
    check_shared(cb, &pins).await?;
    let mut libs = vec![LibChange { alias: alias.clone(), def: Some(def) }];
    libs.extend(more);
    let pinned = |alias: &str, name: &str, version: &str| {
        let other = if alias == default_alias(name) { String::new() } else { format!(" as {alias}") };
        format!("{name} {version}{other}")
    };
    let all = std::iter::once(pinned(&alias, v.release.name(), v.release.version())).chain(also.iter().map(|a| pinned(&a.alias, &a.name, &a.version)));
    let intent = format!("Add {}", all.collect::<Vec<_>>().join(", "));
    let edit = cb.edit(o.branch, &EditRequest { libs, author: o.author.into(), intent, ..Default::default() }).await?;
    Ok(AddResult { alias, verified: v, edit, also })
}

pub struct UpgradePlan {
    pub alias: String,
    pub from: Verified,
    pub to: Verified,
    pub diff: ApiDiff,
    pub allow: Vec<String>,
}

pub struct UpgradeOptions<'a> {
    pub branch: &'a str,
    pub author: &'a str,
    pub alias: &'a str,
    pub version: Option<&'a str>,
    pub registry: Option<&'a Registry>,
    pub allow: Option<Vec<String>>,
}

async fn pinned(cb: &mut Codebase, branch: &str, alias: &str, with_list: bool) -> Result<(NsMap, Arc<LibDef>)> {
    let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
    cb.load_ns(&ns).await?;
    if let Some(h) = ns.get(alias)
        && let Def::Lib(l) = &*cb.def(h)
    {
        return Ok((ns.clone(), l.clone()));
    }
    let note = if with_list {
        let pins: Vec<String> = shadow_codebase::libs_of(&ns, cb).keys().map(|p| format!("`{p}`")).collect();
        if pins.is_empty() { "this branch pins no libraries".to_string() } else { format!("pinned: {}", pins.join(", ")) }
    } else {
        String::new()
    };
    let notes: Vec<&str> = if note.is_empty() { vec![] } else { vec![note.as_str()] };
    Err(lib_error("S0906", format!("no library pinned as `{alias}`"), &[], &notes))
}

/// The releases that independent changes gave an alias, where it is held as a conflict.
async fn held_releases(cb: &mut Codebase, branch: &str, alias: &str) -> Result<Vec<String>> {
    let held = cb.held(branch).await?.into_iter().find(|h| h.name == alias);
    let mut out = vec![];
    for h in held.into_iter().flat_map(|h| h.candidates).filter_map(|c| c.hash) {
        if let Def::Lib(l) = &*cb.get_def(&h).await? {
            out.push(l.release.clone());
        }
    }
    Ok(out)
}

/// What upgrading a pinned library would change, without changing anything. Where branches gave
/// the alias several releases, it can be any of them.
pub async fn plan_upgrade(cb: &mut Codebase, o: &UpgradeOptions<'_>) -> Result<UpgradePlan> {
    let (ns, pin) = pinned(cb, o.branch, o.alias, true).await?;
    let mut memo = HashMap::new();
    let from = verified_before(cb, &pin.release).await?;
    let hash = if pin.name == STD_NAME {
        toolchain_std(cb, o.version).await?
    } else {
        let Some(reg) = o.registry else { return Err(no_registry(&format!("upgrade {} from", pin.name))) };
        let (_, h) = reg.release_of(&pin.name, o.version).await?;
        fetch_release(reg.store.clone(), cb.store.as_ref(), &h).await?;
        reg.check_names(cb.store.as_ref(), vec![(h.clone(), None)], &shadow_codebase::libs_of(&ns, cb)).await?;
        h
    };
    let to = verify_release(cb, &hash, &mut memo).await?;
    if to.release.name() != pin.name {
        return Err(lib_error("S0902", format!("the registry answered {} with {}", pin.name, to.release.name()), &[], &[]));
    }
    if hash != pin.release && pin.name != STD_NAME && !held_releases(cb, o.branch, o.alias).await?.contains(&hash) {
        // The new release must descend from the pinned one, and every step must be signed by the
        // publisher before it or carry that publisher's handoff.
        let mut cur_signed = load_release(cb.store.as_ref(), &hash).await?;
        let mut steps = 0;
        loop {
            let cur = Release(cur_signed["release"].clone());
            let Some(prev_h) = cur.0["previous"].as_str().map(str::to_string) else {
                return Err(lib_error(
                    "S0907",
                    format!("{} {} does not follow {}, the release pinned here", pin.name, to.release.version(), pin.version),
                    &["if you really want an unrelated release, remove the library and add it again"],
                    &["each release names the one it follows; a release that does not lead back to yours is a rollback or a fork"],
                ));
            };
            let prev = match load_release(cb.store.as_ref(), &prev_h).await {
                Ok(p) => Some(p),
                Err(_) => match o.registry {
                    Some(reg) => {
                        fetch_release(reg.store.clone(), cb.store.as_ref(), &prev_h).await?;
                        Some(load_release(cb.store.as_ref(), &prev_h).await?)
                    }
                    None => None,
                },
            };
            let Some(prev) = prev else {
                return Err(lib_error("S0907", format!("cannot find {}, which {} {} follows", short_hash(&prev_h), cur.name(), cur.version()), &[], &[]));
            };
            let pr = Release(prev["release"].clone());
            if let Err(e) = check_release_signature(&prev) {
                return Err(lib_error("S0902", format!("{} {}, on the way back to your pin, is refused: {e}", pr.name(), pr.version()), &[], &[]));
            }
            if !follows(&cur_signed, &prev) {
                let pp = pr.publisher();
                return Err(lib_error(
                    "S0902",
                    format!(
                        "{} {} is signed by {}, but {} was signed by {pp}, and no handoff links them",
                        cur.name(),
                        cur.version(),
                        cur.publisher(),
                        pr.version()
                    ),
                    &["do not upgrade; a new key without the old key's handoff is how a stolen account looks"],
                    &[],
                ));
            }
            if prev_h == pin.release {
                break;
            }
            cur_signed = prev;
            steps += 1;
            if steps > 1000 {
                return Err(lib_error("S0907", format!("{}: the release chain is too long", pin.name), &[], &[]));
            }
        }
        if compare_versions(to.release.version(), &pin.version)? != std::cmp::Ordering::Greater {
            return Err(lib_error("S0907", format!("{} {} is not newer than {}", pin.name, to.release.version(), pin.version), &[], &[]));
        }
    }
    if pin.require_human && !to.human && to.publisher != "toolchain" {
        return Err(lib_error(
            "S0902",
            format!("{} {} was not signed with a security key, and this pin accepts only releases that were", pin.name, to.release.version()),
            &[],
            &[],
        ));
    }
    let diff = diff_api(cb, Some(&from), &to).await?;
    Ok(UpgradePlan { alias: o.alias.into(), from, to, diff, allow: o.allow.clone().unwrap_or_else(|| pin.allow.clone()) })
}

/// Upgrade a pinned library as one patch: the pin and mounts move, and code that used them follows.
pub async fn upgrade_library(cb: &mut Codebase, o: &UpgradeOptions<'_>) -> Result<(UpgradePlan, Option<EditResult>)> {
    let (mut plans, edit) = upgrade_libraries(cb, std::slice::from_ref(o), false).await?;
    Ok((plans.remove(0), edit))
}

/// Upgrade several pinned libraries of one branch as one patch: those that share a type can only
/// move together. With `dry`, only see whether they can.
pub async fn upgrade_libraries(cb: &mut Codebase, all: &[UpgradeOptions<'_>], dry: bool) -> Result<(Vec<UpgradePlan>, Option<EditResult>)> {
    let Some(first) = all.first() else { return Ok((vec![], None)) };
    let (branch, author) = (first.branch, first.author.to_string());
    let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
    cb.load_ns(&ns).await?;
    let mut pins = shadow_codebase::libs_of(&ns, cb);
    let (mut plans, mut libs, mut moved) = (vec![], vec![], vec![]);
    for o in all {
        let plan = plan_upgrade(cb, o).await?;
        let (_, pin) = pinned(cb, branch, o.alias, false).await?;
        let source = if pin.name == STD_NAME { None } else { o.registry.map(|r| r.r#where.clone()).or(pin.source.clone()) };
        let def = make_pin(cb, &plan.to, &plan.allow, pin.require_human, source.as_deref())?;
        if ns.get(o.alias) != Some(&def) || !held_releases(cb, branch, o.alias).await?.is_empty() {
            let Def::Lib(l) = &*cb.def(&def) else { unreachable!("make_pin stores a lib") };
            pins.insert(o.alias.into(), l.clone());
            libs.push(LibChange { alias: o.alias.into(), def: Some(def) });
            moved.push((pin.name.clone(), plan.from.release.version().to_string(), plan.to.release.version().to_string()));
        }
        plans.push(plan);
    }
    if libs.is_empty() {
        return Ok((plans, None));
    }
    check_shared(cb, &pins).await?;
    if dry {
        return Ok((plans, None));
    }
    let intent = match moved.as_slice() {
        [(name, from, to)] if from == to => format!("Change what {name} may use"),
        _ => format!("Upgrade {}", listed(moved.iter().map(|(name, from, to)| format!("{name} from {from} to {to}")).collect())),
    };
    let edit = cb.edit(branch, &EditRequest { libs, author, intent, ..Default::default() }).await?;
    Ok((plans, Some(edit)))
}

pub async fn remove_library(cb: &mut Codebase, branch: &str, author: &str, alias: &str) -> Result<EditResult> {
    let (ns, pin) = pinned(cb, branch, alias, false).await?;
    let mut pins = shadow_codebase::libs_of(&ns, cb);
    pins.shift_remove(alias);
    check_shared(cb, &pins).await?;
    cb.edit(
        branch,
        &EditRequest {
            libs: vec![LibChange { alias: alias.into(), def: None }],
            author: author.into(),
            intent: format!("Remove {} {}", pin.name, pin.version),
            ..Default::default()
        },
    )
    .await
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct PinCheck {
    pub alias: String,
    pub name: String,
    pub version: String,
    pub footprint: Vec<String>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Re-verify every pin on a branch: that it says what its release does, and that its names hold
/// what that exports.
pub async fn verify_pins(cb: &mut Codebase, branch: &str) -> Result<Vec<PinCheck>> {
    let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
    cb.load_ns(&ns).await?;
    let mut out = vec![];
    for (alias, pin) in shadow_codebase::libs_of(&ns, cb) {
        let mut memo = HashMap::new();
        let r: std::result::Result<Vec<String>, String> = async {
            let v = verify_release(cb, &pin.release, &mut memo).await.map_err(|e| e.message())?;
            if let Some(wrong) = unlike_release(&pin, &v) {
                return Err(wrong);
            }
            for (n, h) in &pin.exports {
                if ns.get(&format!("{alias}.{n}")) != Some(h) {
                    return Err(format!("`{alias}.{n}` is not mounted as the release exports it"));
                }
            }
            Ok(v.footprint.clone())
        }
        .await;
        let r = match r {
            Ok(fp) => match check_pin_shared(cb, &alias, &pin, &shadow_codebase::libs_of(&ns, cb)).await {
                Ok(()) => Ok(fp),
                Err(e) => Err(e.message()),
            },
            Err(e) => Err(e),
        };
        out.push(match r {
            Ok(fp) => PinCheck { alias, name: pin.name.clone(), version: pin.version.clone(), footprint: fp, ok: true, error: None },
            Err(e) => PinCheck { alias, name: pin.name.clone(), version: pin.version.clone(), footprint: vec![], ok: false, error: Some(e) },
        });
    }
    Ok(out)
}

/// A pinned library's own tests (they ship with the release but are not mounted): its namespace and (name, hash) of each test.
pub async fn library_tests(cb: &mut Codebase, branch: &str, alias: &str) -> Result<(NsMap, Vec<(String, String)>)> {
    let (_, pin) = pinned(cb, branch, alias, false).await?;
    let signed = load_release(cb.store.as_ref(), &pin.release).await?;
    let lns = cb.get_ns(signed["release"]["ns"].as_str().unwrap_or_default()).await?;
    cb.load_ns(&lns).await?;
    let tests = lns.iter().filter(|(_, h)| matches!(*cb.def(h), Def::Test(_))).map(|(n, h)| (n.clone(), h.clone())).collect();
    Ok((lns, tests))
}
