//! Branches that were deleted.
//!
//! Code, its history and its docs stay in a store for good, so all that a branch takes with it is
//! its name. What it stood for is noted below `refs/gone/`, and brings the branch back as it was.
//! Of several that had one name, that is the last.

use crate::docs::{DOCS_REF, DocsPtr};
use crate::{BranchPtr, CbResult, Codebase, err, store_err};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shadow_core::error::ShadowError;
use shadow_core::hash::sha256_hex;
use shadow_store::PARALLEL_READS;

const NS_REF: &str = "refs/ns/";
pub const GONE_REF: &str = "refs/gone/";

/// Where a deleted branch is noted. In a store that is a folder, `agent` would be the folder of
/// `agent/x`, so it isn't by the name.
fn key_of(name: &str) -> String {
    format!("{GONE_REF}{}", &sha256_hex(name)[..32])
}

/// The pointer of a branch that is on its way out. Nothing can be saved on that branch any more.
const GOING: &str = r#"{"v":1,"gone":true}"#;

/// A branch that was deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gone {
    pub v: u32,
    pub branch: String,
    /// What it had.
    pub ptr: BranchPtr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<DocsPtr>,
    /// Who deleted it, and when.
    pub by: String,
    pub at: String,
}

/// Whether this is what a deletion leaves until it is done, and not a branch.
pub(crate) fn is_going(pointer: &str) -> bool {
    pointer == GOING
}

impl Codebase {
    /// The branch of this name that was deleted last.
    pub async fn gone(&self, name: &str) -> CbResult<Option<Gone>> {
        self.gone_at(&key_of(name)).await
    }

    async fn gone_at(&self, key: &str) -> CbResult<Option<Gone>> {
        let Some(o) = self.store.get(key).await.map_err(store_err)? else { return Ok(None) };
        let unreadable = |e: serde_json::Error| err("integrity", format!("{key}, the note of a deleted branch, is unreadable: {e}"));
        let v: Value = serde_json::from_str(&o.body).map_err(unreadable)?;
        ShadowError::check_form(&v, 1, format!("{key}, the note of a deleted branch,"))?;
        serde_json::from_value(v).map(Some).map_err(unreadable)
    }

    /// Every branch that was deleted, the last one first.
    pub async fn all_gone(&self) -> CbResult<Vec<Gone>> {
        let keys = self.store.list(GONE_REF).await.map_err(store_err)?;
        let mut all = vec![];
        for some in keys.chunks(PARALLEL_READS) {
            for gone in join_all(some.iter().map(|key| self.gone_at(key))).await {
                all.extend(gone?);
            }
        }
        all.sort_by(|a, b| b.at.cmp(&a.at));
        Ok(all)
    }

    /// Delete a branch that is still at `ptr`, which was read with this `etag`. False: it has moved
    /// on since, and is as it was.
    pub async fn delete_branch(&self, name: &str, (ptr, etag): (&BranchPtr, &str), by: &str) -> CbResult<bool> {
        let docs = async || CbResult::Ok(self.docs_ptr(name).await?.map(|(docs, _)| docs));
        let older = self.gone(name).await?;
        let mut gone = Gone { v: 1, branch: name.into(), ptr: ptr.clone(), docs: docs().await?, by: by.into(), at: (self.clock)() };
        self.note_gone(name, Some(&gone)).await?;
        // A save that is under way read another pointer than it finds from here on, and fails.
        if self.store.put_if_match(&format!("{NS_REF}{name}"), GOING, Some(etag)).await.map_err(store_err)?.is_none() {
            self.note_gone(name, older.as_ref()).await?;
            return Ok(false);
        }
        let now = docs().await?;
        if now != gone.docs {
            gone.docs = now;
            self.note_gone(name, Some(&gone)).await?;
        }
        for key in [format!("{DOCS_REF}{name}"), format!("{NS_REF}{name}")] {
            self.store.delete(&key).await.map_err(store_err)?;
        }
        Ok(true)
    }

    /// Bring back the branch of this name that was deleted last, as `to`.
    pub async fn restore_branch(&self, name: &str, to: &str) -> CbResult<BranchPtr> {
        let Some(gone) = self.gone(name).await? else { return Err(err("missing", format!("no deleted branch named '{name}'"))) };
        self.new_branch(to, &gone.ptr).await?;
        if let Some(docs) = &gone.docs {
            self.first_docs(to, docs).await?;
        }
        self.note_gone(name, None).await?;
        Ok(gone.ptr)
    }

    /// Write what is known of a deleted branch, or forget it.
    async fn note_gone(&self, name: &str, gone: Option<&Gone>) -> CbResult<()> {
        let key = key_of(name);
        match gone {
            Some(gone) => self.put_over(&key, &serde_json::to_string(gone).expect("gone json")).await,
            None => self.store.delete(&key).await.map(|_| ()).map_err(store_err),
        }
    }

    /// Write the pointer of a branch that isn't there yet.
    pub(crate) async fn new_branch(&self, name: &str, ptr: &BranchPtr) -> CbResult<()> {
        let (key, body) = (format!("{NS_REF}{name}"), serde_json::to_string(ptr).expect("ptr json"));
        match self.store.put_if_match(&key, &body, None).await {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(e) => {
                // A branch is a file in a store that is a folder: `agent` can't be one beside `agent/x`.
                let inside = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'));
                let there = self.branches().await.unwrap_or_default();
                let Some(b) = there.iter().find(|b| inside(b, name) || inside(name, b)) else { return Err(store_err(e)) };
                return Err(err("exists", format!("there is a branch `{b}`, so there can't be one called `{name}`")));
            }
        }
        // A deletion that was cut off right before its end leaves the name taken.
        if let Some(there) = self.store.get(&key).await.map_err(store_err)?
            && is_going(&there.body)
            && self.store.put_if_match(&key, &body, Some(&there.etag)).await.map_err(store_err)?.is_some()
        {
            return Ok(());
        }
        Err(err("exists", format!("branch '{name}' already exists")))
    }

    /// Write the docs pointer of a new branch, over one that an older branch of its name left.
    pub(crate) async fn first_docs(&self, name: &str, docs: &DocsPtr) -> CbResult<()> {
        self.put_over(&format!("{DOCS_REF}{name}"), &serde_json::to_string(docs).expect("ptr json")).await
    }

    /// Write an object, whatever is there.
    async fn put_over(&self, key: &str, body: &str) -> CbResult<()> {
        let mut there = None;
        for _ in 0..5 {
            if self.store.put_if_match(key, body, there.as_deref()).await.map_err(store_err)?.is_some() {
                return Ok(());
            }
            there = self.store.get(key).await.map_err(store_err)?.map(|o| o.etag);
        }
        Err(err("contention", format!("{key} is changing too fast; try again")))
    }
}
