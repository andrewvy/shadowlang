//! Shadowlang's store formats, shared by every other crate: canonical JSON,
//! sh1 content hashes, name stripping, content-address checks and the file store.
//!
//! These must stay byte-compatible with every store already written: the tests in
//! `tests/corpus.rs` check them against the frozen corpus.

pub mod asset;
pub mod ast;
pub mod error;
pub mod fsstore;
pub mod hash;
pub mod key;
pub mod log;
pub mod nested;
pub mod strip;
pub mod text;
pub mod trace;
pub mod verify;
pub mod version;

pub use fsstore::{FsStore, StoredObject};
pub use hash::{canonical, etag_of, hash_of, short_hash, try_hash_of};
pub use strip::{def_key, strip_names, strip_names_owned};
pub use verify::check_object;
