//! Load Shadowlang source into a fresh in-memory codebase (with std pinned) and run it.
#![allow(dead_code)]

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::collections::BTreeMap;
use std::sync::Arc;

pub struct Loaded {
    pub cb: Codebase,
    pub ns: BTreeMap<String, String>,
}

/// A codebase with std pinned and each source edited in, in order.
pub async fn load(sources: &[&str]) -> Loaded {
    load_as(sources, false).await
}

/// The same, of code that an earlier version may have saved.
pub async fn load_as(sources: &[&str], saved_before: bool) -> Loaded {
    load_with(sources, saved_before, vec![]).await
}

/// A PNG of 16 by 16 pixels, no two beside each other alike, so that it stays a picture with
/// something in it when it is made larger.
pub fn photo() -> Vec<u8> {
    let color = |x: u32, y: u32| [x * 97 + y * 31, x * 53 + y * 151, x * 13 + y * 71].map(|n| n as u8);
    let mut png = std::io::Cursor::new(vec![]);
    image::RgbImage::from_fn(16, 16, |x, y| image::Rgb(color(x, y))).write_to(&mut png, image::ImageFormat::Png).unwrap();
    png.into_inner()
}

/// With these files beside the sources, for the assets they declare.
pub async fn load_with(sources: &[&str], saved_before: bool, assets: Vec<(String, Vec<u8>)>) -> Loaded {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    shadow_libs::add_std(&mut cb, "main", "human:local").await.unwrap();
    for src in sources {
        let req = EditRequest {
            source: Some(src.to_string()),
            assets: assets.clone(),
            saved_before,
            author: "agent:test".into(),
            intent: "test".into(),
            ..Default::default()
        };
        if let Err(e) = cb.edit("main", &req).await {
            panic!("edit refused: {}", serde_json::to_string_pretty(&e.to_json()).unwrap_or_default());
        }
    }
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for h in ns.values() {
        cb.get_def(h).await.unwrap();
    }
    Loaded { ns: ns.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), cb }
}

impl Loaded {
    pub fn runtime(&self, fuel: i64) -> Runtime {
        let defs = FrozenDefs::of(&self.cb);
        Runtime::new(defs as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(fuel) })
    }

    /// Call `name` with `args` and a fresh fuel budget; Err is the runtime's message.
    pub fn call(&self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        let h = self.ns.get(name).unwrap_or_else(|| panic!("no definition {name}"));
        self.runtime(50_000_000).call(h, args).map_err(|e| e.text.clone())
    }

    /// Fuel `name` takes with `args`.
    pub fn fuel(&self, name: &str, args: Vec<Value>) -> i64 {
        let rt = self.runtime(1_000_000_000);
        rt.call(&self.ns[name], args).unwrap();
        1_000_000_000 - rt.fuel_left()
    }

    /// Run every definition whose name starts with `prefix` (no arguments, answering Bool) and
    /// panic with the names of the ones that didn't answer true.
    pub fn checks(&self, prefix: &str) -> usize {
        let mut bad = vec![];
        let mut n = 0;
        for name in self.ns.keys().filter(|k| k.starts_with(prefix)) {
            n += 1;
            match self.call(name, vec![]) {
                Ok(Value::Bool(true)) => {}
                Ok(v) => bad.push(format!("{name} answered {}", shadow_runtime::value::show_value(&v))),
                Err(e) => bad.push(format!("{name} failed: {e}")),
            }
        }
        assert!(n > 0, "no definitions start with {prefix}");
        assert!(bad.is_empty(), "{} of {n} checks failed:\n{}", bad.len(), bad.join("\n"));
        n
    }
}

/// Run std's own `test` blocks, as std is built by this toolchain. Panics naming the failures;
/// answers how many ran.
pub async fn std_tests() -> usize {
    let std = shadow_libs::std_release().await.unwrap();
    let mut cb = Codebase::new(std.store.clone());
    let ns = cb.get_ns(std.release.ns()).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let mut tests = vec![];
    for (name, h) in ns.iter() {
        if matches!(&*cb.get_def(h).await.unwrap(), shadow_core::ast::Def::Test(_)) {
            tests.push((name.to_string(), h.to_string()));
        }
    }
    let defs = FrozenDefs::of(&cb);
    let defs = defs as Arc<dyn Defs>;
    let run = |h: &str| {
        Runtime::new(defs.clone(), RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(5_000_000) }).call(h, vec![])
    };
    let bad: Vec<String> = tests
        .iter()
        .filter_map(|(name, h)| match run(h) {
            Ok(Value::Bool(true)) => None,
            Ok(_) => Some(format!("{name} returned false")),
            Err(e) => Some(format!("{name} failed: {}", e.text)),
        })
        .collect();
    assert!(bad.is_empty(), "std tests failed:\n{}", bad.join("\n"));
    tests.len()
}

pub mod fake;

/// The passkeys library's source (rust/test-libs/).
pub const PASSKEYS: &str = include_str!("../../../../test-libs/passkeys.shd");

/// A codebase with std and shadowlang/passkeys pinned (published from source to a fresh folder
/// registry with a software key), then each source edited in.
pub async fn load_with_passkeys(sources: &[&str]) -> Loaded {
    use shadow_deploy::keys::Keyring;
    use shadow_libs::{AddOptions, PublishOptions, Registry};
    use shadow_store::{DirStore, ObjectStore};
    let reg_dir = tempfile::tempdir().unwrap().keep();
    let reg = Registry::new(Arc::new(DirStore::open(&reg_dir).unwrap()), reg_dir.display().to_string());
    let key_dir = tempfile::tempdir().unwrap().keep();
    let signer = Keyring::new(key_dir, Arc::new(MemoryStore::new())).unwrap().ensure("human:publisher").await.unwrap();

    let mut lib = Codebase::new(Arc::new(MemoryStore::new()) as Arc<dyn ObjectStore>);
    lib.init().await.unwrap();
    shadow_libs::add_std(&mut lib, "main", "human:local").await.unwrap();
    lib.update_docs("main", &mut |_, base| {
        let mut m = base.clone();
        m.lib = Some("shadowlang/passkeys".into());
        Ok(m)
    })
    .await
    .unwrap();
    if let Err(e) = lib
        .edit("main", &EditRequest { source: Some(PASSKEYS.into()), author: "human:publisher".into(), intent: "passkeys".into(), ..Default::default() })
        .await
    {
        panic!("the passkeys library does not check: {}", serde_json::to_string_pretty(&e.to_json()).unwrap_or_default());
    }
    shadow_libs::publish_library(
        &mut lib,
        PublishOptions {
            branch: "main",
            name: "shadowlang/passkeys",
            version: "1.0.0",
            registry: &reg,
            signer: &signer,
            handoff: None,
            time: None,
            notes: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("publish refused: {}", e.message()));

    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    shadow_libs::add_std(&mut cb, "main", "human:local").await.unwrap();
    let added = shadow_libs::add_library(
        &mut cb,
        AddOptions {
            branch: "main",
            author: "human:me",
            name: "shadowlang/passkeys",
            version: None,
            registry: Some(&reg),
            alias: None,
            allow: vec![],
            require_human: false,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("add refused: {}", e.message()));
    assert_eq!(added.alias, "passkeys");
    assert!(added.verified.footprint.is_empty(), "the library is pure: {:?}", added.verified.footprint);
    for src in sources {
        if let Err(e) =
            cb.edit("main", &EditRequest { source: Some(src.to_string()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await
        {
            panic!("edit refused: {}", serde_json::to_string_pretty(&e.to_json()).unwrap_or_default());
        }
    }
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    Loaded { ns: ns.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), cb }
}
