//! Which merge request offers a branch, as far as this folder knows: `.shadow/offered.json`. What is
//! saved on a branch isn't in its request until that is revised, and a save says so. Reading all of
//! a project's requests for that would take as long as the save itself, so it reads this one.

use crate::saving::store_of;
use crate::workspace::{Workspace, put};
use serde::{Deserialize, Serialize};
use shadow_deploy::look::Look;
use shadow_deploy::requests::{self, Request};
use shadow_tools::requestview::Reader;
use std::collections::BTreeMap;
use std::path::PathBuf;
use tokio::task::JoinHandle;

/// Branches whose requests are known, by the store that they are in.
#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Offered {
    stores: BTreeMap<String, BTreeMap<String, u64>>,
}

fn file(ws: &Workspace) -> PathBuf {
    ws.root.join("offered.json")
}

fn known(ws: &Workspace) -> Offered {
    std::fs::read(file(ws)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Branch `branch` is offered as this request now, or as none.
pub fn note(ws: &Workspace, branch: &str, n: Option<u64>) {
    let (was, mut now) = (known(ws), known(ws));
    let of = now.stores.entry(store_of(ws)).or_default();
    match n {
        Some(n) => of.insert(branch.into(), n),
        None => of.remove(branch),
    };
    now.stores.retain(|_, of| !of.is_empty());
    if now != was {
        // Without it, only the hint after a save is missing.
        let _ = put(&file(ws), serde_json::to_string(&now).unwrap_or_default().as_bytes());
    }
}

/// The request that offers a branch, on its way while something is saved there.
pub struct Asked {
    branch: String,
    read: Option<JoinHandle<Option<Request>>>,
}

/// Look for the request of `branch`. A program (`json`) isn't told of it.
pub fn ask(ws: &Workspace, branch: &str, json: bool) -> Asked {
    let n = known(ws).stores.get(&store_of(ws)).and_then(|of| of.get(branch)).copied();
    let read = |n| {
        let store = ws.store.clone();
        tokio::spawn(async move { requests::get(store.as_ref(), n).await.ok()?.map(|(r, _)| r) })
    };
    Asked { branch: branch.into(), read: n.filter(|_| !json).map(read) }
}

impl Asked {
    /// Now that the branch has changed: that its request doesn't have this.
    pub async fn says(self, ws: &Workspace, look: &Look) -> Option<String> {
        let r = self.read?.await.ok()??;
        if r.state != "open" || r.source != self.branch {
            note(ws, &self.branch, None);
            return None;
        }
        let revise = Reader { look: look.clone(), ..Reader::default() }.command("revise", &r);
        Some(format!("  {} #{} doesn't have this yet: {revise}", look.yellow("!"), r.n))
    }
}
