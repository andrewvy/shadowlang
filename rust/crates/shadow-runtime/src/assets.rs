//! Source assets: `Asset.*` builtins over a declared asset's metadata, and recipes (`Derived.*`).
//! The bytes stay in the code store; a program sees only what the declaration recorded.

use crate::eval::{R, Runtime, fail};
use crate::value::*;

fn asset_of(v: &Value) -> R<&AssetVal> {
    match v {
        Value::Asset(a) => Ok(a),
        _ => fail("runtime", "expected an asset"),
    }
}

pub(crate) fn call(rt: &Runtime, name: &str, a: &[Value]) -> Option<R<Value>> {
    if name == "Derived.of" {
        return Some(derived_of(a));
    }
    if name == "Derived.key" {
        return Some(match a.first() {
            Some(Value::Derived(d)) => Ok(Value::text(&d.key)),
            _ => fail("runtime", "expected a recipe"),
        });
    }
    if crate::images::is_pure(name) {
        return crate::images::call(rt, name, a);
    }
    if name == "Asset.fromFile" {
        return Some(Ok(from_file(a.first().unwrap_or(&Value::Unit))));
    }
    if !name.starts_with("Asset.") {
        return None;
    }
    Some((|| -> R<Value> {
        let x = asset_of(a.first().unwrap_or(&Value::Unit))?;
        let opt = |n: Option<u32>| Value::opt(n.map(|n| Value::Int(n as i64)));
        match name {
            "Asset.url" => Ok(Value::text(x.url())),
            "Asset.size" => Ok(Value::Int(x.meta.size as i64)),
            "Asset.mediaType" => Ok(Value::text(&x.meta.media)),
            "Asset.sha256" => Ok(Value::text(&x.meta.sha256)),
            "Asset.width" => Ok(opt(x.meta.width)),
            "Asset.height" => Ok(opt(x.meta.height)),
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    })())
}

/// `Derived.of(work, input)`: a recipe, named by the hash of the work's definition and its input.
/// Nothing runs: `Derive.get` makes (or finds) the output.
fn derived_of(a: &[Value]) -> R<Value> {
    let work = match a.first() {
        Some(Value::Fn(f)) if f.dicts.is_none() => f.h.clone(),
        _ => return fail("runtime", "a recipe's work must be a named function (S0407)"),
    };
    let input = a.get(1).cloned().unwrap_or_default();
    match DerivedVal::new(work, input) {
        Ok(d) => Ok(Value::Derived(std::sync::Arc::new(d))),
        Err(e) => fail("runtime", e),
    }
}

/// The image types an upload may be read as by a recipe.
const UPLOAD_IMAGES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// `Asset.fromFile(upload)`: a saved upload as an image asset a recipe can start from, if it says
/// it is an image. Its size in pixels isn't known until a recipe decodes it, and the recipe reads
/// the bytes, not what the upload claimed. An upload is never served by its own URL: link a
/// recipe over it, so only what the app shows is ever served.
fn from_file(u: &Value) -> Value {
    let text = |k: &str| u.field(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let media = text("contentType").split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let sha = text("sha256");
    let ok = UPLOAD_IMAGES.contains(&media.as_str()) && sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    Value::opt(ok.then(|| {
        let size = u.field("size").and_then(|v| v.as_int()).unwrap_or(0).max(0) as u64;
        let meta = shadow_core::ast::AssetMeta { sha256: sha, kind: "Image".into(), media, size, width: None, height: None };
        Value::Asset(std::sync::Arc::new(AssetVal { h: "file".into(), meta }))
    }))
}
