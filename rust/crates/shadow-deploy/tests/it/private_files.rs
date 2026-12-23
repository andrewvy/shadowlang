//! Files for their owner's eyes: keys, tokens, the settings of a store.

use shadow_deploy::keys::write_private;
use std::path::PathBuf;

/// An empty folder of its own.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("shadow-private-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A service reads its tokens at every request, also while the file with them is written.
#[test]
fn who_reads_one_while_it_is_written_gets_all_of_it() {
    let dir = folder("whole");
    let file = dir.join("server.json");
    let texts = ["a".repeat(200_000), "b".repeat(100_000)];
    write_private(&file, &texts[0]).unwrap();
    std::thread::scope(|s| {
        let writer = s.spawn(|| (0..500).for_each(|i| write_private(&file, &texts[i % 2]).unwrap()));
        while !writer.is_finished() {
            let read = std::fs::read_to_string(&file).unwrap();
            assert!(texts.contains(&read), "a part of {} characters", read.len());
        }
    });
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing stays beside it");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_written_one_stays_where_it_is_and_whose_it_is() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = folder("place");
    let (file, link) = (dir.join("kept.json"), dir.join("link.json"));
    let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    write_private(&file, "one").unwrap();
    assert_eq!(mode(), 0o600);

    // Someone lets their group read it, and keeps it in another folder.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&file, &link).unwrap();
    write_private(&link, "two").unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!((std::fs::read_to_string(&file).unwrap().as_str(), mode()), ("two", 0o640));

    // What is no file is written to, not replaced.
    write_private(std::path::Path::new("/dev/null"), "three").unwrap();
    assert!(!std::fs::metadata("/dev/null").unwrap().is_file());

    let e = write_private(&dir.join("nowhere/key"), "x").unwrap_err();
    assert!(e.message().starts_with("could not write ") && e.message().contains("nowhere/key"), "{}", e.message());
    std::fs::remove_dir_all(dir).unwrap();
}
