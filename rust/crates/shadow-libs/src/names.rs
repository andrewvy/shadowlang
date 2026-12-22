//! Whose name a release goes by.
//!
//! A release says its own name, and its signature only shows who made it. That the name is theirs
//! is for a registry to say. So a library is installed with everything that it brings along only
//! if a registry has each of those releases under its name, signed by the name's owner: else it
//! could bring an `acme/accounts` of its own making.

use crate::*;
use futures::future::{join_all, try_join};
use shadow_store::StoreError;

/// A release that is about to be installed or published.
struct Coming {
    hash: String,
    signed: Value,
    release: Release,
    /// The release that needs it, if one does.
    by: Option<String>,
}

/// What a registry that knows a release's name says of it.
struct Known {
    reg: Registry,
    owner: String,
    /// The release that it has under that version.
    release: Option<String>,
}

impl Release {
    /// The releases that it brings along, for [Registry::check_names].
    pub fn brings(&self) -> Vec<(String, Option<String>)> {
        let by = format!("{} {}", self.name(), self.version());
        self.deps().into_values().map(|(_, _, h)| (h, Some(by.clone()))).collect()
    }
}

impl Coming {
    fn is_a_strangers(&self, owner: &str) -> Error {
        let (name, version, publisher) = (self.release.name(), self.release.version(), self.release.publisher());
        let said = match &self.by {
            None => format!("{name} belongs to {owner}, but this release was signed by {publisher}"),
            Some(by) => format!("{by} brings {name} {version} along, signed by {publisher}, but {name} belongs to {owner}"),
        };
        lib_error("S0902", said, &["do not install it; a release signed by a stranger is how a stolen name looks"], &[])
    }

    /// Is it what this registry has under its name and version?
    async fn check(&self, k: &Known) -> Result<()> {
        if !handed_over(k.reg.store.as_ref(), &self.signed, &k.owner).await {
            return Err(self.is_a_strangers(&k.owner));
        }
        let by = self.by.as_deref().unwrap_or("this codebase");
        let which = format!("{} {}", self.release.name(), self.release.version());
        // A registry that checks what it takes calls itself this one.
        let at = if k.reg.r#where.contains(' ') { k.reg.r#where.clone() } else { format!("the registry at {}", k.reg.r#where) };
        match &k.release {
            Some(h) if *h == self.hash => Ok(()),
            Some(_) => Err(lib_error("S0902", format!("{by} brings another {which} along than {at} has"), &["do not install it"], &[])),
            None => Err(lib_error("S0906", format!("{by} needs {which}, which {at} does not have"), &[], &[])),
        }
    }
}

/// The text that a registry keeps under `key`.
pub(crate) async fn text_at(store: &dyn ObjectStore, key: &str) -> std::result::Result<Option<String>, StoreError> {
    let o = store.get(key).await?;
    Ok(o.and_then(|o| serde_json::from_str::<Value>(&o.body).ok()).and_then(|v| v.as_str().map(str::to_string)))
}

impl Registry {
    /// What each of the registries to look for this release in says of it, if it knows the name.
    async fn known_as(&self, r: &Release) -> Result<Vec<Known>> {
        let homes = self.homes(r.name());
        let said = homes.iter().map(|reg| async {
            let at = format!("pkgs/{}", r.name());
            let (owner, version) = (format!("{at}/owner"), format!("{at}/versions/{}", r.version()));
            try_join(text_at(reg.store.as_ref(), &owner), text_at(reg.store.as_ref(), &version)).await
        });
        let said = join_all(said).await;
        let mut out = vec![];
        for (reg, said) in homes.into_iter().zip(said) {
            // An org's own registry doesn't answer everyone.
            let private = reg.r#where != self.r#where && hub_registry(&reg.r#where).is_some_and(|(_, org)| org != "public");
            match said {
                Ok((owner, release)) => out.extend(owner.map(|owner| Known { reg, owner, release })),
                Err(StoreError::Auth(_) | StoreError::Guard(_)) if private => {}
                Err(e) => return Err(store_err(e)),
            }
        }
        Ok(out)
    }

    /// Refuse releases that go by a name that isn't their publisher's, or that bring such a one
    /// along (S0902). `releases` has each by its hash in `store`, with what needs it if something
    /// does. Where no registry knows a name, a library pinned under it says whose it is. The
    /// answer is the names that nothing says that of.
    pub async fn check_names(
        &self,
        store: &dyn ObjectStore,
        mut releases: Vec<(String, Option<String>)>,
        pins: &IndexMap<String, Arc<LibDef>>,
    ) -> Result<BTreeSet<String>> {
        let mut all = vec![];
        let mut seen = BTreeSet::new();
        while let Some((hash, by)) = releases.pop() {
            if !seen.insert(hash.clone()) {
                continue;
            }
            let signed = load_release(store, &hash).await?;
            check_signed(&signed)?;
            let release = Release(signed["release"].clone());
            // One of the toolchain's own is known by its hash, which verifying it looks at.
            if release.is_toolchain() {
                continue;
            }
            releases.extend(release.brings());
            let c = Coming { hash, signed, release, by };
            if c.release.name() == STD_NAME {
                return Err(c.is_a_strangers("the toolchain"));
            }
            all.push(c);
        }
        let known = join_all(all.iter().map(|c| self.known_as(&c.release))).await;
        let mut unlisted = BTreeSet::new();
        for (c, known) in all.iter().zip(known) {
            let known = known?;
            let mut answers = vec![];
            for k in &known {
                answers.push(c.check(k).await);
            }
            for p in pins.values().filter(|p| known.is_empty() && p.name == c.release.name()) {
                let theirs = p.release == c.hash || handed_over(self.store.as_ref(), &c.signed, &p.publisher).await;
                answers.push(if theirs { Ok(()) } else { Err(c.is_a_strangers(&p.publisher)) });
            }
            if answers.is_empty() {
                unlisted.insert(c.release.name().to_string());
            } else if answers.iter().all(|a| a.is_err()) {
                answers.remove(0)?;
            }
        }
        Ok(unlisted)
    }
}
