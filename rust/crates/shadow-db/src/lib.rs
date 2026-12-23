//! Typed tables in a SQL database: the driver interface, how
//! rows map to columns, and the engine that migrates tables when a server swaps
//! versions. Drivers live in crates of their own.

mod atomic;
pub mod columns;
pub mod driver;
pub mod engine;
mod kept;
pub mod query;
pub mod sql;

pub use driver::{DRIVER_API, Database, DriverModule, SqlDriver, load_driver, open_database, safe_url};
pub use engine::{PrepareStep, SqlTables, told};
pub use shadow_runtime::tablecheck::{read_sql_state, sql_state_key};
