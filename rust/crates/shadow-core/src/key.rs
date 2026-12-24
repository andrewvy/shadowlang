//! What a store's keys are made of. A key is a name in memory and in a bucket, a file in a folder,
//! and part of an address on the web. It names the same object in all of them, and nothing that is
//! outside of its store.

/// Whether `key` is made of names, with a `/` between them. An empty part, `.` and `..` are none: a
/// folder and an address leave them out or go up, so that two keys would name one object, or a key
/// something beside the store.
pub fn is_plain(key: &str) -> bool {
    key.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// The path of a key's file on Windows, which can't hold some names and takes others for something
/// else: `:` begins the name of a stream, `\` ends that of a folder, a dot or a space at the end is
/// left out, and `nul` is a device in every folder. Those characters are written as `%XX`.
pub fn to_windows(key: &str) -> String {
    let mut path = String::with_capacity(key.len());
    for (i, part) in key.split('/').enumerate() {
        if i > 0 {
            path.push('/');
        }
        let device = is_device(part);
        for (at, c) in part.char_indices() {
            let escaped = match c {
                '%' | ':' | '\\' | '<' | '>' | '"' | '|' | '?' | '*' => true,
                '.' | ' ' => at + 1 == part.len(),
                _ => c < ' ' || (device && at == 0),
            };
            if escaped {
                path.push_str(&format!("%{:02X}", c as u32));
            } else {
                path.push(c);
            }
        }
    }
    path
}

/// The key whose file [`to_windows`] put there.
pub fn from_windows(path: &str) -> String {
    let (mut key, mut rest) = (String::with_capacity(path.len()), path);
    while let Some(i) = rest.find('%') {
        let c = rest.get(i + 1..i + 3).and_then(|code| u8::from_str_radix(code, 16).ok()).filter(u8::is_ascii);
        key.push_str(&rest[..i]);
        key.push(c.map_or('%', char::from));
        rest = &rest[i + if c.is_some() { 3 } else { 1 }..];
    }
    key + rest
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
    fn a_file_on_windows_is_that_of_one_key() {
        for (key, path) in [
            ("defs/sh2_00", "defs/sh2_00"),
            ("refs/ns/human:you/100%", "refs/ns/human%3Ayou/100%25"),
            ("a/x. /y./.z", "a/x.%20/y%2E/.z"),
            (r#"C:\x/<"|?*>"#, "C%3A%5Cx/%3C%22%7C%3F%2A%3E"),
            ("nul/Com1.txt/lpt²/con .x/conin$", "%6Eul/%43om1.txt/%6Cpt²/%63on .x/%63onin$"),
            ("null/com/com10/console/a.nul", "null/com/com10/console/a.nul"),
            ("a\nb\u{0}/ü", "a%0Ab%00/ü"),
        ] {
            assert_eq!(to_windows(key), path);
            assert_eq!(from_windows(path), key);
        }
        // What isn't a code stays as it is.
        assert_eq!(from_windows("50%/%zz%2"), "50%/%zz%2");
    }
}
