//! Config.get(name): settings the operator gave the server, through the granted Config effect.

use crate::web;

use shadow_runtime::handlers::config_from;

const APP: &str = r#"
fn setting(name: Text): Text / {Config} { Option.withDefault(Config.get(name), "(unset)") }

test configIsEmptyInTests { Config.get("signups") == None }
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn config_get_answers_the_servers_settings() {
    let vars = vec![
        ("SHADOW_CONFIG_signups".to_string(), "open".to_string()),
        ("SHADOW_CONFIG_rpName".to_string(), "from env".to_string()),
        ("PATH".to_string(), "x".to_string()),
    ];
    let config = config_from(vars, &["rpName=Shadow Hub".to_string(), "publicUrl=https://hub.example".to_string()]).unwrap();
    let opts = shadow_server::ServeOptions { config, ..web::local() };
    let (srv, _dir) = web::serve_app_granting(APP, &[("GET /setting/:name", "setting")], &["Config"], opts).await;
    let base = format!("http://{}", srv.addr);
    let get = |n: &str| reqwest::get(format!("{base}/setting/{n}"));
    assert_eq!(get("signups").await.unwrap().text().await.unwrap(), "open");
    // A flag wins over the variable of the same name.
    assert_eq!(get("rpName").await.unwrap().text().await.unwrap(), "Shadow Hub");
    assert_eq!(get("publicUrl").await.unwrap().text().await.unwrap(), "https://hub.example");
    assert_eq!(get("PATH").await.unwrap().text().await.unwrap(), "(unset)");
    assert_eq!(get("nothing").await.unwrap().text().await.unwrap(), "(unset)");
    // A name that could never be set is the handler's error.
    assert_eq!(get("a%20b").await.unwrap().status().as_u16(), 500);
    srv.stop().await;
}

#[test]
fn config_flags_are_checked() {
    assert!(config_from(vec![], &["novalue".to_string()]).is_err());
    assert!(config_from(vec![], &["bad name=1".to_string()]).is_err());
    let c = config_from(vec![("SHADOW_CONFIG_bad name".to_string(), "1".to_string())], &["a=b=c".to_string()]).unwrap();
    assert_eq!(c.get("a").map(String::as_str), Some("b=c"));
    assert_eq!(c.len(), 1);
}
