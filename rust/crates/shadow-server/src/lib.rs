//! Shadowlang's HTTP runtime: serves an environment, follows its pointer, and
//! runs each request's evaluation in a coroutine so waiting on I/O holds no thread.

mod apart;
pub mod assets;
mod background;
mod claim;
pub mod codestore;
pub mod defs;
mod dev;
pub mod events;
pub mod files;
pub mod forward;
pub mod handler;
pub mod kept;
mod line;
pub mod live;
mod lives;
mod own;
pub mod pool;
pub mod queue;
pub mod server;
pub mod tells;
pub mod wire;

pub use apart::Apart;
pub use codestore::{CodeStoreBucket, CodeStoreBucketRequest, CodeStoreCaller, CodeStoreHost, CodeStoreRef, CodeStoreRequest, CodeStoreUsage};
pub use kept::KeptStore;
pub use server::{HEALTH_PATH, Held, REFRESH_PATH, ServeOptions, Server, match_route, serve};
