//! Signature agility through the CLI: software keys made now are hybrid Ed25519 + ML-DSA-65,
//! records carry their hybrid signatures, and `shadow trust algorithms` changes which
//! algorithms count with a signed trust-log entry.

use std::path::Path;
use std::process::Command;

const APP: &str = "fn api.hello(name: Text): Text { \"Hello, \" ++ name ++ \"!\" }\ntest helloGreets { api.hello(\"Ada\") == \"Hello, Ada!\" }\n";
const APP2: &str = "fn api.hello(name: Text): Text { \"Hi, \" ++ name ++ \"!\" }\ntest helloGreets { api.hello(\"Ada\") == \"Hi, Ada!\" }\n";

fn run(work: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("NO_COLOR", "1")
        .env_remove("SHADOW_KEY_ALG")
        .env_remove("SHADOW_AS")
        .env_remove("SHADOW_STORE")
        .env_remove("SHADOW_TRUST_ROOT")
        .output()
        .unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn shadow(work: &Path, args: &[&str]) -> String {
    let (ok, out) = run(work, args);
    assert!(ok, "shadow {}: {out}", args.join(" "));
    out
}

#[test]
fn software_keys_are_hybrid_and_the_trust_log_says_which_algorithms_count() {
    let work = std::env::temp_dir().join(format!("shadow-algs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("app.shd"), APP).unwrap();
    std::fs::write(work.join("app2.shd"), APP2).unwrap();
    shadow(&work, &["init"]);
    shadow(&work, &["edit", "app.shd"]);
    shadow(&work, &["env", "create", "prod", "--route", "GET /hello/:name=api.hello"]);
    shadow(&work, &["promote", "prod"]);
    let rec: serde_json::Value = serde_json::from_str(&shadow(&work, &["env", "show", "prod", "--json"])).unwrap();
    assert_eq!(rec["sig"]["format"], "all", "{rec}");
    assert_eq!(rec["sig"]["alg"], "ed25519+mldsa65");
    assert_eq!(rec["sig"]["sigs"].as_array().unwrap().len(), 2);

    shadow(&work, &["trust", "init", "--human", "human:morgan", "--dev"]);
    let shown = shadow(&work, &["trust", "show"]);
    assert!(shown.contains("  Approvers  you  key in a file  SHA256:") && !shown.contains("Keys"), "{shown}");

    let landed = shadow(&work, &["trust", "algorithms", "--agent", "ed25519+mldsa65", "--retire", "rsa"]);
    assert!(!landed.contains("already"), "{landed}");
    let shown = shadow(&work, &["trust", "show"]);
    assert!(
        shown.contains("  key in a file, ed25519+mldsa65  ") && shown.contains("  Keys       agents   ed25519+mldsa65\n             retired  rsa\n"),
        "{shown}"
    );
    assert!(shadow(&work, &["trust", "algorithms", "--agent", "ed25519+mldsa65", "--retire", "rsa"]).starts_with("The rules are like that already\n"));
    shadow(&work, &["trust", "algorithms", "--allow", "rsa"]);
    assert!(!shadow(&work, &["trust", "show"]).contains("retired"));
    // A policy that would leave nobody able to sign is refused, and so is a name the registry lacks.
    let (ok, out) = run(&work, &["trust", "algorithms", "--human", "mldsa65"]);
    assert!(!ok && out.contains("leaves 0 of the 1"), "{out}");
    let (ok, out) = run(&work, &["trust", "algorithms", "--human", "ed448"]);
    assert!(!ok && out.contains("unknown signature algorithm"), "{out}");
    // Work carries on under the policy.
    shadow(&work, &["edit", "app2.shd"]);
    assert!(shadow(&work, &["promote", "prod"]).contains("prod is now "));
    assert_eq!(shadow(&work, &["run", "api.hello", "Ada"]).trim(), "Hi, Ada!");
    // Back to anything the registry knows.
    shadow(&work, &["trust", "algorithms", "--any"]);
    assert!(!shadow(&work, &["trust", "show"]).contains("Keys"));
    assert_eq!(shadow(&work, &["trust", "algorithms"]), "  Keys       any algorithm\n");
    let _ = std::fs::remove_dir_all(&work);
}
