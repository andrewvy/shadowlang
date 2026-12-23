//! Shadowlang's runtime: the evaluator, its builtins,
//! the effect handlers it ships with, and typed tables kept in an object store.

pub mod assets;
pub mod atomic;
pub mod background;
pub mod builtins;
pub mod bytes;
pub mod cells;
#[cfg_attr(target_family = "wasm", path = "co_wasm.rs")]
pub mod co;
pub mod compile;
mod cost;
pub mod crypto;
pub mod durable;
pub mod ended;
pub mod eval;
pub mod grown;
pub mod handlers;
pub mod html;
pub mod http;
pub mod images;
pub mod island;
pub mod items;
pub mod jets;
pub mod memory;
pub mod multipart;
#[cfg_attr(target_family = "wasm", path = "net_none.rs")]
pub mod net;
pub mod netguard;
pub mod objects;
mod ordered;
pub mod plan;
pub mod platform;
pub mod profile;
pub mod receive;
mod regions;
pub mod resources;
pub mod router;
pub mod rules;
pub mod schedule;
pub mod seal;
pub mod sse;
mod structural;
pub mod tablecheck;
pub mod tables;
pub mod task;
pub mod turns;
pub mod value;

pub use eval::{DEFAULT_FUEL, Defs, EffectEvent, EffectHandler, Error, Runtime, RuntimeOptions, rt_error};
pub use handlers::{CodebaseDefs, TestHandler};
pub use structural::{fnv, mix};
pub use value::{Value, from_json, show_value, to_json, value_equals};
