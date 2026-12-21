//! Today's store-service formats, pinned (made by shadow-hub on 2026-12-20, master key 0x42 x 32),
//! read by a Shadowlang program through the generic effects, so they keep opening after
//! shadow-hub is gone:
//!
//! - a project's sealed files (`c/projects/<id>/files`'s `sealed`, context
//!   `shadowlang-control\nprojects/<id>/files`): `{"files": {"server.json", "hub-key.pem", "setup-token"}}`;
//! - the Hub key inside: its public key, and its signature over a record
//!   (`shadowlang-hub\n` + the canonical record without `hub`);
//! - an own bucket's sealed key (context `shadowlang-own-bucket\n<id>\n<canonical address>`).

use crate::web;

const ID: &str = "0123456789abcdef0123456789abcdef";
const FILES: &str = "24OmalbIg//hJqH+5qoctV9gMT7KRDKOumiOwvn8ayAqNQpAYNfkacqEoVKZOhbg6LczxMF9k/M+U16qWsyaBW56H7qZoZA3D0IYhHqLUuTORTbTB7U+p6WvbCeldXlecvlvvYNPfo5Em1Y24zY1VyX7UHfc1vGgHSWXzFfD68w3glaW7pqjlJ80HiQQSxWWQ/aNJZ9z9gdpM5xD4JqgImGGSNrp4x1su0NCoALk+9TS7afBo/Uv9YXvAi41rPQr8Fvh2e8GreW+3HAOEQ1ztSopprt/peQo+aq3d+1N0PCmr8aZgqqeWI3L9t/MTnnNelmhdjC02juvfLrj0iozLHsL3Fu4/S6+h0FzqchOmKNZ26XMDVuLgPoHo/lXscU=";
const BUCKET: &str = "sM8jq6LKYgZ9BnxffSFm7NiHuU/Nu7XlvT/jbbHIbGB2TX0WhrNcl3JgC7AZXO9SbAyAeAF5F47WRs/PIhpvkFn7WJE9qWTpZ6Cfg8b5k9Nw";
const PUBLIC: &str = "ed25519:6kpsY-KcUgq-9VB7Ey7F-ZVHdq6-vnuSQh7qaRRG0iw";
const SIG: &str = "Wxg8KJeSXU1eqp2sR95sXxV9TJe6JPG3CngwrqZyX_pOT6KHGfLYFtwxZuLAR0a2ZhskjSG5QUgj88tYvXs8Cg";

const APP: &str = r#"
fn q(req: Request, name: Text): Text { Option.withDefault(Request.query(req, name), "") }

// One file of opened service files, still secret. Secret.pick runs no program code, so
// picking needs no Declassify (Secret.map would).
fn file(files: Secret<Text>, name: Text): Secret<Text> { Secret.pick(Secret.pick(files, "files"), name) }

fn field(s: Secret<Text>, name: Text): Secret<Text> { Secret.pick(s, name) }

fn files(req: Request): Text / {Seal} {
  match Seal.open("shadowlang-control\nprojects/" ++ q(req, "id") ++ "/files", q(req, "sealed")) {
    Err(e) => "refused: " ++ e,
    Ok(f) => {
      let key = file(f, "hub-key.pem");
      let rec = Option.withDefault(Json.parse("{\"v\":2,\"env\":\"prod\",\"seq\":3,\"hub\":null}"), Json.from(0));
      let signed = Bytes.fromText("shadowlang-hub\n" ++ Json.canonical(Json.without(rec, "hub")));
      let public = match Signing.publicKey(key) { Ok(p) => p, Err(e) => e };
      let sig = match Signing.sign(key, signed) { Ok(s) => s, Err(e) => e };
      let token = if Secret.equals(file(f, "setup-token"), "c2V0dXA") { "setup token ok" } else { "setup token differs" };
      let link = if Secret.equals(field(file(f, "server.json"), "linkSecret"), "bGluaw") { "link secret ok" } else { "link secret differs" };
      public ++ " " ++ sig ++ " " ++ token ++ " " ++ link
    }
  }
}

fn bucket(req: Request): Text / {Seal} {
  match Seal.open("shadowlang-own-bucket\n" ++ q(req, "id") ++ "\n" ++ q(req, "canonical"), q(req, "sealed")) {
    Err(e) => "refused: " ++ e,
    Ok(k) => if Secret.equals(field(k, "accessKeyId"), "AKIA1234") && Secret.equals(field(k, "secretAccessKey"), "s3cr3t") { "bucket key ok" } else { "bucket key differs" },
  }
}
"#;

fn url(base: &str, path: &str, q: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in q {
        s.append_pair(k, v);
    }
    format!("{base}{path}?{}", s.finish())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn todays_sealed_files_and_bucket_keys_open_in_shadowlang() {
    let opts = shadow_server::ServeOptions { master_key: Some(shadow_runtime::seal::MasterKey::fixed([0x42; 32])), ..web::local() };
    let (srv, _dir) = web::serve_app_granting(APP, &[("GET /files", "files"), ("GET /bucket", "bucket")], &["Seal"], opts).await;
    let base = format!("http://{}", srv.addr);
    let get = |u: String| async move { reqwest::get(u).await.unwrap().text().await.unwrap() };
    assert_eq!(get(url(&base, "/files", &[("id", ID), ("sealed", FILES)])).await, format!("{PUBLIC} {SIG} setup token ok link secret ok"));
    // The context names the project: another project's id doesn't open them.
    assert!(get(url(&base, "/files", &[("id", "fedcba9876543210fedcba9876543210"), ("sealed", FILES)])).await.starts_with("refused: "));
    assert_eq!(get(url(&base, "/bucket", &[("id", ID), ("canonical", "s3||bucket.example/some/prefix/"), ("sealed", BUCKET)])).await, "bucket key ok");
    assert!(get(url(&base, "/bucket", &[("id", ID), ("canonical", "s3||bucket.example/other/"), ("sealed", BUCKET)])).await.starts_with("refused: "));
    srv.stop().await;
}
