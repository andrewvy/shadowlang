//! The runtime's Crypto.* builtins, called from Shadowlang (C1).
//! The verifiers' own known-answer tests are in shadow-crypto; these check the builtins' types,
//! answers for unknown names, and that fuel follows the work.

use crate::common;

const SRC: &str = r#"
fn t.hex(b: Option<Bytes>): Text { Option.withDefault(Option.map(b, Bytes.hex), "none") }

fn check.sha256(): Bool { t.hex(Crypto.hash("sha256", Bytes.fromText("abc"))) == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" }
fn check.sha3(): Bool { t.hex(Crypto.hash("sha3-256", Bytes.fromText("abc"))) == "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532" }
fn check.sha512Size(): Bool { Option.map(Crypto.hash("sha512", Bytes.fromText("")), Bytes.size) == Some(64) }
fn check.unknownHash(): Bool { Crypto.hash("md5", Bytes.fromText("abc")) == None }
fn check.hmac(): Bool {
  t.hex(Crypto.hmac("sha256", Bytes.fromText("Jefe"), Bytes.fromText("what do ya want for nothing?"))) == "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
}
fn check.pbkdf2(): Bool {
  t.hex(Crypto.pbkdf2("sha256", Bytes.fromText("password"), Bytes.fromText("salt"), 4096, 32)) == "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
    && Crypto.pbkdf2("sha256", Bytes.fromText("p"), Bytes.fromText("s"), 0, 32) == None
}
fn t.pbkdf2(n: Int): Option<Bytes> { Crypto.pbkdf2("sha256", Bytes.fromText("p"), Bytes.fromText("s"), n, 32) }
fn check.unknownHmac(): Bool { Crypto.hmac("sha1", Bytes.fromText("k"), Bytes.fromText("d")) == None }
fn check.equal(): Bool {
  Crypto.equal(Bytes.fromText("tag"), Bytes.fromText("tag")) && !Crypto.equal(Bytes.fromText("tag"), Bytes.fromText("tah")) && !Crypto.equal(Bytes.fromText("tag"), Bytes.fromText("ta"))
}
fn check.schemes(): Bool {
  Crypto.schemes() == ["mldsa44", "mldsa65", "mldsa87", "ed25519+mldsa65", "ed25519", "ecdsa-p256-sha256", "ecdsa-p256-sha256-raw", "rsa-pkcs1-sha256"]
}
fn check.unknownScheme(): Bool {
  !Crypto.verify("ed448", Bytes.fromText("k"), Bytes.fromText("m"), Bytes.fromText("s")) &&
  (match Crypto.checkKey("ed448", Bytes.fromText("k")) { Ok(_) => false, Err(why) => Text.contains(why, "unknown signature scheme") })
}
fn check.badKey(): Bool {
  match Crypto.checkKey("ed25519", Bytes.fromText("short")) { Ok(_) => false, Err(why) => Text.contains(why, "32 bytes") }
}

// RFC 8032 section 7.1, test 2: one-byte message 0x72.
fn t.rfcKey(): Bytes { Option.withDefault(Bytes.fromBase64("PUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw="), Bytes.fromText("")) }
fn t.rfcSig(): Bytes { Option.withDefault(Bytes.fromBase64("kqAJqfDUyrhyDoILX2QlQKKye1QWUD+Ps3YiI+vbadoIWsHkPhWZbkWPNhPQ8R2MOHsurrQwKu6wDSkWErsMAA=="), Bytes.fromText("")) }
fn t.rfcMsg(): Bytes { Option.withDefault(Bytes.fromList([114]), Bytes.fromText("")) }
fn check.ed25519(): Bool {
  Crypto.checkKey("ed25519", t.rfcKey()) == Ok(()) &&
  Crypto.verify("ed25519", t.rfcKey(), t.rfcMsg(), t.rfcSig()) &&
  !Crypto.verify("ed25519", t.rfcKey(), Bytes.fromText("s"), t.rfcSig())
}

fn t.hashMany(n: Int): Int { List.length(List.map(List.range(0, 1), fn(_i: Int) => Crypto.hash("sha256", Bytes.slice(t.big(), 0, n)))) }
fn t.big(): Bytes { Option.withDefault(Bytes.fromList(List.map(List.range(0, 65536), fn(i: Int) => i % 256)), Bytes.fromText("")) }
fn t.verifyWith(scheme: Text): Bool { Crypto.verify(scheme, t.rfcKey(), t.rfcMsg(), t.rfcSig()) }
fn t.random(n: Int): Int / {Random} { Bytes.size(Random.bytes(n)) }
fn t.keyOf(scheme: Text): Bool { match Crypto.checkKey(scheme, t.rfcKey()) { Ok(_) => true, Err(_) => false } }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn crypto_builtins_answer_from_shadowlang() {
    let l = common::load(&[SRC]).await;
    assert_eq!(l.checks("check."), 12);
}

#[tokio::test(flavor = "multi_thread")]
async fn crypto_builtins_charge_fuel_for_their_work() {
    use shadow_runtime::Value;
    let l = common::load(&[SRC]).await;
    // t.big() is a constant, so both runs pay for it alike; the difference is the hashing.
    let small = l.fuel("t.hashMany", vec![Value::Int(64)]);
    let large = l.fuel("t.hashMany", vec![Value::Int(65536)]);
    assert!(large - small >= 1000, "hashing 64 KiB took {large} fuel, 64 bytes {small}");
    // ML-DSA-87 costs more to check than Ed25519, even on a key that doesn't fit.
    let ed = l.fuel("t.verifyWith", vec![Value::text("ed25519")]);
    let pq = l.fuel("t.verifyWith", vec![Value::text("mldsa87")]);
    assert!(pq > ed, "mldsa87 {pq}, ed25519 {ed}");
    // So does checking a key that is a point of a curve, though less.
    let key = l.fuel("t.keyOf", vec![Value::text("ed25519")]);
    let none = l.fuel("t.keyOf", vec![Value::text("mldsa87")]);
    assert!(ed > key && key > none + 50, "ed25519 {ed}, its key {key}, one that is too short for mldsa87 {none}");
    // Random bytes are an effect that waits for nothing, so what they take is counted too.
    let few = l.fuel("t.random", vec![Value::Int(16)]);
    let many = l.fuel("t.random", vec![Value::Int(65536)]);
    assert!(many - few >= 2000, "64 KiB of random bytes took {many}, 16 bytes {few}");
    // PBKDF2's fuel follows the iterations.
    let few = l.fuel("t.pbkdf2", vec![Value::Int(10)]);
    let many = l.fuel("t.pbkdf2", vec![Value::Int(4096)]);
    assert!(many - few >= 8000, "4096 rounds {many}, 10 rounds {few}");
}
