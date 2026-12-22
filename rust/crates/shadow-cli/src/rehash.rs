//! `shadow store rehash`: move a workspace's store to the hash version this build writes.

use crate::approve::WAITS;
use crate::workspace::{R, Workspace, err};
use crate::{Args, out};
use serde_json::{Value, json};
use shadow_codebase::rehash::Rehash;
use shadow_core::hash::{self, short_hash};

pub async fn rehash_command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let target = hash::write_version();
    if let Some(to) = a.flag("to")
        && to != target.name
    {
        return Err(err("usage", format!("this build writes {} hashes; to move a store to {to}, run it with SHADOW_HASH_VERSION={to}", target.name)));
    }
    let dry_run = a.on("dry-run");
    let mut rh = Rehash::new(ws.store.clone(), target, dry_run);
    let mut lines = vec![];
    let mut branches = vec![];
    let mut envs = vec![];
    let mut waiting = vec![];

    let cb = &mut ws.envs.cb;
    for b in cb.branches().await? {
        let Some((ptr, etag)) = cb.get_branch(&b).await? else { continue };
        let ns = rh.hash(&ptr.ns).await?;
        let head = match &ptr.head {
            Some(h) => Some(rh.hash(h).await?),
            None => None,
        };
        if ns == ptr.ns && head == ptr.head {
            continue;
        }
        lines.push(format!("  branch {b}: {} -> {}", short_hash(&ptr.ns), short_hash(&ns)));
        branches.push(json!({ "branch": b, "from": ptr.ns, "to": ns }));
        if !dry_run {
            rh.flush().await?;
            let next = shadow_codebase::BranchPtr { v: ptr.v, ns, head, seq: ptr.seq + 1 };
            let body = serde_json::to_string(&next).map_err(|e| err("internal", e.to_string()))?;
            let ok = ws.store.put_if_match(&format!("refs/ns/{b}"), &body, Some(&etag)).await.map_err(|e| err("store", e.to_string()))?;
            if ok.is_none() {
                return Err(err("conflict", format!("branch {b} moved while it was being rehashed; run `shadow store rehash` again")));
            }
        }
    }

    for env in ws.envs.list().await? {
        match ws.envs.rehash(&env, &mut rh, &ws.identity).await {
            Ok(None) => {}
            Ok(Some(m)) => {
                lines.push(format!("  env {env}: {} -> {}", short_hash(&m.from), short_hash(&m.to)));
                envs.push(json!({ "env": env, "from": m.from, "to": m.to }));
            }
            Err(e) if e.code == "pending" => {
                let request = e.detail.get("request").cloned().unwrap_or(Value::Null);
                lines.push(format!("  env {env}: waiting for approval: {}", e.text));
                if let Some(id) = request.as_str() {
                    lines.push(format!("    a human approves the move once: shadow approve {id} --env {env}; then run `shadow store rehash` again"));
                }
                waiting.push(json!({ "env": env, "request": request }));
            }
            Err(e) => return Err(e),
        }
    }
    rh.flush().await?;

    let counts: Vec<String> = rh.written.iter().map(|(k, n)| format!("{n} {}", kind_word(k, *n))).collect();
    let changed = rh.changed().count();
    let verb = if dry_run { "would rehash" } else { "rehashed" };
    let mut human = vec![if changed == 0 && branches.is_empty() && envs.is_empty() {
        format!("the store is already in {} (nothing to rehash)", target.name)
    } else {
        format!("{verb} to {}: {}", target.name, if counts.is_empty() { "no objects".to_string() } else { counts.join(", ") })
    }];
    human.extend(lines);
    if rh.frozen_count() > 0 {
        human.push(format!("  {} hash(es) of signed library releases stay as they are until their publishers release them again", rh.frozen_count()));
    }
    if !dry_run && changed > 0 {
        human.push("old objects stay readable (and old #hashes resolve) until `shadow gc` removes what nothing uses".into());
    }
    out(
        json,
        &human.join("\n"),
        json!({ "to": target.name, "dryRun": dry_run, "written": rh.written, "branches": branches, "envs": envs, "waiting": waiting, "frozen": rh.frozen_count() }),
    );
    Ok(if waiting.is_empty() { 0 } else { WAITS })
}

fn kind_word(kind: &str, n: usize) -> &'static str {
    let one = n == 1;
    match kind {
        "defs" => {
            if one {
                "definition"
            } else {
                "definitions"
            }
        }
        "ns" => {
            if one {
                "namespace"
            } else {
                "namespaces"
            }
        }
        "patches" => {
            if one {
                "patch"
            } else {
                "patches"
            }
        }
        "evidence" => "evidence",
        "bundles" => {
            if one {
                "bundle"
            } else {
                "bundles"
            }
        }
        "releases" => {
            if one {
                "release"
            } else {
                "releases"
            }
        }
        _ => "objects",
    }
}
