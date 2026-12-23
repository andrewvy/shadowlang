//! Serve a small app for the tests of web features (web_*.rs).

use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::handler::Log;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

/// Options for a server on 127.0.0.1, on a free port.
pub fn local() -> ServeOptions {
    ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, ..Default::default() }
}

/// Edit `app` into a fresh codebase, promote it to prod with these routes (and the Events
/// grant), and serve prod.
#[allow(dead_code)]
pub async fn serve_app(app: &str, routes: &[(&str, &str)], opts: ServeOptions) -> (Server, tempfile::TempDir) {
    serve_app_granting(app, routes, &["Events"], opts).await
}

/// A port that refuses connections for as long as the socket is kept: it is taken, so no other
/// test's server gets it, and nothing listens on it.
pub fn refusing_port() -> (u16, tokio::net::TcpSocket) {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    (s.local_addr().unwrap().port(), s)
}

/// The same, granting these effects.
#[allow(dead_code)]
pub async fn serve_app_granting(app: &str, routes: &[(&str, &str)], grants: &[&str], opts: ServeOptions) -> (Server, tempfile::TempDir) {
    serve_app_in(Arc::new(MemoryStore::new()), app, routes, grants, opts).await
}

/// The same, keeping everything in this store.
#[allow(dead_code)]
pub async fn serve_app_in(store: Arc<dyn ObjectStore>, app: &str, routes: &[(&str, &str)], grants: &[&str], opts: ServeOptions) -> (Server, tempfile::TempDir) {
    serve_app_heard(store, app, routes, grants, opts, Arc::new(|_: &str| {})).await
}

/// The same, with what the server logs.
#[allow(dead_code)]
pub async fn serve_app_heard(
    store: Arc<dyn ObjectStore>,
    app: &str,
    routes: &[(&str, &str)],
    grants: &[&str],
    opts: ServeOptions,
    log: Log,
) -> (Server, tempfile::TempDir) {
    serve_app_with(store, (app, vec![]), routes, grants, opts, log).await
}

/// The same, with files beside the source, for the assets it declares.
#[allow(dead_code)]
pub async fn serve_app_with(
    store: Arc<dyn ObjectStore>,
    (app, assets): (&str, Vec<(String, Vec<u8>)>),
    routes: &[(&str, &str)],
    grants: &[&str],
    opts: ServeOptions,
    log: Log,
) -> (Server, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(app.into()), author: "agent:a".into(), intent: "x".into(), assets, ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes = routes.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), Some(grants.iter().map(|g| g.to_string()).collect()), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let srv = serve(Codebase::new(store), server_envs, "prod", opts, log).await.unwrap();
    (srv, dir)
}
