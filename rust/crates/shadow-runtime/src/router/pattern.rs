//! How a route is written, `GET /users/:id`, and what is wrong with one that no request would ever
//! reach. All of that is said when the route is made: nothing says it later but a `404`.

use super::{FALLBACK, decode_component};
use crate::value::quote;

/// The methods that a route can have. `ANY` is each of them.
const METHODS: [&str; 8] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "ANY"];

/// Below these a server answers by itself, whatever the routes say.
const KEPT: [&str; 2] = ["/_shadow", "/.well-known/shadow"];

/// A route as an environment keeps it, `GET /users/:id` or `FALLBACK`, or what is wrong with it.
pub fn route_key(given: &str) -> Result<String, String> {
    let given = shadow_core::text::normalize(given);
    let (method, path) = match given.split_whitespace().collect::<Vec<_>>()[..] {
        [FALLBACK] => return Ok(FALLBACK.into()),
        [method, path] => (method.to_ascii_uppercase(), path),
        [path] if path.starts_with('/') => return Err(format!("a route says its method: write {}", quote(&format!("GET {path}")))),
        _ => return Err(format!("a route is a method and a path, as in {}", quote("GET /users/:id"))),
    };
    if !METHODS.contains(&method.as_str()) {
        return Err(format!("{method} is no method that a route can have: it takes {}", METHODS.join(", ")));
    }
    check_pattern(path, "the path")?;
    Ok(format!("{method} {path}"))
}

/// A path pattern: `/`, or `/`-separated segments, each literal, `:name`, or (last only) `*name`.
pub(super) fn check_pattern(p: &str, what: &str) -> Result<(), String> {
    let wrong = |why: String| Err(format!("{what} {}{why}", quote(p)));
    if !p.starts_with('/') {
        return wrong(" must start with /".into());
    }
    if p == "/" {
        return Ok(());
    }
    if p.ends_with('/') {
        return wrong(format!(" ends with /: write {}", quote(&format!("/{}", p.trim_matches('/')))));
    }
    let parts: Vec<&str> = p[1..].split('/').collect();
    let anew: Vec<String> = parts.iter().map(|s| value_elsewhere(s).unwrap_or_else(|| s.to_string())).collect();
    if anew != parts {
        let rest = if anew.iter().any(|s| s.starts_with('*')) { ", and the rest of it as *name" } else { "" };
        return wrong(format!(": a value in a path is written as :name{rest}, so write {}", quote(&format!("/{}", anew.join("/")))));
    }
    let mut names: Vec<&str> = vec![];
    for (i, s) in parts.iter().enumerate() {
        if s.is_empty() {
            return wrong(" has an empty segment (//)".into());
        }
        let name = s.strip_prefix(':').or_else(|| s.strip_prefix('*'));
        if let Some(n) = name {
            if !is_name(n) {
                return wrong(format!(": a parameter is : or * then letters, digits and _, not {}", quote(s)));
            }
            if s.starts_with('*') && i + 1 != parts.len() {
                return wrong(format!(": a *{n} segment takes the rest of the path, so it must be last"));
            }
            if names.contains(&n) {
                return wrong(format!(" has two values named {n}: give one another name"));
            }
            names.push(n);
        } else if let Some(c) = s.chars().find(|c| c.is_whitespace() || c.is_control() || "?#:*%{}<>".contains(*c)) {
            let why = not_in_a_path(c, p).map(|why| format!(": {why}")).unwrap_or_default();
            return wrong(format!(": segment {} holds a character a path cannot match{why}", quote(s)));
        } else if matches!(*s, "." | "..") {
            return wrong(format!(": a browser takes {} out of a path before it asks for it", quote(s)));
        }
    }
    if let Some(kept) = KEPT.iter().find(|k| p.strip_prefix(**k).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))) {
        return wrong(format!(": the server keeps {} for itself", quote(kept)));
    }
    Ok(())
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What to write in place of a segment that is a value as it is written elsewhere: `{id}`,
/// `<int:id>`, `{id:int}` and `[id]`, and with the rest of the path `{*rest}`, `<path:rest>` and
/// `[...rest]`.
fn value_elsewhere(segment: &str) -> Option<String> {
    let inner = [('{', '}'), ('<', '>'), ('[', ']')].iter().find_map(|(open, close)| segment.strip_prefix(*open)?.strip_suffix(*close))?;
    let (name, kind) = match inner.split_once(':') {
        Some((kind, name)) if segment.starts_with('<') => (name, kind),
        Some(both) => both,
        None => (inner, ""),
    };
    let rest = name.strip_prefix("...").or_else(|| name.strip_prefix('*'));
    let mark = if rest.is_some() || kind == "path" { '*' } else { ':' };
    let name = rest.unwrap_or(name).replace('-', "_");
    is_name(&name).then(|| format!("{mark}{name}"))
}

/// Why no path has `c`, where there is something to say of it.
fn not_in_a_path(c: char, path: &str) -> Option<String> {
    Some(match c {
        '?' => "what follows a ? is the query, which a handler reads with Query<T>".into(),
        '#' => "what follows a # stays in the browser".into(),
        ':' | '*' | '{' | '}' | '<' | '>' => "a value takes a whole segment, as in \"/:name\"".into(),
        '%' => {
            let read = decode_component(path).filter(|read| check_pattern(read, "").is_ok() && read.matches('/').count() == path.matches('/').count())?;
            format!("write {}, which answers {} too", quote(&read), quote(path))
        }
        _ => return None,
    })
}

/// Whether `x`, a segment of a request's path, is the literal segment `p` of a pattern. What a URL
/// can't have as it is, such as `é`, comes as `%C3%A9`. Nothing else is decoded: the code behind a
/// route goes by the path that was sent, and to it `/%61dmin` is not `/admin`.
pub(super) fn is_literal(p: &str, x: &str) -> bool {
    let mut sent = x.bytes();
    let same = p.bytes().all(|b| match sent.next() {
        Some(b'%') if !b.is_ascii() || b"\"^`|\\".contains(&b) => {
            let mut digit = || sent.next().and_then(|d| char::from(d).to_digit(16));
            digit().zip(digit()).is_some_and(|(high, low)| high * 16 + low == u32::from(b))
        }
        got => got == Some(b),
    });
    same && sent.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_is_refused_that_no_request_would_reach() {
        for fine in ["/", "/a/:b/*rest", "/caf\u{e9}", "/$metadata", "/a[1]", "/a.b/~c", "/a=b", "/_shadows", "/.well-known/security.txt"] {
            assert_eq!(check_pattern(fine, "p"), Ok(()));
        }
        let cases = [
            ("a", "p \"a\" must start with /"),
            ("/a/", "p \"/a/\" ends with /: write \"/a\""),
            ("//", "p \"//\" ends with /: write \"/\""),
            ("/a//b", "p \"/a//b\" has an empty segment (//)"),
            ("/*rest/a", "p \"/*rest/a\": a *rest segment takes the rest of the path, so it must be last"),
            ("/:", "p \"/:\": a parameter is : or * then letters, digits and _, not \":\""),
            ("/:id?", "p \"/:id?\": a parameter is : or * then letters, digits and _, not \":id?\""),
            ("/a b", "p \"/a b\": segment \"a b\" holds a character a path cannot match"),
            (
                "/a?q=1",
                "p \"/a?q=1\": segment \"a?q=1\" holds a character a path cannot match: what follows a ? is the query, which a handler reads with Query<T>",
            ),
            ("/a#b", "p \"/a#b\": segment \"a#b\" holds a character a path cannot match: what follows a # stays in the browser"),
            ("/v{n}", "p \"/v{n}\": segment \"v{n}\" holds a character a path cannot match: a value takes a whole segment, as in \"/:name\""),
            (
                "/caf%C3%A9",
                "p \"/caf%C3%A9\": segment \"caf%C3%A9\" holds a character a path cannot match: write \"/caf\u{e9}\", which answers \"/caf%C3%A9\" too",
            ),
            ("/a%20b", "p \"/a%20b\": segment \"a%20b\" holds a character a path cannot match"),
            ("/a/../b", "p \"/a/../b\": a browser takes \"..\" out of a path before it asks for it"),
            ("/a/:id/b/:id", "p \"/a/:id/b/:id\" has two values named id: give one another name"),
            ("/_shadow/a/x", "p \"/_shadow/a/x\": the server keeps \"/_shadow\" for itself"),
            ("/.well-known/shadow", "p \"/.well-known/shadow\": the server keeps \"/.well-known/shadow\" for itself"),
            ("/users/{id}", "p \"/users/{id}\": a value in a path is written as :name, so write \"/users/:id\""),
            ("/files/{*rest}", "p \"/files/{*rest}\": a value in a path is written as :name, and the rest of it as *name, so write \"/files/*rest\""),
        ];
        for (pattern, says) in cases {
            assert_eq!(check_pattern(pattern, "p"), Err(says.to_string()));
        }
    }

    #[test]
    fn a_value_as_it_is_written_elsewhere() {
        let cases = [
            ("{id}", ":id"),
            ("{id:int}", ":id"),
            ("<id>", ":id"),
            ("<int:id>", ":id"),
            ("<path:rest>", "*rest"),
            ("{rest:path}", "*rest"),
            ("[id]", ":id"),
            ("[...rest]", "*rest"),
            ("{user-id}", ":user_id"),
        ];
        for (elsewhere, here) in cases {
            assert_eq!(value_elsewhere(elsewhere).as_deref(), Some(here));
        }
        for literal in ["id", ":id", "$id", "{}", "[1", "{id}.json", "v{n}"] {
            assert_eq!(value_elsewhere(literal), None, "{literal}");
        }
    }

    #[test]
    fn a_route_is_a_method_and_a_path() {
        let same = ["GET /", "ANY /files/*rest", "OPTIONS /a", "FALLBACK"];
        assert!(same.iter().all(|k| route_key(k).as_deref() == Ok(*k)));
        assert_eq!(route_key(" get   /users/:id ").as_deref(), Ok("GET /users/:id"));
        assert_eq!(route_key("GET /cafe\u{301}").as_deref(), Ok("GET /caf\u{e9}"));
        let cases = [
            ("/users", "a route says its method: write \"GET /users\""),
            ("GET", "a route is a method and a path, as in \"GET /users/:id\""),
            ("", "a route is a method and a path, as in \"GET /users/:id\""),
            ("GET /a b", "a route is a method and a path, as in \"GET /users/:id\""),
            ("GTE /", "GTE is no method that a route can have: it takes GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS, ANY"),
            ("GET users", "the path \"users\" must start with /"),
        ];
        for (given, says) in cases {
            assert_eq!(route_key(given), Err(says.to_string()));
        }
    }

    #[test]
    fn a_literal_segment_is_found_as_browsers_send_it() {
        for sent in ["caf%C3%A9", "caf%c3%a9", "caf\u{e9}"] {
            assert!(is_literal("caf\u{e9}", sent), "{sent}");
        }
        assert!(is_literal("a|b", "a%7Cb") && is_literal("a|b", "a|b") && is_literal("", ""));
        // Only what has to be written so: what a guard compares a path with is what was sent.
        for (p, sent) in
            [("admin", "%61dmin"), ("a@b", "a%40b"), ("caf\u{e9}", "CAF%C3%A9"), ("caf\u{e9}", "caf%C3"), ("caf\u{e9}", "caf%C3%A9s"), ("a", ""), ("", "a")]
        {
            assert!(!is_literal(p, sent), "{p} {sent}");
        }
    }
}
