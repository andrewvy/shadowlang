//! RateLimit.take(key, perMinute, burst): token buckets the server keeps, through the granted
//! RateLimit effect.

use crate::web;

const APP: &str = r#"
fn hello(req: Request): Response / {RateLimit} {
  let key = "ip:" ++ Request.clientIp(req);
  let wait = RateLimit.take(key, 1, 2);
  if wait > 0 { Response.withHeader(Response.text(429, "slow down"), "retry-after", Int.toText(wait)) } else { Response.text(200, "hi") }
}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limits_hold_across_requests() {
    let (srv, _dir) = web::serve_app_granting(APP, &[("GET /hello", "hello")], &["RateLimit"], web::local()).await;
    let url = format!("http://{}/hello", srv.addr);
    let mut got = vec![];
    for _ in 0..3 {
        let r = reqwest::get(&url).await.unwrap();
        got.push((r.status().as_u16(), r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string())));
    }
    assert_eq!(got[0], (200, None));
    assert_eq!(got[1], (200, None));
    // One a minute: the third waits most of a minute.
    let (status, wait) = &got[2];
    assert_eq!(*status, 429);
    let wait: i64 = wait.as_deref().unwrap().parse().unwrap();
    assert!((55..=60).contains(&wait), "{wait}");
    srv.stop().await;
}
