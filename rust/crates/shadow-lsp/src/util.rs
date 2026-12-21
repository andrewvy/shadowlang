//! JavaScript string semantics the server needs: UTF-16 lengths and slices
//! (LSP positions and parser columns count UTF-16 units), and URI components.

/// `s.length`.
pub fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The byte offset of UTF-16 index `i` in `s` (clamped to the end; an index inside a surrogate pair rounds down).
pub fn byte_at(s: &str, i: usize) -> usize {
    let mut n = 0;
    for (b, c) in s.char_indices() {
        if n >= i {
            return b;
        }
        n += c.len_utf16();
        if n > i {
            return b;
        }
    }
    s.len()
}

/// `s.slice(i)`.
pub fn slice_from(s: &str, i: usize) -> &str {
    &s[byte_at(s, i)..]
}

/// `s.slice(0, i)`.
pub fn slice_to(s: &str, i: usize) -> &str {
    &s[..byte_at(s, i)]
}

/// `s.indexOf(needle)` in UTF-16 units.
pub fn index_of(s: &str, needle: &str) -> Option<usize> {
    s.find(needle).map(|b| len16(&s[..b]))
}

/// `text.split(/\r?\n/)`.
pub fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

/// `encodeURIComponent`.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `decodeURIComponent`; None where JavaScript throws a URIError.
pub fn decode_uri_component(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// JavaScript's default `Array.prototype.sort()` order for strings: UTF-16 code units.
pub fn js_sort(v: &mut [String]) {
    v.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16() {
        assert_eq!(len16("a😀b"), 4);
        assert_eq!(slice_from("a😀b", 3), "b");
        assert_eq!(slice_to("a😀b", 3), "a😀");
        assert_eq!(index_of("😀?x", "?x"), Some(2));
        assert_eq!(encode_uri_component("sandbox/agent-1 é"), "sandbox%2Fagent-1%20%C3%A9");
        assert_eq!(decode_uri_component("sandbox%2Fagent-1%20%C3%A9").as_deref(), Some("sandbox/agent-1 é"));
        assert_eq!(decode_uri_component("%zz"), None);
    }
}
