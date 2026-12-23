//! An app's data stays with the server that runs it, also when its code comes from a Hub or a
//! bucket. What isn't in a table (files, `Db.put`, events, jobs, schedules, workflow runs, recipes)
//! is kept in a folder on its machine, beside the database. Everyone who works on the code may
//! write to where that is, and a server runs the jobs, workflows and recipes that it finds with all
//! that its environment may do. So it looks for none of them there.

use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_runtime::tablecheck::sql_state_key;
use shadow_store::{DirStore, ObjectStore, PackAccepted, PackSupport, Result, StoreInfo, read_each};
use std::path::Path;
use std::sync::Arc;

/// Code from one store, and the app's data in a folder.
pub struct Apart {
    code: Arc<dyn ObjectStore>,
    data: DirStore,
}

/// The app's keys, and where they are in an environment's part of the folder.
const KINDS: [(&str, &str); 2] = [("data/", "files/"), ("outbox/", "outbox/")];

/// Where one of the app's keys is in the folder: `data/prod/blobs/x` is `prod/files/blobs/x`, next
/// to `prod/app.db`. None for a key that goes to the code. That includes what the tables hold: a
/// promote goes by it wherever it is made, and it names no row.
fn here(key: &str) -> Option<String> {
    KINDS.iter().find_map(|(kind, folder)| {
        let (env, rest) = key.strip_prefix(kind)?.split_once('/')?;
        (key != sql_state_key(env)).then(|| format!("{env}/{folder}{rest}"))
    })
}

/// The key that [`here`] put there. None for a file that isn't the store's, such as `prod/app.db`.
fn key_of(file: &str) -> Option<String> {
    let (env, rest) = file.split_once('/')?;
    KINDS.iter().find_map(|(kind, folder)| Some(format!("{kind}{env}/{}", rest.strip_prefix(folder)?)))
}

impl Apart {
    pub fn new(code: Arc<dyn ObjectStore>, folder: &Path) -> Result<Apart> {
        Ok(Apart { code, data: DirStore::open(folder)? })
    }
}

#[async_trait]
impl ObjectStore for Apart {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        match here(key) {
            Some(file) => self.data.get(&file).await,
            None => self.code.get(key).await,
        }
    }

    async fn get_body(&self, key: &str) -> Result<Option<String>> {
        match here(key) {
            Some(file) => self.data.get_body(&file).await,
            None => self.code.get_body(key).await,
        }
    }

    async fn get_bodies(&self, keys: &[String]) -> Vec<Result<Option<String>>> {
        let files: Vec<String> = keys.iter().filter_map(|k| here(k)).collect();
        if files.is_empty() {
            self.code.get_bodies(keys).await
        } else if files.len() == keys.len() {
            self.data.get_bodies(&files).await
        } else {
            read_each(self, keys).await
        }
    }

    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        match here(key) {
            Some(file) => self.data.put_if_absent(&file, body).await,
            None => self.code.put_if_absent(key, body).await,
        }
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        match here(key) {
            Some(file) => self.data.put_if_match(&file, body, etag).await,
            None => self.code.put_if_match(key, body, etag).await,
        }
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        match here(key) {
            Some(file) => self.data.get_bytes(&file).await,
            None => self.code.get_bytes(key).await,
        }
    }

    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        match here(key) {
            Some(file) => self.data.put_bytes_if_absent(&file, body).await,
            None => self.code.put_bytes_if_absent(key, body).await,
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        if let Some(folder) = here(prefix) {
            return Ok(self.data.list(&folder).await?.iter().filter_map(|file| key_of(file)).collect());
        }
        let mut keys = self.code.list(prefix).await?;
        keys.retain(|k| here(k).is_none());
        // A prefix that is shorter than an environment's, such as `data/`, has both.
        if KINDS.iter().any(|(kind, _)| kind.starts_with(prefix) || prefix.starts_with(kind)) {
            keys.extend(self.data.list("").await?.iter().filter_map(|file| key_of(file)).filter(|k| k.starts_with(prefix)));
        }
        Ok(keys)
    }

    async fn describe(&self) -> Result<StoreInfo> {
        self.code.describe().await
    }

    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        if items.iter().all(|(k, _)| here(k).is_none()) {
            return self.code.put_many(items).await;
        }
        let mut out = Vec::with_capacity(items.len());
        for (key, body) in items {
            out.push(self.put_if_absent(key, body).await?);
        }
        Ok(out)
    }

    async fn delete(&self, key: &str) -> Result<bool> {
        match here(key) {
            Some(file) => self.data.delete(&file).await,
            None => self.code.delete(key).await,
        }
    }

    async fn pack_support(&self) -> Result<Option<PackSupport>> {
        self.code.pack_support().await
    }

    async fn put_pack(&self, pack: &[u8]) -> Result<PackAccepted> {
        self.code.put_pack(pack).await
    }

    fn evict(&self, key: &str) -> bool {
        here(key).is_none() && self.code.evict(key)
    }

    async fn remember(&self, items: &[(String, String)]) {
        self.code.remember(items).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_store::MemoryStore;

    #[tokio::test]
    async fn an_apps_data_is_read_and_written_in_the_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("prod")).unwrap();
        std::fs::write(dir.path().join("prod/app.db"), [0xff, 0xfe]).unwrap();
        let code = Arc::new(MemoryStore::new());
        for key in ["defs/a", "refs/env/prod", "data/prod/jobs/q/1", "data/prod/sql/state", "data/dev/kv/x", "outbox/prod/1"] {
            code.put_if_absent(key, "in the code's store").await.unwrap();
        }
        let s = Apart::new(code.clone(), dir.path()).unwrap();

        // What lies with the code is code, and what the tables hold.
        let read = async |key: &str| s.get(key).await.unwrap().map(|o| o.body);
        for key in ["defs/a", "refs/env/prod", "data/prod/sql/state"] {
            assert_eq!(read(key).await.as_deref(), Some("in the code's store"), "{key}");
        }
        for key in ["data/prod/jobs/q/1", "data/dev/kv/x", "outbox/prod/1"] {
            assert_eq!(read(key).await, None, "{key}");
            assert_eq!(s.get_body(key).await.unwrap(), None, "{key}");
            assert_eq!(s.get_bytes(key).await.unwrap(), None, "{key}");
            assert!(!s.delete(key).await.unwrap(), "{key}");
        }
        let keys: Vec<String> = ["defs/a", "data/prod/jobs/q/1"].map(String::from).into();
        let both: Vec<Option<String>> = s.get_bodies(&keys).await.into_iter().map(Result::unwrap).collect();
        assert_eq!(both, [Some("in the code's store".to_string()), None]);
        assert!(s.list("data/prod/").await.unwrap().is_empty());
        assert_eq!(s.list("data/").await.unwrap(), ["data/prod/sql/state"]);

        // Its own, in the environment's part of the folder.
        assert!(s.put_if_absent("data/prod/jobs/q/1", "mine").await.unwrap());
        assert!(s.put_bytes_if_absent("data/prod/blobs/f", &[0xff]).await.unwrap());
        assert!(s.put_if_match("outbox/prod/1", "mine", None).await.unwrap().is_some());
        assert_eq!(s.put_many(&[("defs/b".into(), "b".into()), ("data/prod/kv/k".into(), "v".into())]).await.unwrap(), [true, true]);
        assert_eq!(std::fs::read_to_string(dir.path().join("prod/files/jobs/q/1")).unwrap(), "mine");
        assert_eq!(read("data/prod/jobs/q/1").await.as_deref(), Some("mine"));
        let mut mine = s.list("data/prod/").await.unwrap();
        mine.sort();
        assert_eq!(mine, ["data/prod/blobs/f", "data/prod/jobs/q/1", "data/prod/kv/k"]);
        assert_eq!(s.list("data/prod/jobs/q/").await.unwrap(), ["data/prod/jobs/q/1"]);
        assert_eq!(s.list("").await.unwrap().iter().filter(|k| k.starts_with("outbox/")).count(), 1);
        assert!(s.delete("data/prod/jobs/q/1").await.unwrap());
        assert_eq!(read("data/prod/jobs/q/1").await, None);
        assert_eq!(code.get("data/prod/jobs/q/1").await.unwrap().unwrap().body, "in the code's store");
        assert!(code.get("data/prod/kv/k").await.unwrap().is_none() && code.get("defs/b").await.unwrap().is_some());

        // What the tables hold is told where the code is.
        let was = s.get("data/prod/sql/state").await.unwrap().unwrap().etag;
        s.put_if_match("data/prod/sql/state", "now", Some(&was)).await.unwrap().unwrap();
        assert_eq!(code.get("data/prod/sql/state").await.unwrap().unwrap().body, "now");
    }
}
