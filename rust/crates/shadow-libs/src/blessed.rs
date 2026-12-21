//! The blessed libraries (shadowlang/*) whose source lives in this repository (libs/), for code
//! that builds a codebase in memory, such as benches. A workspace on disk pins them with
//! `shadow lib publish` and `shadow lib add` instead.

use crate::{AddOptions, PublishOptions, Registry, Result, add_library, publish_library};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::keys::SoftwareSigner;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

/// shadowlang/passkeys: WebAuthn passkeys over std.Crypto and std.Cbor.
pub const PASSKEYS: &str = include_str!("../libs/passkeys/passkeys.shd");

/// (name, version, source) of each blessed library, in the order they can be published.
pub const LIBRARIES: [(&str, &str, &str); 1] = [("shadowlang/passkeys", "1.0.0", PASSKEYS)];

/// Publish every blessed library from its source to a registry in memory, signed by a key made
/// for the purpose, and pin each in `cb` under its default alias. Only for codebases in memory:
/// the signature names no one, and nothing outside this call ever sees the registry.
pub async fn pin_in_memory(cb: &mut Codebase, branch: &str, author: &str) -> Result<()> {
    let reg = Registry::new(Arc::new(MemoryStore::new()), "memory");
    let signer = SoftwareSigner::new("agent:blessed", ed25519_dalek::SigningKey::from_bytes(&[7; 32]));
    for (name, version, source) in LIBRARIES {
        let mut lib = Codebase::new(Arc::new(MemoryStore::new()) as Arc<dyn ObjectStore>);
        lib.init().await?;
        crate::add_std(&mut lib, "main", author).await?;
        lib.edit("main", &EditRequest { source: Some(source.into()), author: author.into(), intent: format!("{name} {version}"), ..Default::default() })
            .await?;
        publish_library(&mut lib, PublishOptions { branch: "main", name, version, registry: &reg, signer: &signer, handoff: None, time: None, notes: None })
            .await?;
        add_library(cb, AddOptions { branch, author, name, version: Some(version), registry: Some(&reg), alias: None, allow: vec![], require_human: false })
            .await?;
    }
    Ok(())
}
