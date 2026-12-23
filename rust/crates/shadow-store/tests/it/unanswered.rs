//! What a person reads when a Hub doesn't answer.

use shadow_store::ObjectStore;
use shadow_store::http::{HttpStore, no_answer};
use std::io::{Read, Write};
use std::net::TcpListener;

fn a_project_at(port: u16) -> HttpStore {
    HttpStore::new(&format!("http://127.0.0.1:{port}/p/ada/notes"), None, false).unwrap()
}

/// Who it is, and why, instead of the call that failed.
#[tokio::test]
async fn it_names_the_hub_and_the_reason() {
    // Nobody listens on a port that was just given back.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let e = a_project_at(port).get("refs/ns/main").await.unwrap_err();
    assert_eq!(e.to_string(), format!("can't reach 127.0.0.1:{port}: nothing answers there"));

    // No name has a part this long, so nobody is asked for it.
    let url = format!("http://{}.example/p/ada/notes", "a".repeat(70));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let e = client.get(&url).send().await.unwrap_err();
    assert_eq!(no_answer(&url, &e), format!("can't reach {}.example: this computer is offline, or there is no such address", "a".repeat(70)));
}

/// While a Hub starts again, what stands before it answers in its place.
#[tokio::test]
async fn a_hub_that_is_away_is_told_from_one_that_refuses() {
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = door.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for call in door.incoming() {
            let mut call = call.unwrap();
            let _ = call.read(&mut [0; 4096]);
            let _ = call.write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 4\r\nconnection: close\r\n\r\nnope");
        }
    });
    let e = a_project_at(port).get("refs/ns/main").await.unwrap_err();
    assert_eq!(e.to_string(), format!("127.0.0.1:{port} isn't up right now (HTTP 502), try again in a moment"));
}
