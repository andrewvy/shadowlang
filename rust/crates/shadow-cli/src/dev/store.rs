//! Where `shadow dev` keeps what it makes of files that nobody has saved.

use async_trait::async_trait;
use regex::Regex;
use shadow_core::{StoredObject, etag_of};
use shadow_store::{DirStore, MemoryStore, ObjectStore, Result, StoreError};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

/// Drafts whose versions and evidence stay in memory. An environment remembers ten.
const REMEMBERED: u64 = 16;

/// A project's store with drafts beside it. Branches, environments and what the app keeps are
/// their own, so nothing that is tried out reaches the project. What goes by its content is read
/// from the project too.
pub struct Drafts {
    project: Arc<dyn ObjectStore>,
    /// What moves: branches, environments, and who may do what.
    own: MemoryStore,
    /// What outlives a draft: the app's data and the code that it names, images, and what is made
    /// of them.
    disk: DirStore,
    /// The part of that which goes by its content.
    on_disk: Mutex<HashSet<String>>,
    /// Everything else, and the draft that made it.
    made: Mutex<BTreeMap<String, Made>>,
    nth: Mutex<u64>,
}

type Made = (Arc<[u8]>, u64);

enum Place {
    Own,
    Data,
    Disk,
    Memory,
    /// Nowhere: the same is there in another form.
    Copy,
}

fn place(key: &str) -> Place {
    const OWN: [&str; 10] = ["refs/", "trust/", "keys/", "pending/", "pendingtrust/", "approvals/", "mergeapprovals/", "comments/", "requests/", "hub/"];
    let under = |prefixes: &[&str]| prefixes.iter().any(|p| key.starts_with(p));
    match () {
        _ if under(&OWN) => Place::Own,
        _ if under(&["data/", "outbox/"]) => Place::Data,
        _ if under(&["assets/", "cache/"]) => Place::Disk,
        // All that a version serves, so that a server loads it at once.
        _ if under(&["bundles/"]) => Place::Copy,
        _ => Place::Memory,
    }
}

/// The definitions that a text names.
fn named(text: &str) -> impl Iterator<Item = String> + '_ {
    static HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bsh\d+_[0-9a-f]{40,}").unwrap());
    HASH.find_iter(text).map(|m| format!("defs/{}", m.as_str()))
}

fn text(key: &str, bytes: &[u8]) -> Result<String> {
    std::str::from_utf8(bytes).map(str::to_string).map_err(|_| StoreError::Store(format!("{key} is not text")))
}

impl Drafts {
    pub fn open(project: Arc<dyn ObjectStore>, folder: &Path) -> Result<Drafts> {
        let disk = DirStore::open(folder)?;
        let mut on_disk = HashSet::new();
        for kind in ["defs/", "assets/", "cache/"] {
            on_disk.extend(disk.0.list(kind)?);
        }
        Ok(Drafts { project, own: MemoryStore::new(), disk, on_disk: Mutex::new(on_disk), made: Mutex::default(), nth: Mutex::default() })
    }

    /// Have a branch as the project has it now. Whether it is another version than before, or has
    /// other docs.
    pub async fn follow(&self, branch: &str) -> Result<bool> {
        let refs = [format!("refs/ns/{branch}"), format!("refs/docs/{branch}")];
        let (ns, docs) = tokio::try_join!(self.project.get(&refs[0]), self.project.get(&refs[1]))?;
        let mut moved = false;
        for (key, now) in refs.iter().zip([ns, docs]) {
            let was = self.own.get(key).await?;
            if was.as_ref().map(|o| &o.etag) == now.as_ref().map(|o| &o.etag) {
                continue;
            }
            moved = true;
            match now {
                Some(now) => _ = self.own.put_if_match(key, &now.body, was.as_ref().map(|o| o.etag.as_str())).await?,
                None => _ = self.own.delete(key).await?,
            }
        }
        Ok(moved)
    }

    /// Forget a branch.
    pub async fn forget(&self, branch: &str) -> Result<()> {
        for key in [format!("refs/ns/{branch}"), format!("refs/docs/{branch}")] {
            self.own.delete(&key).await?;
        }
        Ok(())
    }

    /// A draft is served, so the ones long before it aren't asked for any more.
    pub fn served(&self) {
        let nth = {
            let mut nth = self.nth.lock().unwrap();
            *nth += 1;
            *nth
        };
        // These are as large as the project, and nothing but an environment's history names them.
        let old = |key: &str, by: u64| by + REMEMBERED < nth && ["ns/", "evidence/", "patches/"].iter().any(|p| key.starts_with(p));
        self.made.lock().unwrap().retain(|key, (_, by)| !old(key, *by));
    }

    fn known(&self, key: &str) -> Option<Arc<[u8]>> {
        Some(self.made.lock().unwrap().get(key)?.0.clone())
    }

    fn is_on_disk(&self, key: &str) -> bool {
        self.on_disk.lock().unwrap().contains(key)
    }

    fn make(&self, key: &str, bytes: &[u8]) -> bool {
        let nth = *self.nth.lock().unwrap();
        let mut made = self.made.lock().unwrap();
        let had = made.get_mut(key).map(|(_, by)| *by = nth);
        if had.is_none() {
            made.insert(key.into(), (bytes.into(), nth));
        }
        had.is_none()
    }

    async fn on_disk(&self, key: &str, bytes: &[u8]) -> Result<bool> {
        let new = self.disk.put_bytes_if_absent(key, bytes).await?;
        self.on_disk.lock().unwrap().insert(key.into());
        Ok(new)
    }

    /// Data that names code of a draft has it beside it, with all that the code itself names: a
    /// table's rows are read with their type, and a queued job runs its function.
    async fn keep_code(&self, data: &[u8]) -> Result<()> {
        let Ok(data) = std::str::from_utf8(data) else { return Ok(()) };
        let mut next: Vec<String> = named(data).collect();
        while let Some(key) = next.pop() {
            if let Some(bytes) = self.known(&key).filter(|_| !self.is_on_disk(&key)) {
                self.on_disk(&key, &bytes).await?;
                next.extend(named(&text(&key, &bytes)?));
            }
        }
        Ok(())
    }
}

#[async_trait]
impl ObjectStore for Drafts {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        match place(key) {
            Place::Own => self.own.get(key).await,
            Place::Data => self.disk.get(key).await,
            _ => Ok(self.get_body(key).await?.map(|body| StoredObject { etag: etag_of(&body), body })),
        }
    }

    async fn get_body(&self, key: &str) -> Result<Option<String>> {
        match place(key) {
            Place::Own => Ok(self.own.get(key).await?.map(|o| o.body)),
            Place::Data => self.disk.get_body(key).await,
            _ => match self.known(key) {
                Some(bytes) => text(key, &bytes).map(Some),
                None if self.is_on_disk(key) => self.disk.get_body(key).await,
                None => self.project.get_body(key).await,
            },
        }
    }

    async fn get_bodies(&self, keys: &[String]) -> Vec<Result<Option<String>>> {
        // The project answers many at once.
        let here = |k: &String| matches!(place(k), Place::Own | Place::Data) || self.known(k).is_some() || self.is_on_disk(k);
        let here: Vec<bool> = keys.iter().map(here).collect();
        let theirs: Vec<String> = keys.iter().zip(&here).filter(|(_, here)| !**here).map(|(k, _)| k.clone()).collect();
        let mut theirs = self.project.get_bodies(&theirs).await.into_iter();
        let mut out = Vec::with_capacity(keys.len());
        for (k, here) in keys.iter().zip(here) {
            out.push(if here { self.get_body(k).await } else { theirs.next().unwrap_or(Ok(None)) });
        }
        out
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        match place(key) {
            Place::Own => self.own.get_bytes(key).await,
            Place::Data => self.disk.get_bytes(key).await,
            _ => match self.known(key) {
                Some(bytes) => Ok(Some(bytes.to_vec())),
                None if self.is_on_disk(key) => self.disk.get_bytes(key).await,
                None => self.project.get_bytes(key).await,
            },
        }
    }

    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.put_bytes_if_absent(key, body.as_bytes()).await
    }

    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        match place(key) {
            Place::Own => self.own.put_bytes_if_absent(key, body).await,
            Place::Data => {
                self.keep_code(body).await?;
                self.disk.put_bytes_if_absent(key, body).await
            }
            Place::Disk => self.on_disk(key, body).await,
            Place::Memory => Ok(self.make(key, body)),
            Place::Copy => Ok(true),
        }
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        match place(key) {
            Place::Own => self.own.put_if_match(key, body, etag).await,
            Place::Data => {
                self.keep_code(body.as_bytes()).await?;
                self.disk.put_if_match(key, body, etag).await
            }
            _ => Err(StoreError::Store(format!("{key} does not change"))),
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        match place(prefix) {
            Place::Own => return self.own.list(prefix).await,
            Place::Data => return self.disk.list(prefix).await,
            _ => {}
        }
        let mut keys: BTreeSet<String> = self.project.list(prefix).await?.into_iter().collect();
        keys.extend(self.on_disk.lock().unwrap().iter().filter(|k| k.starts_with(prefix)).cloned());
        keys.extend(self.made.lock().unwrap().keys().filter(|k| k.starts_with(prefix)).cloned());
        let mut keys: Vec<String> = keys.into_iter().collect();
        keys.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        Ok(keys)
    }

    async fn delete(&self, key: &str) -> Result<bool> {
        match place(key) {
            Place::Own => self.own.delete(key).await,
            Place::Data => self.disk.delete(key).await,
            _ => Ok(self.made.lock().unwrap().remove(key).is_some()),
        }
    }

    fn evict(&self, key: &str) -> bool {
        self.project.evict(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "sh2_00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    async fn drafts() -> (Arc<MemoryStore>, Drafts, tempfile::TempDir) {
        let (project, dir) = (Arc::new(MemoryStore::new()), tempfile::tempdir().unwrap());
        for (key, body) in [("refs/ns/main", "1"), ("refs/env/prod", "p"), ("data/prod/k", "theirs"), ("ns/a", "names"), ("defs/a", "code")] {
            project.put_if_absent(key, body).await.unwrap();
        }
        let drafts = Drafts::open(project.clone(), dir.path()).unwrap();
        (project, drafts, dir)
    }

    #[tokio::test]
    async fn nothing_that_a_draft_does_reaches_the_project() {
        let (project, drafts, _dir) = drafts().await;
        let before = project.list("").await.unwrap();
        for key in ["refs/ns/draft", "refs/env/dev", "keys/a.pub", "data/dev/k", "outbox/dev/1", "defs/b", "assets/c", "cache/d", "ns/b", "testcache/x"] {
            assert!(drafts.put_if_absent(key, key).await.unwrap() && !drafts.put_if_absent(key, key).await.unwrap(), "{key}");
            assert_eq!(drafts.get_body(key).await.unwrap().as_deref(), Some(key));
        }
        let many = ["defs/b", "defs/d", "ns/b", "ns/d"].map(|k| (k.to_string(), k.to_string()));
        assert_eq!(drafts.put_many(&many).await.unwrap(), [false, true, false, true]);
        assert_eq!(project.list("").await.unwrap(), before);
        // Code is read from there, and nothing that moves or that an app keeps.
        for (key, found) in [("defs/a", true), ("ns/a", true), ("refs/ns/main", false), ("refs/env/prod", false), ("data/prod/k", false)] {
            assert_eq!(drafts.get(key).await.unwrap().is_some(), found, "{key}");
        }
        let keys = ["ns/b", "defs/a", "nope", "assets/c", "ns/a"].map(String::from);
        let found: Vec<Option<String>> = drafts.get_bodies(&keys).await.into_iter().map(Result::unwrap).collect();
        assert_eq!(found.iter().map(Option::as_deref).collect::<Vec<_>>(), [Some("ns/b"), Some("code"), None, Some("assets/c"), Some("names")]);
        assert_eq!(drafts.list("defs/").await.unwrap(), ["defs/a", "defs/b", "defs/d"]);
    }

    #[tokio::test]
    async fn a_branch_is_followed_and_forgotten() {
        let (project, drafts, _dir) = drafts().await;
        assert!(drafts.follow("main").await.unwrap() && !drafts.follow("main").await.unwrap());
        assert_eq!(drafts.get_body("refs/ns/main").await.unwrap().as_deref(), Some("1"));
        let etag = etag_of("1");
        project.put_if_match("refs/ns/main", "2", Some(&etag)).await.unwrap().unwrap();
        project.put_if_absent("refs/docs/main", "d").await.unwrap();
        assert!(drafts.follow("main").await.unwrap());
        assert_eq!(drafts.get_body("refs/ns/main").await.unwrap().as_deref(), Some("2"));
        assert_eq!(drafts.get_body("refs/docs/main").await.unwrap().as_deref(), Some("d"));
        drafts.forget("main").await.unwrap();
        assert!(drafts.list("refs/").await.unwrap().is_empty() && project.get("refs/ns/main").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn old_versions_go_and_data_stays_with_its_code() {
        let (project, drafts, dir) = drafts().await;
        let [row, of_row, other] = ["1", "2", "3"].map(|n| format!("defs/{}{n}", &HASH[..HASH.len() - 1]));
        let hash = |key: &str| key["defs/".len()..].to_string();
        for (key, body) in [("ns/old", "x"), ("docs/old", "x"), (&row, &*format!("{{\"h\":\"{}.1\"}}", hash(&of_row))), (&of_row, "text"), (&other, "x")] {
            drafts.put_if_absent(key, body).await.unwrap();
        }
        for _ in 0..=REMEMBERED {
            drafts.put_if_absent("ns/again", "x").await.unwrap();
            drafts.served();
        }
        assert_eq!(drafts.list("ns/").await.unwrap(), ["ns/a", "ns/again"]);
        assert!(drafts.get("docs/old").await.unwrap().is_some());
        drafts.put_if_match("data/dev/sql/state", &format!("rows are {}", hash(&row)), None).await.unwrap();
        // All else is made again from the files.
        let again = Drafts::open(project, dir.path()).unwrap();
        assert_eq!(again.list("data/").await.unwrap(), ["data/dev/sql/state"]);
        assert_eq!(again.list("defs/").await.unwrap(), ["defs/a", &row, &of_row]);
        assert_eq!(again.get_body(&of_row).await.unwrap().as_deref(), Some("text"));
        assert!(again.get("docs/old").await.unwrap().is_none());
    }
}
