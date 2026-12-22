//! A project that an earlier toolchain saved still opens, does what it did, and moves on to this
//! toolchain's std. `corpus/projects/shop` is from Shadowlang 0.3.0, when the JSON of a date, a
//! price or any other opaque type showed what is inside it.

use std::path::Path;
use std::process::Command;

fn copy(from: &Path, to: &Path) {
    if from.is_dir() {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            copy(&e.path(), &to.join(e.file_name()));
        }
    } else {
        std::fs::copy(from, to).unwrap();
    }
}

/// The saved project in a folder of its own, with the rows of its environment `live`.
fn open(name: &str) -> tempfile::TempDir {
    let saved = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/projects").join(name);
    let dir = tempfile::tempdir().unwrap();
    copy(&saved.join("store"), &dir.path().join(".shadow/store"));
    std::fs::create_dir_all(dir.path().join(".shadow/data/live")).unwrap();
    copy(&saved.join("app.db"), &dir.path().join(".shadow/data/live/app.db"));
    dir
}

fn run(cwd: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .current_dir(cwd)
        .env("SHADOW_HOME", cwd.join(".shadow"))
        .env("NO_COLOR", "1")
        .env_remove("SHADOW_STORE")
        .env_remove("SHADOW_STD_SOURCE")
        .args(args)
        .output()
        .unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn shadow(cwd: &Path, args: &[&str]) -> String {
    let (ok, out) = run(cwd, args);
    assert!(ok, "shadow {}: {out}", args.join(" "));
    out
}

#[test]
fn a_project_on_std_0_3_0_does_what_it_did_and_upgrades() {
    let dir = open("shop");
    let w = dir.path();
    let item = |w: &Path| shadow(w, &["call", "live", "items.json", "1", "--grant", "Db"]).trim().to_string();
    let booking = |w: &Path, day: &str| {
        let json = format!(r#"{{"day":{day},"price":"3.50","nights":2}}"#);
        shadow(w, &["call", "live", "booking.read", &json, "--grant", "none"]).trim().to_string()
    };
    // Its code runs as it was checked then.
    assert!(shadow(w, &["test"]).contains("shop.jsonReads"));
    assert!(shadow(w, &["lib", "show", "std"]).contains("shadowlang/std 0.3.0"));
    assert!(shadow(w, &["lib", "verify"]).contains("ok   std"));
    assert_eq!(item(w), r#"{"name":"Cup","price":{"places":1,"units":35},"sku":{"code":"CUP-1"}}"#);
    let old_form = r#"{"day":{"day":30,"month":11,"year":2026},"nights":2,"price":{"places":1,"units":35}}"#;
    assert_eq!(booking(w, r#""2026-11-30""#), old_form);
    // A promotion is checked by today's rules, and says how to meet them.
    let (ok, out) = run(w, &["promote", "live"]);
    assert!(!ok && out.contains("`std.Date` is opaque") && out.contains("run `shadow lib upgrade std`"), "{out}");

    // The docs of its std were in the toolchain that saved it. Today's are shown for it, marked
    // where the code they were written for is not its own.
    let parse = shadow(w, &["doc", "std.Date.parse"]);
    assert!(parse.contains("back into a date") && parse.contains("doc written for another version"), "{parse}");
    let iso = shadow(w, &["doc", "std.Date.iso"]);
    assert!(iso.contains("2026-12-20") && !iso.contains("another version"), "{iso}");

    let up = shadow(w, &["lib", "upgrade", "std"]);
    assert!(up.contains("shadowlang/std 0.3.0 -> 0.6.0") && up.contains("+ Encode.Date") && up.contains("+ Order.Date"), "{up}");
    // No type of std is another one than before, or every row with a date in it would have to migrate.
    assert!(up.contains("this is a minor change") && !up.contains("type changed"), "{up}");
    assert!(up.contains("↻ shop.json") && up.contains("todo items.json"), "{up}");
    std::fs::write(w.join("sku.shd"), "impl Encode<Sku> { fn encode(s: Sku): Text { sku.text(s) } }\n").unwrap();
    let edit = shadow(w, &["edit", "sku.shd"]);
    assert!(edit.contains("↻ items.json") && !edit.contains("todo"), "{edit}");
    // What is live changes with the promotion, not before. Its rows are still read.
    assert_eq!(booking(w, r#""2026-11-30""#), old_form);
    let promoted = shadow(w, &["promote", "live"]);
    // Only code changed: a date, a price and a row type with both are the types they were.
    assert!(promoted.contains("table orders: rows Order (#83bd35e216)"), "{promoted}");
    // A price keeps its zeros, except one that was stored without them.
    assert_eq!(booking(w, r#""2026-11-30""#), r#"{"day":"2026-11-30","nights":2,"price":"3.50"}"#);
    assert_eq!(booking(w, r#"{"day":30,"month":11,"year":2026}"#), r#"{"day":"2026-11-30","nights":2,"price":"3.50"}"#);
    assert_eq!(booking(w, r#""2026-02-30""#), "day: expected a date such as 2026-12-20");
    assert_eq!(item(w), r#"{"name":"Cup","price":"3.5","sku":"CUP-1"}"#);
    let all: serde_json::Value = serde_json::from_str(&shadow(w, &["call", "live", "shop.all", "--grant", "Db", "--json"])).unwrap();
    assert_eq!(
        all["value"][1],
        serde_json::json!({
            "id": 2, "customer": "c2", "due": "2026-01-05", "placed": "2026-12-19T14:19:49.002Z", "total": "10",
            "status": { "tag": "Sent", "values": ["2026-01-02"] }, "mood": "Calm",
            "lines": [{ "item": "cup", "price": "10", "count": 2 }], "tags": ["a", "b"], "rates": { "no": "0.25" },
            "hold": null, "paid": "2026-12-01"
        })
    );
    assert_eq!(all["value"][0]["hold"], 300000);
}
