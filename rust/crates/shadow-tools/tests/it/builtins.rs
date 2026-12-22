//! `shadow doc` on what is built in.

use shadow_codebase::{Codebase, DocMap, NsMap};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_lang::core::{tables, written_builtins};
use shadow_store::{MemoryStore, ObjectStore};
use shadow_tools::docview::{DocView, doc_view};
use std::sync::Arc;

async fn page(envs: &mut Environments, name: &str) -> DocView {
    doc_view(envs, &NsMap::new(), &DocMap::default(), name).await.unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Each function, type, trait and effect, by the name that code writes.
#[tokio::test]
async fn everything_built_in_has_a_page() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let envs = &mut envs;
    let t = tables();
    let functions = written_builtins().map(|(n, _)| n).filter(|n| n.starts_with(|c: char| c.is_ascii_alphabetic()));
    let types = t.typedefs.iter().map(|(n, _)| n.as_str()).chain(t.builtin_types.iter().map(String::as_str));
    for name in functions.chain(types).chain(t.effects.iter().map(|(n, _)| n.as_str())) {
        let v = page(envs, name).await;
        assert!(!name.contains('@') && v.sig.as_deref().is_some_and(|s| s.contains(name)), "{name}: {:?}", v.sig);
        assert!(v.doc.is_some_and(|d| !d.summary().is_empty()), "{name} says nothing");
    }

    let shown =
        [("HttpFailure", "builtin type", "type HttpFailure =\n"), ("Eq", "builtin trait", "trait Eq<a> {\n  fn eq("), ("Json", "builtin type", "type Json")];
    for (name, kind, sig) in shown {
        let v = page(envs, name).await;
        assert_eq!((v.kind.as_str(), v.sig.as_deref().is_some_and(|s| s.contains(sig))), (kind, true), "{:?}", v.sig);
    }
    // The effects are those that it has itself: not the ones of the function that it is given.
    assert_eq!(page(envs, "List.map").await.effects, []);
    assert_eq!(page(envs, "Image.encode").await.effects, [("Derive".to_string(), true)]);
}
