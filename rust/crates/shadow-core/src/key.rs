//! What a store's keys are made of. A key is a name in memory and in a bucket, a file in a folder,
//! and part of an address on the web. It names the same object in all of them, and nothing that is
//! outside of its store.

use std::borrow::Cow;

/// Whether `key` is made of names, with a `/` between them. An empty part, `.` and `..` are none: a
/// folder and an address leave them out or go up, so that two keys would name one object, or a key
/// something beside the store.
pub fn is_plain(key: &str) -> bool {
    key.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// How the files end that a store in a folder has for itself while it writes, beside the file of an
/// object: its lock, and what is to take its place.
const OWN: [&str; 2] = [".lock", ".tmp"];

/// Whether a file of this name is one of those. No listing has it.
pub fn is_own(name: &str) -> bool {
    OWN.iter().any(|end| name.ends_with(end))
}

/// Whether a part of a key gives way to such a file: it ends like one, whatever its case, since that
/// is one name on macOS and Windows. So does a part that ends like the name which that one gets.
fn gives_way(part: &str) -> bool {
    let name = part.trim_end_matches('=').as_bytes();
    OWN.iter().any(|end| name.len() >= end.len() && name[name.len() - end.len()..].eq_ignore_ascii_case(end.as_bytes()))
}

/// The name in a folder for a part of a key, and the one that it had in versions before this. Every
/// part has a name of its own, and none has that of a file which the store has for itself: a `=` at
/// the end keeps those apart.
pub fn to_name(part: &str) -> (Cow<'_, str>, Cow<'_, str>) {
    let name = if cfg!(windows) { Cow::Owned(to_windows(part)) } else { Cow::Borrowed(part) };
    let before = if cfg!(windows) { Cow::Owned(name.replace("%7E", "~")) } else { name.clone() };
    if !gives_way(part) {
        return (name, before);
    }
    let name = name + "=";
    // What had a `=` there before is now taken for the part without it.
    let before = if part.ends_with('=') { name.clone() } else { before };
    (name, before)
}

/// The part of a key that has this name in a folder.
pub fn from_name(name: &str) -> Cow<'_, str> {
    let part = if cfg!(windows) { Cow::Owned(from_windows(name)) } else { Cow::Borrowed(name) };
    match part.strip_suffix('=') {
        Some(rest) if gives_way(rest) => Cow::Owned(rest.to_string()),
        _ => part,
    }
}

/// A part of a key as a name on Windows, which can't hold some names and takes others for something
/// else: `:` begins the name of a stream, `\` ends that of a folder, a dot or a space at the end is
/// left out, `nul` is a device in every folder, and `PROGRA~1` is short for a longer name. Those
/// characters are written as `%XX`.
fn to_windows(part: &str) -> String {
    let mut name = String::with_capacity(part.len());
    let device = is_device(part);
    for (at, c) in part.char_indices() {
        let escaped = match c {
            '%' | ':' | '\\' | '<' | '>' | '"' | '|' | '?' | '*' => true,
            '.' | ' ' => at + 1 == part.len(),
            '~' => part[at + 1..].starts_with(|next: char| next.is_ascii_digit()),
            _ => c < ' ' || (device && at == 0),
        };
        if escaped {
            name.push_str(&format!("%{:02X}", c as u32));
        } else {
            name.push(c);
        }
    }
    name
}

/// The part of a key that [`to_windows`] wrote like this.
fn from_windows(name: &str) -> String {
    let (mut part, mut rest) = (String::with_capacity(name.len()), name);
    while let Some(i) = rest.find('%') {
        let c = rest.get(i + 1..i + 3).and_then(|code| u8::from_str_radix(code, 16).ok()).filter(u8::is_ascii);
        part.push_str(&rest[..i]);
        part.push(c.map_or('%', char::from));
        rest = &rest[i + if c.is_some() { 3 } else { 1 }..];
    }
    part + rest
}

/// Whether Windows takes a file of this name for a device, as it does whatever follows a dot.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_lowercase();
    match stem.strip_prefix("com").or_else(|| stem.strip_prefix("lpt")) {
        Some(n) => matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"),
        None => matches!(&*stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_made_of_names() {
        for key in ["a", "refs/ns/feat/x", ".hidden/x.", "a..b/...", "a b/ünï", " "] {
            assert!(is_plain(key), "{key}");
        }
        for key in ["", "/", "/etc/passwd", "a/", "a//b", ".", "..", "./a", "a/./b", "a/../b", "../a", "a/.."] {
            assert!(!is_plain(key), "{key}");
        }
    }

    #[test]
    fn a_name_on_windows_is_that_of_one_key() {
        let each = |key: &str, change: fn(&str) -> String| key.split('/').map(change).collect::<Vec<_>>().join("/");
        for (key, path) in [
            ("defs/sh2_00", "defs/sh2_00"),
            ("refs/ns/human:you/100%", "refs/ns/human%3Ayou/100%25"),
            ("a/x. /y./.z", "a/x.%20/y%2E/.z"),
            (r#"C:\x/<"|?*>"#, "C%3A%5Cx/%3C%22%7C%3F%2A%3E"),
            ("nul/Com1.txt/lpt²/con .x/conin$", "%6Eul/%43om1.txt/%6Cpt²/%63on .x/%63onin$"),
            ("null/com/com10/console/a.nul", "null/com/com10/console/a.nul"),
            ("a\nb\u{0}/ü", "a%0Ab%00/ü"),
            ("PROGRA~1/a~12.txt/~1~/a~b/~", "PROGRA%7E1/a%7E12.txt/%7E1~/a~b/~"),
        ] {
            assert_eq!(each(key, to_windows), path);
            assert_eq!(each(path, from_windows), key);
        }
        // What isn't a code stays as it is.
        assert_eq!(each("50%/%zz%2", from_windows), "50%/%zz%2");
    }

    #[test]
    fn no_key_has_the_name_of_a_file_that_the_store_has_for_itself() {
        for (part, name) in [
            ("yarn.lock", "yarn.lock="),
            ("yarn.lock=", "yarn.lock=="),
            ("yarn.lock==", "yarn.lock==="),
            ("x.TMP", "x.TMP="),
            (".lock", ".lock="),
            ("ü.tmp", "ü.tmp="),
            ("yarn.lock=x", "yarn.lock=x"),
            ("lock", "lock"),
            ("a=", "a="),
            ("=", "="),
        ] {
            assert_eq!((&*to_name(part).0, &*from_name(name)), (name, part));
            assert!(!is_own(&name.to_lowercase()), "{part}");
        }
        // What a version before this one wrote is found, unless another key has the name now.
        assert_eq!(to_name("yarn.lock").1, "yarn.lock");
        assert_eq!(to_name("yarn.lock=").1, "yarn.lock==");
        assert_eq!(from_name("yarn.lock"), "yarn.lock");
    }
}
