//! Text.chars is a builtin, like the other Text functions (std 0.3.0 no longer repeats it).

use crate::web;

use shadow_server::Server;

const APP: &str = r#"
fn letters(t: Text): List<Text> { Text.chars(t) }

fn letterCount(t: Text): Int { List.length(Text.chars(t)) }
"#;

const ROUTES: &[(&str, &str)] = &[("GET /letters/:t", "letters"), ("GET /count/:t", "letterCount")];

async fn setup() -> (Server, tempfile::TempDir) {
    web::serve_app(APP, ROUTES, web::local()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_chars_is_a_builtin() {
    let (srv, _dir) = setup().await;
    let base = format!("http://{}", srv.addr);
    // Characters, as Text.length counts them: an emoji is one, not two halves.
    let v: serde_json::Value = reqwest::get(format!("{base}/letters/h%C3%A9%F0%9F%98%80")).await.unwrap().text().await.unwrap().parse().unwrap();
    assert_eq!(v, serde_json::json!(["h", "é", "😀"]));
    let v: serde_json::Value = reqwest::get(format!("{base}/count/abc")).await.unwrap().text().await.unwrap().parse().unwrap();
    assert_eq!(v, serde_json::json!(3));
    srv.stop().await;
}
