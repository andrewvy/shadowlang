//! Files kept in an environment's data, by sha256. A small one is a single object, its bytes as
//! base64 (`data/<env>/blobs/<sha>`). A larger one, which only `Files.receive` can save, is kept
//! in parts of raw bytes under an id of its own (`blobs/parts/<id>/<n>`) and a list that names
//! them (`blobs/lists/<sha>`), so nothing ever holds all of it.
//!
//! The parts are written before the file's sha256 is known. A list is written last and only once,
//! so a file is there whole or not at all. `shadow gc` removes parts that no list names.

use crate::handler::{blob_key, now_ms, rand36, touch_file};
use crate::server::{BrokeOff, break_off};
use base64::Engine;
use bytes::Bytes;
use shadow_deploy::gc::{FileParts, file_list_key, file_part_key};
use shadow_store::ObjectStore;
use std::sync::Arc;

/// A name for the parts of a file that starts to arrive now: when, for `shadow gc`, and at random.
pub fn new_parts_id() -> String {
    format!("{}-{}{}", now_ms(), rand36(), rand36())
}

pub async fn put_part(store: &dyn ObjectStore, env: &str, id: &str, n: i64, bytes: &[u8]) -> Result<(), String> {
    match store.put_bytes_if_absent(&file_part_key(env, id, n), bytes).await {
        Ok(true) => Ok(()),
        Ok(false) => Err("a part of the file was there already".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Keep a file that is one object.
pub async fn put_whole(store: &dyn ObjectStore, env: &str, sha: &str, bytes: &[u8]) -> Result<(), String> {
    // Note when it was saved before the bytes, so `shadow gc` never removes a file that a
    // request is about to point a row at.
    touch_file(store, env, sha, now_ms()).await?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    store.put_if_absent(&blob_key(env, sha), &b64).await.map_err(|e| e.to_string())?;
    Ok(())
}

/// Keep a file whose parts are all written.
pub async fn put_list(store: &dyn ObjectStore, env: &str, sha: &str, parts: &FileParts) -> Result<(), String> {
    touch_file(store, env, sha, now_ms()).await?;
    let list = serde_json::to_string(parts).map_err(|e| e.to_string())?;
    if !store.put_if_absent(&file_list_key(env, sha), &list).await.map_err(|e| e.to_string())? {
        // The same file was saved before: its parts serve for both.
        drop_parts(store, env, &parts.id, parts.count).await;
    }
    Ok(())
}

pub async fn drop_parts(store: &dyn ObjectStore, env: &str, id: &str, count: i64) {
    for n in 0..count {
        // What stays behind goes with the next `shadow gc`.
        let _ = store.delete(&file_part_key(env, id, n)).await;
    }
}

/// A saved file, as it is kept.
pub enum Saved {
    Whole(Vec<u8>),
    Parts(FileParts),
}

pub async fn find(store: &dyn ObjectStore, env: &str, sha: &str) -> Result<Option<Saved>, String> {
    if let Some(o) = store.get(&blob_key(env, sha)).await.map_err(|e| e.to_string())? {
        let bytes = base64::engine::general_purpose::STANDARD.decode(o.body.trim()).map_err(|e| format!("file {sha}: {e}"))?;
        return Ok(Some(Saved::Whole(bytes)));
    }
    let Some(o) = store.get(&file_list_key(env, sha)).await.map_err(|e| e.to_string())? else { return Ok(None) };
    serde_json::from_str(&o.body).map(|p| Some(Saved::Parts(p))).map_err(|e| format!("file {sha}: {e}"))
}

/// Whether a file is saved, without reading it if it is a large one.
pub async fn is_saved(store: &dyn ObjectStore, env: &str, sha: &str) -> Result<bool, String> {
    Ok(find(store, env, sha).await?.is_some())
}

async fn part(store: &dyn ObjectStore, env: &str, parts: &FileParts, n: i64) -> Result<Vec<u8>, String> {
    let key = file_part_key(env, &parts.id, n);
    store.get_bytes(&key).await.map_err(|e| e.to_string())?.ok_or_else(|| format!("{key} is missing"))
}

/// All of a file, for what needs it whole (an image to transform); Err if it is larger than `most`.
pub async fn read(store: &dyn ObjectStore, env: &str, sha: &str, most: i64) -> Result<Option<Vec<u8>>, String> {
    match find(store, env, sha).await? {
        None => Ok(None),
        Some(Saved::Whole(b)) => Ok(Some(b)),
        Some(Saved::Parts(p)) if p.size > most => Err(format!("file {sha} has {} bytes, too many to hold at once (up to {most})", p.size)),
        Some(Saved::Parts(p)) => {
            let mut out = Vec::with_capacity(p.size.max(0) as usize);
            for n in 0..p.count {
                out.extend(part(store, env, &p, n).await?);
            }
            Ok(Some(out))
        }
    }
}

/// The parts of a file one after another, each read once the one before it is on its way. The
/// stream breaks off if a part can't be read, after `failed` heard why.
pub fn stream(
    store: Arc<dyn ObjectStore>,
    env: String,
    parts: FileParts,
    failed: impl Fn(&str) + Send + Sync + 'static,
) -> impl futures::Stream<Item = Result<Bytes, BrokeOff>> + Send + Sync + 'static {
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let count = parts.count;
    tokio::spawn(async move {
        for n in 0..parts.count {
            // Room first, so a slow client has at most two parts waiting for it.
            let Ok(room) = tx.reserve().await else { return };
            match part(store.as_ref(), &env, &parts, n).await {
                Ok(b) => room.send(Bytes::from(b)),
                Err(e) => return failed(&e),
            }
        }
    });
    futures::stream::unfold((rx, count), |(mut rx, left)| async move {
        if left <= 0 {
            return None;
        }
        Some(match rx.recv().await {
            Some(b) => (Ok(b), (rx, left - 1)),
            None => (Err(break_off().await), (rx, 0)),
        })
    })
}
