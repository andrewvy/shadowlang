//! `shadow hub fly`: the files it writes, the images (which build
//! and run `shadow` from this toolchain's Rust source), and the command line's flags.

use shadow_deploy::fly::{FlyOptions, RUNTIME_IMAGE, RUST_IMAGE, default_toolchain, fly_command, fly_files, write_fly};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh directory under the system temp dir, removed on drop.
struct Tmp(PathBuf);

impl Tmp {
    fn new(prefix: &str) -> Tmp {
        static N: AtomicU32 = AtomicU32::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("{prefix}{}-{}-{nanos}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn str(&self) -> String {
        self.0.to_str().unwrap().to_string()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap()
}

fn file<'a>(files: &'a [(String, String)], name: &str) -> &'a str {
    &files.iter().find(|(k, _)| k == name).unwrap_or_else(|| panic!("no {name}")).1
}

fn s(x: &str) -> String {
    x.to_string()
}

fn single(app: &str, hub: Option<&str>, bucket: &str, out: &str) -> FlyOptions {
    FlyOptions { app: s(app), hub: hub.map(s), bucket: s(bucket), env: s("live"), region: s("iad"), env_buckets: vec![], out: s(out), org: None }
}

/// /AWS_SECRET_ACCESS_KEY=[^<\s]/
fn has_secret_value(body: &str) -> bool {
    body.match_indices("AWS_SECRET_ACCESS_KEY=").any(|(i, m)| body[i + m.len()..].chars().next().is_some_and(|c| c != '<' && !c.is_whitespace()))
}

#[test]
fn store_fly_writes_a_hub_and_an_app_with_no_secrets_in_them() {
    let out = Tmp::new("shadow-fly-");
    let mut o = single("bugboard", None, "tigris://bb/shadow", &out.str());
    o.env_buckets = vec![(s("live"), s("tigris://bb-live/shadow"))];
    o.org = Some(s("acme"));
    let steps = write_fly(&o, &default_toolchain()).unwrap();
    let hub_toml = read(out.path().join("hub/fly.toml"));
    let app_toml = read(out.path().join("app/fly.toml"));
    let hub_docker = read(out.path().join("hub/Dockerfile"));
    assert!(hub_toml.contains("app = \"bugboard-hub\""));
    assert!(hub_toml.contains("hub_data"));
    assert!(app_toml.contains("SHADOW_STORE = \"http://bugboard-hub.internal:7070\""));
    assert!(hub_docker.contains("--env-objects"));
    assert!(hub_docker.contains("live=tigris://bb-live/shadow"));
    assert_buildable(&out.path().join("hub/shadowlang"));
    assert_buildable(&out.path().join("app/shadowlang"));
    // Secrets only ever appear as placeholders, in the printed steps.
    for body in [&hub_toml, &app_toml, &hub_docker, &steps] {
        assert!(!has_secret_value(body), "a secret value in:\n{body}");
    }
    assert!(steps.contains("SHADOW_BUCKET_LIVE_ACCESS_KEY_ID=<live bucket key id>"));
    assert!(steps.contains("--scopes runtime --env live"));
    assert!(steps.contains("hub --ha=false"));
    let e = fly_files(&single("Bad_Name", None, "tigris://b/p", &out.str())).err().unwrap();
    assert!(e.text.contains("lower case"), "{}", e.text);
    // The hub can have a name of its own.
    let named = fly_files(&single("bugboard", Some("shadow-hub"), "tigris://bb/shadow", &out.str())).unwrap();
    assert!(file(&named, "hub/fly.toml").contains("app = \"shadow-hub\""));
    assert!(file(&named, "app/fly.toml").contains("shadow-hub.internal:7070"));
    let e = fly_files(&single("bugboard", Some("Bad Hub"), "tigris://b/p", &out.str())).err().unwrap();
    assert!(e.text.contains("lower case"), "{}", e.text);
}

// ---- The images build and run shadow ----

/// The CMD line's JSON array.
fn cmd_of(dockerfile: &str) -> Vec<String> {
    let line = dockerfile.lines().find_map(|l| l.strip_prefix("CMD ")).expect("a CMD line");
    serde_json::from_str(line).expect("CMD is a JSON array")
}

fn rust_args(dockerfile: &str) -> Vec<String> {
    let c = cmd_of(dockerfile);
    assert_eq!(c[0], "shadow");
    c[1..].to_vec()
}

fn assert_rust_image(d: &str, port: u16) {
    for want in [
        "# syntax=docker/dockerfile:1\n",
        &format!("FROM {RUST_IMAGE} AS build\n"),
        "WORKDIR /build\nCOPY shadowlang/ ./\n",
        "--mount=type=cache,target=/build/rust/target",
        "cd rust && cargo build --release --locked -p shadow-cli && cp target/release/shadow /usr/local/bin/shadow\n",
        &format!("FROM {RUNTIME_IMAGE}\n"),
        "ca-certificates",
        "COPY --from=build /usr/local/bin/shadow /usr/local/bin/shadow\n",
        &format!("EXPOSE {port}\n"),
    ] {
        assert!(d.contains(want), "{want:?} not in\n{d}");
    }
    assert!(!d.contains("node"), "{d}");
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| s(x)).collect()
}

#[test]
fn images_run_shadow_with_the_hub_and_app_commands() {
    let mut o = single("bugboard", Some("shadow-hub"), "tigris://bb/shadow", "out");
    o.env = s("prod");
    o.env_buckets = vec![(s("live"), s("tigris://bb-live/shadow")), (s("prod-eu"), s("tigris://eu/shadow"))];
    let f = fly_files(&o).unwrap();
    assert_eq!(
        f.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(),
        ["hub/Dockerfile", "hub/fly.toml", "hub/.dockerignore", "app/Dockerfile", "app/fly.toml", "app/.dockerignore"]
    );
    assert_eq!(
        rust_args(file(&f, "hub/Dockerfile")),
        strs(&[
            "hub",
            "serve",
            "--dir",
            "/data/hub",
            "--host",
            "::",
            "--port",
            "7070",
            "--public-url",
            "https://shadow-hub.fly.dev",
            "--objects",
            "tigris://bb/shadow",
            "--env-objects",
            "live=tigris://bb-live/shadow",
            "--env-objects",
            "prod-eu=tigris://eu/shadow",
            "--admin-token-file",
            "--gc-every",
            "1d",
        ])
    );
    assert_eq!(rust_args(file(&f, "app/Dockerfile")), ["serve", "prod", "--port", "8080"]);
    assert_rust_image(file(&f, "hub/Dockerfile"), 7070);
    assert_rust_image(file(&f, "app/Dockerfile"), 8080);
    assert!(file(&f, "app/Dockerfile").contains("ENV SHADOW_HOME=/tmp/.shadow\n"));
    assert!(!file(&f, "hub/Dockerfile").contains("ENV "));
    assert!(file(&f, "app/fly.toml").contains("SHADOW_STORE = \"http://shadow-hub.internal:7070\""));
    for ignore in ["hub/.dockerignore", "app/.dockerignore"] {
        assert!(file(&f, ignore).contains("shadowlang/rust/target*"));
        assert!(!file(&f, ignore).contains("node"));
    }
}

/// Every file the build reads must be in the context the generator copied, at the path the
/// Dockerfile expects: COPY shadowlang/ to /build, then cargo in /build/rust.
fn assert_buildable(context: &Path) {
    let rust = context.join("rust");
    assert!(rust.join("Cargo.toml").is_file() && rust.join("Cargo.lock").is_file(), "no workspace in {}", context.display());
    let names: Vec<String> = std::fs::read_dir(&rust).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n.starts_with("target") || n == "corpus"), "build output or corpus copied: {names:?}");
    for other in ["src", "node_modules", "package.json"] {
        assert!(!context.join(other).exists(), "{other} was copied: only rust/ is");
    }
    // Every workspace member, with its manifest.
    let manifest = read(rust.join("Cargo.toml"));
    let members = regex::Regex::new(r#"members\s*=\s*\[([^\]]*)\]"#).unwrap().captures(&manifest).expect("members")[1].to_string();
    for m in regex::Regex::new(r#""([^"]+)""#).unwrap().captures_iter(&members) {
        assert!(rust.join(&m[1]).join("Cargo.toml").is_file(), "workspace member {} not copied", &m[1]);
    }
    // The binary the Dockerfile copies out.
    let cli = read(rust.join("crates/shadow-cli/Cargo.toml"));
    assert!(cli.contains("[[bin]]\nname = \"shadow\""), "shadow-cli's binary is not named shadow");
    // Every file a crate's library or binary includes at compile time (tests are not built).
    let include = regex::Regex::new(r#"include_(?:str|bytes)!\(\s*"([^"]+)"\s*\)"#).unwrap();
    let mut seen = 0;
    let mut stack = vec![rust.join("crates")];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                if !matches!(name.as_str(), "tests" | "benches" | "examples") {
                    stack.push(p);
                }
            } else if name.ends_with(".rs") {
                for c in include.captures_iter(&read(&p)) {
                    let target = p.parent().unwrap().join(&c[1]);
                    assert!(target.is_file(), "{} includes {}, which is not in the image context", p.display(), &c[1]);
                    seen += 1;
                }
            }
        }
    }
    assert!(seen >= 7, "found only {seen} include_str!s: the scan is broken");
}

#[test]
fn images_copy_what_the_build_needs() {
    let out = Tmp::new("shadow-fly-rust-");
    let o = single("bugboard", None, "tigris://bb/shadow", &out.str());
    let steps = write_fly(&o, &default_toolchain()).unwrap();
    assert_buildable(&out.path().join("hub/shadowlang"));
    assert_buildable(&out.path().join("app/shadowlang"));
    assert!(steps.contains("-C \"shadow hub token --dir /data/hub runtime:bugboard --scopes runtime --env live\""), "{steps}");
    assert!(!steps.contains("node "), "{steps}");

    let out = Tmp::new("shadow-fly-rust-flags-");
    let args: Vec<String> = ["--app", "bugboard", "--bucket", "tigris://bb/shadow", "--out"].into_iter().map(s).chain([out.str()]).collect();
    let (steps, files) = run(&args, out.path()).unwrap();
    assert_rust_image(&read(out.path().join("hub/Dockerfile")), 7070);
    // --rust (which picked these images when they were not the default) changes nothing.
    let mut with_rust = args.clone();
    with_rust.insert(0, s("--rust"));
    let (steps2, files2) = run(&with_rust, out.path()).unwrap();
    assert_eq!(steps2, steps);
    assert!(files2 == files, "--rust wrote other files");
}

// ---- The command line's flags ----

/// The command line's flag parsing (parse_args in shadow-cli): `--k=v`, `--k v`, or a switch.
fn parse_flags(argv: &[String]) -> HashMap<String, Vec<String>> {
    const SWITCHES: &[&str] = &["no-browser", "force", "link", "no-link", "projects", "shadowlang", "rust"];
    let mut flags: HashMap<String, Vec<String>> = HashMap::new();
    let mut i = 0;
    while i < argv.len() {
        if let Some(rest) = argv[i].strip_prefix("--") {
            let mut parts = rest.split('=');
            let k = parts.next().unwrap_or("").to_string();
            let v = match parts.next() {
                Some(v) => v.to_string(),
                None if !SWITCHES.contains(&k.as_str()) && i + 1 < argv.len() && !argv[i + 1].starts_with("--") => {
                    i += 1;
                    argv[i].clone()
                }
                None => "true".into(),
            };
            flags.entry(k).or_default().push(v);
        }
        i += 1;
    }
    flags
}

/// Every file under `dir`, by its path with `/`.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// `shadow hub fly <args>`: the steps printed (or the usage error) and the files under `out_dir`.
fn run(args: &[String], out_dir: &Path) -> Result<(String, BTreeMap<String, Vec<u8>>), String> {
    let flags = parse_flags(args);
    let flag = |k: &str| flags.get(k).and_then(|v| v.last()).cloned();
    let all = |k: &str| flags.get(k).cloned().unwrap_or_default();
    match fly_command(&flag, &all, &default_toolchain()) {
        Ok(text) => Ok((text, snapshot(out_dir))),
        Err(e) => {
            assert_eq!(e.code, "usage", "{}", e.text);
            assert!(snapshot(out_dir).is_empty(), "a usage error wrote files");
            Err(e.text.clone())
        }
    }
}

/// What a case must do: Ok with the strings the steps contain, or Err with a string the usage error contains.
type Want<'a> = Result<Vec<String>, &'a str>;

/// The command line's cases, flag for flag: what each must do.
#[test]
fn flags_files_and_steps() {
    let tmp = Tmp::new("shadow-fly-cmd-");
    let out_dir = tmp.path().join("out");
    // An unnormalized --out: forward slashes, a `..` and a trailing separator, resolved to out_dir.
    let out_arg = format!("{}/x/../out/", tmp.str().replace('\\', "/"));
    let out_shown = out_dir.display().to_string();
    let usage_single = "shadow hub fly --app <name> --bucket tigris://<bucket>/<prefix>";
    let cases: Vec<(Vec<&str>, Want)> = vec![
        // The single-project form: defaults, then every flag.
        (
            vec!["--app", "bugboard", "--bucket", "tigris://bb/shadow"],
            Ok(vec![
                format!("Wrote {} (the hub)", Path::new(&out_shown).join("hub").display()),
                s("fly apps create bugboard-hub\n"),
                s("fly volumes create hub_data --size 1 --region iad -a bugboard-hub"),
                s("fly ssh console -a bugboard-hub -C \"shadow hub token --dir /data/hub runtime:bugboard --scopes runtime --env live\""),
            ]),
        ),
        (
            vec![
                "--app",
                "bugboard",
                "--hub",
                "shadow-hub",
                "--bucket",
                "tigris://bb/shadow",
                "--env",
                "prod.v2",
                "--region",
                "ams",
                "--env-bucket",
                "live=tigris://bb-live/shadow,prod-eu=tigris://eu/shadow",
                "--env-bucket",
                "7=tigris://n/s,ß-x=tigris://u/v,live=tigris://again/x",
                "--env-bucket=bare,a=b=c",
                "--org",
                "acme co",
            ],
            Ok(vec![
                s("fly apps create shadow-hub --org \"acme co\""),
                s("SHADOW_BUCKET_7_ACCESS_KEY_ID=<7 bucket key id>"),
                s("SHADOW_BUCKET_PROD_EU_ACCESS_KEY_ID=<prod-eu bucket key id>"),
                s("SHADOW_BUCKET_SS_X_ACCESS_KEY_ID=<ß-x bucket key id>"),
                s("--scopes runtime --env prod.v2"),
            ]),
        ),
        // An empty --hub is a name, and not a valid one.
        (
            vec!["--app", "bugboard", "--bucket", "tigris://bb/shadow", "--org", "", "--hub=", "--env", "live"],
            Err("app names are lower case letters, digits and dashes: "),
        ),
        (vec!["--app", "bugboard", "--bucket", "tigris://bb/shadow", "--org", "", "--env", "live"], Ok(vec![s("fly apps create bugboard-hub\n")])),
        // Usage errors, before anything is written.
        (vec!["--app", "bugboard"], Err(usage_single)),
        (vec!["--app", "Bad_Name", "--bucket", "tigris://b/p"], Err("app names are lower case letters, digits and dashes: Bad_Name")),
        (vec!["--app", "bugboard", "--bucket", "tigris://b/p", "--env", "a b"], Err("bad environment name a b")),
        (vec!["--app", "bugboard", "--bucket", "tigris://b/p", "--region", "IAD"], Err("a Fly region is three letters, such as iad: IAD")),
        (vec!["--app", "bugboard", "--bucket", "tigris://b/p", "--hub", "Bad Hub"], Err("app names are lower case letters, digits and dashes: Bad Hub")),
        // Shadow Hub's files (`--projects` and `--shadowlang`) are its own.
        (vec!["--projects", "--hub", "acme-hub", "--bucket", "tigris://acme-hub/shadow"], Err("keeps its own Fly files")),
        (vec!["--shadowlang", "--hub", "acme-hub", "--bucket", "tigris://acme-hub/shadow"], Err("keeps its own Fly files")),
    ];
    let mut failures = vec![];
    for (case, want) in cases {
        let mut args: Vec<String> = case.into_iter().map(s).collect();
        args.extend([s("--out"), out_arg.clone()]);
        let _ = std::fs::remove_dir_all(&out_dir);
        let got = run(&args, &out_dir);
        let line = format!("shadow hub fly {}", args.join(" "));
        match (got, want) {
            (Ok((steps, files)), Ok(parts)) => {
                for p in parts {
                    if !steps.contains(&p) {
                        failures.push(format!("{line}\nthe steps do not contain {p:?}:\n{steps}"));
                    }
                }
                if steps.contains("node") {
                    failures.push(format!("{line}\nthe steps mention node:\n{steps}"));
                }
                let dockerfiles: Vec<&String> = files.keys().filter(|k| k.ends_with("Dockerfile") && !k.contains("shadowlang/")).collect();
                if dockerfiles.is_empty() {
                    failures.push(format!("{line}\nno Dockerfile in {}", out_dir.display()));
                }
                for d in dockerfiles {
                    let text = String::from_utf8_lossy(&files[d]);
                    if !text.contains(&format!("FROM {RUST_IMAGE} AS build")) || text.contains("node") {
                        failures.push(format!("{line}\n{d} is not the Rust image:\n{text}"));
                    }
                }
                if !files.keys().any(|k| k.ends_with("shadowlang/rust/Cargo.toml")) {
                    failures.push(format!("{line}\nno Rust source copied"));
                }
            }
            (Err(e), Err(part)) if e.contains(part) => {}
            (got, want) => failures.push(format!("{line}\ngot {:?}, want {want:?}", got.map(|g| g.0))),
        }
    }
    let _ = std::fs::remove_dir_all(&out_dir);
    assert!(failures.is_empty(), "{} case(s) failed:\n\n{}", failures.len(), failures.join("\n\n"));
}
