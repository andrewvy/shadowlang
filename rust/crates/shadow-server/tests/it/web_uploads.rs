//! What a handler reads of the files uploaded with a request: Request.file and Request.fileBytes.

use crate::web;

use shadow_server::Server;

const APP: &str = r#"
fn uploads.show(req: Request): Response {
  let Some(file) = Request.file(req, "file") else { Response.badRequest("attach a file") };
  let bytes = Request.fileBytes(req, file);
  let text = match Bytes.toText(bytes) { Some(t) => t, None => "not text" };
  Response.text(200, "${file.filename} ${file.size} ${Bytes.size(bytes)} ${text}")
}

// Every file of the request, also those that share a field.
fn uploads.all(req: Request): List<Text> {
  List.map(Request.files(req), fn(f: Upload) => "${f.field}=${Bytes.hex(Request.fileBytes(req, f))}")
}

// A file that came with no request.
fn uploads.other(req: Request): Text {
  Bytes.hex(Request.fileBytes(req, Upload { field: "file", filename: "a", contentType: "text/plain", size: 3, sha256: "nope" }))
}
"#;

const ROUTES: &[(&str, &str)] = &[("POST /show", "uploads.show"), ("POST /all", "uploads.all"), ("POST /other", "uploads.other")];

async fn setup() -> (Server, tempfile::TempDir) {
    web::serve_app(APP, ROUTES, web::local()).await
}

/// A multipart form with these files: field, file name, contents.
async fn send(url: String, files: &[(&str, &str, &[u8])]) -> (u16, String) {
    let mut body = Vec::new();
    for (field, name, contents) in files {
        body.extend_from_slice(
            format!("--edge\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{name}\"\r\nContent-Type: text/csv\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(contents);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--edge--\r\n");
    let r = reqwest::Client::new().post(url).header("content-type", "multipart/form-data; boundary=edge").body(body).send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handler_reads_an_uploaded_file() {
    let (srv, _dir) = setup().await;
    let base = format!("http://{}", srv.addr);
    // Its line ends stay as they came.
    assert_eq!(send(format!("{base}/show"), &[("file", "a.csv", "sku,né\r\n1,2\r\n".as_bytes())]).await, (200, "a.csv 14 14 sku,né\r\n1,2\r\n".into()));
    // Bytes that are no text come whole, and an empty file is a file.
    assert_eq!(send(format!("{base}/show"), &[("file", "a.bin", &[0xff, 0, 0xfe])]).await, (200, "a.bin 3 3 not text".into()));
    assert_eq!(send(format!("{base}/show"), &[("file", "a.csv", b"")]).await, (200, "a.csv 0 0 ".into()));
    // No file in that field.
    assert_eq!(send(format!("{base}/show"), &[("other", "a.csv", b"x")]).await.0, 400);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_file_of_a_request_can_be_read_and_no_other() {
    let (srv, _dir) = setup().await;
    let base = format!("http://{}", srv.addr);
    let (status, body) = send(format!("{base}/all"), &[("f", "a", b"one"), ("f", "b", b"two"), ("g", "c", b"one")]).await;
    assert_eq!((status, body.parse::<serde_json::Value>().unwrap()), (200, serde_json::json!(["f=6f6e65", "f=74776f", "g=6f6e65"])));
    assert_eq!(send(format!("{base}/other"), &[("file", "a", b"one")]).await.0, 500);
    srv.stop().await;
}
