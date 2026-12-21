//! Change records written by an sh1 build survive `shadow store rehash`: the changes a branch
//! lists are the same ones after the move to sh2, named in sh2, and `#prefix` finds them.

use std::path::Path;
use std::process::Command;

fn ok(work: &Path, version: &str, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("SHADOW_HASH_VERSION", version)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

fn edit(work: &Path, src: &str, extra: &[&str]) {
    std::fs::write(work.join("e.shd"), src).unwrap();
    let mut a = vec!["edit", "e.shd"];
    a.extend_from_slice(extra);
    ok(work, "sh1", &a);
}

fn changes(work: &Path, version: &str, branch: &str) -> serde_json::Value {
    serde_json::from_str(&ok(work, version, &["changes", branch, "--json"])).unwrap()
}

fn intents(v: &serde_json::Value) -> Vec<String> {
    v["changes"].as_array().unwrap().iter().map(|c| c["intent"].as_str().unwrap().to_string()).collect()
}

#[test]
fn change_records_move_to_sh2_with_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, "sh1", &["init", "--no-std"]);
    edit(work, "fn greet(name: Text): Text { \"hi \" ++ name }\nfn other(): Int { 1 }\n", &["--intent", "base"]);
    ok(work, "sh1", &["fork", "main", "b"]);
    edit(work, "fn greet(name: Text): Text { \"hey \" ++ name }\n", &["--on", "b", "--intent", "casual"]);
    edit(work, "fn other(): Int { 2 }\n", &["--on", "b", "--intent", "other two"]);

    let before = changes(work, "sh1", "b");
    assert!(before["changes"].as_array().unwrap().iter().all(|c| c["id"].as_str().unwrap().starts_with("sh1_")), "{before}");

    ok(work, "sh2", &["store", "rehash"]);

    let after = changes(work, "sh2", "b");
    assert_eq!(intents(&after), intents(&before));
    let ids: Vec<&str> = after["changes"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert!(ids.iter().all(|i| i.starts_with("sh2_")), "{after}");
    // `#prefix` finds a change in the version the store now holds it in.
    let newest = ids[0];
    let out = ok(work, "sh2", &["pick", &format!("#{}", &newest[4..14]), "--into", "main"]);
    assert!(out.contains("~ other"), "{out}");
    assert!(ok(work, "sh2", &["view", "other"]).contains('2'));
}
