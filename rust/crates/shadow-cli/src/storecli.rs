//! `shadow store upgrade | repack | info`: a store's format (see docs/storage.md).

use crate::Args;
use crate::workspace::{Opened, R, env_var, err, open_store, read_config, workspace_root};
use serde_json::json;
use shadow_store::packed::{FORMAT, PACKED, PackedStore, read_format, upgrade};
use shadow_store::{DirStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;

/// The store a command names (a folder or a bucket address), or this workspace's own.
fn target(a: &Args) -> R<(Arc<dyn ObjectStore>, String, bool)> {
    if let Some(addr) = a.pos.get(2) {
        if shadow_store::bucket::is_bucket_url(addr) {
            let vars: std::collections::HashMap<String, String> = std::env::vars().collect();
            let b = shadow_store::bucket::open_bucket(addr, &vars).map_err(|e| err("usage", e.to_string()))?;
            return Ok((Arc::new(b), addr.clone(), false));
        }
        if addr.contains("://") {
            return Err(err("usage", "a Hub's store is upgraded on the Hub, not by a client: name a folder or a bucket"));
        }
        let dir = PathBuf::from(addr);
        return Ok((Arc::new(DirStore::open(&dir).map_err(|e| err("store", format!("{}: {e}", dir.display())))?), dir.display().to_string(), false));
    }
    let root = workspace_root();
    let config = read_config(&root);
    let url = env_var("SHADOW_STORE").or_else(|| config.get("store").and_then(|v| v.as_str()).map(str::to_string));
    match open_store(&root, url.as_deref())? {
        Opened::Plain(s) => {
            let own = url.is_none();
            Ok((s, url.unwrap_or_else(|| root.join("store").display().to_string()), own))
        }
        Opened::Hub(_) => Err(err("usage", "this workspace's store is a Hub: a Hub's store is upgraded on the Hub, not by a client")),
    }
}

fn grace_ms(a: &Args) -> R<i64> {
    match a.flag("grace") {
        None => Ok(24 * 3_600_000),
        Some(g) => Ok(shadow_deploy::gc::parse_duration(g).map_err(|e| err("usage", e.to_string()))? as i64),
    }
}

pub async fn command(a: &Args, json: bool) -> R<u8> {
    let sub = a.pos.get(1).map(String::as_str).unwrap_or("");
    let (store, name, own) = target(a)?;
    let fail = |e: shadow_store::StoreError| err("store", e.to_string());
    match sub {
        "upgrade" => {
            // A workspace store that `shadow hub serve` serves goes to clients through a Hub that
            // reads loose objects only.
            if own && workspace_root().join("service").exists() && !a.on("force") {
                return Err(err(
                    "usage",
                    "this workspace's store is served by `shadow hub serve` (.shadow/service), which reads loose objects only: clients would stop finding new code. Pass --force if nothing serves it any more.",
                ));
            }
            let before = read_format(store.as_ref()).await.map_err(fail)?;
            let r = upgrade(store).await.map_err(fail)?;
            let text = match &r {
                None => format!("{name} is already format {FORMAT}"),
                Some(r) => format!(
                    "{name}: format {before} -> {FORMAT}. Packed {} objects into {}; the {} loose copies stay until `shadow store repack` after the grace period (1d).\nOnly this build and newer read it now. A Hub that serves this store (shadow hub serve --objects / --env-objects) must be updated first.",
                    r.objects,
                    r.pack.as_deref().map(|p| format!("pack {}", &p[..12])).unwrap_or_else(|| "no pack (nothing to pack yet)".into()),
                    r.loose_packed
                ),
            };
            crate::out(json, &text, json!({ "store": name, "from": before, "format": FORMAT, "repack": r }));
            Ok(0)
        }
        "repack" => {
            let s = PackedStore::new(store);
            let r = s.repack(grace_ms(a)?).await.map_err(fail)?;
            let mut lines = vec![];
            match &r.pack {
                Some(p) => lines.push(format!("packed {} objects ({} packs, {} loose) into pack {}", r.objects, r.packs_before, r.loose_packed, &p[..12])),
                None => lines.push("nothing to pack: one pack and no loose code".into()),
            }
            if r.packs_deleted + r.loose_deleted > 0 {
                lines.push(format!("deleted {} retired packs and {} loose copies", r.packs_deleted, r.loose_deleted));
            }
            if r.waiting > 0 {
                lines.push(format!("{} retired sets wait for the grace period", r.waiting));
            }
            crate::out(json, &lines.join("\n"), json!({ "store": name, "repack": r }));
            Ok(0)
        }
        "info" => {
            let s = PackedStore::new(store.clone());
            let format = s.format().await.map_err(fail)?;
            let ix = s.index().await.map_err(fail)?;
            let mut loose = 0;
            for p in PACKED {
                loose += store.list(p).await.map_err(fail)?.len();
            }
            let packed: usize = ix.packs.values().map(|p| p.keys.len()).sum();
            let bytes: u64 = ix.packs.values().map(|p| p.size).sum();
            let text = format!(
                "{name}\nformat {format}\n{} packs, {packed} objects, {} KB\n{loose} loose code objects\n{} retired sets waiting",
                ix.packs.len(),
                bytes / 1024,
                ix.retired.len()
            );
            crate::out(
                json,
                &text,
                json!({ "store": name, "format": format, "packs": ix.packs.len(), "packed": packed, "bytes": bytes, "loose": loose, "retired": ix.retired.len() }),
            );
            Ok(0)
        }
        _ => Err(err("usage", "shadow store upgrade|repack|info [<folder>|<bucket address>] [--grace 1d] [--force]")),
    }
}
