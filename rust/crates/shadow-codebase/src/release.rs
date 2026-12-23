//! Release records: what a library's publisher signed, as far as whoever pins one reads it here.

use crate::{CbResult, Codebase, store_err};
use futures::future::BoxFuture;
use serde_json::Value;
use shadow_core::ast::{Def, LibDef, Type};
use shadow_core::error::{Help, ShadowError};
use shadow_core::hash::{hash_of, short_hash};
use shadow_store::ObjectStore;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Says what is wrong with each of these pins, if anything, by the release that it names.
pub type CheckPins = for<'a> fn(&'a mut Codebase, Vec<Arc<LibDef>>) -> BoxFuture<'a, CbResult<Vec<Option<String>>>>;

impl Codebase {
    /// Hold pins against their releases with this. What verifies a release is built on this crate,
    /// so whoever opens a codebase hands it in. Without it, no pin is known to be right.
    pub fn check_pins_with(&mut self, by: CheckPins) {
        self.check_pins = Some(by);
    }

    /// What is wrong with each of these pins, given by their hashes, if anything: a pin says who
    /// signed a library and what its code is, which nothing but the release can bear out.
    pub async fn wrong_pins(&mut self, pins: &[String]) -> CbResult<Vec<Option<String>>> {
        // A pin that is right stays right, wherever it is.
        let right = |h: &String| format!("right pin {h}");
        let new: Vec<usize> = (0..pins.len()).filter(|i| self.known::<()>(&right(&pins[*i])).is_none()).collect();
        let mut defs = vec![];
        for i in &new {
            match &*self.get_def(&pins[*i]).await? {
                Def::Lib(l) => defs.push(l.clone()),
                _ => return Err(crate::err("internal", format!("{} is not a pin", short_hash(&pins[*i])))),
            }
        }
        let said = match self.check_pins {
            Some(by) => by(self, defs).await?,
            None => vec![Some("nothing here can verify its release".into()); defs.len()],
        };
        let mut out = vec![None; pins.len()];
        for (i, wrong) in new.into_iter().zip(said) {
            if wrong.is_none() {
                self.remember(&right(&pins[i]), Arc::new(()), 0);
            }
            out[i] = wrong;
        }
        Ok(out)
    }
}

pub fn lib_error(id: &str, message: impl Into<String>, help: &[&str], notes: &[&str]) -> Box<ShadowError> {
    let mut e = ShadowError::simple("lib", message);
    e.id = Some(id.into());
    for h in help {
        e.help.push(Help::msg(*h));
    }
    for n in notes {
        e.notes.push(n.to_string());
    }
    Box::new(e)
}

/// A release record, kept as the JSON it was read as so its hash is exact.
#[derive(Clone, Debug)]
pub struct Release(pub Value);

impl Release {
    pub fn hash(&self) -> String {
        hash_of(&self.0)
    }
    pub fn name(&self) -> &str {
        self.0["name"].as_str().unwrap_or_default()
    }
    pub fn version(&self) -> &str {
        self.0["version"].as_str().unwrap_or_default()
    }
    pub fn ns(&self) -> &str {
        self.0["ns"].as_str().unwrap_or_default()
    }
    pub fn exports(&self) -> BTreeMap<String, String> {
        self.0["exports"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect()).unwrap_or_default()
    }
    /// alias -> (name, version, release)
    pub fn deps(&self) -> BTreeMap<String, (String, String, String)> {
        self.0["deps"]
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(k, d)| {
                        (
                            k.clone(),
                            (
                                d["name"].as_str().unwrap_or_default().into(),
                                d["version"].as_str().unwrap_or_default().into(),
                                d["release"].as_str().unwrap_or_default().into(),
                            ),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    /// The releases that it brings along, each with who brings it.
    pub fn brings(&self) -> Vec<(String, Option<String>)> {
        let by = format!("{} {}", self.name(), self.version());
        self.deps().into_values().map(|(_, _, h)| (h, Some(by.clone()))).collect()
    }
    pub fn is_toolchain(&self) -> bool {
        self.0["publisher"].get("toolchain").is_some()
    }
    pub fn publisher(&self) -> String {
        if self.is_toolchain() { "toolchain".into() } else { self.0["publisher"]["keyId"].as_str().unwrap_or_default().into() }
    }
    /// What the library is for, in a line: its README's first paragraph when it was published.
    pub fn summary(&self) -> &str {
        self.0["summary"].as_str().unwrap_or_default()
    }
    /// The release notes' doc hash, when the publisher wrote some.
    pub fn notes(&self) -> Option<&str> {
        self.0["notes"].as_str()
    }
}

pub async fn load_release(store: &dyn ObjectStore, h: &str) -> CbResult<Value> {
    let Some(o) = store.get(&format!("releases/{h}")).await.map_err(store_err)? else {
        return Err(lib_error("S0906", format!("release {} is not in the store", short_hash(h)), &[], &[]));
    };
    let v: Value = serde_json::from_str(&o.body).map_err(|_| lib_error("S0902", format!("release {} is not a release record", short_hash(h)), &[], &[]))?;
    if !shadow_core::hash::hashes_to(h, &v["release"]) {
        return Err(lib_error(
            "S0902",
            format!("release {} does not hash to its key; refusing it", short_hash(h)),
            &[],
            &["someone changed the record after it was published"],
        ));
    }
    ShadowError::check_form(&v["release"], 1, format!("release {}", short_hash(h)))?;
    Ok(v)
}

/// The types an export shows its callers: a function's signature, a type's fields and
/// constructor arguments (an opaque type shows none), what is sent with a signal, or a table's
/// key and rows.
pub fn api_types(d: &Def) -> Vec<Type> {
    let mut types = vec![];
    match d {
        Def::Fn(t) | Def::Test(t) => types.push(t.sig.clone()),
        Def::Type(t) if t.opaque.is_none() => {
            for (_, ft) in t.record.iter().flatten() {
                types.push(ft.clone());
            }
            for (_, args) in t.variants.iter().flatten() {
                types.extend(args.iter().cloned());
            }
            types.extend(t.signal.clone());
        }
        Def::Table(t) => types.extend([t.key.clone(), t.row.clone()]),
        _ => {}
    }
    types
}
