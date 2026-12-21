//! `shadow serve` and `hub serve` listen on `::` by default; on a machine without IPv6 that
//! fails, and they fall back to 0.0.0.0 (seen on an IPv4-only host: os error 97).
use shadow_server::server::{bind_listener, bind_with_fallback, no_ipv6};
use std::io::{Error, ErrorKind};
use std::sync::Mutex;

fn no_family() -> Error {
    Error::from_raw_os_error(if cfg!(windows) {
        10047
    } else if cfg!(target_os = "linux") {
        97
    } else {
        47
    })
}

#[tokio::test]
async fn falls_back_to_ipv4_when_ipv6_is_missing() {
    let tried = Mutex::new(vec![]);
    let r = bind_with_fallback("::", 10000, |h, p| {
        tried.lock().unwrap().push(format!("{h}:{p}"));
        async move { if h == "::" { Err(no_family()) } else { Ok(h) } }
    })
    .await
    .unwrap();
    assert_eq!(r, "0.0.0.0");
    assert_eq!(*tried.lock().unwrap(), vec![":::10000", "0.0.0.0:10000"]);
}

#[tokio::test]
async fn other_hosts_and_other_errors_are_not_retried() {
    let tried = Mutex::new(0);
    let r: std::io::Result<String> = bind_with_fallback("127.0.0.1", 1, |_, _| {
        *tried.lock().unwrap() += 1;
        async { Err(no_family()) }
    })
    .await;
    assert!(r.is_err());
    let r: std::io::Result<String> = bind_with_fallback("::", 1, |_, _| {
        *tried.lock().unwrap() += 1;
        async { Err(Error::new(ErrorKind::AddrInUse, "in use")) }
    })
    .await;
    assert_eq!(r.unwrap_err().kind(), ErrorKind::AddrInUse);
    assert_eq!(*tried.lock().unwrap(), 2);
    assert!(no_ipv6(&no_family()));
}

#[tokio::test]
async fn binds_for_real() {
    // Loopback only: a test that listens on every interface (`::`, 0.0.0.0) makes Windows
    // ask to allow each freshly built test binary through its firewall. The `::` fallback
    // itself is covered above with a fake binder.
    let l = bind_listener("127.0.0.1", 0).await.unwrap();
    assert!(l.local_addr().unwrap().ip().is_loopback());
}
