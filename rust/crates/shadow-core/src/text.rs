//! What a character is, and the one form every Text is kept in.
//!
//! A **character** is an extended grapheme cluster (UAX #29): what a person sees as one
//! character, so "👍🏽", "🇳🇴", "é" and "👩‍👩‍👧" are one each. The one exception is "\r\n", which
//! counts as two characters, so line handling is the same whichever line breaks a text has.
//! `Text.length`, `Text.substring`, `Text.chars` and `Text.split(t, "")` count and cut
//! characters, and `Text.contains`, `startsWith` and `split` only match on character
//! boundaries, so no operation splits an emoji, a flag or an accent from its letter.
//!
//! Every Text is in **NFC** (UAX #15): "é" typed as one code point or as "e" plus a combining
//! accent is the same Text, so `==`, Map keys, table keys and hashes agree on it. The runtime
//! keeps that true where text is made (`normalize`) and where two texts are joined
//! (`joins_cleanly`); the lexer does it for text literals, so source written either way gets
//! the same content hash. Exact bytes that must not change belong in `Bytes`.
//!
//! ASCII text takes a fast path everywhere: each byte is a character and ASCII is already NFC.

use std::borrow::Cow;
use unicode_normalization::{IsNormalized, UnicodeNormalization, char::canonical_combining_class, is_nfc_quick};
use unicode_segmentation::UnicodeSegmentation;

/// `s` in NFC. Borrows when it already is (always, for ASCII).
pub fn normalize(s: &str) -> Cow<'_, str> {
    if is_nfc(s) { Cow::Borrowed(s) } else { Cow::Owned(s.nfc().collect()) }
}

/// Whether `s` is already in NFC.
pub fn is_nfc(s: &str) -> bool {
    s.is_ascii()
        || match is_nfc_quick(s.chars()) {
            IsNormalized::Yes => true,
            IsNormalized::No => false,
            IsNormalized::Maybe => unicode_normalization::is_nfc(s),
        }
}

/// Whether `a ++ b` is in NFC whenever `a` and `b` each are. True when `b` is empty or starts
/// with a character that nothing before it can combine with or reorder around: a starter
/// (combining class 0) that never comes second in a composition. Otherwise ("e" ++ "\u{301}")
/// the joined text needs `normalize`.
pub fn joins_cleanly(b: &str) -> bool {
    match b.chars().next() {
        None => true,
        Some(c) if c.is_ascii() => true,
        Some(c) => canonical_combining_class(c) == 0 && matches!(is_nfc_quick(std::iter::once(c)), IsNormalized::Yes),
    }
}

/// The characters of `s`, in order.
pub fn chars(s: &str) -> Vec<&str> {
    if s.is_ascii() {
        return (0..s.len()).map(|i| &s[i..i + 1]).collect();
    }
    let mut out = Vec::new();
    for g in s.graphemes(true) {
        if g == "\r\n" {
            out.push(&g[..1]);
            out.push(&g[1..]);
        } else {
            out.push(g);
        }
    }
    out
}

/// How many characters `s` has.
pub fn count(s: &str) -> usize {
    if s.is_ascii() {
        return s.len();
    }
    s.graphemes(true).map(|g| if g == "\r\n" { 2 } else { 1 }).sum()
}

/// The byte offsets where characters of `s` start, and `s.len()`. `None` for ASCII text, where
/// every offset is one.
pub fn boundaries(s: &str) -> Option<Vec<usize>> {
    if s.is_ascii() {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2 + 2);
    for (i, g) in s.grapheme_indices(true) {
        out.push(i);
        if g == "\r\n" {
            out.push(i + 1);
        }
    }
    out.push(s.len());
    Some(out)
}

fn on_boundary(b: &Option<Vec<usize>>, i: usize) -> bool {
    match b {
        None => true,
        Some(v) => v.binary_search(&i).is_ok(),
    }
}

/// The first byte offset at or after `from` where `needle` occurs in `hay` starting and ending
/// on character boundaries (`bounds` is `boundaries(hay)`). An empty needle is found at `from`.
pub fn find_from(hay: &str, needle: &str, from: usize, bounds: &Option<Vec<usize>>) -> Option<usize> {
    let mut at = from;
    while at <= hay.len() {
        let i = at + hay.get(at..)?.find(needle)?;
        if on_boundary(bounds, i) && on_boundary(bounds, i + needle.len()) {
            return Some(i);
        }
        // Not on a boundary: look again one code point on, as a match may overlap this one.
        at = i + hay[i..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// Whether `needle` occurs in `hay` as whole characters.
pub fn contains(hay: &str, needle: &str) -> bool {
    if hay.is_ascii() {
        return hay.contains(needle);
    }
    find_from(hay, needle, 0, &boundaries(hay)).is_some()
}

/// Whether `hay` starts with the whole characters of `prefix`.
pub fn starts_with(hay: &str, prefix: &str) -> bool {
    hay.starts_with(prefix) && (hay.is_ascii() || on_boundary(&boundaries(hay), prefix.len()))
}

/// Whether `hay` ends with the whole characters of `suffix`.
pub fn ends_with(hay: &str, suffix: &str) -> bool {
    hay.ends_with(suffix) && (hay.is_ascii() || on_boundary(&boundaries(hay), hay.len() - suffix.len()))
}

/// `hay` cut at each whole-character occurrence of `sep`. An empty `sep` gives the characters.
pub fn split<'a>(hay: &'a str, sep: &str) -> Vec<&'a str> {
    if sep.is_empty() {
        return chars(hay);
    }
    if hay.is_ascii() {
        return hay.split(sep).collect();
    }
    let b = boundaries(hay);
    let (mut out, mut start) = (Vec::new(), 0);
    while let Some(i) = find_from(hay, sep, start, &b) {
        out.push(&hay[start..i]);
        start = i + sep.len();
    }
    out.push(&hay[start..]);
    out
}

/// The characters of `s` from `from` up to `to`, not including it, each clamped to
/// 0..count(s): past either end there is nothing.
pub fn substring(s: &str, from: i64, to: i64) -> &str {
    let (n, b) = match boundaries(s) {
        None => (s.len(), None),
        Some(v) => (v.len() - 1, Some(v)),
    };
    let from = from.clamp(0, n as i64) as usize;
    let to = to.clamp(0, n as i64) as usize;
    if to <= from {
        return "";
    }
    match b {
        None => &s[from..to],
        Some(v) => &s[v[from]..v[to]],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_are_what_a_person_sees() {
        for (t, n) in
            [("", 0), ("hello", 5), ("héllo", 5), ("e\u{301}", 1), ("👍", 1), ("👍🏽", 1), ("🇳🇴", 1), ("🇳🇴🇸🇪", 2), ("👩‍👩‍👧", 1), ("한국어", 3), ("a\r\nb", 4)]
        {
            assert_eq!(count(t), n, "{t:?}");
            assert_eq!(chars(t).len(), n, "{t:?}");
            assert_eq!(chars(t).concat(), t);
        }
    }

    #[test]
    fn matches_never_split_a_character() {
        assert!(!contains("👍🏽", "👍"));
        assert!(!contains("🇳🇴🇸🇪", "🇴🇸"));
        assert!(contains("🇳🇴🇸🇪", "🇸🇪"));
        assert!(!contains("é", "e"));
        assert!(contains("a😀b", "😀"));
        assert!(!starts_with("👍🏽!", "👍"));
        assert!(starts_with("👍🏽!", "👍🏽"));
        assert!(!ends_with("x🇳🇴", "🇴"));
        assert_eq!(split("a👍🏽b👍c", "👍"), vec!["a👍🏽b", "c"]);
        assert_eq!(split("a\r\nb", "\n"), vec!["a\r", "b"]);
        assert_eq!(split("x,y,é", ","), vec!["x", "y", "é"]);
    }

    #[test]
    fn substring_counts_characters_and_clamps() {
        assert_eq!(substring("shs_abc", 4, 7), "abc");
        assert_eq!(substring("shs_abc", -3, 2), "sh");
        assert_eq!(substring("shs_abc", 5, 2), "");
        assert_eq!(substring("a👍🏽b", 1, 2), "👍🏽");
        assert_eq!(substring("🇳🇴🇸🇪", 1, 9), "🇸🇪");
    }

    #[test]
    fn nfc_is_the_one_form() {
        assert_eq!(normalize("e\u{301}"), "é");
        assert!(matches!(normalize("plain"), Cow::Borrowed(_)));
        assert!(matches!(normalize("é👍🏽"), Cow::Borrowed(_)));
        assert_eq!(normalize("\u{1100}\u{1161}"), "가");
        assert!(joins_cleanly("") && joins_cleanly("abc") && joins_cleanly("é") && joins_cleanly("👍"));
        assert!(!joins_cleanly("\u{301}x"));
        // Hangul: a vowel jamo composes with the syllable before it.
        assert!(!joins_cleanly("\u{1161}"));
    }
}
