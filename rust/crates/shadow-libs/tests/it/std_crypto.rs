//! std.Bytes, std.Cbor and std.Crypto (C2), called as a program
//! that pinned std calls them.

use crate::common;

#[tokio::test(flavor = "multi_thread")]
async fn std_builds_with_bytes_cbor_and_crypto() {
    let l = common::load(&["fn check.loaded(): Bool { std.Bytes.base64url(Bytes.fromText(\"f\")) == \"Zg\" }"]).await;
    l.checks("check.");
}

#[tokio::test(flavor = "multi_thread")]
async fn std_tests_pass() {
    // Every std file has its own tests; each passes.
    assert!(common::std_tests().await >= 8);
}
