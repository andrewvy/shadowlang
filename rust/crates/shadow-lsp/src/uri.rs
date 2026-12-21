//! shadow:// URIs.
//!
//!   shadow://<branch>/<a>/<b>.shd          the definition a.b on a branch (editable)
//!   shadow://~ns/<ns hash>/<a>/<b>.shd     a.b as it was in a namespace (read-only)
//!   shadow://~def/<hash>/<a>/<b>.shd       one exact version of a definition (read-only)

use crate::util::{decode_uri_component, encode_uri_component as enc};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowUri {
    pub branch: Option<String>,
    /// For ~ns documents.
    pub ns: Option<String>,
    /// For ~def documents.
    pub hash: Option<String>,
    /// Dotted definition name, for documents.
    pub name: Option<String>,
    /// Path segments, for directories.
    pub dir: Option<Vec<String>>,
}

fn path_of(name: &str) -> String {
    name.split('.').map(enc).collect::<Vec<_>>().join("/")
}

pub fn def_uri(branch: &str, name: &str) -> String {
    format!("shadow://{}/{}.shd", enc(branch), path_of(name))
}

pub fn ns_def_uri(ns: &str, name: &str) -> String {
    format!("shadow://~ns/{ns}/{}.shd", path_of(name))
}

pub fn version_uri(hash: &str, name: &str) -> String {
    format!("shadow://~def/{hash}/{}.shd", path_of(name))
}

fn dec(s: &str) -> String {
    // decodeURIComponent throws on malformed input; keep the text as written instead.
    decode_uri_component(s).unwrap_or_else(|| s.to_string())
}

pub fn parse_shadow_uri(uri: &str) -> Option<ShadowUri> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^shadow://([^/?#]*)(/[^?#]*)?").unwrap());
    let m = RE.captures(uri)?;
    let auth = dec(&m[1]);
    let mut segs: Vec<String> = m.get(2).map_or("/", |x| x.as_str()).split('/').filter(|s| !s.is_empty()).map(dec).collect();
    let mut out = ShadowUri::default();
    if auth == "~ns" || auth == "~def" {
        let h = if segs.is_empty() { None } else { Some(segs.remove(0)) };
        if auth == "~ns" {
            out.ns = h;
        } else {
            out.hash = h;
        }
    } else {
        out.branch = Some(if auth.is_empty() { "main".into() } else { auth });
    }
    match segs.last() {
        Some(last) if last.ends_with(".shd") => {
            let stem = last[..last.len() - 4].to_string();
            let n = segs.len();
            segs[n - 1] = stem;
            out.name = Some(segs.join("."));
        }
        _ => out.dir = Some(segs),
    }
    Some(out)
}
