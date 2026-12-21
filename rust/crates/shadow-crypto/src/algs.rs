//! The signature algorithms Shadowlang knows, in one table.
//!
//! Every key and signature names its algorithm, and code asks this table about
//! it: whether it is post-quantum, its COSE number for passkeys, its OpenSSH key
//! types. A project's trust log says which of these count (shadow-deploy's
//! `AlgPolicy`); adding an algorithm is a row here plus its verifier.
//!
//! These are the names the trust log uses (`ecdsa-p256`, `rsa`). Programs verify
//! with complete scheme names instead (`ecdsa-p256-sha256`, see `crate::schemes`),
//! where the hash and encoding are part of the name.

/// One signature algorithm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SigAlg {
    /// The name the trust policy and `shadow trust show` use.
    pub name: &'static str,
    /// Safe against a quantum computer (ML-DSA, or a hybrid with an ML-DSA part).
    pub post_quantum: bool,
    /// Its COSE algorithm number, when a passkey can use it.
    pub cose: Option<i64>,
    /// OpenSSH key types that sign with it.
    pub ssh: &'static [&'static str],
    /// For a hybrid: its parts, every one of which must verify.
    pub parts: &'static [&'static str],
}

pub const ED25519: &str = "ed25519";
pub const ECDSA_P256: &str = "ecdsa-p256";
pub const RSA: &str = "rsa";
pub const MLDSA44: &str = "mldsa44";
pub const MLDSA65: &str = "mldsa65";
pub const MLDSA87: &str = "mldsa87";
pub const ED25519_MLDSA65: &str = "ed25519+mldsa65";

/// COSE numbers (RFC 9053 and RFC 9964).
pub const COSE_ES256: i64 = -7;
pub const COSE_EDDSA: i64 = -8;
pub const COSE_RS256: i64 = -257;
pub const COSE_MLDSA44: i64 = -48;
pub const COSE_MLDSA65: i64 = -49;
pub const COSE_MLDSA87: i64 = -50;

pub const SIG_ALGS: &[SigAlg] = &[
    SigAlg { name: MLDSA65, post_quantum: true, cose: Some(COSE_MLDSA65), ssh: &[], parts: &[] },
    SigAlg { name: MLDSA44, post_quantum: true, cose: Some(COSE_MLDSA44), ssh: &[], parts: &[] },
    SigAlg { name: ED25519_MLDSA65, post_quantum: true, cose: None, ssh: &[], parts: &[ED25519, MLDSA65] },
    SigAlg { name: ECDSA_P256, post_quantum: false, cose: Some(COSE_ES256), ssh: &["ecdsa-sha2-nistp256", "sk-ecdsa-sha2-nistp256@openssh.com"], parts: &[] },
    SigAlg { name: ED25519, post_quantum: false, cose: Some(COSE_EDDSA), ssh: &["ssh-ed25519", "sk-ssh-ed25519@openssh.com"], parts: &[] },
    SigAlg { name: RSA, post_quantum: false, cose: Some(COSE_RS256), ssh: &["ssh-rsa"], parts: &[] },
];

pub fn sig_alg(name: &str) -> Option<&'static SigAlg> {
    SIG_ALGS.iter().find(|a| a.name == name)
}

pub fn by_cose(n: i64) -> Option<&'static SigAlg> {
    SIG_ALGS.iter().find(|a| a.cose == Some(n))
}

pub fn by_ssh_type(t: &str) -> Option<&'static SigAlg> {
    SIG_ALGS.iter().find(|a| a.ssh.contains(&t))
}

/// Is this name in the table?
pub fn known(name: &str) -> bool {
    sig_alg(name).is_some()
}

pub fn is_post_quantum(name: &str) -> bool {
    sig_alg(name).is_some_and(|a| a.post_quantum)
}

/// COSE numbers a passkey may be made with, post-quantum first: a browser takes
/// the first one its authenticator supports, so ML-DSA wins wherever it can.
/// `allowed` (from the trust policy) narrows the list; None is every passkey algorithm.
pub fn passkey_offer(allowed: Option<&[String]>) -> Vec<i64> {
    // The table's order is the offer's: post-quantum, then ES256 (every authenticator), EdDSA, RS256.
    SIG_ALGS.iter().filter(|a| a.cose.is_some() && allowed.is_none_or(|l| l.iter().any(|x| x == a.name))).filter_map(|a| a.cose).collect()
}

/// Every COSE number this crate can verify.
pub fn passkey_supported(cose: i64) -> bool {
    by_cose(cose).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_answers_by_name_cose_and_ssh_type() {
        assert_eq!(by_cose(-7).unwrap().name, ECDSA_P256);
        assert_eq!(by_cose(-49).unwrap().name, MLDSA65);
        assert_eq!(by_ssh_type("sk-ssh-ed25519@openssh.com").unwrap().name, ED25519);
        assert!(is_post_quantum(ED25519_MLDSA65) && !is_post_quantum(ED25519));
        assert_eq!(passkey_offer(None), vec![-49, -48, -7, -8, -257]);
        assert_eq!(passkey_offer(Some(&["ecdsa-p256".into(), "mldsa44".into()])), vec![-48, -7]);
        for a in SIG_ALGS {
            for p in a.parts {
                assert!(known(p), "{} names an unknown part {p}", a.name);
            }
        }
    }
}
