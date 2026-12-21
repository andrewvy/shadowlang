//! `String.prototype.localeCompare` as V8 does it (ICU root collation) for the
//! strings it is used on here: identifiers, dotted names and routes. Not a general
//! collator: other characters fall back to code point order after these.

use std::cmp::Ordering;

/// Root collation order of ASCII punctuation and symbols, which all sort before digits and letters.
const PUNCT: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

fn primary(c: char) -> (u32, u32) {
    if c.is_whitespace() {
        return (0, c as u32);
    }
    if let Some(i) = PUNCT.find(c) {
        return (1, i as u32);
    }
    if c.is_ascii_digit() {
        return (2, c as u32);
    }
    if c.is_ascii_alphabetic() {
        return (3, c.to_ascii_lowercase() as u32);
    }
    (4, c as u32)
}

/// Compare like `a.localeCompare(b)`: letters ignore case first, then lowercase sorts first.
pub fn locale_cmp(a: &str, b: &str) -> Ordering {
    let pa = a.chars().map(primary);
    let pb = b.chars().map(primary);
    pa.cmp(pb)
        .then_with(|| {
            // Tertiary: lowercase before uppercase, position by position.
            let ta = a.chars().map(|c| c.is_ascii_uppercase());
            let tb = b.chars().map(|c| c.is_ascii_uppercase());
            ta.cmp(tb)
        })
        .then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::locale_cmp;
    use std::cmp::Ordering::*;

    #[test]
    fn like_v8() {
        assert_eq!(locale_cmp("add", "Add"), Less);
        assert_eq!(locale_cmp("Add", "addX"), Less);
        assert_eq!(locale_cmp("a.b", "ab"), Less);
        assert_eq!(locale_cmp("a_b", "a.b"), Less);
        assert_eq!(locale_cmp("List.get", "list"), Greater);
        assert_eq!(locale_cmp("x1", "xa"), Less);
        let mut v = vec!["notes.add", "Notes", "note", "List.add", "add", "Add"];
        v.sort_by(|a, b| locale_cmp(a, b));
        assert_eq!(v, ["add", "Add", "List.add", "note", "Notes", "notes.add"]);
    }
}
