//! Helpers shared by the store service's tests: a software passkey, plain HTTP calls,
//! and a person signed up on a Shadow Hub.
#![allow(dead_code)]

use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use shadow_codestore::{GuardOptions, GuardedStore};
use shadow_deploy::env::EnvOptions;
use shadow_deploy::load_hub_key;
use shadow_store::DirStore;
use shadow_store::http::HttpStore;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// A fresh temporary folder, kept for the test's life (the OS cleans the temp folder).
pub fn tmp() -> PathBuf {
    tempfile::tempdir().unwrap().keep()
}

/// The options of a client that has the Hub change its environments, as `shadow` does.
pub fn asking(hub: &Arc<HttpStore>) -> EnvOptions {
    EnvOptions { remote: Some(hub.clone()), ..Default::default() }
}

/// The store that a service in `dir` serves, as its own calls write it: no token is behind what
/// comes this way, and the rest of its checks hold.
pub fn own_side(dir: &Path) -> GuardedStore {
    let hub = Some(Arc::new(load_hub_key(dir).unwrap()));
    GuardedStore::new(Arc::new(DirStore::open(dir.join("objects")).unwrap()), GuardOptions { hub, ..Default::default() })
}

pub fn sha(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

enum Cbor {
    Int(i64),
    Text(String),
    Bytes(Vec<u8>),
    Map(Vec<(Cbor, Cbor)>),
}

fn cbor(v: &Cbor) -> Vec<u8> {
    fn head(major: u8, n: u64) -> Vec<u8> {
        match n {
            0..24 => vec![(major << 5) | n as u8],
            24..256 => vec![(major << 5) | 24, n as u8],
            256..65536 => vec![(major << 5) | 25, (n >> 8) as u8, n as u8],
            _ => [vec![(major << 5) | 26], (n as u32).to_be_bytes().to_vec()].concat(),
        }
    }
    match v {
        Cbor::Int(i) if *i >= 0 => head(0, *i as u64),
        Cbor::Int(i) => head(1, (-1 - *i) as u64),
        Cbor::Text(s) => [head(3, s.len() as u64), s.as_bytes().to_vec()].concat(),
        Cbor::Bytes(b) => [head(2, b.len() as u64), b.clone()].concat(),
        Cbor::Map(m) => {
            let mut out = head(5, m.len() as u64);
            for (k, x) in m {
                out.extend(cbor(k));
                out.extend(cbor(x));
            }
            out
        }
    }
}

/// A software passkey (P-256), as a browser's navigator.credentials would answer.
pub struct FakePasskey {
    pub credential_id: String,
    key: SigningKey,
    counter: u32,
    pub origin: String,
    pub rp_id: String,
}

impl FakePasskey {
    pub fn new(origin: &str) -> FakePasskey {
        let id: [u8; 16] = rand::random();
        let rp_id = url::Url::parse(origin).unwrap().host_str().unwrap().to_string();
        FakePasskey { credential_id: B64.encode(id), key: SigningKey::random(&mut rand::thread_rng()), counter: 0, origin: origin.into(), rp_id }
    }

    fn client_data(&self, ty: &str, challenge: &str) -> String {
        B64.encode(json!({ "type": ty, "challenge": challenge, "origin": self.origin, "crossOrigin": false }).to_string())
    }

    /// The public key as a registration carries it.
    fn cose(&self) -> Vec<u8> {
        let p = self.key.verifying_key().to_encoded_point(false);
        cbor(&Cbor::Map(vec![
            (Cbor::Int(1), Cbor::Int(2)),
            (Cbor::Int(3), Cbor::Int(-7)),
            (Cbor::Int(-1), Cbor::Int(1)),
            (Cbor::Int(-2), Cbor::Bytes(p.x().unwrap().to_vec())),
            (Cbor::Int(-3), Cbor::Bytes(p.y().unwrap().to_vec())),
        ]))
    }

    /// This passkey as someone who registered it before knows it (`/ui/setup/use`).
    pub fn known(&self) -> Value {
        json!({ "credentialId": self.credential_id, "publicKey": B64.encode(self.cose()) })
    }

    /// navigator.credentials.create()
    pub fn register(&self, options: &Value) -> Value {
        let challenge = options["publicKey"]["challenge"].as_str().unwrap_or_else(|| panic!("no challenge in {options}"));
        let cred = B64.decode(&self.credential_id).unwrap();
        let mut auth = sha(self.rp_id.as_bytes());
        auth.push(0x01 | 0x04 | 0x40);
        auth.extend(self.counter.to_be_bytes());
        auth.extend([0u8; 16]);
        auth.extend((cred.len() as u16).to_be_bytes());
        auth.extend(&cred);
        auth.extend(self.cose());
        let att = Cbor::Map(vec![
            (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
            (Cbor::Text("attStmt".into()), Cbor::Map(vec![])),
            (Cbor::Text("authData".into()), Cbor::Bytes(auth)),
        ]);
        json!({ "credentialId": self.credential_id, "attestationObject": B64.encode(cbor(&att)), "clientDataJSON": self.client_data("webauthn.create", challenge) })
    }

    /// navigator.credentials.get()
    pub fn assert(&mut self, options: &Value) -> Value {
        self.assert_challenge(options["publicKey"]["challenge"].as_str().unwrap_or_else(|| panic!("no challenge in {options}")))
    }

    pub fn assert_challenge(&mut self, challenge: &str) -> Value {
        self.counter += 1;
        let mut auth = sha(self.rp_id.as_bytes());
        auth.push(0x01 | 0x04);
        auth.extend(self.counter.to_be_bytes());
        let cdj = self.client_data("webauthn.get", challenge);
        let signed = [auth.clone(), sha(&B64.decode(&cdj).unwrap())].concat();
        let sig: Signature = self.key.sign(&signed);
        json!({ "credentialId": self.credential_id, "authenticatorData": B64.encode(&auth), "clientDataJSON": cdj, "signature": B64.encode(sig.to_der().as_bytes()) })
    }

    /// This passkey as a human key in the trust log.
    pub fn trust_key(&self, principal: &str) -> Value {
        let p = self.key.verifying_key().to_encoded_point(false);
        let jwk = json!({ "kty": "EC", "crv": "P-256", "x": B64.encode(p.x().unwrap()), "y": B64.encode(p.y().unwrap()) });
        json!({ "keyId": format!("webauthn:{}", self.credential_id), "principal": principal, "kind": "human", "presence": "required",
                "webauthn": { "credentialId": self.credential_id, "alg": -7, "jwk": jwk, "rpId": self.rp_id, "origins": [self.origin] } })
    }

    /// A root naming only this passkey, signed by it.
    pub fn root(&mut self, principal: &str, dev: bool) -> Value {
        let entry = json!({ "v": 1, "seq": 0, "prev": null, "time": "2026-12-19T00:00:00.000Z", "by": principal, "op": "root", "keys": [self.trust_key(principal)], "policy": shadow_deploy::TrustPolicy::default(), "dev": dev });
        json!({ "entry": entry, "sigs": [self.sign_entry(&entry)] })
    }

    /// A signature over a trust entry, as the trust page asks for one.
    pub fn sign_entry(&mut self, entry: &Value) -> Value {
        let a = self.assert_challenge(&B64.encode(shadow_deploy::webauthn_challenge(entry, "shadowlang-trust")));
        json!({ "keyId": format!("webauthn:{}", self.credential_id), "format": "webauthn", "authenticatorData": a["authenticatorData"], "clientDataJSON": a["clientDataJSON"], "signature": a["signature"] })
    }
}

// ---------- HTTP calls ----------

pub struct Res {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub text: String,
}

impl Res {
    /// The body as JSON (Null when it isn't).
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    pub fn header(&self, k: &str) -> Option<String> {
        self.headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string)
    }

    /// The session cookie a sign-up or sign-in set.
    pub fn cookie(&self) -> Option<String> {
        let c = self.header("set-cookie")?;
        regex::Regex::new(r"shs=([^;]+)").unwrap().captures(&c).map(|m| m[1].to_string())
    }
}

/// A client for one request. "localhost" goes straight to 127.0.0.1, where test Hubs listen:
/// on Windows, trying ::1 first costs each new connection 300 ms (the Happy Eyeballs fallback),
/// enough to run out short-lived codes. The URL, and so the Host header, is unchanged.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .resolve("localhost", std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .build()
        .unwrap()
}

/// One request; `token` goes in as a bearer token. A fresh client each time, so nothing is
/// pooled across a Hub that restarts on the same port.
pub async fn raw(method: &str, url: &str, token: Option<&str>, body: Option<String>, headers: &[(&str, &str)]) -> Res {
    let c = client();
    let mut b = c.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), url);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    if let Some(body) = body {
        b = b.body(body);
    }
    let r = b.send().await.unwrap_or_else(|e| panic!("{method} {url}: {e}"));
    let status = r.status().as_u16();
    let headers = r.headers().clone();
    let text = r.text().await.unwrap_or_default();
    Res { status, headers, text }
}

pub async fn get(url: &str, token: Option<&str>) -> Res {
    raw("GET", url, token, None, &[]).await
}

pub async fn post(url: &str, token: Option<&str>, body: Value) -> Res {
    raw("POST", url, token, Some(body.to_string()), &[]).await
}

/// A call to the Hub's API: (status, JSON body or Null).
pub async fn api(url: &str, token: &str, method: &str, p: &str, body: Option<Value>) -> (u16, Value) {
    let r = raw(method, &format!("{url}{p}"), Some(token), body.map(|b| b.to_string()), &[]).await;
    (r.status, r.json())
}

pub struct SignedUp {
    pub key: FakePasskey,
    pub cookie: String,
    pub token: String,
}

/// Make an account with a passkey, then sign the CLI in with a device code confirmed from the browser session.
pub async fn signup(url: &str, handle: &str) -> SignedUp {
    let key = FakePasskey::new(url);
    let opts = post(&format!("{url}/v1/hub/signup/begin"), None, json!({ "handle": handle })).await.json();
    let r = post(&format!("{url}/v1/hub/signup/finish"), None, json!({ "registration": key.register(&opts) })).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let cookie = r.cookie().expect("a session cookie");
    // The CLI's way in: a device code confirmed from the browser session.
    let d = raw("POST", &format!("{url}/v1/hub/device"), None, None, &[]).await.json();
    let waiting = post(&format!("{url}/v1/hub/device/token"), None, json!({ "deviceCode": d["deviceCode"] })).await;
    assert_eq!(waiting.status, 400);
    assert_eq!(waiting.json()["error"], json!("authorization_pending"));
    let c = format!("shs={cookie}");
    let ok = raw(
        "POST",
        &format!("{url}/v1/hub/device/approve"),
        None,
        Some(json!({ "userCode": d["userCode"] }).to_string()),
        &[("cookie", &c), ("x-shadow-hub-page", "1"), ("origin", url)],
    )
    .await;
    assert_eq!(ok.status, 200, "{}", ok.text);
    let t = post(&format!("{url}/v1/hub/device/token"), None, json!({ "deviceCode": d["deviceCode"] })).await.json();
    let token = t["token"].as_str().unwrap_or_else(|| panic!("no token: {t}")).to_string();
    assert!(token.starts_with("shs_"), "{token}");
    SignedUp { key, cookie, token }
}
