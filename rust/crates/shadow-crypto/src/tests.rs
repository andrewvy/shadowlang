use super::*;

fn h(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

#[test]
fn hashes_match_published_test_vectors() {
    // FIPS 180-4 and FIPS 202 examples for "abc".
    let abc = b"abc";
    assert_eq!(hash("sha256", abc).unwrap(), h("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    assert_eq!(hash("sha384", abc).unwrap(), h("cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"));
    assert_eq!(
        hash("sha512", abc).unwrap(),
        h("ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f")
    );
    assert_eq!(hash("sha3-256", abc).unwrap(), h("3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"));
    assert_eq!(
        hash("sha3-512", abc).unwrap(),
        h("b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0")
    );
    assert_eq!(hash("md5", abc), None);
    for a in HASHES {
        assert_eq!(hash(a, b"").unwrap().len(), hash_len(a).unwrap());
    }
}

#[test]
fn hmac_matches_rfc_4231() {
    // RFC 4231 test case 2: key "Jefe", data "what do ya want for nothing?".
    let (k, d) = (b"Jefe", b"what do ya want for nothing?");
    assert_eq!(hmac("sha256", k, d).unwrap(), h("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"));
    assert_eq!(hmac("sha384", k, d).unwrap(), h("af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e8e2240ca5e69e2c78b3239ecfab21649"));
    assert_eq!(
        hmac("sha512", k, d).unwrap(),
        h("164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea2505549758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737")
    );
    // RFC 4231 test case 6: a key longer than the block size is hashed first.
    let long = [0xaau8; 131];
    assert_eq!(
        hmac("sha256", &long, b"Test Using Larger Than Block-Size Key - Hash Key First").unwrap(),
        h("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54")
    );
    assert!(hmac("sha3-256", k, d).is_some_and(|t| t.len() == 32));
    assert_eq!(hmac("md5", k, d), None);
}

#[test]
fn equal_is_byte_equality() {
    assert!(equal(b"", b""));
    assert!(equal(b"abc", b"abc"));
    assert!(!equal(b"abc", b"abd"));
    assert!(!equal(b"abc", b"ab"));
}

#[test]
fn every_scheme_is_listed_once_post_quantum_first() {
    let names: Vec<_> = SCHEMES.iter().map(|s| s.name).collect();
    assert_eq!(names, ["mldsa44", "mldsa65", "mldsa87", "ed25519+mldsa65", "ed25519", "ecdsa-p256-sha256", "ecdsa-p256-sha256-raw", "rsa-pkcs1-sha256"]);
    let first_classical = SCHEMES.iter().position(|s| !s.post_quantum).unwrap();
    assert!(SCHEMES[first_classical..].iter().all(|s| !s.post_quantum));
    assert_eq!(scheme_by_cose(-7).unwrap().name, ECDSA_P256_SHA256);
    assert_eq!(scheme_by_cose(-50).unwrap().name, MLDSA87);
    assert_eq!(scheme_by_cose(-1), None);
}

#[test]
fn unknown_schemes_never_verify_and_say_why() {
    assert!(!verify("ed448", &[0; 57], b"m", &[0; 114]));
    assert!(check_key("ed448", &[0; 57]).unwrap_err().contains("unknown signature scheme"));
}

#[test]
fn check_key_explains_bad_keys() {
    assert!(check_key("ed25519", &[1; 31]).unwrap_err().contains("32 bytes"));
    // The identity point encodes as 1 followed by zeros: small order.
    let mut ident = [0u8; 32];
    ident[0] = 1;
    assert!(check_key("ed25519", &ident).unwrap_err().contains("small-order"));
    assert!(check_key("ecdsa-p256-sha256", &[4; 65]).unwrap_err().contains("not a point"));
    assert!(check_key("mldsa65", &[0; 1312]).unwrap_err().contains("1952"));
    assert!(check_key("rsa-pkcs1-sha256", b"nope").unwrap_err().contains("RSAPublicKey"));
    // A 1024-bit key is refused: n = 2^1023 + 1 (odd), e = 65537.
    let mut n = vec![0u8; 128];
    n[0] = 0x80;
    n[127] = 1;
    let der = rsa_der(&n, &[1, 0, 1]).unwrap();
    assert!(check_key("rsa-pkcs1-sha256", &der).unwrap_err().contains("at least 2048"));
}

#[test]
fn rsa_keys_have_2048_to_8192_bits() {
    let modulus = |bits: usize| {
        let mut n = vec![0u8; bits / 8];
        (n[0], n[bits / 8 - 1]) = (0x80, 1);
        n
    };
    for bits in [2048, 4096, 8192] {
        assert_eq!(check_key("rsa-pkcs1-sha256", &rsa_der(&modulus(bits), &[1, 0, 1]).unwrap()), Ok(()), "{bits}");
    }
    assert!(rsa_der(&modulus(8200), &[1, 0, 1]).unwrap_err().contains("bad RSA key"));
}

#[test]
fn odd_numbers_make_no_rsa_key() {
    let mut n = vec![0xf1; 256];
    // Zeros before a number are not part of it, and take no work.
    let long = |b: &[u8]| [vec![0; 4_000_000], b.to_vec()].concat();
    assert_eq!(rsa_der(&long(&n), &long(&[1, 0, 1])), rsa_der(&n, &[1, 0, 1]));
    assert!(rsa_der(&n, &[3]).is_ok());
    for (what, e) in [("none", &[][..]), ("zero", &[0]), ("one", &[1]), ("even", &[1, 0, 0]), ("too long", &[1; 9]), ("longer than the modulus", &[1; 300])] {
        assert!(rsa_der(&n, e).unwrap_err().contains("bad RSA key"), "{what}");
    }
    for (what, n) in [("none", &[][..]), ("zero", &[0, 0]), ("one", &[1]), ("the exponent", &[1, 0, 1])] {
        assert!(rsa_der(n, &[1, 0, 1]).unwrap_err().contains("bad RSA key"), "{what}");
    }
    n[255] = 0xf0;
    assert!(rsa_der(&n, &[1, 0, 1]).unwrap_err().contains("bad RSA key"));
}

#[test]
fn ed25519_signs_and_verifies_with_a_fixed_key() {
    use ed25519_dalek::Signer;
    let sk = ed25519_dalek::SigningKey::from_bytes(&[3u8; 32]);
    let pk = sk.verifying_key().to_bytes();
    let sig = sk.sign(b"hello").to_bytes();
    assert!(check_key("ed25519", &pk).is_ok());
    assert!(verify("ed25519", &pk, b"hello", &sig));
    assert!(!verify("ed25519", &pk, b"hellp", &sig));
    assert!(!verify("ed25519", &pk, b"hello", &sig[..63]));
}

#[test]
fn the_hybrid_needs_both_parts_and_its_parts_dont_pass_alone() {
    use ed25519_dalek::Signer;
    let ed = ed25519_dalek::SigningKey::from_bytes(&[4u8; 32]);
    let seed = [5u8; 32];
    let pq = mldsa::public_key(mldsa::Level::L65, &seed);
    let key = [ed.verifying_key().to_bytes().to_vec(), pq.clone()].concat();
    assert!(check_key(ED25519_MLDSA65, &key).is_ok());
    let m = [HYBRID_PREFIX, b"release 1".as_slice()].concat();
    let ed_sig = ed.sign(&m).to_bytes().to_vec();
    let pq_sig = mldsa::sign(mldsa::Level::L65, &seed, &m, b"").unwrap();
    let sig = [ed_sig.clone(), pq_sig.clone()].concat();
    assert!(verify(ED25519_MLDSA65, &key, b"release 1", &sig));
    assert!(!verify(ED25519_MLDSA65, &key, b"release 2", &sig));
    // One part wrong is enough to refuse.
    let other = ed25519_dalek::SigningKey::from_bytes(&[6u8; 32]).sign(&m).to_bytes().to_vec();
    assert!(!verify(ED25519_MLDSA65, &key, b"release 1", &[other, pq_sig.clone()].concat()));
    // A part lifted out is not a signature of the message by that part's key alone.
    assert!(!verify(ED25519, &key[..32], b"release 1", &ed_sig));
    assert!(!verify(MLDSA65, &pq, b"release 1", &pq_sig));
}

#[test]
fn costs_grow_with_the_work() {
    assert!(verify_cost(MLDSA87, 2592, 0) > verify_cost(MLDSA44, 1312, 0));
    assert!(verify_cost(ED25519, 32, 64_000) > verify_cost(ED25519, 32, 0));
    // RSA keys of 2048, 3072, 4096 and 8192 bits as DER, one that is far too long, and what the table says.
    let rsa = [270, 398, 526, 1038].map(|n| verify_cost(RSA_PKCS1_SHA256, n, 0));
    assert_eq!(rsa, [2_920, 6_342, 11_075, 43_113]);
    assert!(verify_cost(RSA_PKCS1_SHA256, 1_000_000, 0) < 2 * rsa[3]);
    assert!((rsa[0] - scheme(RSA_PKCS1_SHA256).unwrap().cost).abs() < 100);
    // A point that comes as one coordinate takes longer to read than one that comes as two.
    assert!(check_key_cost(ECDSA_P256_SHA256, 33) > 10 * check_key_cost(ECDSA_P256_SHA256, 65));
    assert_eq!(hash_cost("sha256", 0), 1);
    assert_eq!(["sha256", "sha384", "sha512", "sha3-256", "sha3-512"].map(|a| hash_cost(a, 640)), [11, 24, 24, 30, 54]);
    assert_eq!(["sha256", "sha512", "sha3-512"].map(|a| pbkdf2_cost(a, 8, 8, 1_000, 32)), [2_002, 8_008, 12_012]);
}

/// What a step of each scheme and hash takes on your machine, which should be near 64 ns for all of
/// them (run by hand, since times differ between machines):
///
/// cargo test --release -p shadow-crypto what_a_step_covers -- --ignored --nocapture
#[test]
#[ignore]
fn what_a_step_covers() {
    use ed25519_dalek::Signer as _;
    use std::hint::black_box;
    use std::time::Instant;
    fn time(what: &str, steps: i64, f: impl Fn()) {
        let of = |n: u32| {
            let t = Instant::now();
            (0..n).for_each(|_| f());
            t.elapsed().as_nanos() as f64 / f64::from(n)
        };
        let n = (20_000_000. / of(1).max(of(1))).clamp(3., 100_000.) as u32;
        let ns = (0..3).map(|_| of(n)).fold(f64::MAX, f64::min);
        println!("{what:28} {steps:8} steps {:10.2} us {:7.0} ns a step", ns / 1000., ns / steps as f64);
    }
    let checks = |scheme: &str, key: &[u8], m: &[u8], sig: &[u8], good: bool| {
        time(&format!("{scheme} {}", key.len()), verify_cost(scheme, key.len(), m.len()), || assert_eq!(verify(scheme, black_box(key), m, sig), good));
        time(&format!("  its key, {}", key.len()), check_key_cost(scheme, key.len()), || assert!(check_key(scheme, black_box(key)).is_ok()));
    };
    let m = b"release 1".as_slice();
    let ed = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    checks(ED25519, ed.verifying_key().as_bytes(), m, &ed.sign(m).to_bytes(), true);
    let ec = p256::ecdsa::SigningKey::from_slice(&[7; 32]).unwrap();
    let sig: p256::ecdsa::Signature = ec.sign(m);
    for short in [false, true] {
        checks(ECDSA_P256_SHA256, ec.verifying_key().to_encoded_point(short).as_bytes(), m, sig.to_der().as_bytes(), true);
    }
    for (name, level) in [(MLDSA44, mldsa::Level::L44), (MLDSA65, mldsa::Level::L65), (MLDSA87, mldsa::Level::L87)] {
        checks(name, &mldsa::public_key(level, &[9; 32]), m, &mldsa::sign(level, &[9; 32], m, b"").unwrap(), true);
    }
    let both = [HYBRID_PREFIX, m].concat();
    let key = [ed.verifying_key().to_bytes().to_vec(), mldsa::public_key(mldsa::Level::L65, &[9; 32])].concat();
    let sig = [ed.sign(&both).to_bytes().to_vec(), mldsa::sign(mldsa::Level::L65, &[9; 32], &both, b"").unwrap()].concat();
    checks(ED25519_MLDSA65, &key, m, &sig, true);
    for bytes in [256, 384, 512, 1024] {
        // Any odd number is as much work as the product of two primes, and a wrong signature as a right one.
        let key = rsa_der(&vec![0xf1; bytes], &[1, 0, 1]).unwrap();
        checks(RSA_PKCS1_SHA256, &key, m, &vec![0x11; bytes], false);
    }
    for alg in HASHES {
        for n in [0, 200, 64_000] {
            time(&format!("{alg} of {n} bytes"), hash_cost(alg, n), || drop(black_box(hash(alg, &vec![7; n]))));
        }
        time(&format!("pbkdf2 with {alg}"), pbkdf2_cost(alg, 8, 8, 1_000, 32), || drop(black_box(pbkdf2(alg, b"password", b"saltsalt", 1_000, 32))));
    }
}

#[test]
fn pbkdf2_matches_published_vectors() {
    // PBKDF2-HMAC-SHA256 for "password" and "salt" (the RFC 6070 inputs), as RFC 7914 and others list them.
    let (p, s) = (b"password", b"salt");
    assert_eq!(pbkdf2("sha256", p, s, 1, 32).unwrap(), h("120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"));
    assert_eq!(pbkdf2("sha256", p, s, 2, 32).unwrap(), h("ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"));
    assert_eq!(pbkdf2("sha256", p, s, 4096, 32).unwrap(), h("c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"));
    // RFC 7914 section 11: PBKDF2-HMAC-SHA256 ("passwd", "salt", 1, 64).
    assert_eq!(
        pbkdf2("sha256", b"passwd", s, 1, 64).unwrap(),
        h("55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783")
    );
    assert_eq!(pbkdf2("md5", p, s, 1, 32), None);
    assert_eq!(pbkdf2("sha256", p, s, 0, 32), None);
    assert_eq!(pbkdf2("sha256", p, s, 1, 0), None);
    assert_eq!(pbkdf2("sha256", p, s, PBKDF2_MAX_ITERATIONS + 1, 32), None);
    assert!(pbkdf2_cost("sha256", 8, 4, 4096, 32) > 8000);
}
