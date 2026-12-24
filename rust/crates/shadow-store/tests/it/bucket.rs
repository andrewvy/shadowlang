//! The bucket client: recorded SigV4 vectors (frozen in rust/corpus/sigv4.json),
//! and a fake bucket (shadow-codestore/tests/common/s3.rs) that checks every signature itself.

use crate::s3;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, Response, body::Incoming, service::service_fn};
use s3::{FakeBucket, FakeOptions, fake_bucket_with};
use serde_json::Value;
use shadow_store::bucket::{BucketOptions, BucketStore, Flavor};
use shadow_store::check::check_store;
use shadow_store::sigv4::{self, Credentials};
use shadow_store::{DirStore, MemoryStore, ObjectStore};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use url::Url;

fn rust_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn sigv4_matches_the_reference_vectors() {
    let text = std::fs::read_to_string(rust_dir().join("corpus/sigv4.json")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let cred = &v["credentials"];
    for c in v["cases"].as_array().unwrap() {
        let credentials = Credentials {
            access_key_id: cred["accessKeyId"].as_str().unwrap().into(),
            secret_access_key: cred["secretAccessKey"].as_str().unwrap().into(),
            session_token: c.get("session").and_then(Value::as_str).map(str::to_string),
        };
        let headers: Vec<(String, String)> = c["headers"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().into())).collect();
        let url = Url::parse(c["url"].as_str().unwrap()).unwrap();
        let date = c["date"].as_str().unwrap();
        // 2026-12-19T08:09:10.123Z
        let unix = 1_797_667_750;
        assert!(date.starts_with("2026-12-19T08:09:10"));
        let got = sigv4::sign(&sigv4::SignInput {
            method: c["method"].as_str().unwrap(),
            url: &url,
            headers: &headers,
            payload_hash: c["payloadHash"].as_str().unwrap(),
            region: c["region"].as_str().unwrap(),
            service: "s3",
            credentials: &credentials,
            unix_secs: unix,
        });
        let want: std::collections::BTreeMap<String, String> =
            c["signed"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().into())).collect();
        assert_eq!(got, want, "{}", c["url"]);
    }
    for e in v["uriEncode"].as_array().unwrap() {
        let s = e[0].as_str().unwrap();
        assert_eq!(sigv4::uri_encode(s, false), e[1].as_str().unwrap());
        assert_eq!(sigv4::uri_encode(s, true), e[2].as_str().unwrap());
    }
}

fn options(endpoint: &str) -> BucketOptions {
    BucketOptions {
        endpoint: endpoint.into(),
        bucket: "test-bucket".into(),
        prefix: String::new(),
        region: "us-east-1".into(),
        flavor: Flavor::S3,
        virtual_host: false,
        credentials: Credentials { access_key_id: s3::FAKE_KEY_ID.into(), secret_access_key: s3::FAKE_SECRET.into(), session_token: None },
        retries: 4,
        reach: None,
    }
}

fn store(f: &FakeBucket, flavor: Flavor, prefix: &str) -> BucketStore {
    BucketStore::new(BucketOptions { flavor, prefix: prefix.into(), ..options(&f.url) }).unwrap()
}

#[tokio::test]
async fn bucket_passes_the_store_check() {
    for (name, flavor) in [("s3", Flavor::S3), ("gcs", Flavor::Gcs)] {
        let f = fake_bucket_with(FakeOptions { gcs: flavor == Flavor::Gcs, page_size: Some(2) }).await;
        let s = store(&f, flavor, "pre/fix");
        let steps = check_store(&s, 8, true).await;
        for st in &steps {
            assert!(st.ok, "{name}: {}: {:?}", st.step, st.detail);
        }
        // Keys with characters SigV4 must encode, and paged listing (page size 2).
        for k in ["refs/env/human:you", "a b/c+d", "ünï/😀", "x/y!'()*"] {
            assert!(s.put_if_absent(k, "{}").await.unwrap(), "{k}");
            assert_eq!(s.get(k).await.unwrap().unwrap().body, "{}");
        }
        let keys = s.list("").await.unwrap();
        assert_eq!(keys, vec!["a b/c+d", "refs/env/human:you", "x/y!'()*", "ünï/😀"]);
        f.close().await;
    }
}

/// A key is never the way to an object that is outside of the prefix, or to one with another key.
#[tokio::test]
async fn a_key_stays_under_the_prefix() {
    for flavor in [Flavor::S3, Flavor::Gcs] {
        let f = fake_bucket_with(FakeOptions { gcs: flavor == Flavor::Gcs, page_size: None }).await;
        let (s, beside) = (store(&f, flavor, "ours"), store(&f, flavor, "theirs"));
        assert!(s.put_if_absent("refs/env/prod", "p").await.unwrap() && beside.put_if_absent("k", "theirs").await.unwrap());
        for key in ["../theirs/k", "refs/../../theirs/k", "/../theirs/k", "refs/./env/prod", "refs/x/../env/prod", "refs//env/prod", "."] {
            assert!(s.get(key).await.unwrap().is_none() && s.get_bytes(key).await.unwrap().is_none(), "{key}");
            assert!(s.put_if_absent(key, "x").await.is_err() && s.put_if_match(key, "x", None).await.is_err(), "{key}");
            assert!(!s.delete(key).await.unwrap(), "{key}");
        }
        assert_eq!((s.list("").await.unwrap(), beside.get("k").await.unwrap().unwrap().body), (vec!["refs/env/prod".into()], "theirs".into()));
        f.close().await;
    }
}

#[tokio::test]
async fn retries_and_lost_responses() {
    let f = fake_bucket_with(FakeOptions::default()).await;
    let s = store(&f, Flavor::S3, "");
    // Two 500s, then success: retried.
    f.fail_next(500, 2);
    assert!(s.put_if_absent("k1", "v").await.unwrap());
    // The write lands but its response is lost; the retry sees 412 and then our own body.
    f.lose_next_response(1);
    assert!(s.put_if_absent("k2", "mine").await.unwrap());
    assert_eq!(s.get("k2").await.unwrap().unwrap().body, "mine");
    // The same where the retry comes while the bucket still has the first one in hand (409).
    f.lose_next_response_then(409);
    assert!(s.put_if_absent("k3", "mine").await.unwrap());
    let tag = s.get("k3").await.unwrap().unwrap().etag;
    f.lose_next_response_then(409);
    assert!(s.put_if_match("k3", "newer", Some(&tag)).await.unwrap().is_some());
    // 403 is not retried and says the credentials were refused.
    f.fail_next(403, 1);
    let err = s.get("k1").await.unwrap_err();
    assert!(err.to_string().contains("HTTP 403") || err.to_string().contains("refused"), "{err}");
    f.close().await;
}

/// A server that gives every request this answer, where it is, and how often it was asked.
async fn answering(status: u16, location: Option<String>) -> (String, Arc<AtomicUsize>) {
    answering_with(status, location, Bytes::from("inside")).await
}

async fn answering_with(status: u16, location: Option<String>, body: Bytes) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (count, location, body) = (count.clone(), location.clone(), body.clone());
            let answer = service_fn(move |_: Request<Incoming>| {
                count.fetch_add(1, Ordering::SeqCst);
                let answer = Response::builder().status(status).header("etag", "\"t\"");
                let answer = location.iter().fold(answer, |a, to| a.header("location", to));
                std::future::ready(answer.body(Full::new(body.clone())))
            });
            tokio::spawn(hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(stream), answer));
        }
    });
    (url, asked)
}

#[tokio::test]
async fn a_bucket_that_sends_elsewhere_is_not_followed() {
    let (elsewhere, asked) = answering(200, None).await;
    for status in [301, 302, 303, 307, 308] {
        let (url, _) = answering(status, Some(format!("{elsewhere}/x"))).await;
        let s = BucketStore::new(options(&url)).unwrap();
        for e in [
            s.get("k").await.map(|_| ()).unwrap_err(),
            s.get_bytes("k").await.map(|_| ()).unwrap_err(),
            s.list("").await.map(|_| ()).unwrap_err(),
            s.put_if_absent("k", "v").await.map(|_| ()).unwrap_err(),
            s.put_if_match("k", "v", Some("t")).await.map(|_| ()).unwrap_err(),
            s.delete("k").await.map(|_| ()).unwrap_err(),
        ] {
            assert!(e.to_string().contains(&format!("HTTP {status}")), "{e}");
        }
    }
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_bucket_is_reached_only_where_it_may_be() {
    let (url, asked) = answering(200, None).await;
    let named = url.replace("127.0.0.1", "localhost");
    let to = |endpoint: &str, reach: fn(IpAddr) -> bool| BucketStore::new(BucketOptions { reach: Some(reach), retries: 1, ..options(endpoint) });
    // An address says where it is, and a name says so when it is looked up.
    for literal in [&url, "https://10.1.2.3", "https://[::1]:9000"] {
        let e = to(literal, |_| false).err().unwrap();
        assert!(e.to_string().contains("is not at an address that this store may reach"), "{literal}: {e}");
    }
    let e = to(&named, |_| false).unwrap().get("k").await.unwrap_err();
    assert!(e.to_string().contains("localhost is not at an address that this store may reach"), "{e}");
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    for endpoint in [&url, &named] {
        assert_eq!(to(endpoint, |ip| ip.is_loopback()).unwrap().get("k").await.unwrap().unwrap().body, "inside");
    }
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_list_that_never_ends_is_given_up() {
    let key = "k".repeat(16 << 20);
    let page = format!("<R><IsTruncated>true</IsTruncated><NextContinuationToken>t</NextContinuationToken><Key>{key}</Key></R>");
    let (url, asked) = answering_with(200, None, page.into()).await;
    let s = BucketStore::new(BucketOptions { reach: Some(|_| true), ..options(&url) }).unwrap();
    let e = s.list("").await.unwrap_err();
    assert!(e.to_string().contains("the bucket's keys take more than"), "{e}");
    assert_eq!(asked.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn binary_objects_round_trip() {
    let body: Vec<u8> = (0..=255u8).collect();
    for (name, flavor) in [("s3", Flavor::S3), ("gcs", Flavor::Gcs)] {
        let f = fake_bucket_with(FakeOptions { gcs: flavor == Flavor::Gcs, page_size: None }).await;
        let s = store(&f, flavor, "p");
        assert!(s.put_bytes_if_absent("packs/a", &body).await.unwrap(), "{name}");
        assert!(!s.put_bytes_if_absent("packs/a", b"other").await.unwrap(), "{name}: create-only");
        assert_eq!(s.get_bytes("packs/a").await.unwrap().as_deref(), Some(&body[..]), "{name}");
        assert_eq!(s.get_bytes("packs/none").await.unwrap(), None);
        assert!(s.get("packs/a").await.is_err(), "{name}: not text");
        f.close().await;
    }
    let m = MemoryStore::new();
    let dir = std::env::temp_dir().join(format!("shadow-dirstore-bytes-{}", std::process::id()));
    let d = DirStore::open(&dir).unwrap();
    for s in [&m as &dyn ObjectStore, &d] {
        assert!(s.put_bytes_if_absent("packs/a", &body).await.unwrap());
        assert!(!s.put_bytes_if_absent("packs/a", b"other").await.unwrap());
        assert_eq!(s.get_bytes("packs/a").await.unwrap().as_deref(), Some(&body[..]));
        assert_eq!(s.get_bytes("packs/none").await.unwrap(), None);
        // Text objects read as bytes too.
        s.put_if_absent("defs/t", "text").await.unwrap();
        assert_eq!(s.get_bytes("defs/t").await.unwrap().as_deref(), Some(&b"text"[..]));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn put_many_writes_in_parallel_in_order() {
    let f = fake_bucket_with(FakeOptions::default()).await;
    let s = store(&f, Flavor::S3, "p");
    assert!(s.put_if_absent("defs/k3", "already").await.unwrap());
    f.set_latency(20);
    let items: Vec<(String, String)> = (0..64).map(|i| (format!("defs/k{i}"), format!("body {i}"))).collect();
    let written = s.put_many(&items).await.unwrap();
    // In order: everything new was written, and k3 was there already.
    assert_eq!(written, (0..64).map(|i| i != 3).collect::<Vec<_>>());
    assert_eq!(s.get("defs/k5").await.unwrap().unwrap().body, "body 5");
    assert_eq!(s.get("defs/k3").await.unwrap().unwrap().body, "already");
    let most = f.max_in_flight();
    assert!(most > 1 && most <= shadow_store::PUT_MANY_IN_FLIGHT, "{most} in flight at once");
    // An error fails the batch.
    f.set_latency(0);
    f.fail_next(403, 1);
    let items: Vec<(String, String)> = (0..4).map(|i| (format!("defs/m{i}"), "x".to_string())).collect();
    assert!(s.put_many(&items).await.is_err());
    f.close().await;
}

#[tokio::test]
async fn memory_and_directory_stores_pass_the_store_check() {
    let m = MemoryStore::new();
    assert!(check_store(&m, 8, true).await.iter().all(|s| s.ok));
    let dir = std::env::temp_dir().join(format!("shadow-dirstore-{}", std::process::id()));
    let d = DirStore::open(&dir).unwrap();
    let steps = check_store(&d, 8, true).await;
    std::fs::remove_dir_all(&dir).ok();
    for st in steps {
        assert!(st.ok, "{}: {:?}", st.step, st.detail);
    }
}
