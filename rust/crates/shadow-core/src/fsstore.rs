//! A directory that behaves like a bucket, with the same layout on disk as a bucket's keys (a few
//! names differ, see `key::to_name`).
//!
//! Create-only writes link a temp file into place (atomic, fails if present);
//! compare-and-swap takes a short lock file so writers on one machine
//! serialize the way S3 serializes conditional writes to one key.

use crate::hash::etag_of;
use crate::key::{self, is_own};
use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    pub body: String,
    pub etag: String,
}

#[derive(Debug, Clone)]
pub struct FsStore {
    root: PathBuf,
    /// Objects read or written here, each with the stamp of the file it came from (see `Stamp`).
    /// A read whose file still has that stamp answers from memory: one look at the file's
    /// attributes instead of reading it, which also spares a virus scanner's first look at a
    /// file just written. Any other writer (another process, another FsStore on the same
    /// folder) replaces the file, so its stamp changes and the next read reads it.
    memory: Arc<Mutex<HashMap<String, Remembered>>>,
    /// Listings, each with the stamps of the folders walked (see `Listed`).
    listings: Arc<Mutex<HashMap<String, Listed>>>,
}

/// A listing and the folders it walked. A folder's write time changes whenever a file in it is
/// made, moved or removed, so while every folder keeps its stamp the listing stands. A folder
/// changed within `LISTING_RACY_MS` of the walk isn't relied on: a second change in the same
/// clock tick could leave its write time as it was. Only Windows can stamp folders cheaply
/// (`by_name`), so elsewhere no listing is remembered and these are never read.
#[derive(Debug, Clone)]
#[cfg_attr(not(windows), expect(dead_code, reason = "listings are remembered only on Windows"))]
struct Listed {
    folders: Vec<(PathBuf, Option<Stamp>)>,
    keys: Vec<String>,
}

/// Listings remembered, at most; past it, they start over.
const LISTINGS_MAX: usize = 1024;
#[cfg(windows)]
const LISTING_RACY_MS: u64 = 1000;

/// Objects remembered, at most; past it, memory starts over.
const MEMORY_MAX: usize = 16 * 1024;
/// Larger objects are not remembered.
const MEMORY_BODY_MAX: usize = 256 * 1024;

#[derive(Debug, Clone)]
struct Remembered {
    stamp: Stamp,
    object: StoredObject,
}

/// What tells one version of a file from another without reading it: the file's identity and
/// size and when it was written. Every write here makes a new file and moves it into place,
/// so a new version is a new file. On Windows the identity is the volume and the file's index,
/// which NTFS never gives two files (it counts reuses), so a stamp can be trusted at once.
/// Elsewhere it is the device and inode, which are reused, and timestamps may be coarse: a stamp
/// is only trusted once the file is older than `RACY` (as git trusts its index), so two
/// versions written in one tick can't be mistaken for each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    id: (u64, u64),
    len: u64,
    written: (u64, u64),
}

#[cfg(unix)]
const RACY_SECS: i64 = 2;

impl Stamp {
    #[cfg(windows)]
    fn of(f: &fs::File) -> io::Result<Stamp> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
        // SAFETY: the handle is open for the life of `f`, and `info` is a plain struct the call fills.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let w = info.ftLastWriteTime;
        Ok(Stamp {
            id: (u64::from(info.dwVolumeSerialNumber), (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)),
            len: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            written: ((u64::from(w.dwHighDateTime) << 32) | u64::from(w.dwLowDateTime), 0),
        })
    }

    #[cfg(unix)]
    fn of(f: &fs::File) -> io::Result<Stamp> {
        use std::os::unix::fs::MetadataExt;
        let m = f.metadata()?;
        let ns = |s: i64, n: i64| (s as u64).wrapping_mul(1_000_000_000).wrapping_add(n as u64);
        Ok(Stamp { id: (m.dev(), m.ino()), len: m.len(), written: (ns(m.mtime(), m.mtime_nsec()), ns(m.ctime(), m.ctime_nsec())) })
    }

    /// Where files have no identity to go by (WebAssembly), a stamp is never trusted.
    #[cfg(not(any(windows, unix)))]
    fn of(f: &fs::File) -> io::Result<Stamp> {
        Ok(Stamp { id: (0, 0), len: f.metadata()?.len(), written: (0, 0) })
    }

    /// The stamp of the file at `path` without reading it (or opening it to read), None if
    /// there is none.
    fn at(path: &Path) -> io::Result<Option<Stamp>> {
        #[cfg(windows)]
        if let Some(by_name) = by_name::get() {
            return by_name.stamp(path);
        }
        let mut o = fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // No access: only the attributes. FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE.
            o.access_mode(0).share_mode(7);
        }
        #[cfg(not(windows))]
        o.read(true);
        match o.open(path) {
            Ok(f) => Stamp::of(&f).map(Some),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// May a read rely on this stamp? (On Windows always; elsewhere once the file is old enough.)
    #[cfg(windows)]
    fn trusted(&self, _f: &fs::File) -> bool {
        true
    }

    #[cfg(unix)]
    fn trusted(&self, f: &fs::File) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(m) = f.metadata() else { return false };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        // Whole seconds, rounded up: the file was last changed before `newest`.
        let newest = m.mtime().max(m.ctime()) + 1;
        newest + RACY_SECS <= now
    }

    #[cfg(not(any(windows, unix)))]
    fn trusted(&self, _f: &fs::File) -> bool {
        false
    }
}

/// `GetFileInformationByName` (Windows 11 24H2 and later): a file's identity, size and times
/// by its name, without opening a handle. Three times quicker than opening the file for its
/// attributes, and it doesn't serialize on the folder the way opens do under many threads.
/// Looked up at run time, so older Windows opens the file as before. A process stamps every
/// file one way or the other, so its stamps always compare like with like.
#[cfg(windows)]
mod by_name {
    use super::Stamp;
    use std::ffi::c_void;
    use std::io::{self, ErrorKind};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::OnceLock;

    /// FILE_STAT_BASIC_INFORMATION.
    #[repr(C)]
    #[derive(Default)]
    struct StatBasic {
        file_id: i64,
        creation_time: i64,
        last_access_time: i64,
        last_write_time: i64,
        change_time: i64,
        allocation_size: i64,
        end_of_file: i64,
        file_attributes: u32,
        reparse_tag: u32,
        number_of_links: u32,
        device_type: u32,
        device_characteristics: u32,
        reserved: u32,
        volume_serial_number: i64,
        file_id_128: [u8; 16],
    }

    /// FileStatBasicByNameInfo.
    const FILE_STAT_BASIC_BY_NAME_INFO: i32 = 0;

    type Call = unsafe extern "system" fn(name: *const u16, class: i32, info: *mut c_void, size: u32) -> i32;

    #[derive(Clone, Copy)]
    pub(super) struct ByName(Call);

    pub(super) fn get() -> Option<ByName> {
        static CALL: OnceLock<Option<ByName>> = OnceLock::new();
        *CALL.get_or_init(|| {
            use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
            let module: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
            // SAFETY: kernel32 is loaded in every process; the name is NUL-terminated, and the
            // function, where it exists, has the signature `Call` describes.
            unsafe {
                let m = GetModuleHandleW(module.as_ptr());
                if m.is_null() {
                    return None;
                }
                GetProcAddress(m, c"GetFileInformationByName".as_ptr().cast())
                    .map(|f| ByName(std::mem::transmute::<unsafe extern "system" fn() -> isize, Call>(f)))
            }
        })
    }

    /// `\\?\C:\..` (or `\\?\UNC\server\..`) for an absolute, normalized `path`: no `/`, `.` or `..`.
    fn verbatim(path: &Path) -> io::Result<std::path::PathBuf> {
        let full = std::path::absolute(path)?;
        let s = full.as_os_str().to_string_lossy();
        Ok(if s.starts_with(r"\\?\") {
            full
        } else if let Some(unc) = s.strip_prefix(r"\\") {
            format!(r"\\?\UNC\{unc}").into()
        } else {
            format!(r"\\?\{s}").into()
        })
    }

    impl ByName {
        pub(super) fn stamp(self, path: &Path) -> io::Result<Option<Stamp>> {
            // Past MAX_PATH a name needs its verbatim form, as std::fs gives it for itself.
            let long;
            let path = if path.as_os_str().len() >= 240 {
                long = verbatim(path)?;
                long.as_path()
            } else {
                path
            };
            let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            let mut info = StatBasic::default();
            // SAFETY: `name` is NUL-terminated and `info` is the struct this class fills, of the size given.
            let ok =
                unsafe { (self.0)(name.as_ptr(), FILE_STAT_BASIC_BY_NAME_INFO, (&mut info as *mut StatBasic).cast(), std::mem::size_of::<StatBasic>() as u32) };
            if ok == 0 {
                let e = io::Error::last_os_error();
                return if e.kind() == ErrorKind::NotFound { Ok(None) } else { Err(e) };
            }
            Ok(Some(Stamp {
                id: (info.volume_serial_number as u64, info.file_id as u64),
                len: info.end_of_file as u64,
                written: (info.last_write_time as u64, 0),
            }))
        }

        /// A folder's stamp, if a listing may rely on it: None while it is missing, and an
        /// error-free `Err(())` if it changed too recently (or can't be read).
        pub(super) fn folder(self, path: &Path) -> Result<Option<Stamp>, ()> {
            let s = self.stamp(path).map_err(|_| ())?;
            if let Some(s) = s {
                // FILETIME: 100 ns since 1601.
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| ())?;
                let now = now.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
                if s.written.0.saturating_add(super::LISTING_RACY_MS * 10_000) > now {
                    return Err(());
                }
            }
            Ok(s)
        }
    }
}

fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    format!("{}.{:x}{:x}", std::process::id(), nanos, N.fetch_add(1, Ordering::Relaxed))
}

/// `f` with a name that goes on with `end`.
fn beside(f: &Path, end: &str) -> PathBuf {
    let mut path = f.as_os_str().to_os_string();
    path.push(end);
    path.into()
}

/// Whether an object is at `path`, or a folder of them. An empty file is a lock.
fn is_stored(path: &Path) -> bool {
    // Windows finds a file by its short name too, and that may be the file of another key.
    let by_its_name = || !cfg!(windows) || path.canonicalize().is_ok_and(|real| real.file_name() == path.file_name());
    fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || m.len() > 0) && by_its_name()
}

/// Where the object, or the folder of them, is that a version before this one had at `before`: it
/// moves to `path`, unless it can't, or there is one already.
fn moved(before: PathBuf, path: PathBuf) -> PathBuf {
    let stays = !path.exists() && is_stored(&before) && fs::rename(&before, &path).is_err() && is_stored(&before);
    if stays { before } else { path }
}

/// How long the same lock may be there until it counts as one that a writer left behind, because it
/// crashed.
const STALE: Duration = Duration::from_secs(2);

/// A writer's lock on the file of an object: an empty file beside it, which only one writer can make.
/// The others wait until it is gone.
struct Lock {
    path: PathBuf,
    file: fs::File,
    since: Instant,
}

/// When the file at `path` was written, which tells a lock from the next one.
fn written_at(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).ok()?.modified().ok()
}

impl Lock {
    fn on(f: &Path) -> io::Result<Lock> {
        let path = beside(f, ".lock");
        // The lock that is there, and since when.
        let mut other = (None, Instant::now());
        loop {
            let since = Instant::now();
            let refused = match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok(Lock { path, file, since }),
                Err(e) => e,
            };
            match refused.kind() {
                ErrorKind::AlreadyExists => {}
                // On Windows, creating the lock while another writer is deleting it fails with
                // "Access is denied" (the old file is still pending deletion): also a held lock.
                ErrorKind::PermissionDenied if cfg!(windows) => {}
                // The folder was empty, and went with what was deleted there.
                ErrorKind::NotFound => fs::create_dir_all(f.parent().unwrap_or(f))?,
                _ => return Err(refused),
            }
            if is_stored(&path) {
                // A version before this one gave the name to an object.
                moved(path.clone(), beside(&path, "="));
                if is_stored(&path) {
                    return Err(io::Error::new(ErrorKind::AlreadyExists, format!("{} is where a lock has to be", path.display())));
                }
                continue;
            }
            let there = written_at(&path);
            if there != other.0 {
                other = (there, Instant::now());
            } else if other.1.elapsed() > STALE {
                match there {
                    Some(written) => Lock::remove_stale(&path, written)?,
                    // No lock is there, and none can be made.
                    None => return Err(refused),
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Removes a lock that a writer left behind. Only one of those who wait for it does, or the next
    /// one would remove the lock that the first then has.
    fn remove_stale(path: &Path, written: SystemTime) -> io::Result<()> {
        let file = fs::File::open(path).ok();
        // Where files can't be locked, the last look has to do.
        if file.as_ref().is_some_and(|f| matches!(f.try_lock(), Err(fs::TryLockError::WouldBlock))) || written_at(path) != Some(written) {
            return Ok(());
        }
        fs::remove_file(path).or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) })
    }

    /// Whether the lock is still this writer's. The others don't touch it for as long as `STALE`.
    fn is_held(&self) -> bool {
        self.since.elapsed() < STALE || written_at(&self.path) == self.file.metadata().and_then(|m| m.modified()).ok()
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if self.is_held() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Whether a read failed because there is no such object: nothing at all, or a folder that other
/// keys are in, or a key where its own folder would be, or a name that is too long for a file.
fn is_nothing(e: &io::Error, path: &Path) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename) || path.is_dir()
}

impl FsStore {
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(FsStore { root, memory: Arc::default(), listings: Arc::default() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where in the store's folder a key's file is. None for a text that is no key: as a path it
    /// could lead to the file of another key, or out of the folder. Nothing is stored under it.
    fn file(&self, key: &str) -> Option<PathBuf> {
        let below = |mut folder: PathBuf, part| {
            let (name, before) = key::to_name(part);
            if name != before {
                return moved(folder.join(&*before), folder.join(&*name));
            }
            folder.push(&*name);
            folder
        };
        key::is_plain(key).then(|| key.split('/').fold(self.root.clone(), below))
    }

    /// The same for a write, which has to put it somewhere.
    fn file_to_write(&self, key: &str) -> io::Result<PathBuf> {
        self.file(key).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("bad key {key:?}")))
    }

    pub fn get(&self, key: &str) -> io::Result<Option<StoredObject>> {
        let Some(path) = self.file(key) else { return Ok(None) };
        let known = self.memory.lock().unwrap().get(key).cloned();
        if let Some(r) = known {
            match Stamp::at(&path) {
                Ok(Some(s)) if s == r.stamp => return Ok(Some(r.object)),
                Ok(None) => {
                    self.forget(key);
                    return Ok(None);
                }
                // Another version, or no stamp to be had: read it.
                _ => {}
            }
        }
        // The stamp is taken before the body is read: a version written in between is read
        // under the older stamp, which the file no longer has, so it is read again next time.
        // A stamp that can't be had only means this read isn't remembered.
        #[cfg(windows)]
        let before = match by_name::get().map(|b| b.stamp(&path)) {
            Some(Ok(None)) => {
                self.forget(key);
                return Ok(None);
            }
            Some(Ok(Some(s))) => Some(Ok(s)),
            Some(Err(e)) => Some(Err(e)),
            None => None,
        };
        // Else the stamp comes from the handle the body is read through, so the two always agree.
        let mut f = match fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if is_nothing(&e, &path) => {
                self.forget(key);
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let mut body = String::new();
        match f.read_to_string(&mut body) {
            Err(e) if is_nothing(&e, &path) => return Ok(None),
            read => read?,
        };
        let object = StoredObject { etag: etag_of(&body), body };
        #[cfg(windows)]
        let stamp = before.unwrap_or_else(|| Stamp::of(&f));
        #[cfg(not(windows))]
        let stamp = Stamp::of(&f);
        match stamp {
            Ok(stamp) if stamp.trusted(&f) => self.remember(key, stamp, &object),
            _ => self.forget(key),
        }
        Ok(Some(object))
    }

    fn remember(&self, key: &str, stamp: Stamp, object: &StoredObject) {
        if object.body.len() > MEMORY_BODY_MAX {
            return self.forget(key);
        }
        let mut m = self.memory.lock().unwrap();
        if m.len() >= MEMORY_MAX && !m.contains_key(key) {
            m.clear();
        }
        m.insert(key.to_string(), Remembered { stamp, object: object.clone() });
    }

    fn forget(&self, key: &str) {
        self.memory.lock().unwrap().remove(key);
    }

    /// Write `body` to a new file beside `f`, and its stamp if a read may trust it at once.
    fn write_new(&self, f: &Path, body: &[u8]) -> io::Result<(PathBuf, Option<Stamp>)> {
        let tmp = beside(f, &format!(".{}.tmp", unique_suffix()));
        let file = fs::File::create(&tmp)?;
        let written = (|| {
            use std::io::Write;
            (&file).write_all(body)?;
            // Moving or linking the file into place keeps its identity, size and write time.
            Ok::<_, io::Error>(Stamp::of(&file).ok().filter(|s| cfg!(windows) && s.trusted(&file)))
        })();
        drop(file);
        // Stamped by name, if reads are, once the file is closed (no other writer knows its name).
        #[cfg(windows)]
        let written = written.and_then(|s| match (s, by_name::get()) {
            (Some(_), Some(b)) => Ok(b.stamp(&tmp).ok().flatten()),
            (s, _) => Ok(s),
        });
        match written {
            Ok(stamp) => Ok((tmp, stamp)),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    /// Create-only write. Returns false if the key already exists.
    pub fn put_if_absent(&self, key: &str, body: &str) -> io::Result<bool> {
        self.create(key, body.as_bytes(), Some(body))
    }

    /// The bytes of an object that need not be text (a pack, a dictionary). Not remembered:
    /// such objects are large and read once.
    pub fn get_bytes(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(path) = self.file(key) else { return Ok(None) };
        match fs::read(&path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if is_nothing(&e, &path) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Create-only write of bytes that need not be text. Returns false if the key already exists.
    pub fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> io::Result<bool> {
        self.create(key, body, None)
    }

    /// Create-only write; `text` is the body as text, to remember it for reads.
    fn create(&self, key: &str, body: &[u8], text: Option<&str>) -> io::Result<bool> {
        let f = self.file_to_write(key)?;
        // Already there (an edit stores again every definition it re-derives, most of them
        // unchanged): one look instead of writing a temporary file to link and delete. A file
        // that appears after this look still makes the link below fail.
        if fs::symlink_metadata(&f).is_ok() {
            return Ok(false);
        }
        if let Some(dir) = f.parent() {
            fs::create_dir_all(dir)?;
        }
        let (tmp, stamp) = self.write_new(&f, body)?;
        let r = fs::hard_link(&tmp, &f);
        let _ = fs::remove_file(&tmp);
        match r {
            Ok(()) => {
                match (stamp, text) {
                    (Some(s), Some(body)) => self.remember(key, s, &StoredObject { body: body.to_string(), etag: etag_of(body) }),
                    _ => self.forget(key),
                }
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Compare-and-swap. `etag == None` means "only if the key does not exist".
    /// Returns the new etag, or None when the precondition failed.
    pub fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> io::Result<Option<String>> {
        let f = self.file_to_write(key)?;
        if let Some(dir) = f.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock = Lock::on(&f)?;
        let cur = self.get(key)?;
        if cur.as_ref().map(|c| c.etag.as_str()) != etag {
            return Ok(None);
        }
        let (tmp, stamp) = self.write_new(&f, body.as_bytes())?;
        // Windows refuses to replace a file another process has open for reading; retry briefly.
        let mut tries = 0;
        loop {
            if !lock.is_held() {
                let _ = fs::remove_file(&tmp);
                return Err(io::Error::new(ErrorKind::TimedOut, format!("another writer took over while {key} was written")));
            }
            match fs::rename(&tmp, &f) {
                Ok(()) => break,
                // An empty folder is in its place: what was in there is gone.
                Err(_) if fs::remove_dir(&f).is_ok() => {}
                Err(e) if tries < 50 && matches!(e.kind(), ErrorKind::PermissionDenied | ErrorKind::ResourceBusy) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(e);
                }
            }
        }
        let object = StoredObject { body: body.to_string(), etag: etag_of(body) };
        match stamp {
            Some(s) => self.remember(key, s, &object),
            None => self.forget(key),
        }
        Ok(Some(object.etag))
    }

    /// Keys under a prefix, sorted. The walk starts at the prefix's own folder (everything
    /// before its last `/`), so listing a table's rows reads that table's folder, not the
    /// whole store.
    pub fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        let start = match prefix.rsplit_once('/') {
            None => self.root.clone(),
            Some((folder, _)) => match self.file(folder) {
                Some(folder) => folder,
                // No key begins like that.
                None => return Ok(vec![]),
            },
        };
        #[cfg(windows)]
        let by_name = by_name::get();
        #[cfg(windows)]
        if let Some(b) = by_name {
            let known = self.listings.lock().unwrap().get(prefix).cloned();
            if let Some(l) = known
                && l.folders.iter().all(|(dir, stamp)| b.folder(dir).is_ok_and(|s| s == *stamp))
            {
                return Ok(l.keys);
            }
        }
        // Each folder is stamped before it is read, so a change while walking shows next time.
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut folders: Option<Vec<(PathBuf, Option<Stamp>)>> = None;
        #[cfg(windows)]
        if by_name.is_some() {
            folders = Some(Vec::new());
        }
        let mut out = Vec::new();
        let mut stack = vec![start];
        while let Some(dir) = stack.pop() {
            #[cfg(windows)]
            if let (Some(b), Some(fs_)) = (by_name, folders.as_mut()) {
                match b.folder(&dir) {
                    Ok(s) => fs_.push((dir.clone(), s)),
                    Err(()) => folders = None,
                }
            }
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            for e in entries.flatten() {
                let path = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    stack.push(path);
                } else if !is_own(&name) {
                    let rel = path.strip_prefix(&self.root).unwrap_or(&path);
                    let rel: Vec<String> = rel.components().map(|c| key::from_name(&c.as_os_str().to_string_lossy()).into_owned()).collect();
                    let key = rel.join("/");
                    if key.starts_with(prefix) {
                        out.push(key);
                    }
                }
            }
        }
        // JavaScript's default sort: UTF-16 code units.
        out.sort_by(|a, b| crate::hash::utf16_cmp(a, b));
        let mut listings = self.listings.lock().unwrap();
        match folders {
            Some(folders) => {
                if listings.len() >= LISTINGS_MAX && !listings.contains_key(prefix) {
                    listings.clear();
                }
                listings.insert(prefix.to_string(), Listed { folders, keys: out.clone() });
            }
            None => {
                listings.remove(prefix);
            }
        }
        Ok(out)
    }

    pub fn delete(&self, key: &str) -> io::Result<bool> {
        self.forget(key);
        let Some(f) = self.file(key) else { return Ok(false) };
        match fs::remove_file(&f) {
            Ok(()) => {
                // Without branch `agent/x`, there can be one called `agent`.
                if key.starts_with("refs/") {
                    let folders = f.ancestors().skip(1).take_while(|dir| *dir != self.root);
                    let _ = folders.map(fs::remove_dir).take_while(io::Result::is_ok).count();
                }
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_only_and_cas() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let s = FsStore::open(&dir).unwrap();
        assert!(s.put_if_absent("defs/a", "1").unwrap());
        assert!(!s.put_if_absent("defs/a", "2").unwrap());
        assert_eq!(s.get("defs/a").unwrap().unwrap().body, "1");
        let t = s.put_if_match("refs/ns/main", "x", None).unwrap().unwrap();
        assert!(s.put_if_match("refs/ns/main", "y", None).unwrap().is_none());
        assert!(s.put_if_match("refs/ns/main", "y", Some(&t)).unwrap().is_some());
        assert_eq!(s.list("").unwrap(), vec!["defs/a".to_string(), "refs/ns/main".to_string()]);
        // A prefix is walked from its own folder; a partial last part still filters by name.
        assert!(s.put_if_absent("data/t/h:x/k1", "1").unwrap());
        assert!(s.put_if_absent("data/t/h:x/sub/k2", "2").unwrap());
        assert!(s.put_if_absent("data/t/hy/k3", "3").unwrap());
        assert_eq!(s.list("data/t/h:x/").unwrap(), vec!["data/t/h:x/k1".to_string(), "data/t/h:x/sub/k2".to_string()]);
        assert_eq!(s.list("data/t/h").unwrap().len(), 3);
        assert_eq!(s.list("refs/").unwrap(), vec!["refs/ns/main".to_string()]);
        assert!(s.list("nothing/here/").unwrap().is_empty());
        assert_eq!(s.list("d").unwrap().len(), 4);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_name_is_free_again_once_all_that_was_below_it_is_gone() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let s = FsStore::open(&dir).unwrap();
        s.put_if_match("refs/ns/main", "m", None).unwrap().unwrap();
        s.put_if_match("refs/ns/agent/one/x", "x", None).unwrap().unwrap();
        // Neither the folder of a key nor what would be below one is an object.
        for key in ["refs/ns/agent", "refs/ns/agent/one", "refs/ns/main/x"] {
            assert!(s.get(key).unwrap().is_none(), "{key}");
            assert!(s.put_if_match(key, "no", None).is_err(), "{key}");
        }
        assert_eq!(s.list("refs/").unwrap(), ["refs/ns/agent/one/x", "refs/ns/main"]);
        assert!(s.delete("refs/ns/agent/one/x").unwrap() && !s.delete("refs/ns/agent/one/x").unwrap());
        s.put_if_match("refs/ns/agent", "a", None).unwrap().unwrap();
        assert_eq!(s.get("refs/ns/agent").unwrap().unwrap().body, "a");
        assert_eq!(s.list("refs/").unwrap(), ["refs/ns/agent", "refs/ns/main"]);
        // So is one with nothing but empty folders below.
        fs::create_dir_all(dir.join("refs/ns/idea")).unwrap();
        s.put_if_match("refs/ns/idea", "i", None).unwrap().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_key_leads_to_its_own_file_and_nowhere_else() {
        let beside = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let s = FsStore::open(beside.join("store")).unwrap();
        s.put_if_absent("refs/env/prod", "p").unwrap();
        fs::write(beside.join("other"), "o").unwrap();
        let there = beside.to_str().unwrap();
        let elsewhere = [format!("{there}/other"), format!("/{there}/other"), "../other".into(), "refs/../../other".into()];
        let another_name = ["refs//env/prod", "refs/./env/prod", "./refs/env/prod", "refs/env/prod/", "refs/ns/../env/prod"].map(String::from);
        for key in elsewhere.iter().chain(&another_name) {
            assert!(s.get(key).unwrap().is_none() && s.get_bytes(key).unwrap().is_none(), "{key}");
            assert!(s.put_if_absent(key, "x").is_err() && s.put_if_match(key, "x", None).is_err(), "{key}");
            assert!(!s.delete(key).unwrap(), "{key}");
        }
        for prefix in [format!("{there}/"), format!("/{there}/"), "../".into(), "/".into(), "refs//".into(), "refs/./".into()] {
            assert!(s.list(&prefix).unwrap().is_empty(), "{prefix}");
        }
        assert_eq!(fs::read_to_string(beside.join("other")).unwrap(), "o");
        assert_eq!((s.get("refs/env/prod").unwrap().unwrap().body.as_str(), s.list("refs/e").unwrap().len()), ("p", 1));
        // Two dots in a name go nowhere, and nothing has a name that is too long.
        assert!(s.put_if_absent("data/a..b", "ab").unwrap() && s.delete("data/a..b").unwrap());
        let long = format!("data/{}", "x".repeat(300));
        assert!(s.get(&long).unwrap().is_none() && s.get_bytes(&long).unwrap().is_none() && s.put_if_absent(&long, "x").is_err());
        fs::remove_dir_all(beside).unwrap();
    }

    #[test]
    fn an_object_may_have_the_name_of_a_lock() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let s = FsStore::open(&dir).unwrap();
        let mut keys = ["data/yarn.lock", "data/yarn.lock=", "data/yarn.tmp", "data/Y.LOCK", "data/x.lock/a", "data/x.lock/b.tmp/c"].map(String::from).to_vec();
        for key in &keys {
            assert!(s.put_if_absent(key, key).unwrap(), "{key}");
        }
        // Their names keep nobody from the objects whose locks are called like that.
        for key in ["data/yarn", "data/x"] {
            assert!(s.put_if_match(key, key, None).unwrap().is_some());
            keys.push(key.into());
        }
        keys.sort();
        assert_eq!(s.list("data/").unwrap(), keys);
        assert_eq!(s.list("data/x.lock/").unwrap(), ["data/x.lock/a", "data/x.lock/b.tmp/c"]);
        assert_eq!(s.list("data/yarn.l").unwrap(), ["data/yarn.lock", "data/yarn.lock="]);
        for key in &keys {
            let o = s.get(key).unwrap().unwrap();
            assert!(o.body == *key && s.put_if_match(key, "new", Some(&o.etag)).unwrap().is_some() && s.delete(key).unwrap(), "{key}");
        }
        assert!(s.list("").unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_object_that_an_earlier_version_gave_the_name_of_a_lock_is_found() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let s = FsStore::open(&dir).unwrap();
        fs::create_dir_all(dir.join("data/x.lock/y.tmp")).unwrap();
        for name in ["yarn.lock", "x.lock/a", "x.lock/y.tmp/b", "z.lock", "old.lock", "old.lock="] {
            fs::write(dir.join("data").join(name), name).unwrap();
        }
        assert_eq!(s.get("data/yarn.lock").unwrap().unwrap().body, "yarn.lock");
        assert_eq!(s.get_bytes("data/x.lock/y.tmp/b").unwrap().unwrap(), b"x.lock/y.tmp/b");
        assert_eq!(s.list("data/x.lock/").unwrap(), ["data/x.lock/a", "data/x.lock/y.tmp/b"]);
        assert!(!s.put_if_absent("data/x.lock/a", "new").unwrap());
        // Also by who needs the name for a lock, at once.
        let start = Instant::now();
        for key in ["data/yarn", "data/x", "data/z"] {
            assert!(s.put_if_match(key, "new", None).unwrap().is_some(), "{key}");
        }
        assert!(start.elapsed() < STALE);
        assert_eq!(s.get("data/z.lock").unwrap().unwrap().body, "z.lock");
        // None is lost where there are two.
        assert!(s.put_if_match("data/old", "new", None).unwrap_err().to_string().contains("where a lock has to be"));
        assert_eq!(s.get("data/old.lock").unwrap().unwrap().body, "old.lock=");
        assert_eq!(fs::read_to_string(dir.join("data/old.lock")).unwrap(), "old.lock");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_lock_goes_only_once_it_was_left_behind() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let s = FsStore::open(&dir).unwrap();
        let (crashed, busy, next) = (dir.join("crashed.lock"), dir.join("busy.lock"), dir.join("next"));
        fs::write(&crashed, "").unwrap();
        fs::write(&busy, "").unwrap();
        let start = Instant::now();
        std::thread::scope(|threads| {
            // Of many that wait for a writer which crashed, one writes.
            let many = [(); 8].map(|()| threads.spawn(|| s.put_if_match("crashed", "new", None).unwrap().is_some()));
            // One that waits for others, who write one after another, leaves their locks alone.
            let one = threads.spawn(|| s.put_if_match("busy", "new", None).unwrap().map(|_| start.elapsed()));
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(250));
                fs::write(&next, "").unwrap();
                assert!(busy.exists(), "a lock that is in use went away");
                fs::rename(&next, &busy).unwrap();
            }
            fs::remove_file(&busy).unwrap();
            assert!(one.join().unwrap().unwrap() > Duration::from_millis(2500));
            assert_eq!(many.map(|wrote| usize::from(wrote.join().unwrap())).iter().sum::<usize>(), 1);
        });
        assert!(!crashed.exists() && !busy.exists());
        // A writer that took so long that another one has the lock neither writes nor removes it.
        let mut late = Lock::on(&dir.join("late")).unwrap();
        late.since -= STALE;
        assert!(late.is_held());
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&next, "").unwrap();
        fs::rename(&next, &late.path).unwrap();
        assert!(!late.is_held());
        drop(late);
        assert!(dir.join("late.lock").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn long_names_are_read_written_and_listed_from_memory() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix())).join("d".repeat(120));
        let s = FsStore::open(&dir).unwrap();
        let key = format!("data/t/{}/k{}", "x".repeat(60), "y".repeat(100));
        assert!(dir.join(&key).as_os_str().len() > 300);
        assert!(s.put_if_absent(&key, "1").unwrap());
        // A long name has a stamp, so its reads can come from memory.
        assert!(Stamp::at(&s.file(&key).unwrap()).unwrap().is_some());
        assert_eq!(s.get(&key).unwrap().unwrap().body, "1");
        assert_eq!(s.get(&key).unwrap().unwrap().body, "1");
        let t = s.put_if_match(&key, "2", None).unwrap();
        assert!(t.is_none());
        let etag = s.get(&key).unwrap().unwrap().etag;
        assert!(s.put_if_match(&key, "2", Some(&etag)).unwrap().is_some());
        assert_eq!(s.get(&key).unwrap().unwrap().body, "2");
        assert_eq!(s.list("data/t/").unwrap(), vec![key.clone()]);
        assert!(s.delete(&key).unwrap());
        assert!(s.get(&key).unwrap().is_none());
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn listings_from_memory_see_every_other_writer() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let (a, b) = (FsStore::open(&dir).unwrap(), FsStore::open(&dir).unwrap());
        assert!(a.put_if_absent("data/t/x/k1", "1").unwrap());
        assert!(a.put_if_absent("data/t/x/sub/k2", "2").unwrap());
        // Old enough to be relied on (folders changed within a second are walked every time).
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let both = vec!["data/t/x/k1".to_string(), "data/t/x/sub/k2".to_string()];
        assert_eq!(a.list("data/t/x/").unwrap(), both);
        assert_eq!(a.list("data/t/x/").unwrap(), both);
        assert!(b.put_if_absent("data/t/x/sub/k3", "3").unwrap());
        assert_eq!(a.list("data/t/x/").unwrap().len(), 3);
        assert!(b.delete("data/t/x/k1").unwrap());
        assert_eq!(a.list("data/t/x/").unwrap(), vec!["data/t/x/sub/k2".to_string(), "data/t/x/sub/k3".to_string()]);
        fs::create_dir_all(dir.join("data/t/x/new")).unwrap();
        fs::write(dir.join("data/t/x/new/k4"), "4").unwrap();
        assert_eq!(a.list("data/t/x/").unwrap().len(), 3);
        // A folder that didn't exist, then does.
        assert!(a.list("data/t/y/").unwrap().is_empty());
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(a.list("data/t/y/").unwrap().is_empty());
        assert!(b.put_if_absent("data/t/y/k5", "5").unwrap());
        assert_eq!(a.list("data/t/y/").unwrap(), vec!["data/t/y/k5".to_string()]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_from_memory_see_every_other_writer() {
        let dir = std::env::temp_dir().join(format!("shadow-fsstore-{}", unique_suffix()));
        let a = FsStore::open(&dir).unwrap();
        // Another store on the same folder: another process, as far as `a` can tell.
        let b = FsStore::open(&dir).unwrap();
        let t1 = a.put_if_match("k", "one", None).unwrap().unwrap();
        assert_eq!(a.get("k").unwrap().unwrap().body, "one");
        assert_eq!(b.get("k").unwrap().unwrap().body, "one");
        // Same length, written at once: still told apart.
        for (i, v) in ["two", "six", "ten"].iter().enumerate() {
            let w = if i % 2 == 0 { &b } else { &a };
            let cur = w.get("k").unwrap().unwrap().etag;
            assert!(w.put_if_match("k", v, Some(&cur)).unwrap().is_some());
            assert_eq!(a.get("k").unwrap().unwrap().body, *v);
            assert_eq!(b.get("k").unwrap().unwrap().body, *v);
        }
        assert!(a.put_if_match("k", "x", Some(&t1)).unwrap().is_none(), "a stale etag still fails");
        // A file changed in place by something else entirely.
        fs::write(dir.join("k"), "eleven").unwrap();
        assert_eq!(a.get("k").unwrap().unwrap().body, "eleven");
        assert!(b.delete("k").unwrap());
        assert_eq!(a.get("k").unwrap(), None);
        assert!(a.put_if_absent("k", "back").unwrap());
        assert_eq!(b.get("k").unwrap().unwrap().body, "back");
        assert_eq!(a.get("k").unwrap().unwrap().body, "back");
        fs::remove_dir_all(dir).unwrap();
    }
}
