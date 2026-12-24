//! The store side of format 2 for a service that holds a bucket and serves it to clients (a
//! Hub): what its pack endpoints call (see "Hub pack endpoints" in docs/storage.md). Plain
//! functions over an ObjectStore, with no HTTP in them, so an HTTP service or a runtime effect
//! can call them alike.
//!
//! A client's pack is never trusted. `PackHost::accept` takes the bytes and, before anything is
//! written:
//!
//!   - refuses more than `Limits::max_bytes` sent, more than `max_objects` objects, or more than
//!     `max_raw` bytes once decompressed (it reads the sizes from the pack's index first), and
//!     waits until there is room in memory for those;
//!   - parses the whole pack (its trailer hash, index and block bounds: pack::Pack::parse);
//!   - takes only dictionaries it offers, and keys under defs/, ns/ and patches/ that name one
//!     file in one folder;
//!   - rebuilds every namespace stored as a change (its bases from the same pack or the store,
//!     at most nsdelta::MAX_CHAIN links inside the pack), then checks every object against its
//!     key with shadow_core::verify::check_object, the namespace in full. A namespace whose
//!     chain, counted through the store, would pass nsdelta::MAX_CHAIN is stored whole;
//!   - asks the caller's `allow` about every key and full body (token scopes, write_check).
//!
//! Then it stores the objects with its own pack writer (a new pack, named by its own bytes) and
//! adds that pack to `packs/index` by compare-and-swap, folding in small packs. The client's
//! bytes are never stored as they came.

use crate::cache::safe_key;
use crate::nsdelta::{self, Names, Stored};
use crate::pack::{Pack, builtin_dictionary, is_content_name};
use crate::packed::{FORMAT, FORMAT_KEY, INDEX_KEY, NAMES_BYTES, PackedStore, RepackReport, is_packed_key, upgrade};
use crate::recent::Recent;
use crate::room::{MOST, Room, takes};
use crate::{ObjectStore, PackAccepted, PackSupport, Result, StoreError};
use shadow_core::StoredObject;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

/// What one pack sent to a store service may be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Bytes as sent. Under 1 MB, so a Hub on several machines can send a request on (fly-replay).
    pub max_bytes: usize,
    pub max_objects: usize,
    /// Bytes once decompressed: what checking the pack costs in memory.
    pub max_raw: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { max_bytes: 900 * 1024, max_objects: 5000, max_raw: 32 * 1024 * 1024 }
    }
}

/// Why a pack was refused: an HTTP status and error code for the service to answer with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// 400 not a pack or a key it may not hold, 403 `allow` refused, 409 the store takes no packs,
    /// 413 over a limit, 422 an object that does not match its key, 500 the store failed, 503 no
    /// room now.
    pub status: u16,
    /// usage, guard, format, too_large, hash, store, unavailable.
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}): {}", self.status, self.code, self.message)
    }
}

fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal { status, code, message: message.into() }
}

fn store_failed(e: StoreError) -> Refusal {
    refuse(500, "store", e.to_string())
}

/// Keys only the service writes: clients may not write them through the plain object calls
/// (`PUT /v1/o/..`, `/v1/batch`), or they could point the index at anything.
pub fn reserved(key: &str) -> bool {
    key == FORMAT_KEY || key.starts_with("packs/") || key.starts_with("dicts/")
}

/// Namespaces by their hash: the names, and the links to a whole one.
type Rebuilt = Recent<String, (Arc<Names>, usize)>;

fn keep(done: &mut Rebuilt, h: &str, names: Arc<Names>, depth: usize) {
    let size = nsdelta::in_memory(&names).min(NAMES_BYTES / 2);
    done.put(h.to_string(), (names, depth), size);
}

pub struct PackHost {
    store: Arc<PackedStore>,
    pub limits: Limits,
    room: Room,
}

impl PackHost {
    /// Over the bucket itself (not a guard over it): the service checks writes with `accept`.
    pub fn new(bucket: Arc<dyn ObjectStore>) -> PackHost {
        PackHost { store: Arc::new(PackedStore::new(bucket)), limits: Limits::default(), room: Room::default() }
    }

    pub fn with_limits(mut self, limits: Limits) -> PackHost {
        self.limits = limits;
        self
    }

    /// Packs share this room with whoever else has it.
    pub fn with_room(mut self, room: Room) -> PackHost {
        self.room = room;
        self
    }

    /// The bucket as clients see it: packed objects come out of packs. The service's object
    /// reads (`GET /v1/o`, `/v1/list`) and writes go through this.
    pub fn store(&self) -> Arc<dyn ObjectStore> {
        self.store.clone()
    }

    /// Make the bucket format 2 if it is not yet (`shadow store upgrade` on the service's side).
    pub async fn enable(&self) -> Result<Option<RepackReport>> {
        let r = upgrade(self.store.inner.clone()).await?;
        self.store.forget().await;
        Ok(r)
    }

    /// What to put in `/v1/info` as `packs`: None while the bucket is format 1.
    pub async fn support(&self) -> Result<Option<PackSupport>> {
        if self.store.format().await? < FORMAT {
            return Ok(None);
        }
        let mut dicts = self.store.dicts().await?;
        let builtin = builtin_dictionary().id.clone();
        if !dicts.contains(&builtin) {
            dicts.push(builtin);
        }
        Ok(Some(PackSupport { v: 1, dicts, max_bytes: self.limits.max_bytes, max_objects: self.limits.max_objects }))
    }

    /// `packs/index` as the bucket has it now, with its tag (`GET /v1/packs/index`).
    pub async fn index(&self) -> Result<Option<StoredObject>> {
        self.store.inner.get(INDEX_KEY).await
    }

    /// What an index says to a client that reads this version of it (`?v=`). One from before the
    /// lists asks for none: it gets every pack with its keys.
    pub async fn index_for(&self, version: u32, index: String) -> Result<String> {
        if version >= crate::index::VERSION {
            return Ok(index);
        }
        match self.store.in_full(&index).await? {
            None => Ok(index),
            Some(full) => serde_json::to_string(&full).map_err(|e| StoreError::Store(e.to_string())),
        }
    }

    /// The bytes of a pack or a list (`GET /v1/packs/<name>`). None for a name that is not one.
    pub async fn pack(&self, name: &str) -> Result<Option<Vec<u8>>> {
        if !is_content_name(name) {
            return Ok(None);
        }
        self.store.inner.get_bytes(&format!("packs/{name}")).await
    }

    /// A dictionary's bytes (`GET /v1/dicts/<name>`).
    pub async fn dictionary(&self, name: &str) -> Result<Option<Vec<u8>>> {
        if !is_content_name(name) {
            return Ok(None);
        }
        let builtin = builtin_dictionary();
        if builtin.id == name {
            return Ok(Some(builtin.bytes.clone()));
        }
        self.store.inner.get_bytes(&format!("dicts/{name}")).await
    }

    /// One pack for everything, deleting what it replaced `grace_ms` ago (an upkeep job).
    pub async fn repack(&self, grace_ms: i64) -> Result<RepackReport> {
        self.store.repack(grace_ms).await
    }

    /// Check a pack a client sent and store its objects (`POST /v1/packs`). `allow(key, body)`
    /// is the service's own rule for a write of that object by that caller, with the body in
    /// full: the same checks a single create-only write of it would get.
    pub async fn accept<F, Fut>(&self, bytes: Vec<u8>, allow: F) -> std::result::Result<PackAccepted, Refusal>
    where
        F: Fn(String, String) -> Fut,
        Fut: Future<Output = std::result::Result<(), String>>,
    {
        let (l, sent) = (&self.limits, bytes.len());
        if sent > l.max_bytes {
            return Err(refuse(413, "too_large", format!("a pack may be at most {} bytes; this one is {sent}", l.max_bytes)));
        }
        let Some(offered) = self.support().await.map_err(store_failed)? else {
            return Err(refuse(409, "format", "this store keeps loose objects only (format 1)"));
        };
        let pack = tokio::task::spawn_blocking(move || Pack::parse(bytes))
            .await
            .map_err(|e| refuse(500, "store", e.to_string()))?
            .map_err(|e| refuse(400, "usage", e.0))?;
        if pack.len() > l.max_objects {
            return Err(refuse(413, "too_large", format!("a pack may hold at most {} objects; this one holds {}", l.max_objects, pack.len())));
        }
        if pack.raw_size() > l.max_raw {
            return Err(refuse(413, "too_large", format!("a pack may hold at most {} bytes decompressed; this one says {}", l.max_raw, pack.raw_size())));
        }
        if let Some(k) = pack.keys().find(|k| !is_packed_key(k) || !safe_key(k)) {
            return Err(refuse(400, "usage", format!("{k}: a pack holds only definitions, namespaces and patches")));
        }
        let dict = match pack.dictionary() {
            None => None,
            Some(d) if offered.dicts.iter().any(|o| o == d) => Some(self.store.dictionary(d).await.map_err(store_failed)?),
            Some(d) => return Err(refuse(422, "hash", format!("the pack is compressed with dictionary {d}, which this store does not offer"))),
        };
        let mut place = self.room.keep(sent + pack.raw_size()).await;
        let objects = tokio::task::spawn_blocking(move || pack.all(dict.as_deref()))
            .await
            .map_err(|e| refuse(500, "store", e.to_string()))?
            .map_err(|e| refuse(400, "usage", e.0))?;
        let mut bodies: Vec<(String, String)> = Vec::with_capacity(objects.len());
        for (k, b) in objects {
            let body = String::from_utf8(b).map_err(|_| refuse(400, "usage", format!("{k} is not text")))?;
            if takes(&body) > MOST {
                return Err(refuse(413, "too_large", format!("{k} holds too many values for one object")));
            }
            bodies.push((k, body));
        }
        // Namespaces stored as changes, rebuilt from their bases in this pack or in the store.
        // One whose chain of bases, counted in the store as it is, would pass MAX_CHAIN is kept
        // whole instead: the client counts the chain from what it has seen, which can be short
        // of the store's (a namespace it read whole, or one the store already had in a longer
        // chain), and a refusal there would leave it no way to send its edit.
        let raw_ns: HashMap<&str, &str> = bodies.iter().filter_map(|(k, b)| k.strip_prefix("ns/").map(|h| (h, b.as_str()))).collect();
        // The ones used last: a pack can hold thousands of a large project's, each as a small change.
        let mut rebuilt = Recent::new(NAMES_BYTES);
        let mut whole: HashMap<String, Vec<u8>> = HashMap::new();
        for (k, body) in &bodies {
            // Thousands of changes to a large project take minutes: others get on with theirs meanwhile.
            tokio::task::yield_now().await;
            let _reads = self.room.read(takes(body)).await;
            let full = match k.strip_prefix("ns/").map(|h| (h, nsdelta::parse(body))) {
                Some((h, Some(Stored::Change { parts, .. }))) => {
                    let (names, depth) = self.rebuild(h, &raw_ns, &mut rebuilt).await?;
                    let full = nsdelta::render_full(&names, &parts);
                    if depth > nsdelta::MAX_CHAIN {
                        if !place.grow(full.len()) {
                            return Err(refuse(
                                503,
                                "unavailable",
                                "the store has no room for all of this pack at the moment; try again, or send less at once",
                            ));
                        }
                        keep(&mut rebuilt, h, names, 0);
                        whole.insert(k.clone(), full.clone().into_bytes());
                    }
                    full
                }
                _ => body.clone(),
            };
            shadow_core::verify::check_object(k, &full).map_err(|e| refuse(422, "hash", e))?;
            allow(k.clone(), full).await.map_err(|e| refuse(403, "guard", e))?;
        }
        let objects: Vec<(String, Vec<u8>)> = bodies
            .into_iter()
            .map(|(k, b)| match whole.remove(&k) {
                Some(full) => (k, full),
                None => (k, b.into_bytes()),
            })
            .collect();
        let n = objects.len();
        let (pack, written) = self.store.add_objects(objects).await.map_err(store_failed)?;
        let index = self.store.index_etag().await.map_err(store_failed)?;
        Ok(PackAccepted { pack, objects: n, written, index })
    }

    /// A namespace's names, following its changes through this pack and then the store.
    async fn rebuild(&self, h: &str, raw: &HashMap<&str, &str>, done: &mut Rebuilt) -> std::result::Result<(Arc<Names>, usize), Refusal> {
        let mut changes = vec![];
        let mut cur = h.to_string();
        let (base, base_depth) = loop {
            if let Some(b) = done.get(&cur) {
                break b.clone();
            }
            if changes.len() > nsdelta::MAX_CHAIN {
                return Err(refuse(422, "hash", format!("namespace {h}: its chain of changes is longer than {}", nsdelta::MAX_CHAIN)));
            }
            // A namespace the store already has is counted as the store keeps it: the pack's
            // copy of it is not what gets stored.
            let sent = match raw.get(cur.as_str()) {
                Some(body) if !self.store.has(&format!("ns/{cur}")).await.map_err(store_failed)? => Some(body),
                _ => None,
            };
            match sent {
                Some(body) => match nsdelta::parse(body) {
                    Some(Stored::Full { names, .. }) => break (Arc::new(names), 0),
                    Some(Stored::Change { base, add, remove, .. }) => {
                        changes.push((add, remove));
                        cur = base;
                    }
                    None => return Err(refuse(422, "hash", format!("ns/{cur} is not a namespace"))),
                },
                None => match self.store.read_ns(&cur).await.map_err(|e| refuse(422, "hash", e.to_string()))? {
                    Some(b) => break b,
                    None => return Err(refuse(422, "hash", format!("namespace {h} is stored as a change from {cur}, which is not in the store"))),
                },
            }
        };
        // Past MAX_CHAIN the caller keeps it whole (accept); the links inside this pack are
        // bounded above, and the store's own chains by what it keeps.
        let depth = base_depth + changes.len();
        let names = Arc::new(changes.into_iter().rev().fold((*base).clone(), |n, (add, remove)| nsdelta::apply(&n, &add, &remove)));
        keep(done, h, names.clone(), depth);
        Ok((names, depth))
    }
}
