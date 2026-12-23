//! The files that `shadow dev` follows, and what they say once somebody has written to one. It
//! looks at them several times a second, which works on every file system.

use crate::saving::{path_of, project, sources};
use crate::workspace::{R, Workspace, err, err_help};
use crate::{assets_named, saving};
use shadow_tools::workbench::is_workbench;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

/// How often it looks at them, and for new ones.
const LOOKS: Duration = Duration::from_millis(100);
const WALKS: Duration = Duration::from_secs(1);
/// Both may take a tenth of the time, where there are many files or a slow disk.
const SHARE: u32 = 10;
/// How long a file stays as it is before it is read: some editors write one in several steps.
const SETTLES: Duration = Duration::from_millis(25);
/// The same for one that is gone or empty. Others first take the old one away.
const COMES_BACK: Duration = Duration::from_millis(400);

/// When a file was written, and how long it is. None: it isn't there.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len()))
}

/// What a file says, with the bytes of the files that it names.
#[derive(PartialEq)]
pub struct Text {
    pub source: String,
    pub assets: Vec<(String, Vec<u8>)>,
}

/// A file that somebody writes.
pub struct Written {
    /// What its reader calls it.
    pub label: String,
    /// What the project calls it.
    pub path: String,
    full: PathBuf,
    /// None: it is gone, or no source.
    pub text: Option<Rc<Text>>,
    /// Counts what it said.
    pub nth: u64,
    /// The files that it names.
    names: Vec<String>,
    /// How it and those are, since when, and whether they have been read since.
    seen: Vec<Stamp>,
    since: Instant,
    read: bool,
}

impl Written {
    fn new(ws: &Workspace, full: PathBuf, label: String) -> Written {
        let path = path_of(ws, &full.to_string_lossy());
        Written { label, path, full, text: None, nth: 0, names: vec![], seen: vec![], since: Instant::now(), read: true }
    }

    fn beside(&self, name: &str) -> PathBuf {
        self.full.parent().unwrap_or(Path::new("")).join(name)
    }

    fn stamps(&self) -> Vec<Stamp> {
        std::iter::once(stamp(&self.full)).chain(self.names.iter().map(|n| stamp(&self.beside(n)))).collect()
    }

    pub fn written_at(&self) -> SystemTime {
        self.seen.iter().flatten().map(|(at, _)| *at).max().unwrap_or(SystemTime::UNIX_EPOCH)
    }

    /// See whether somebody has written to it. True while it isn't sure that they are done.
    fn look(&mut self) -> bool {
        let now = self.stamps();
        if now != self.seen {
            (self.seen, self.since, self.read) = (now, Instant::now(), false);
        }
        let settles = if matches!(self.seen[0], None | Some((_, 0))) { COMES_BACK } else { SETTLES };
        if !self.read && self.since.elapsed() >= settles {
            self.read();
        }
        !self.read
    }

    /// Read it as it is, also if somebody is still writing it.
    fn read_now(&mut self) {
        self.seen = vec![stamp(&self.full)];
        self.read();
    }

    fn read(&mut self) {
        // The bytes that are no text are for the lexer to complain of.
        let source = std::fs::read(&self.full).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        // One that can't be read right now still names what it named before.
        if let Some(names) = source.as_deref().and_then(assets_named) {
            self.names = names;
        }
        let own = self.seen.first().copied().flatten();
        // How they are is noted before they are read, so that what is written meanwhile is seen.
        self.seen = self.stamps();
        self.seen[0] = own;
        let assets = || self.names.iter().filter_map(|n| Some((n.clone(), std::fs::read(self.beside(n)).ok()?))).collect();
        // A scratch file has definitions of several versions, and is saved in its own way.
        let text = source.filter(|s| !is_workbench(s)).map(|source| Rc::new(Text { source, assets: assets() }));
        if text != self.text {
            self.text = text;
            self.nth += 1;
        }
        self.read = true;
    }
}

pub struct Files {
    /// The folder of which all are followed. None: only those that were named.
    folder: Option<PathBuf>,
    /// The one that their labels start from.
    here: PathBuf,
    pub all: Vec<Written>,
    walks: Instant,
}

impl Files {
    pub fn new(ws: &Workspace, named: &[String]) -> R<Files> {
        let here = std::env::current_dir().and_then(std::fs::canonicalize).unwrap_or_default();
        // A store that is kept somewhere else says nothing about where the project is.
        let folder = if ws.root.ends_with(".shadow") { project(ws) } else { here.clone() };
        let mut files = Files { folder: named.is_empty().then_some(folder), here, all: vec![], walks: Instant::now() };
        for name in named {
            if saving::guide_of(name)?.is_some() {
                return Err(err_help(
                    "usage",
                    format!("{name} is a guide, and not part of what is served"),
                    "S0801",
                    &["name `.shd` files, or none to follow all"],
                ));
            }
            let full = std::fs::canonicalize(name).map_err(|e| err("io", format!("could not read {name}: {e}")))?;
            if !files.all.iter().any(|w| w.full == full) {
                files.all.push(Written::new(ws, full, name.clone()));
            }
        }
        files.find(ws);
        files.all.iter_mut().for_each(Written::read_now);
        // What was written first is what the rest was written for.
        files.all.sort_by_key(Written::written_at);
        Ok(files)
    }

    /// Follow what is new in the folder.
    fn find(&mut self, ws: &Workspace) {
        let began = Instant::now();
        let Some(folder) = self.folder.as_ref().filter(|_| began >= self.walks) else { return };
        for full in sources(folder) {
            if !self.all.iter().any(|w| w.full == full) {
                let label = full.strip_prefix(&self.here).map(|p| p.to_string_lossy().into_owned());
                let label = label.unwrap_or_else(|_| path_of(ws, &full.to_string_lossy()));
                self.all.push(Written::new(ws, full, label));
            }
        }
        self.walks = Instant::now() + WALKS.max(began.elapsed() * SHARE);
    }

    /// Counts what somebody has written.
    pub fn nth(&self) -> u64 {
        self.all.iter().map(|w| w.nth).sum()
    }

    /// See what somebody has written. How long to wait until the next time.
    pub fn look(&mut self, ws: &Workspace) -> Duration {
        self.find(ws);
        let began = Instant::now();
        let mut unsure = false;
        for w in &mut self.all {
            unsure |= w.look();
        }
        if unsure { SETTLES } else { LOOKS.max(began.elapsed() * SHARE) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(dir: &Path) -> Written {
        let mut w = Written {
            label: "app.shd".into(),
            path: "app.shd".into(),
            full: dir.join("app.shd"),
            text: None,
            nth: 0,
            names: vec![],
            seen: vec![],
            since: Instant::now(),
            read: true,
        };
        w.read_now();
        w
    }

    /// Look again once the file was left alone for this long.
    fn after(w: &mut Written, time: Duration) -> Option<String> {
        w.look();
        w.since = Instant::now().checked_sub(time).unwrap();
        w.look();
        w.text.as_ref().map(|t| t.source.clone())
    }

    #[test]
    fn a_file_is_read_once_its_editor_is_done_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let (file, bak) = (dir.path().join("app.shd"), dir.path().join("app.bak"));
        std::fs::write(&file, "fn a(): Int { 1 }").unwrap();
        let mut w = written(dir.path());
        assert!(!w.look() && w.nth == 1);
        // One editor empties it first, another puts it aside.
        std::fs::write(&file, "").unwrap();
        assert!(w.look());
        assert_eq!(after(&mut w, SETTLES).as_deref(), Some("fn a(): Int { 1 }"));
        std::fs::rename(&file, &bak).unwrap();
        assert_eq!(after(&mut w, SETTLES).as_deref(), Some("fn a(): Int { 1 }"));
        std::fs::write(&file, "fn a(): Int { 22 }").unwrap();
        assert_eq!(after(&mut w, SETTLES).as_deref(), Some("fn a(): Int { 22 }"));
        assert_eq!(w.nth, 2);
        // The same text again is nothing new.
        std::fs::rename(&file, &bak).unwrap();
        std::fs::write(&file, "fn a(): Int { 22 }").unwrap();
        after(&mut w, SETTLES);
        assert_eq!(w.nth, 2);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(after(&mut w, COMES_BACK), None);
        assert_eq!(w.nth, 3);
    }

    #[test]
    fn the_files_that_a_file_names_are_followed_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let css = |text: &str| std::fs::write(dir.path().join("app.css"), text).unwrap();
        css("a {}");
        std::fs::write(dir.path().join("app.shd"), "asset style = \"app.css\"\n").unwrap();
        let mut w = written(dir.path());
        assert_eq!(w.text.as_ref().unwrap().assets, [("app.css".to_string(), b"a {}".to_vec())]);
        css("a { color: red }");
        after(&mut w, SETTLES);
        assert_eq!((w.nth, w.text.as_ref().unwrap().assets[0].1.len()), (2, 16));
    }

    #[test]
    fn a_scratch_file_is_left_to_whoever_saves_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.shd"), "//@ a sh2_00\nfn a(): Int { 1 }\n").unwrap();
        assert!(is_workbench(&std::fs::read_to_string(dir.path().join("app.shd")).unwrap()));
        assert!(written(dir.path()).text.is_none());
    }
}
