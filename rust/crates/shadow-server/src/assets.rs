//! Serving assets: `GET /_shadow/a/<sha256>.<ext>` for source assets and the files recipes made,
//! `GET /_shadow/d/<key>` for a recipe linked in a page, by its key, and `GET /_shadow/i/<key>` for
//! the script of an island. The page's own script adds one from there, and no app can put anything there.
//!
//! An asset's URL is the hash of its bytes, so its answer never changes: it is served with a
//! year of `immutable` caching. Only assets the loaded code declares are served, and the bytes
//! are checked against their hash on every read from the store, since a kept copy or a bucket
//! is not trusted because it was kept.

use bytes::Bytes;
use shadow_core::asset::{asset_key, ext_for, read_asset_body};
use shadow_store::ObjectStore;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

pub const ASSET_PREFIX: &str = "/_shadow/a/";
pub const DERIVED_PREFIX: &str = "/_shadow/d/";

/// The recipe key (64 hex digits) a request path names, if it is a recipe URL, and whether it is
/// that of an island's script.
pub fn parse_derived(path: &str) -> Option<(&str, bool)> {
    let script = path.strip_prefix(shadow_runtime::island::PREFIX);
    let hex = script.or_else(|| path.strip_prefix(DERIVED_PREFIX))?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())).then_some((hex, script.is_some()))
}

/// How many bytes of assets a server keeps in memory.
const CACHE_BYTES: usize = 64 * 1024 * 1024;

/// The largest one that it keeps.
const LARGEST: usize = CACHE_BYTES / 4;

#[derive(Default)]
pub struct AssetCache {
    inner: Arc<Mutex<Cache>>,
    /// Held by the one compression that is going on.
    packing: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct Cache {
    by_sha: HashMap<String, (String, Bytes)>,
    order: VecDeque<String>,
    bytes: usize,
}

pub enum Served {
    Found { media: String, body: Bytes },
    NotFound,
}

/// The sha and extension a request path names, if it is an asset URL at all.
pub fn parse(path: &str) -> Option<(&str, &str)> {
    let tail = path.strip_prefix(ASSET_PREFIX)?;
    let (sha, ext) = tail.split_once('.')?;
    (sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())).then_some((sha, ext))
}

impl Cache {
    fn put(&mut self, sha: &str, media: String, body: Bytes) {
        if body.len() > LARGEST || self.by_sha.contains_key(sha) {
            return;
        }
        self.bytes += body.len();
        self.by_sha.insert(sha.to_string(), (media, body));
        self.order.push_back(sha.to_string());
        while self.bytes > CACHE_BYTES {
            let Some(old) = self.order.pop_front() else { break };
            if let Some((_, b)) = self.by_sha.remove(&old) {
                self.bytes -= b.len();
            }
        }
    }
}

impl AssetCache {
    fn get(&self, sha: &str) -> Option<(String, Bytes)> {
        self.inner.lock().unwrap().by_sha.get(sha).cloned()
    }

    fn put(&self, sha: &str, media: String, body: Bytes) {
        self.inner.lock().unwrap().put(sha, media, body);
    }

    /// An answer with a WebAssembly module in the coding that the client takes, if it takes one. Modules are megabytes, so each
    /// is compressed once and well, away from other requests, and kept. One that stays too large to keep is sent as it is.
    pub async fn packed(&self, sha: &str, body: Bytes, coding: &'static str) -> Option<Bytes> {
        let name = format!("{sha}.{coding}");
        let kept = || self.get(&name).map(|(_, b)| Some(b).filter(|b| !b.is_empty()));
        if let Some(b) = kept() {
            return b;
        }
        // Who asks meanwhile waits for it. The work goes on when the client has gone, and is kept all the same.
        let turn = self.packing.clone().lock_owned().await;
        if let Some(b) = kept() {
            return b;
        }
        let cache = self.inner.clone();
        let work = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let out = match coding {
                "br" => crate::server::brotli(&body, 9),
                _ => crate::server::gzip(&body),
            };
            let out = Some(Bytes::from(out?)).filter(|b| b.len() <= LARGEST);
            cache.lock().unwrap().put(&name, String::new(), out.clone().unwrap_or_default());
            out
        });
        work.await.ok()?
    }

    /// The asset `sha`: a source asset if `declared` says the loaded code names it, else a file
    /// a recipe made in environment `env`.
    pub async fn serve(&self, store: &dyn ObjectStore, sha: &str, ext: &str, declared: bool, env: &str) -> Result<Served, String> {
        let (media, body) = match self.get(sha) {
            Some(x) => x,
            None => {
                // A source asset the code declares, or a file a recipe made: in this environment's
                // data, or made by promote for a static recipe.
                let keys =
                    if declared { vec![asset_key(sha)] } else { vec![crate::handler::output_key(env, sha), shadow_runtime::handlers::cache_output_key(sha)] };
                let mut found = None;
                for k in keys {
                    if let Some(o) = store.get(&k).await.map_err(|e| e.to_string())? {
                        found = Some((k, o));
                        break;
                    }
                }
                let Some((key, o)) = found else { return Ok(Served::NotFound) };
                let (media, bytes) = read_asset_body(&key, &o.body)?;
                let body = Bytes::from(bytes);
                self.put(sha, media.clone(), body.clone());
                (media, body)
            }
        };
        // One URL per asset: the extension is the one its media type has.
        if ext != ext_for(&media) {
            return Ok(Served::NotFound);
        }
        Ok(Served::Found { media, body })
    }
}

/// The headers an asset is served with.
pub fn headers(media: &str) -> Vec<(String, String)> {
    let mut hs = vec![
        ("content-type".to_string(), if media.starts_with("text/") { format!("{media}; charset=utf-8") } else { media.to_string() }),
        ("cache-control".to_string(), "public, max-age=31536000, immutable".to_string()),
        ("x-content-type-options".to_string(), "nosniff".to_string()),
    ];
    // Opened on its own, an SVG is a document: it may not run anything.
    if media == "image/svg+xml" {
        hs.push(("content-security-policy".to_string(), "sandbox; default-src 'none'; style-src 'unsafe-inline'".to_string()));
    }
    hs
}
