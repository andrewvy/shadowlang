//! Storage benchmarks on a sample codebase (bench/bugboard.shd over std, or the files in
//! $SHADOW_BENCH_FILES, loaded in order), through a store that waits a
//! fixed latency per request and counts requests (shadow_store::latency):
//!
//!   upload  write every object of the codebase to an empty store, then its branch pointer
//!   load    a cold `shadow ls` of main: a new codebase reads the branch, its namespace and
//!           every definition it reaches
//!   edit    a cold `shadow edit` adding one definition to main
//!
//! Run from rust/: `cargo run --release -p shadow-bench -- [--latency 0,20,100] [--runs N]`.
//! Each line is the median of the runs, with the requests the operation made.
//!
//! `cargo run --release -p shadow-bench -- local [--objects 22000] [--dir <folder>]` writes and
//! reads that many code objects on this machine's disk three ways: one file each (a format 1
//! directory store), one SQLite table, and packs (a format 2 directory store).
//!
//! `cargo run --release -p shadow-bench -- hub [--latency 100] [--runs 5]` uploads the
//! codebase to a fake Hub (shadow-store/tests/common/fakehub.rs) and loads it cold, through
//! HttpStore, from a Hub without pack endpoints and from one with them.
//!
//! `cargo run --release -p shadow-bench -- dict` trains the zstd dictionary packs are written
//! with (shadow-store/dict/shadow-1.zdict) on the same codebase, and prints compression ratios.

#[path = "../../shadow-store/tests/common/fakehub.rs"]
mod fakehub;

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::latency::{Counts, LatencyStore};
use shadow_store::packed::{packed, upgrade};
use shadow_store::{DirStore, MemoryStore, ObjectStore, pack};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The files the codebase is built from: $SHADOW_BENCH_FILES (paths separated by spaces, edited
/// in that order), else bench/bugboard.shd.
fn bench_files() -> Vec<PathBuf> {
    match std::env::var("SHADOW_BENCH_FILES") {
        Ok(v) if !v.trim().is_empty() => v.split_whitespace().map(PathBuf::from).collect(),
        _ => vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../bench/bugboard.shd")],
    }
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// The bench codebase in memory: std, the blessed libraries, then each bench file.
async fn seed() -> Arc<MemoryStore> {
    let store = Arc::new(MemoryStore::new());
    seed_into(store.clone()).await;
    store
}

async fn seed_into(store: Arc<dyn ObjectStore>) {
    let mut cb = Codebase::new(store.clone());
    cb.init().await.expect("init");
    shadow_libs::add_std(&mut cb, "main", "human:bench").await.expect("std");
    let passkeys = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../test-libs/passkeys.shd")).expect("test-libs/passkeys.shd");
    shadow_libs::blessed::pin_source(&mut cb, "main", "human:bench", "shadowlang/passkeys", "1.0.0", &passkeys, &[]).await.expect("passkeys");
    for path in bench_files() {
        let f = path.display().to_string();
        let source = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{f}: {e}"));
        let req = EditRequest { source: Some(source), author: "human:bench".into(), intent: format!("edit {f}"), ..Default::default() };
        cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{f}: {e:?}"));
    }
}

/// Namespace bytes when the same codebase is built in a format 2 store: whole, and as stored.
async fn namespace_sizes() -> (usize, usize, usize) {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.expect("upgrade");
    let store = packed(mem.clone());
    seed_into(store.clone()).await;
    let ix = shadow_store::packed::PackedStore::new(mem.clone()).index().await.unwrap();
    let d = pack::builtin_dictionary();
    let (mut whole, mut stored, mut n) = (0, 0, 0);
    for id in ix.packs.keys() {
        let p = pack::Pack::parse(mem.get_bytes(&format!("packs/{id}")).await.unwrap().unwrap()).unwrap();
        for (k, b) in p.all(Some(&d)).unwrap() {
            if k.starts_with("ns/") {
                n += 1;
                stored += b.len();
                whole += store.get(&k).await.unwrap().unwrap().body.len();
            }
        }
    }
    (n, whole, stored)
}

/// Every object of a store: content-addressed ones first, then pointers (`refs/`).
async fn objects(s: &MemoryStore) -> (Vec<(String, String)>, Vec<(String, String)>) {
    let mut content = vec![];
    let mut refs = vec![];
    for k in s.list("").await.expect("list") {
        let body = s.get(&k).await.expect("get").expect("listed").body;
        if k.starts_with("refs/") { refs.push((k, body)) } else { content.push((k, body)) }
    }
    (content, refs)
}

/// The store a benchmark talks to, over the one that adds latency: as is (format 1, loose
/// objects) or through a PackedStore (format 2).
fn layered(net: Arc<LatencyStore>, format: u32) -> Arc<dyn ObjectStore> {
    if format >= 2 { packed(net) } else { net }
}

/// An empty store of this format.
async fn empty(format: u32) -> Arc<MemoryStore> {
    let mem = Arc::new(MemoryStore::new());
    if format >= 2 {
        upgrade(mem.clone()).await.expect("upgrade");
    }
    mem
}

struct Sample {
    took: Duration,
    counts: Counts,
}

async fn upload(content: &[(String, String)], refs: &[(String, String)], latency: Duration, format: u32) -> (Sample, Arc<MemoryStore>) {
    let mem = empty(format).await;
    let net = Arc::new(LatencyStore::new(mem.clone(), latency));
    let store = layered(net.clone(), format);
    let t = Instant::now();
    store.put_many(content).await.expect("put_many");
    for (k, b) in refs {
        store.put_if_match(k, b, None).await.expect("ref");
    }
    (Sample { took: t.elapsed(), counts: net.counts() }, mem)
}

async fn load(mem: Arc<MemoryStore>, latency: Duration, format: u32) -> (Sample, usize) {
    let net = Arc::new(LatencyStore::new(mem, latency));
    let store = layered(net.clone(), format);
    let t = Instant::now();
    let mut cb = Codebase::new(store);
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.expect("main")).await.expect("ns");
    let listed = cb.ls(&ns).await.expect("ls");
    (Sample { took: t.elapsed(), counts: net.counts() }, listed.len())
}

async fn edit(mem: Arc<MemoryStore>, latency: Duration, n: usize, format: u32) -> Sample {
    let net = Arc::new(LatencyStore::new(mem, latency));
    let store = layered(net.clone(), format);
    let t = Instant::now();
    let mut cb = Codebase::new(store);
    let source = format!("fn benchEdit{n}(): Int {{ {n} }}\n");
    let req = EditRequest { source: Some(source), author: "human:bench".into(), intent: "bench".into(), ..Default::default() };
    let r = cb.edit("main", &req).await.expect("edit");
    assert!(!r.noop);
    Sample { took: t.elapsed(), counts: net.counts() }
}

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    xs[xs.len() / 2]
}

fn row(what: &str, format: u32, latency: Duration, samples: &[Sample]) {
    let took = median(samples.iter().map(|s| s.took).collect());
    println!("{what:<8} format {format}  {:>4} ms latency  {:>9.1} ms  requests {}", latency.as_millis(), took.as_secs_f64() * 1000.0, samples[0].counts);
}

/// Objects packs hold: definitions, namespaces and patches.
fn packable(k: &str) -> bool {
    ["defs/", "ns/", "patches/"].iter().any(|p| k.starts_with(p))
}

async fn train_dictionary() {
    let seed = seed().await;
    let (content, _) = objects(&seed).await;
    let samples: Vec<Vec<u8>> = content.iter().filter(|(k, _)| packable(k)).map(|(_, b)| b.clone().into_bytes()).collect();
    let raw: usize = samples.iter().map(Vec::len).sum();
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shadow-store/dict/shadow-1.zdict");
    let dict = zstd::dict::from_samples(&samples, 32 * 1024).expect("train");
    std::fs::write(&out, &dict).expect("write the dictionary");
    println!("trained {} bytes on {} objects ({} KB) -> {}", dict.len(), samples.len(), raw / 1024, out.display());
    let ratio = |n: usize| raw as f64 / n as f64;
    let plain: usize = samples.iter().map(|s| zstd::bulk::compress(s, pack::LEVEL).unwrap().len()).sum();
    let mut c = zstd::bulk::Compressor::with_dictionary(pack::LEVEL, &dict).unwrap();
    let framed: usize = samples.iter().map(|s| c.compress(s).unwrap().len()).sum();
    let whole = zstd::bulk::compress(&samples.concat(), pack::LEVEL).unwrap().len();
    let items: Vec<(String, Vec<u8>)> = content.iter().filter(|(k, _)| packable(k)).map(|(k, b)| (k.clone(), b.clone().into_bytes())).collect();
    let d = pack::Dictionary::new(dict);
    let t = Instant::now();
    let with = pack::write_pack(&items, Some(&d)).unwrap().len();
    let took = t.elapsed();
    let without = pack::write_pack(&items, None).unwrap().len();
    println!(
        "zstd level {}: per object {:.1}x, per object with the dictionary {:.1}x, one stream {:.1}x",
        pack::LEVEL,
        ratio(plain),
        ratio(framed),
        ratio(whole)
    );
    println!(
        "as a pack ({} KB blocks): {:.1}x with the dictionary ({} KB, written in {:.0} ms), {:.1}x without",
        pack::BLOCK / 1024,
        ratio(with),
        with / 1024,
        took.as_secs_f64() * 1000.0,
        ratio(without)
    );
}

/// `n` distinct code objects shaped like the bench codebase's: its own, then copies with a
/// counter in them, each under the hash of what it is.
async fn many_objects(n: usize) -> Vec<(String, String)> {
    let seed = seed().await;
    let (content, _) = objects(&seed).await;
    let base: Vec<&(String, String)> = content.iter().filter(|(k, _)| packable(k)).collect();
    (0..n)
        .map(|i| {
            let (k, b) = base[i % base.len()];
            let round = i / base.len();
            if round == 0 { (k.clone(), b.clone()) } else { copy_with(k, b, &format!(r#""copy":{round}"#)) }
        })
        .collect()
}

/// The object with one more field, under a name of its own.
fn copy_with(key: &str, body: &str, field: &str) -> (String, String) {
    let body = body.replacen('{', &format!("{{{field},"), 1);
    let folder = key.split('/').next().unwrap_or_default();
    (format!("{folder}/{}", pack::content_name(body.as_bytes())), body)
}

fn ms(d: Duration) -> String {
    format!("{:>8.1} ms", d.as_secs_f64() * 1000.0)
}

async fn local(n: usize, dir: PathBuf) {
    let items = many_objects(n).await;
    let bytes: usize = items.iter().map(|(_, b)| b.len()).sum();
    println!("{n} objects, {} MB, under {}", bytes / (1024 * 1024), dir.display());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // In the order of their names, as whoever copies or checks a whole store reads it.
    let mut keys: Vec<&String> = items.iter().map(|(k, _)| k).collect();
    keys.sort();

    // One file each.
    let files = dir.join("files");
    let t = Instant::now();
    let d = DirStore::open(&files).unwrap();
    d.put_many(&items).await.unwrap();
    let write = t.elapsed();
    let t = Instant::now();
    let d = DirStore::open(&files).unwrap();
    for k in &keys {
        assert!(d.get(k).await.unwrap().is_some());
    }
    println!("files   write {}   read all {}", ms(write), ms(t.elapsed()));

    // One SQLite table.
    let db = dir.join("objects.db");
    let t = Instant::now();
    {
        let mut c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE objects (key TEXT PRIMARY KEY, body BLOB NOT NULL) WITHOUT ROWID;").unwrap();
        let tx = c.transaction().unwrap();
        {
            let mut st = tx.prepare("INSERT OR IGNORE INTO objects (key, body) VALUES (?1, ?2)").unwrap();
            for (k, b) in &items {
                st.execute(rusqlite::params![k, b.as_bytes()]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let write = t.elapsed();
    let t = Instant::now();
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        let mut st = c.prepare("SELECT body FROM objects WHERE key = ?1").unwrap();
        for k in &keys {
            let b: Vec<u8> = st.query_row([k], |r| r.get(0)).unwrap();
            assert!(!b.is_empty());
        }
    }
    let db_size = std::fs::metadata(&db).map(|m| m.len()).unwrap_or(0) + std::fs::metadata(dir.join("objects.db-wal")).map(|m| m.len()).unwrap_or(0);
    println!("sqlite  write {}   read all {}   {} MB", ms(write), ms(t.elapsed()), db_size / (1024 * 1024));

    // Packs.
    let packs = dir.join("packs");
    let t = Instant::now();
    let d: Arc<dyn ObjectStore> = Arc::new(DirStore::open(&packs).unwrap());
    upgrade(d.clone()).await.unwrap();
    packed(d).put_many(&items).await.unwrap();
    let write = t.elapsed();
    let t = Instant::now();
    let p = packed(Arc::new(DirStore::open(&packs).unwrap()));
    for k in &keys {
        assert!(p.get(k).await.unwrap().is_some());
    }
    let read = t.elapsed();
    let size: u64 = std::fs::read_dir(packs.join("packs")).unwrap().flatten().map(|e| e.metadata().map(|m| m.len()).unwrap_or(0)).sum();
    println!("packs   write {}   read all {}   {} MB", ms(write), ms(read), size / (1024 * 1024));
    // An edit's write into that store: a few objects, so a small pack and the index again.
    let edit: Vec<(String, String)> = items.iter().take(3).map(|(k, b)| copy_with(k, b, r#""edit":1"#)).collect();
    let p = packed(Arc::new(DirStore::open(&packs).unwrap()));
    p.get(keys[0]).await.unwrap();
    let t = Instant::now();
    p.put_many(&edit).await.unwrap();
    let index = std::fs::metadata(packs.join("packs").join("index")).map(|m| m.len()).unwrap_or(0);
    println!("packs   a 3-object write after that {}   (packs/index is {} KB)", ms(t.elapsed()), index / 1024);
    // What a command reads: 465 objects (the size of a mid-sized app's codebase) out of all of them.
    let some: Vec<&String> = items.iter().take(465).map(|(k, _)| k).collect();
    let t = Instant::now();
    let d = DirStore::open(&files).unwrap();
    for k in &some {
        d.get(k).await.unwrap();
    }
    let f = t.elapsed();
    let t = Instant::now();
    let p = packed(Arc::new(DirStore::open(&packs).unwrap()));
    for k in &some {
        p.get(k).await.unwrap();
    }
    println!("465 of them: files {}, packs {}", ms(f), ms(t.elapsed()));
}

/// Upload the bench codebase to a fake Hub and load it cold, through HttpStore, as a client does.
async fn hub(latency: Duration, runs: usize) {
    let seed = seed().await;
    let (content, refs) = objects(&seed).await;
    for packs in [false, true] {
        let mut up = vec![];
        let mut down = vec![];
        let mut seen = None;
        for _ in 0..runs {
            let h = fakehub::fake_hub(fakehub::FakeHubOptions { packs, latency, limits: None }).await;
            h.reset();
            let client = |url: &str| packed(Arc::new(shadow_store::http::HttpStore::new(url, Some("writer".into()), true).unwrap()));
            let store = client(&h.url);
            let t = Instant::now();
            store.put_many(&content).await.expect("upload");
            for (k, b) in &refs {
                store.put_if_match(k, b, None).await.expect("ref");
            }
            up.push(t.elapsed());
            let up_counts = (h.total(), h.bytes().0, h.counts());
            h.reset();
            let t = Instant::now();
            let mut cb = Codebase::new(client(&h.url));
            let ns = cb.get_ns(&cb.ns_hash_of("main").await.expect("main")).await.expect("ns");
            let n = cb.ls(&ns).await.expect("ls").len();
            down.push(t.elapsed());
            seen = Some((up_counts, (h.total(), h.bytes().1, h.counts()), n));
        }
        let ((ur, ub, uc), (dr, db, dc), n) = seen.unwrap();
        let what = if packs { "packs" } else { "loose" };
        let fmt = |c: &std::collections::BTreeMap<String, u64>| c.iter().map(|(k, v)| format!("{v} {k}")).collect::<Vec<_>>().join(", ");
        println!(
            "hub {what}  {:>4} ms latency  upload {:>8.1} ms  {ur} requests, {} KB sent  ({})",
            latency.as_millis(),
            median(up).as_secs_f64() * 1000.0,
            ub / 1024,
            fmt(&uc)
        );
        println!(
            "hub {what}  {:>4} ms latency  load   {:>8.1} ms  {dr} requests, {} KB received, {n} names  ({})",
            latency.as_millis(),
            median(down).as_secs_f64() * 1000.0,
            db / 1024,
            fmt(&dc)
        );
    }
}

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("dict") {
        return train_dictionary().await;
    }
    if std::env::args().nth(1).as_deref() == Some("hub") {
        let latency = Duration::from_millis(arg("--latency").map(|l| l.parse().expect("a latency in ms")).unwrap_or(100));
        let runs = arg("--runs").map(|r| r.parse().expect("a number of runs")).unwrap_or(5);
        return hub(latency, runs).await;
    }
    if std::env::args().nth(1).as_deref() == Some("local") {
        let n = arg("--objects").map(|n| n.parse().expect("a number")).unwrap_or(22_000);
        let dir = arg("--dir").map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("shadow-bench-local"));
        return local(n, dir).await;
    }
    let latencies: Vec<u64> = arg("--latency").unwrap_or_else(|| "0,20,100".into()).split(',').map(|s| s.trim().parse().expect("a latency in ms")).collect();
    let runs: usize = arg("--runs").map(|r| r.parse().expect("a number of runs")).unwrap_or(5);

    let t = Instant::now();
    let seed = seed().await;
    let (content, refs) = objects(&seed).await;
    let bytes: usize = content.iter().map(|(_, b)| b.len()).sum();
    let defs = content.iter().filter(|(k, _)| k.starts_with("defs/")).count();
    println!("bench codebase: {} objects ({defs} definitions), {} KB, built in {:.1} s", content.len() + refs.len(), bytes / 1024, t.elapsed().as_secs_f64());
    let (n, whole, stored) = namespace_sizes().await;
    println!("namespaces: {n}, {} KB whole, {} KB as changes (format 2, before compression)", whole / 1024, stored / 1024);

    let formats: Vec<u32> = arg("--format").unwrap_or_else(|| "1,2".into()).split(',').map(|s| s.trim().parse().expect("a format")).collect();
    let mut n = 0;
    for ms in latencies {
        let latency = Duration::from_millis(ms);
        let runs = if ms >= 100 { runs.min(3) } else { runs };
        for &format in &formats {
            let (mut up, mut ld, mut ed) = (vec![], vec![], vec![]);
            let mut items = 0;
            for _ in 0..runs {
                let (s, mem) = upload(&content, &refs, latency, format).await;
                up.push(s);
                let (s, listed) = load(mem.clone(), latency, format).await;
                assert!(items == 0 || items == listed);
                items = listed;
                ld.push(s);
                n += 1;
                ed.push(edit(mem, latency, n, format).await);
            }
            row("upload", format, latency, &up);
            row("load", format, latency, &ld);
            row("edit", format, latency, &ed);
        }
    }
}
