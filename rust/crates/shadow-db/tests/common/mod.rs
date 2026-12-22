//! Where a test's database lives: a SQLite file in a temporary folder, or with
//! SHADOW_TEST_POSTGRES=host:port, a fresh Postgres database made for the test (as the role
//! `trusty`, which signs in without a password and may create databases).

#![allow(dead_code)]

use shadow_codebase::Codebase;
use shadow_db::{DriverModule, open_database};
use shadow_runtime::tables::block_on;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const DRIVERS: [&DriverModule; 2] = [&shadow_db_sqlite::DRIVER, &shadow_db_postgres::DRIVER];

pub fn sqlite_url(dir: &tempfile::TempDir) -> String {
    format!("sqlite:{}", dir.path().join("app.db").display())
}

/// A new, empty Postgres database, or None (the test is skipped) without SHADOW_TEST_POSTGRES.
pub fn postgres_url() -> Option<String> {
    let addr = std::env::var("SHADOW_TEST_POSTGRES").ok().filter(|a| !a.is_empty())?;
    static N: AtomicUsize = AtomicUsize::new(0);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
    let name = format!("shadow_test_{}_{}_{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst), stamp);
    let admin = open_database(&format!("postgres://trusty@{addr}/trusty?sslmode=disable"), &DRIVERS, None, None).unwrap_or_else(|e| panic!("{e}"));
    admin.connect().unwrap().inspect(&format!("CREATE DATABASE {name}")).unwrap();
    admin.close().unwrap();
    Some(format!("postgres://trusty@{addr}/{name}?sslmode=disable"))
}

pub fn skipped() {
    eprintln!("skipped: set SHADOW_TEST_POSTGRES=host:port to run against a Postgres server");
}

/// Pin shadowlang/db in a codebase as an app does, published from its source here (libs/db).
pub fn pin_db(cb: &mut Codebase) {
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../libs/db/db.shd")).unwrap();
    block_on(shadow_libs::blessed::pin_source(cb, "main", "agent:a", "shadowlang/db", "0.1.0", &source, &["Db"])).unwrap_or_else(|e| panic!("{e}"));
}
