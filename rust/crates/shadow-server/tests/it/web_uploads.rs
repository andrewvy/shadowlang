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

fn uploads.note(req: Request): Text { "${Text.length(Option.withDefault(Request.form(req, "note"), ""))} and ${List.length(Request.files(req))}" }

// A file that came with no request.
fn uploads.other(req: Request): Text {
  Bytes.hex(Request.fileBytes(req, Upload { field: "file", filename: "a", contentType: "text/plain", size: 3, sha256: "nope" }))
}
"#;

const ROUTES: &[(&str, &str)] =
    &[("POST /show", "uploads.show"), ("POST /all", "uploads.all"), ("POST /note", "uploads.note"), ("POST /other", "uploads.other")];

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

/// All of a form's body may be text. One that can't be read is refused with the reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_form_with_a_file_has_its_texts_whole_or_is_refused() {
    let (srv, _dir) = setup().await;
    let post = async |content_type: &str, body: String| {
        let r = reqwest::Client::new().post(format!("http://{}/note", srv.addr)).header("content-type", content_type).body(body).send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    let form = "multipart/form-data; boundary=edge";
    let file = "--edge\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\none\r\n";
    let note = |t: &str| format!("--edge\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\n{t}\r\n");
    let long = note(&"a".repeat(3_000_000));
    assert_eq!(post(form, format!("{long}{file}--edge--")).await, (200, "3000000 and 1".into()));
    assert_eq!(post(form, format!("{}--edge--", file.repeat(1000))).await, (200, "0 and 1000".into()));

    let refused = |why: &str| (400, serde_json::json!({ "error": { "code": "bad_request", "message": why } }).to_string());
    assert_eq!(post(form, format!("{}--edge--", file.repeat(1001))).await, refused("the form has more than 1000 fields and files"));
    assert_eq!(post(form, long).await, refused("the form ends before its last boundary"));
    assert_eq!(post("multipart/form-data", format!("{file}--edge--")).await, refused("the form's content type names no boundary"));
    srv.stop().await;
}
