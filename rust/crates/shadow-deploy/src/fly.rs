//! `shadow hub fly`: the files to run a hub and an app's servers on Fly.io.
//!
//! Two apps in one region, on Fly's private network:
//!   <app>-hub  the hub. One machine, always on, with a volume for its key,
//!              its tokens and its high-water marks. It alone holds bucket keys.
//!   <app>      the app's servers, scaled freely. Each holds a runtime token for one
//!              environment, reaches the hub at <app>-hub.internal, and holds
//!              no bucket key.
//!
//! Shadow Hub keeps its own files; `--projects` and `--shadowlang`, which wrote them, now say so.
//!
//! This only writes files and prints the commands to run; it never calls Fly itself,
//! and never sees a secret.
//!
//! The images run `shadow`: the Rust workspace this toolchain was built from is copied next to
//! each Dockerfile and a multi-stage build compiles it (Fly's remote builder has no prebuilt
//! binary to take), then copies only the binary into a slim image. (`--rust`, which once chose
//! these images, is accepted and changes nothing.)

use crate::{Error, Result, err};
use std::path::{Path, PathBuf};

pub struct FlyOptions {
    /// The app's name.
    pub app: String,
    /// The hub's app name (default <app>-hub).
    pub hub: Option<String>,
    /// The bucket for code and shared objects, such as tigris://my-app/shadow.
    pub bucket: String,
    /// The environment the app's servers serve.
    pub env: String,
    pub region: String,
    /// Environments with a bucket of their own: env -> bucket address. Read like a JavaScript
    /// object's entries: a later duplicate replaces the value in the first one's place, and
    /// integer-like keys come first, in numeric order.
    pub env_buckets: Vec<(String, String)>,
    /// Where to write the files (used as given: the CLI resolves it with [`resolve`]).
    pub out: String,
    pub org: Option<String>,
}

/// /^[a-z0-9][a-z0-9-]{1,40}$/
fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=41).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn bad_name(s: &str) -> Error {
    err("usage", format!("app names are lower case letters, digits and dashes: {s}"))
}

/// /^[a-z]{3}$/
fn valid_region(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|c| c.is_ascii_lowercase())
}

fn bad_region(s: &str) -> Error {
    err("usage", format!("a Fly region is three letters, such as iad: {s}"))
}

/// e.toUpperCase().replace(/[^A-Z0-9]/g, "_"): one `_` per UTF-16 unit, as JavaScript does.
fn env_tag(e: &str) -> String {
    let mut out = String::new();
    for c in e.to_uppercase().chars() {
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            out.push(c);
        } else {
            for _ in 0..c.len_utf16() {
                out.push('_');
            }
        }
    }
    out
}

/// Whether JavaScript treats an object key as an array index (those come first, in numeric order).
fn is_array_index(k: &str) -> bool {
    if k == "0" {
        return true;
    }
    let b = k.as_bytes();
    !b.is_empty()
        && b.len() <= 10
        && (b'1'..=b'9').contains(&b[0])
        && b.iter().all(u8::is_ascii_digit)
        && k.parse::<u64>().map(|n| n < 4_294_967_295).unwrap_or(false)
}

/// Object.entries(Object.fromEntries(pairs)).
fn js_entries(pairs: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for (k, v) in pairs {
        match out.iter_mut().find(|(k2, _)| k2 == k) {
            Some(e) => e.1 = v.clone(),
            None => out.push((k.clone(), v.clone())),
        }
    }
    let (mut ints, strs): (Vec<_>, Vec<_>) = out.into_iter().partition(|(k, _)| is_array_index(k));
    ints.sort_by_key(|(k, _)| k.parse::<u64>().unwrap_or(0));
    ints.extend(strs);
    ints
}

/// The CLI's --env-bucket values: comma-separated env=bucket pairs, read as they always were
/// (`a=b=c` is a -> b; a pair with no `=` has the bucket "undefined").
pub fn env_buckets_from_flags(values: &[String]) -> Vec<(String, String)> {
    let pairs: Vec<(String, String)> = values
        .iter()
        .flat_map(|x| x.split(','))
        .filter(|x| !x.is_empty())
        .map(|x| {
            let mut p = x.split('=');
            (p.next().unwrap_or("").to_string(), p.next().unwrap_or("undefined").to_string())
        })
        .collect();
    js_entries(&pairs)
}

fn js_json(args: &[String]) -> String {
    serde_json::to_string(args).expect("strings serialize")
}

fn some_nonempty(o: &Option<String>) -> Option<&str> {
    o.as_deref().filter(|s| !s.is_empty())
}

/// The Rust toolchain the images build with: the one this workspace is built and tested with.
pub const RUST_IMAGE: &str = "rust:1.99.1-bookworm";

/// The runtime image; bookworm, as the builder is, so the binary finds the same glibc.
pub const RUNTIME_IMAGE: &str = "debian:bookworm-slim";

/// What the images' build context leaves out (the copy already skips build output).
pub const RUST_DOCKERIGNORE: &str = "*.tar.gz\nshadowlang/rust/target*\n";

/// A Dockerfile that builds `shadow` from the Rust workspace copied into ./shadowlang (see
/// [`copy_rust_source`]) and runs `shadow <args>`. Fly's remote builder runs BuildKit, so the
/// cargo registry and target directory are cache mounts: a deploy after a small change rebuilds
/// only what changed. The binary is copied out of the cached target in the same step.
pub fn rust_dockerfile(env: Option<&str>, port: u16, args: &[String]) -> String {
    let mut cmd: Vec<String> = vec!["shadow".into()];
    cmd.extend_from_slice(args);
    dockerfile("Build shadow from the Rust workspace in ./shadowlang, then run it on a slim image.", "", env, port, &cmd)
}

/// The two-stage image: `shadow` built from ./shadowlang, then `copy` (more COPY lines for the
/// runtime image), `env` and `cmd` on a slim image.
fn dockerfile(comment: &str, copy: &str, env: Option<&str>, port: u16, cmd: &[String]) -> String {
    let env = env.map(|e| format!("ENV {e}\n")).unwrap_or_default();
    format!(
        "# syntax=docker/dockerfile:1
# {comment}
FROM {RUST_IMAGE} AS build
WORKDIR /build
COPY shadowlang/ ./
RUN --mount=type=cache,target=/usr/local/cargo/registry \\
    --mount=type=cache,target=/usr/local/cargo/git \\
    --mount=type=cache,target=/build/rust/target \\
    cd rust && cargo build --release --locked -p shadow-cli && cp target/release/shadow /usr/local/bin/shadow

FROM {RUNTIME_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/shadow /usr/local/bin/shadow
{copy}{env}EXPOSE {port}
CMD {}
",
        js_json(cmd)
    )
}

/// The files `writeFly` writes, in order: path relative to `out` (with `/`) and contents.
pub fn fly_files(o: &FlyOptions) -> Result<Vec<(String, String)>> {
    if !valid_name(&o.app) {
        return Err(bad_name(&o.app));
    }
    if o.env.is_empty() || !o.env.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-')) {
        return Err(err("usage", format!("bad environment name {}", o.env)));
    }
    if !valid_region(&o.region) {
        return Err(bad_region(&o.region));
    }
    let hub = o.hub.clone().unwrap_or_else(|| format!("{}-hub", o.app));
    if !valid_name(&hub) {
        return Err(bad_name(&hub));
    }
    let env_buckets = js_entries(&o.env_buckets);
    let mut serve_args: Vec<String> =
        ["hub", "serve", "--dir", "/data/hub", "--host", "::", "--port", "7070", "--public-url"].iter().map(|s| s.to_string()).collect();
    serve_args.push(format!("https://{hub}.fly.dev"));
    serve_args.push("--objects".into());
    serve_args.push(o.bucket.clone());
    for (e, b) in &env_buckets {
        serve_args.push("--env-objects".into());
        serve_args.push(format!("{e}={b}"));
    }
    serve_args.extend(["--admin-token-file", "--gc-every", "1d"].iter().map(|s| s.to_string()));
    let bucket_notes: String =
        env_buckets.iter().map(|(e, _)| format!("  # (and SHADOW_BUCKET_{}_ACCESS_KEY_ID / _SECRET_ACCESS_KEY for {e}'s own bucket)\n", env_tag(e))).collect();
    let region = &o.region;
    let app = &o.app;
    let env = &o.env;
    let serve_app: Vec<String> = vec!["serve".into(), env.clone(), "--port".into(), "8080".into()];
    let files: Vec<(String, String)> = vec![
        ("hub/Dockerfile".into(), rust_dockerfile(None, 7070, &serve_args)),
        (
            "hub/fly.toml".into(),
            format!(
                "# The hub: the only machine that holds bucket keys.
app = \"{hub}\"
primary_region = \"{region}\"

[env]
  # Bucket keys are Fly secrets of this app only: AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY
{bucket_notes}
[mounts]
  # Its signing key, tokens and the newest record per environment. Back up hub-key.pem.
  source = \"hub_data\"
  destination = \"/data\"

[http_service]
  internal_port = 7070
  force_https = true
  # Always on, and only one: two hubs would take turns holding the bucket lease.
  auto_stop_machines = \"off\"
  auto_start_machines = false
  min_machines_running = 1

[[vm]]
  size = \"shared-cpu-1x\"
  memory = \"512mb\"
"
            ),
        ),
        ("hub/.dockerignore".into(), RUST_DOCKERIGNORE.into()),
        ("app/Dockerfile".into(), rust_dockerfile(Some("SHADOW_HOME=/tmp/.shadow"), 8080, &serve_app)),
        (
            "app/fly.toml".into(),
            format!(
                "# The app's servers. They hold a runtime token for {env} and no bucket key.
app = \"{app}\"
primary_region = \"{region}\"

[env]
  # The hub, over Fly's private network. SHADOW_STORE_TOKEN, SHADOW_TRUST_ROOT and
  # SHADOW_HUB_KEY are secrets set with the commands shadow hub fly printed.
  SHADOW_STORE = \"http://{hub}.internal:7070\"

[http_service]
  internal_port = 8080
  force_https = true
  auto_stop_machines = \"stop\"
  auto_start_machines = true
  min_machines_running = 0

[[vm]]
  size = \"shared-cpu-1x\"
  memory = \"256mb\"
"
            ),
        ),
        ("app/.dockerignore".into(), RUST_DOCKERIGNORE.into()),
    ];
    Ok(files)
}

/// Write the files and the toolchain's source (from `toolchain`, see [`default_toolchain`]); return the steps to print.
pub fn write_fly(o: &FlyOptions, toolchain: &Path) -> Result<String> {
    let files = fly_files(o)?;
    write_files(&o.out, &files)?;
    copy_rust_source(toolchain, Path::new(&join(&o.out, "hub/shadowlang")))?;
    copy_rust_source(toolchain, Path::new(&join(&o.out, "app/shadowlang")))?;
    let hub = o.hub.clone().unwrap_or_else(|| format!("{}-hub", o.app));
    let org = some_nonempty(&o.org).map(|g| format!(" --org \"{g}\"")).unwrap_or_default();
    let shell = |args: String| format!("fly ssh console -a {hub} -C \"shadow {args}\"");
    let bucket_secrets: String = js_entries(&o.env_buckets)
        .iter()
        .map(|(e, _)| {
            let t = env_tag(e);
            format!("   fly secrets set -a {hub} SHADOW_BUCKET_{t}_ACCESS_KEY_ID=<{e} bucket key id> SHADOW_BUCKET_{t}_SECRET_ACCESS_KEY=<{e} bucket secret>\n")
        })
        .collect();
    let (out_hub, out_app) = (join(&o.out, "hub"), join(&o.out, "app"));
    let (app, env, region, bucket) = (&o.app, &o.env, &o.region, &o.bucket);
    let token = shell(format!("hub token --dir /data/hub runtime:{app} --scopes runtime --env {env}"));
    Ok(format!(
        "Wrote {out_hub} (the hub) and {out_app} (the app's servers), each with {COPY_NOTE}.

1. The hub (once):
   fly apps create {hub}{org}
   fly volumes create hub_data --size 1 --region {region} -a {hub}
   fly secrets set -a {hub} AWS_ACCESS_KEY_ID=<bucket key id> AWS_SECRET_ACCESS_KEY=<bucket secret>
{bucket_secrets}   fly deploy {out_hub} --ha=false        (one machine: a second would only stand by)

2. Its admin token and keys (the admin token never goes to the log):
   fly ssh console -a {hub} -C \"cat /data/hub/admin-token\"
   fly logs -a {hub} --no-tail            (shows the hub key)
   fly ssh console -a {hub} -C \"cat /data/hub/setup-link\"   (if there is no trust root yet: open it and use your passkey)

3. A runtime token for the app's servers, limited to {env}:
   {token}

4. The app (once, then fly deploy after a toolchain upgrade; code changes need only shadow promote):
   fly apps create {app}{org}
   fly secrets set -a {app} SHADOW_STORE_TOKEN=<token from step 3> SHADOW_TRUST_ROOT=<your trust root, if you have one> SHADOW_HUB_KEY=<hub key from step 2>
   fly deploy {out_app}

5. On your PC:
   SHADOW_STORE=https://{hub}.fly.dev SHADOW_STORE_TOKEN=<admin token, or one made with shadow hub token>
   shadow trust hub        (if you have a trust root: then servers check the hub's signature from the root alone)

The hub adopts the records already in {bucket} on its first start, so an app that read the bucket directly keeps serving what it served. After that, take the bucket keys off the app (fly secrets unset -a {app} AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY), so only the hub holds them."
    ))
}

/// `shadow hub fly` from the command line's flags: `flag` is the
/// last value of a flag, `all` every value. `--rust` is accepted and ignored (the images are
/// always the Rust ones now). Returns the text to print (println! it).
pub fn fly_command(flag: &dyn Fn(&str) -> Option<String>, all: &dyn Fn(&str) -> Vec<String>, toolchain: &Path) -> Result<String> {
    let nonempty = |k: &str| flag(k).filter(|s| !s.is_empty());
    if flag("shadowlang").as_deref() == Some("true") {
        // Shadow Hub's Fly files are its own, kept with its code.
        return Err(err("usage", "Shadow Hub keeps its own Fly files: shadow hub fly writes an app's"));
    }
    if flag("projects").as_deref() == Some("true") {
        // The Rust Hub (`hub serve --projects`) is gone: the Hub is a Shadowlang program.
        return Err(err("usage", "Shadow Hub keeps its own Fly files: shadow hub fly writes an app's"));
    }
    let (Some(app), Some(bucket)) = (nonempty("app"), nonempty("bucket")) else {
        return Err(err(
            "usage",
            "shadow hub fly --app <name> --bucket tigris://<bucket>/<prefix> [--hub <name>] [--env live] [--region iad] [--env-bucket prod=tigris://..] [--org <org>] [--out fly]",
        ));
    };
    let o = FlyOptions {
        app,
        hub: flag("hub"),
        bucket,
        env: flag("env").unwrap_or_else(|| "live".into()),
        region: flag("region").unwrap_or_else(|| "iad".into()),
        env_buckets: env_buckets_from_flags(&all("env-bucket")),
        org: flag("org"),
        out: resolve(&flag("out").unwrap_or_else(|| "fly".into()))?,
    };
    write_fly(&o, toolchain)
}

/// The source the images build: the repository this crate was built from (the directory
/// above rust/).
pub fn default_toolchain() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let p = p.canonicalize().unwrap_or(p);
    // canonicalize gives a verbatim \\?\D:\... path on Windows; keep the plain form.
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if !s.starts_with("UNC\\") => PathBuf::from(s),
        _ => p,
    }
}

/// What the printed steps say was copied next to each Dockerfile.
const COPY_NOTE: &str = "the Rust source of this toolchain (the image builds shadow from it)";

/// What building `shadow` needs, copied to `to` with the same layout as the repository: the
/// rust/ workspace without build output (target*) or the test corpus, and the guide, which
/// `shadow guide` prints. Everything else a crate includes at compile time is inside rust/.
pub fn copy_rust_source(root: &Path, to: &Path) -> Result<()> {
    remove(to)?;
    let rust = root.join("rust");
    let rd = std::fs::read_dir(&rust).map_err(|e| io_err("cannot read", &rust, e))?;
    for entry in rd {
        let entry = entry.map_err(|e| io_err("cannot read", &rust, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if RUST_SKIP.iter().any(|s| name == *s) || name.starts_with("target") {
            continue;
        }
        copy_rec(&entry.path(), &to.join("rust").join(&name))?;
    }
    copy_rec(&root.join(GUIDE), &to.join(GUIDE))
}

const GUIDE: &str = "docs/getting-started.md";

/// Entries of rust/ the image does not need: the corpus is only read by tests.
const RUST_SKIP: &[&str] = &["corpus", ".git"];

fn remove(to: &Path) -> Result<()> {
    match std::fs::symlink_metadata(to) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(to).map_err(|e| io_err("cannot remove", to, e)),
        Ok(_) => std::fs::remove_file(to).map_err(|e| io_err("cannot remove", to, e)),
        Err(_) => Ok(()),
    }
}

fn io_err(what: &str, p: &Path, e: std::io::Error) -> Error {
    err("io", format!("{what} {}: {e}", p.display()))
}

fn write_files(out: &str, files: &[(String, String)]) -> Result<()> {
    for (rel, body) in files {
        let f = PathBuf::from(join(out, rel));
        if let Some(dir) = f.parent() {
            std::fs::create_dir_all(dir).map_err(|e| io_err("cannot make", dir, e))?;
        }
        std::fs::write(&f, body).map_err(|e| io_err("cannot write", &f, e))?;
    }
    Ok(())
}

fn copy_rec(from: &Path, to: &Path) -> Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to).map_err(|e| io_err("cannot make", to, e))?;
        for entry in std::fs::read_dir(from).map_err(|e| io_err("cannot read", from, e))? {
            let entry = entry.map_err(|e| io_err("cannot read", from, e))?;
            copy_rec(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(|e| io_err("cannot make", dir, e))?;
        }
        std::fs::copy(from, to).map_err(|e| io_err("cannot copy", from, e))?;
    }
    Ok(())
}

// path.resolve and path.join as Node defines them, for this platform (win32 on Windows,
// posix elsewhere), so printed paths follow each platform's conventions.

const WIN: bool = cfg!(windows);

fn is_sep(c: char) -> bool {
    c == '/' || (WIN && c == '\\')
}

/// A path's device (`C:` or `\\server\share` on Windows), whether it is rooted, and the rest.
fn split_root(p: &str) -> (String, bool, &str) {
    if !WIN {
        let rooted = p.starts_with('/');
        return (String::new(), rooted, p);
    }
    let chars: Vec<char> = p.chars().collect();
    if chars.len() >= 2 && is_sep(chars[0]) && is_sep(chars[1]) {
        // UNC: \\server\share
        let rest = &p[2..];
        let server_end = rest.find(is_sep).unwrap_or(rest.len());
        let server = &rest[..server_end];
        let after = &rest[server_end..];
        let share_start = after.find(|c| !is_sep(c)).unwrap_or(after.len());
        let after = &after[share_start..];
        let share_end = after.find(is_sep).unwrap_or(after.len());
        let share = &after[..share_end];
        if !server.is_empty() && !share.is_empty() {
            return (format!("\\\\{server}\\{share}"), true, &after[share_end..]);
        }
        return (String::new(), true, p);
    }
    if chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':' {
        let rooted = chars.len() >= 3 && is_sep(chars[2]);
        return (p[..2].to_string(), rooted, &p[2..]);
    }
    (String::new(), p.starts_with(is_sep), p)
}

/// Node's normalizeString: drop empty and `.` segments, fold `..`.
fn fold(tail: &str, above_root: bool) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for seg in tail.split(is_sep) {
        match seg {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|s| s != "..") {
                    out.pop();
                } else if above_root {
                    out.push("..".into());
                }
            }
            s => out.push(s.to_string()),
        }
    }
    out
}

fn sep() -> &'static str {
    if WIN { "\\" } else { "/" }
}

/// path.normalize.
fn normalize(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let (device, rooted, tail) = split_root(p);
    let segs = fold(tail, !rooted);
    let mut t = segs.join(sep());
    if t.is_empty() && !rooted {
        t = ".".into();
    }
    if !t.is_empty() && p.ends_with(is_sep) && t != "." {
        t.push_str(sep());
    }
    format!("{device}{}{t}", if rooted { sep() } else { "" })
}

/// path.join(a, b).
pub fn join(a: &str, b: &str) -> String {
    let joined = match (a.is_empty(), b.is_empty()) {
        (true, true) => String::new(),
        (true, false) => b.to_string(),
        (false, true) => a.to_string(),
        (false, false) => format!("{a}{}{b}", sep()),
    };
    normalize(&joined)
}

/// path.resolve(p): absolute against the current directory, normalized, no trailing separator.
pub fn resolve(p: &str) -> Result<String> {
    let (device, rooted, _) = split_root(p);
    let full = if rooted {
        p.to_string()
    } else {
        let cwd = std::env::current_dir().map_err(|e| err("io", format!("no current directory: {e}")))?;
        let cwd = cwd.to_string_lossy().into_owned();
        let (cwd_device, _, _) = split_root(&cwd);
        if device.is_empty() {
            format!("{cwd}{}{p}", sep())
        } else if device.eq_ignore_ascii_case(&cwd_device) {
            // C:foo on the current drive: relative to the current directory.
            format!("{cwd}{}{}", sep(), &p[device.len()..])
        } else {
            format!("{device}{}{}", sep(), &p[device.len()..])
        }
    };
    let (device, _, tail) = split_root(&full);
    let segs = fold(tail, false);
    Ok(format!("{device}{}{}", sep(), segs.join(sep())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_like_node() {
        if WIN {
            assert_eq!(resolve("D:/a/b/../c/").unwrap(), r"D:\a\c");
            assert_eq!(resolve(r"D:\").unwrap(), r"D:\");
            assert_eq!(join(r"D:\a", "hub/shadowlang"), r"D:\a\hub\shadowlang");
            assert_eq!(join(r"D:\", "hub"), r"D:\hub");
            assert_eq!(join(r"\\srv\share\x", "hub"), r"\\srv\share\x\hub");
        } else {
            assert_eq!(resolve("/a/b/../c/").unwrap(), "/a/c");
            assert_eq!(resolve("/").unwrap(), "/");
            assert_eq!(join("/a", "hub/shadowlang"), "/a/hub/shadowlang");
        }
    }

    #[test]
    fn env_buckets_read_like_an_object() {
        let v = env_buckets_from_flags(&["live=a,prod=b=c".into(), "7=n,live=z,bare,,2=m".into()]);
        let want: Vec<(String, String)> =
            [("2", "m"), ("7", "n"), ("live", "z"), ("prod", "b"), ("bare", "undefined")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        assert_eq!(v, want);
        assert_eq!(env_tag("prod-eu.ß"), "PROD_EU_SS");
    }
}
