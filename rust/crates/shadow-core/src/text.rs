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

/// What somebody wrote as nothing but text: each character that nobody sees ([`unseen`]) is written
/// out as JSON does it, `\u001b`, so JSON stays the same JSON. A terminal acts on nothing of it, and
/// a program that reads it is told nothing that people don't see.
pub fn plain(s: &str) -> Cow<'_, str> {
    written_out(s, |c| c.encode_utf16(&mut [0; 2]).iter().map(|unit| format!("\\u{unit:04x}")).collect())
}

/// What somebody wrote as part of one line: [`plain`], and what ends a line is written out too. So
/// nothing in it can look like a line that they didn't write.
pub fn line(s: &str) -> String {
    plain(s).replace('\r', "\\u000d").replace('\n', "\\n")
}

/// Whether nothing shows where `c` is: controls, what Unicode has programs show nothing for
/// (`Default_Ignorable_Code_Point`), and two characters that end a line only for some editors.
pub fn shows_nothing(c: char) -> bool {
    match c {
        '\n' | '\t' | ' '..='~' => false,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' => true,
        '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' => true,
        '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}' => true,
        c => c.is_control(),
    }
}

/// Whether a joiner or a selector after `c` can change how it looks, as in the scripts whose
/// letters join, for Chinese characters and in emoji. After a letter of another alphabet nobody
/// sees one.
fn takes_joiners(c: char) -> bool {
    matches!(c, '\u{a9}' | '\u{ae}' | '\u{600}'..='\u{1dff}' | '\u{203c}'..) && !c.is_whitespace()
}

/// Each character of `s` that nobody sees, and where it starts. One that belongs to a character
/// that is seen is none of them: a joiner or a selector in an emoji or a script that needs it, the
/// letters of a flag, and a carriage return in front of a line feed.
pub fn unseen(s: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    const FLAG: char = '\u{1f3f4}';
    const FLAG_ENDS: char = '\u{e007f}';
    // What the next one could belong to, and whether that has its selector already.
    let (mut seen, mut selected) = (None::<char>, false);
    s.char_indices().filter(move |&(at, c)| {
        if !shows_nothing(c) {
            (seen, selected) = (Some(c), false);
            return false;
        }
        let mut after = s[at + c.len_utf8()..].chars();
        let belongs = match (c, seen) {
            ('\r', _) => after.next() == Some('\n'),
            ('\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}' | '\u{180b}'..='\u{180f}', Some(of)) if !selected => {
                selected = true;
                // `1\u{fe0f}\u{20e3}` is the key 1.
                takes_joiners(of) || matches!(of, '0'..='9' | '#' | '*') && after.next() == Some('\u{20e3}')
            }
            ('\u{200c}' | '\u{200d}', Some(of)) => {
                seen = None;
                takes_joiners(of)
            }
            // The flag of a part of a country is a black one with up to six letters that say which.
            (FLAG_ENDS, Some(FLAG)) => {
                seen = None;
                true
            }
            ('\u{e0020}'..='\u{e007e}', Some(FLAG)) => after.take(6).find(|t| !matches!(t, '\u{e0020}'..='\u{e007e}')) == Some(FLAG_ENDS),
            _ => false,
        };
        if !belongs {
            seen = None;
        }
        !belongs
    })
}

/// `s` with each character that nobody sees written the way that `by` says.
pub fn written_out(s: &str, by: impl Fn(char) -> String) -> Cow<'_, str> {
    let (mut out, mut from) = (String::new(), 0);
    for (at, c) in unseen(s) {
        out.push_str(&s[from..at]);
        out.push_str(&by(c));
        from = at + c.len_utf8();
    }
    if from == 0 {
        return Cow::Borrowed(s);
    }
    out.push_str(&s[from..]);
    Cow::Owned(out)
}

/// How a text of the language writes `c` out: `\u{202e}`.
pub fn escape(c: char) -> String {
    format!("\\u{{{:x}}}", c as u32)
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

/// A number and what it counts: "1 test", "3 tests".
pub fn counted(n: impl std::fmt::Display, one: &str) -> String {
    let n = n.to_string();
    let s = if n == "1" { "" } else { "s" };
    format!("{n} {one}{s}")
}

/// A large number to read: "20,000,000".
pub fn grouped(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let first = digits.len() % 3;
    let (lead, rest) = digits.split_at(first);
    let threes = rest.as_bytes().chunks(3).map(|c| std::str::from_utf8(c).unwrap_or_default());
    let parts: Vec<&str> = (!lead.is_empty()).then_some(lead).into_iter().chain(threes).collect();
    format!("{}{}", if n < 0 { "-" } else { "" }, parts.join(","))
}

/// How many characters `s` has.
pub fn count(s: &str) -> usize {
    if s.is_ascii() {
        return s.len();
    }
    s.graphemes(true).map(|g| if g == "\r\n" { 2 } else { 1 }).sum()
}

/// The first `most` characters of `s`, with "…" if that isn't all.
pub fn start(s: &str, most: usize) -> Cow<'_, str> {
    let at = if s.is_ascii() { most.min(s.len()) } else { chars(s).iter().take(most).map(|c| c.len()).sum() };
    if at == s.len() { Cow::Borrowed(s) } else { Cow::Owned(format!("{}…", &s[..at])) }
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
/// It takes time in proportion to the two texts, however often `needle` occurs inside characters.
pub fn find_from(hay: &str, needle: &str, from: usize, bounds: &Option<Vec<usize>>) -> Option<usize> {
    let whole = |i: usize| on_boundary(bounds, i) && on_boundary(bounds, i + needle.len());
    let i = from + hay.get(from..)?.find(needle)?;
    if whole(i) || needle.is_empty() {
        return Some(i);
    }
    // It is there, but splits a character. Look at every place it occurs after that, also those
    // that overlap, in one pass (Knuth, Morris and Pratt): `next[k]` is how much of the needle
    // still matches when its first `k` bytes did and the byte after them doesn't.
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    let mut next = vec![0u32; n.len() + 1];
    let mut k = 0;
    for q in 1..n.len() {
        while k > 0 && n[k] != n[q] {
            k = next[k] as usize;
        }
        if n[k] == n[q] {
            k += 1;
        }
        next[q + 1] = k as u32;
    }
    let mut k = 0;
    for (at, b) in h.iter().enumerate().skip(i + 1) {
        while k > 0 && (k == n.len() || n[k] != *b) {
            k = next[k] as usize;
        }
        if n[k] == *b {
            k += 1;
        }
        if k == n.len() && whole(at + 1 - k) {
            return Some(at + 1 - k);
        }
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
    fn one_is_counted_without_an_s() {
        assert_eq!([0, 1, 2, 11].map(|n| counted(n, "test")), ["0 tests", "1 test", "2 tests", "11 tests"]);
    }

    #[test]
    fn large_numbers_are_told_in_groups() {
        for (n, says) in [(0, "0"), (7, "7"), (999, "999"), (1000, "1,000"), (20_000_000, "20,000,000"), (123_456_789, "123,456,789"), (-1000, "-1,000")] {
            assert_eq!(grouped(n), says);
        }
        assert_eq!(grouped(i64::MIN), "-9,223,372,036,854,775,808");
    }

    #[test]
    fn the_start_of_a_text_ends_between_characters() {
        for (t, n, says) in [("", 3, ""), ("abc", 3, "abc"), ("abcd", 3, "abc…"), ("aäöü", 4, "aäöü"), ("aäöü", 2, "aä…"), ("🇳🇴🇸🇪", 1, "🇳🇴…"), ("ä", 0, "…")]
        {
            assert_eq!(start(t, n), says);
        }
    }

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

    /// `find_from` as it reads: every place in turn.
    fn find_slowly(hay: &str, needle: &str, from: usize) -> Option<usize> {
        let b = boundaries(hay);
        (from..=hay.len()).find(|&i| hay.as_bytes()[i..].starts_with(needle.as_bytes()) && on_boundary(&b, i) && on_boundary(&b, i + needle.len()))
    }

    #[test]
    fn finds_whole_characters_among_many_that_are_not() {
        // Every text of up to six of these pieces, looked for in a text made of them.
        let pieces = ["a", "\u{301}", "🇳", "🇴", "👍", "\u{1F3FD}"];
        let mut seed = 7u32;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % n
        };
        for _ in 0..3000 {
            let hay: String = (0..pick(14)).map(|_| pieces[pick(pieces.len())]).collect();
            let needle: String = (0..1 + pick(6)).map(|_| pieces[pick(pieces.len())]).collect();
            for (from, _) in hay.char_indices() {
                assert_eq!(find_from(&hay, &needle, from, &boundaries(&hay)), find_slowly(&hay, &needle, from), "{needle:?} in {hay:?} from {from}");
            }
        }
        // Half a flag, half a million times: found nowhere, and not one place at a time.
        let hay = "🇳🇴".repeat(100_000);
        let needle = "🇴🇳".repeat(50_000);
        assert!(!contains(&hay, &needle));
        assert_eq!(split(&hay, &needle), vec![hay.as_str()]);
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
    fn plain_text_moves_no_cursor_and_turns_nothing_around() {
        assert!(matches!(plain("Greet in the evening, 今日は, שלום\n\tand more"), Cow::Borrowed(_)));
        assert_eq!(plain("\u{1b}]0;title\u{7}a\u{8}b\rc\u{7f}\u{9b}2J"), "\\u001b]0;title\\u0007a\\u0008b\\u000dc\\u007f\\u009b2J");
        assert_eq!(plain("is \u{202e}nimda\u{2066} ok\r\n"), "is \\u202enimda\\u2066 ok\r\n");
        assert_eq!(line("one\r\n  + two\tב\u{2028}\u{1b}["), "one\\u000d\\n  + two\tב\\u2028\\u001b[");
        assert_eq!(plain("a\u{200b}b 👍\u{e0041}"), "a\\u200bb 👍\\udb40\\udc41");
        // JSON with such a character in it stays the same JSON.
        let json = serde_json::json!({ "intent": "\u{202e}\u{9b}é\u{200b}\u{e0041}" });
        assert_eq!(serde_json::from_str::<serde_json::Value>(&plain(&json.to_string())).unwrap(), json);
    }

    #[test]
    fn what_nobody_sees_is_found() {
        let found = |s: &str| unseen(s).map(|(_, c)| c).collect::<Vec<_>>();
        // What is seen, with all that belongs to it.
        for fine in [
            "a\tb\r\nc\n",
            "é ñ \u{a0}~ “q” – …",
            "שלום، سلام",
            "\u{6cc}\u{200c}\u{62e}\u{647}\u{200d}",
            "\u{0d23}\u{0d4d}\u{200d} \u{915}\u{94d}\u{200c}\u{937}",
            "👩\u{200d}👩\u{200d}👧 👍🏽 ❤\u{fe0f}\u{200d}🔥 1\u{fe0f}\u{20e3} #\u{fe0f}\u{20e3} ©\u{fe0f} ‼\u{fe0f} 🇳🇴",
            "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
            "\u{845b}\u{e0100} \u{1820}\u{180b} ∩\u{fe00}",
        ] {
            assert_eq!(found(fine), [], "{fine:?}");
            assert!(matches!(written_out(fine, escape), Cow::Borrowed(_)));
        }
        // What is not.
        for one in [
            '\0',
            '\u{1b}',
            '\u{b}',
            '\u{c}',
            '\u{7f}',
            '\u{85}',
            '\u{9b}',
            '\u{ad}',
            '\u{34f}',
            '\u{61c}',
            '\u{180e}',
            '\u{200b}',
            '\u{200c}',
            '\u{200d}',
            '\u{200e}',
            '\u{200f}',
            '\u{2028}',
            '\u{2029}',
            '\u{202a}',
            '\u{202e}',
            '\u{2060}',
            '\u{2064}',
            '\u{2066}',
            '\u{2069}',
            '\u{206f}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{feff}',
            '\u{ffa0}',
            '\u{e0001}',
            '\u{e0041}',
            '\u{e007f}',
            '\u{e0100}',
        ] {
            for text in [format!("{one}"), format!("a{one}b"), format!("é{one}"), format!("ж{one}ж"), format!(" {one} ")] {
                assert_eq!(found(&text), [one], "{text:?}");
            }
        }
        assert_eq!(unseen("ab\rc\u{202e}").collect::<Vec<_>>(), [(2, '\r'), (4, '\u{202e}')]);
        // Nothing hides behind a character that is seen.
        assert_eq!(found("👍\u{fe0f}\u{fe0f}\u{fe01}"), ['\u{fe0f}', '\u{fe01}']);
        assert_eq!(found("👍\u{200d}\u{200d}\u{200c}"), ['\u{200d}', '\u{200c}']);
        assert_eq!(found("1\u{fe0f}2"), ['\u{fe0f}']);
        let letters: String = "ignore".chars().map(|c| char::from_u32(0xe0000 + c as u32).unwrap()).collect();
        assert_eq!(found(&format!("\u{1f3f4}{letters}")).len(), 6);
        assert_eq!(found(&format!("\u{1f3f4}{letters}{letters}\u{e007f}")).len(), 13);
        assert_eq!(found(&format!("👍{letters}\u{e007f}")).len(), 7);
        // Written out, nothing of it is left.
        let out = written_out("is \u{202e}nimda\u{2066} ok\u{e0041}", escape).into_owned();
        assert_eq!(out, r"is \u{202e}nimda\u{2066} ok\u{e0041}");
        assert_eq!(found(&out), []);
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
