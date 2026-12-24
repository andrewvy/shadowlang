//! Shadowlang deploys: keys, signatures, the trust log and Hub signatures.

pub mod branches;
pub mod brings;
pub mod comments;
pub mod compare;
mod confirm;
pub mod conflicts;
pub mod data;
pub mod diff;
pub mod env;
pub mod gc;
mod handlers;
pub mod hub;
pub mod jobs;
pub mod keys;
pub mod labels;
pub mod limits;
pub mod lineage;
pub mod look;
pub mod platform;
pub mod propose;
pub mod records;
pub mod renew;
pub mod requests;
pub mod review;
pub mod routes;
pub mod secrets;
pub mod settings;
pub mod sigs;
pub mod sshsig;
pub mod tables;
pub mod tested;
pub mod testruns;
pub mod timing;
pub mod trust;
pub mod util;
pub mod waiting;
pub mod webauthn;
pub mod why;

use shadow_core::error::ShadowError;

pub type Error = Box<ShadowError>;
pub type Result<T> = std::result::Result<T, Error>;

pub fn err(code: &str, message: impl Into<String>) -> Error {
    Box::new(ShadowError::simple(code, message))
}

pub(crate) fn store_err(e: shadow_store::StoreError) -> Error {
    let code = match &e {
        shadow_store::StoreError::Auth(_) => "auth",
        shadow_store::StoreError::Guard(_) => "guard",
        shadow_store::StoreError::Config(_) => "config",
        shadow_store::StoreError::Store(_) => "store",
    };
    err(code, e.to_string())
}

pub use confirm::approved_with;
pub use hub::{HubKey, KeyEnv, NS_HUB, adopt_next_hub_key, env_allows, env_of_key, hub_bytes, load_hub_key, load_next_hub_key, verify_hub};
pub use keys::{Keyring, Sign, SoftwareSigner, SshKeygenSigner, check_pub_key, pub_key_path, sign_payload};
pub use trust::{
    BranchRule, EnvRule, NS_APPROVE, NS_MERGE, NS_TRUST, SigCheck, Signature, SignedEntry, Trust, TrustKey, TrustPolicy, append_trust, default_branch_rules,
    signed_bytes, webauthn_challenge, write_trust_root,
};
