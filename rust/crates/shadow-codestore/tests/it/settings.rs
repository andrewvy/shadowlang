//! `server.json`: the tokens of a store, and who may approve changes to it.

use crate::common::{client, tmp};
use shadow_codestore::{ServeStoreOptions, add_token, revoke_tokens, serve_store};
use std::path::Path;
use std::sync::Arc;

fn options(dir: &Path) -> ServeStoreOptions {
    ServeStoreOptions { dir: dir.into(), port: 0, log: Some(Arc::new(|_: &str| {})), ..Default::default() }
}

/// Taken as a store without settings, it would forget all of them with the next one it writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn damaged_settings_are_not_taken_as_none() {
    let dir = tmp();
    let token = add_token(&dir, "human:morgan", &["admin".into()], None).unwrap();
    let svc = serve_store(options(&dir)).await.unwrap();
    let asks = || async { client().get(format!("{}/v1/deploy/envs", svc.url)).bearer_auth(&token).send().await.unwrap().status().as_u16() };
    assert_eq!(asks().await, 200);

    let file = dir.join("server.json");
    let whole = std::fs::read_to_string(&file).unwrap();
    let part = &whole[..whole.len() / 2];
    std::fs::write(&file, part).unwrap();
    assert_eq!(asks().await, 401);
    let says = |e: String| assert!(e.starts_with(&format!("could not read {}, which holds this store's tokens", file.display())), "{e}");
    says(add_token(&dir, "human:ada", &["write".into()], None).unwrap_err().message());
    says(revoke_tokens(&dir, "human:morgan").unwrap_err().message());
    says(serve_store(options(&dir)).await.err().unwrap().message());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), part);

    std::fs::write(&file, &whole).unwrap();
    assert_eq!(asks().await, 200);
}
