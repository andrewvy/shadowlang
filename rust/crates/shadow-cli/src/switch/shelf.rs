//! Where the files of the branches are that the folder of a project isn't on: `.shadow/files` has a
//! folder like the project's for each, with what is noted about them. And how the project's files
//! become others, all of them or none.

use crate::saving::{project, store_of};
use crate::workspace::{Error, R, Workspace, err, put, read_config, work_on};
use serde::{Deserialize, Serialize};
use shadow_core::asset::sha256_hex;
use shadow_tools::saved::Notes;
use std::collections::BTreeMap;
use std::fs::{File, TryLockError, canonicalize, copy, create_dir_all, read, read_dir, read_to_string, remove_dir, remove_dir_all, remove_file, rename, write};
use std::io::{ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// What is noted about the files, in the project's folder and in each like it.
const NOTES: &str = ".shadow/saved";

/// Files by their paths in the project.
pub type Files = BTreeMap<String, Vec<u8>>;

/// What files are, in short.
pub fn digest(files: &Files) -> String {
    let all: BTreeMap<&String, String> = files.iter().map(|(path, bytes)| (path, sha256_hex(bytes))).collect();
    sha256_hex(serde_json::to_string(&all).unwrap_or_default().as_bytes())
}

/// What is known of the files of a branch.
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    branch: String,
    /// What they are, in short, while they are put away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    put: Option<String>,
    /// The branch whose files they were before, and what those were then, in short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<(String, String)>,
}

/// The project's files are on their way to another branch's.
#[derive(Serialize, Deserialize)]
struct Going {
    from: String,
    /// What each is to be, in short. None: it goes.
    to: BTreeMap<String, Option<String>>,
}

pub struct Shelf {
    /// `.shadow`.
    root: PathBuf,
    dir: PathBuf,
    project: PathBuf,
    /// The branches of another store are other ones.
    store: String,
    /// Held while it is open.
    _lock: File,
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| err("io", format!("{}: {e}", path.display()))
}

/// Nothing is wrong if it wasn't there.
fn gone(done: Result<()>) -> Result<()> {
    done.or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

/// Have a folder with the files that another one has, if that is there.
fn copy_all(from: &Path, to: &Path) -> Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    create_dir_all(to)?;
    read_dir(from)?.try_for_each(|entry| {
        let entry = entry?;
        if entry.file_type()?.is_file() { copy(entry.path(), to.join(entry.file_name())).map(|_| ()) } else { Ok(()) }
    })
}

fn journal(root: &Path) -> PathBuf {
    root.join("files/switching.json")
}

/// Have the files back that a switch was cut off from changing. One that is at work ends first.
pub fn recover(ws: &mut Workspace) -> R<()> {
    let is_going = |ws: &Workspace| journal(&ws.root).exists();
    if is_going(ws) {
        let lock = Shelf::lock(&ws.root)?;
        if lock.lock().is_err() {
            // Not every file system has locks. It takes no longer than this.
            let began = Instant::now();
            while is_going(ws) && began.elapsed() < Duration::from_secs(5) {
                sleep(Duration::from_millis(50));
            }
        }
        Shelf::of(ws, lock)?;
    }
    Ok(())
}

/// Branches of the project are in another store too now: `names` has each with the name that it has
/// there. What is noted about their files holds there, and those that were put away go along.
pub fn go_along(ws: &mut Workspace, store: &str, names: &[(String, String)]) -> R<()> {
    let mut shelf = Shelf::open(ws)?;
    let named = |branch: &str| names.iter().find(|(was, _)| was == branch).map(|(_, name)| name.clone());
    let known = names.iter().map(|(was, name)| Ok((shelf.place(was), shelf.about(was)?, name))).collect::<R<Vec<_>>>()?;
    let old = std::mem::replace(&mut shelf.store, store.into());
    Notes::new(&shelf.root, &old).go_along(store, &named);
    for (was, kept, name) in known {
        let place = shelf.place(name);
        if was.is_dir() {
            rename(&was, &place).map_err(io(&was))?;
            Notes::new(&place.join(".shadow"), &old).go_along(store, &named);
        }
        gone(remove_file(was.with_extension("json"))).map_err(io(&was))?;
        let from = kept.from.and_then(|(branch, put)| Some((named(&branch)?, put)));
        shelf.note(name, Kept { from, ..kept })?;
    }
    Ok(())
}

impl Shelf {
    pub fn open(ws: &mut Workspace) -> R<Shelf> {
        let lock = Shelf::lock(&ws.root)?;
        // Not every file system has locks.
        if matches!(lock.try_lock(), Err(TryLockError::WouldBlock)) {
            return Err(err("usage", "another `shadow switch` is at work here"));
        }
        Shelf::of(ws, lock)
    }

    fn lock(root: &Path) -> R<File> {
        let dir = root.join("files");
        create_dir_all(&dir).and_then(|()| File::options().create(true).append(true).open(dir.join("lock"))).map_err(io(&dir))
    }

    fn of(ws: &mut Workspace, lock: File) -> R<Shelf> {
        let shelf = Shelf { root: ws.root.clone(), dir: ws.root.join("files"), project: project(ws), store: store_of(ws), _lock: lock };
        let journal = journal(&ws.root);
        if let Ok(text) = read_to_string(&journal) {
            let going: Going = serde_json::from_str(&text).map_err(|e| err("integrity", format!("{}: {e}", journal.display())))?;
            shelf.undo(&going)?;
            eprintln!("A switch was cut off here. The files are those of {} again.", going.from);
        }
        ws.config = read_config(&ws.root);
        Ok(shelf)
    }

    fn place(&self, branch: &str) -> PathBuf {
        self.dir.join(&sha256_hex(format!("{}\n{branch}", self.store).as_bytes())[..16])
    }

    fn about(&self, branch: &str) -> R<Kept> {
        let at = self.place(branch).with_extension("json");
        match read_to_string(&at) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| err("integrity", format!("{}: {e}", at.display()))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Kept::default()),
            Err(e) => Err(io(&at)(e)),
        }
    }

    fn note(&self, branch: &str, kept: Kept) -> R<()> {
        let kept = Kept { branch: branch.into(), ..kept };
        put(&self.place(branch).with_extension("json"), serde_json::to_string(&kept).unwrap_or_default().as_bytes())
    }

    /// Put these away as the files of a branch, with what is noted about the project's.
    pub fn put(&self, branch: &str, files: &Files) -> R<()> {
        let place = self.place(branch);
        let part = place.with_extension("part");
        let write = |(path, bytes): (&String, &Vec<u8>)| {
            let at = part.join(path);
            create_dir_all(at.parent().unwrap_or(&part)).and_then(|()| write(&at, bytes)).map_err(io(&at))
        };
        gone(remove_dir_all(&part)).and_then(|()| create_dir_all(&part)).map_err(io(&part))?;
        files.iter().try_for_each(write)?;
        copy_all(&self.root.join("saved"), &part.join(NOTES)).map_err(io(&part))?;
        gone(remove_dir_all(&place)).and_then(|()| rename(&part, &place)).map_err(io(&place))?;
        self.note(branch, Kept { put: Some(digest(files)), ..self.about(branch)? })
    }

    /// What is noted about the files that were put away for a branch.
    pub fn notes(&self, branch: &str) -> Notes {
        Notes::new(&self.place(branch).join(".shadow"), &self.store)
    }

    /// The branches that files were put away for.
    pub fn branches(&self) -> Vec<String> {
        let about = |at: &Path| serde_json::from_str::<Kept>(&read_to_string(at).ok()?).ok();
        let all = read_dir(&self.dir).into_iter().flatten().flatten().map(|entry| entry.path());
        let kept = all.filter_map(|at| about(&at).filter(|kept| kept.put.is_some() && self.place(&kept.branch).with_extension("json") == at));
        kept.map(|kept| kept.branch).collect()
    }

    /// The files that were put away for a branch. None: there are none.
    pub fn files(&self, branch: &str) -> R<Option<Files>> {
        let place = self.place(branch);
        if self.about(branch)?.put.is_none() || !place.is_dir() {
            return Ok(None);
        }
        let (mut folders, mut files) = (vec![place.clone()], Files::new());
        while let Some(folder) = folders.pop() {
            for entry in read_dir(&folder).map_err(io(&folder))? {
                let path = entry.map_err(io(&folder))?.path();
                if path == place.join(".shadow") {
                    continue;
                } else if path.is_dir() {
                    folders.push(path);
                } else if let Ok(name) = path.strip_prefix(&place) {
                    files.insert(name.to_string_lossy().replace('\\', "/"), read(&path).map_err(io(&path))?);
                }
            }
        }
        Ok(Some(files))
    }

    /// Leave the files that were put away for a branch where nothing touches them any more, and say
    /// where that is.
    pub fn set_aside(&self, branch: &str) -> R<PathBuf> {
        let place = self.place(branch);
        let free = |n: usize| Some(place.with_extension(format!("old{n}"))).filter(|at| !at.exists());
        let at = (1..).find_map(free).unwrap_or_else(|| place.clone());
        rename(&place, &at).map_err(io(&place))?;
        Ok(at)
    }

    /// Whether the project's files, those of `branch`, were made from the ones that are put away for
    /// another, as these are now.
    pub fn came_from(&self, branch: &str, other: &str) -> R<bool> {
        let (its, theirs) = (self.about(branch)?, self.about(other)?);
        Ok(its.from.is_some_and(|(from, put)| from == other && theirs.put == Some(put)))
    }

    /// The project's files are those of a branch now, so that the ones that were put away for it can
    /// go. `from`: they were made from another's, and what those were.
    pub fn is_here(&self, branch: &str, from: Option<(&str, &Files)>) -> R<()> {
        let from = from.map(|(from, files)| (from.to_string(), digest(files)));
        self.note(branch, Kept { put: None, from: from.or(self.about(branch)?.from), ..Default::default() })?;
        let place = self.place(branch);
        gone(remove_dir_all(&place)).map_err(io(&place))
    }

    /// Have the project get these files for the ones that it `had` of a branch, for which they were
    /// put away, and do the `rest`. Where `back` names a branch, what is noted comes from its files.
    /// All of that, or nothing if something goes wrong.
    pub fn go(&self, from: &str, (had, has): (&Files, &Files), back: Option<&str>, rest: impl FnOnce() -> R<()>) -> R<()> {
        // Somebody may have written to them while it was worked out what they become.
        if let Some(path) = had.iter().find(|(path, bytes)| read(self.project.join(path)).ok().as_ref() != Some(bytes)).map(|(path, _)| path) {
            return Err(err("stale", format!("{path} was changed just now: run this again")));
        }
        let differ = had.keys().chain(has.keys()).filter(|path| had.get(*path) != has.get(*path));
        let to = differ.map(|path| (path.clone(), has.get(path).map(|bytes| sha256_hex(bytes)))).collect();
        let going = Going { from: from.into(), to };
        put(&journal(&self.root), serde_json::to_string(&going).unwrap_or_default().as_bytes())?;
        let noted = || back.map_or(Ok(()), |branch| self.take_notes(branch));
        if let Err(e) = self.write(had, has).and_then(|()| noted()).and_then(|()| rest()) {
            // Where this fails too, the next command tries it again.
            let _ = self.undo(&going);
            return Err(e);
        }
        self.arrived()
    }

    fn arrived(&self) -> R<()> {
        let journal = journal(&self.root);
        gone(remove_file(&journal)).map_err(io(&journal))
    }

    fn write(&self, had: &Files, has: &Files) -> R<()> {
        // First what goes: names that only differ in their case are one file on some computers.
        had.keys().filter(|path| !has.contains_key(*path)).try_for_each(|path| self.remove(path))?;
        has.iter().filter(|(path, bytes)| had.get(*path) != Some(bytes)).try_for_each(|(path, bytes)| self.write_one(path, bytes))
    }

    fn write_one(&self, path: &str, bytes: &[u8]) -> R<()> {
        let at = self.project.join(path);
        create_dir_all(at.parent().unwrap_or(&self.project)).map_err(io(&at))?;
        // A link stays one.
        put(&canonicalize(&at).unwrap_or(at), bytes)
    }

    /// Take a file away, and the folders that this leaves empty.
    fn remove(&self, path: &str) -> R<()> {
        let at = self.project.join(path);
        gone(remove_file(&at)).map_err(io(&at))?;
        let folders = at.ancestors().skip(1).take_while(|folder| *folder != self.project);
        let _ = folders.take_while(|folder| remove_dir(folder).is_ok()).count();
        Ok(())
    }

    /// What was noted about the files of a branch is what is noted about the project's now.
    fn take_notes(&self, branch: &str) -> R<()> {
        let saved = self.root.join("saved");
        gone(remove_dir_all(&saved)).and_then(|()| copy_all(&self.place(branch).join(NOTES), &saved)).map_err(io(&saved))
    }

    /// Have the project's files as they were on the branch that they come from, but for the ones that
    /// somebody has written to since.
    fn undo(&self, going: &Going) -> R<()> {
        let had = self.files(&going.from)?.unwrap_or_default();
        for (path, to) in &going.to {
            if read(self.project.join(path)).ok().map(|bytes| sha256_hex(&bytes)) != *to {
                continue;
            }
            match had.get(path) {
                Some(bytes) => self.write_one(path, bytes)?,
                None => self.remove(path)?,
            }
        }
        self.take_notes(&going.from)?;
        work_on(&self.root, &going.from)?;
        self.arrived()
    }
}
