//! A Shadowlang code store's own rules, served over HTTP: what has to sit next to the bytes and
//! hold even when every client is hostile, so that the code deciding what may run never depends
//! on code still waiting for approval. Any program granted the `CodeStore` effect serves stores
//! through these (`shadow serve --code-store`), and so does a single store's `shadow hub serve`.
//!
//! - [guard]: the checks on every write (content hashes, the trust log, signed environment
//!   records, fresh human approvals on strict environments, release signatures).
//! - [service]: one store's API (objects, list, batch, watch, packs, links, environment
//!   operations) with token scopes, and the passkey checks behind the setup, enroll and approval
//!   forms (`/ui/*`). `page.html` is the page of a store served on its own.
//! - [coherent], [routed], [prefixed]: a bucket lease with an in-memory copy, a bucket per
//!   environment, and key prefixes.
//! - [behind]: what the people a server serves read when its bucket fails.
//! - `codeview`, `deployview` and `requestview`: read-only JSON views of a store's code,
//!   environments and merge requests (`/v1/code`, `/v1/deploy`, `/v1/requests`).
//!
//! Many stores in one process, as `shadow serve --code-store <dir>` serves them to a program
//! (Shadow Hub is one):
//!
//! - [tenancy]: the host. Each store under its bucket lease, spread over machines, started on
//!   its first request and stopped when idle, or when others need the room; a store in a bucket
//!   of its own; the stores' sealed keys and files in the control state ([control]); usage per
//!   owner ([limits]).
//!   The program in front decides who is asking, which store, the plan's limits and where a
//!   store's own bucket is (the `CodeStoreRef` it passes); nothing here keeps a list of them.
//! - [ownbucket]: a bucket of a store's own: its address checks, and its key sealed under the
//!   master key for that store.
//! - [storehost]: [tenancy::StoreHost] as the server's `CodeStoreHost`.
//! - `tenancy::import_project`: a single-store Hub's store moved in, as
//!   `shadow hub project import` runs it.

pub mod behind;
mod branchview;
mod codeview;
pub mod coherent;
pub mod control;
mod deployview;
pub mod guard;
pub mod limits;
pub mod ownbucket;
pub mod prefixed;
pub mod releaseview;
mod requestview;
pub mod routed;
mod servers;
pub mod service;
pub mod storehost;
pub mod tenancy;

pub use guard::{GuardOptions, GuardedStore};
pub use service::{ProjectService, ServeStoreOptions, Served, TokenRecord, add_token, revoke_tokens, serve_store};
