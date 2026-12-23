//! The Net effect and the Bytes integers a wire protocol needs: sockets to declared
//! `tcp://` origins, TLS checked by the runtime (upgraded in place, as Postgres does after
//! an SSLRequest), grants narrowed to one origin, and big-endian integers.

use serde_json::{Value as J, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::ast::{Def, Type};
use shadow_runtime::net::NetSockets;
use shadow_runtime::value::OriginVal;
use shadow_runtime::{CodebaseDefs, Defs, EffectHandler, Runtime, RuntimeOptions, TestHandler, Value, to_json};
use shadow_store::MemoryStore;
use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The test handler, with real sockets for Net.
struct NetHandler {
    test: TestHandler,
    net: NetSockets,
}

impl EffectHandler for NetHandler {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, shadow_runtime::Error> {
        if op.starts_with("Net.") { self.net.perform(op, args) } else { self.test.perform(op, args) }
    }
}

const BYTES: &str = r#"
fn ints(): List<Option<Int>> {
  let b = Bytes.join([Option.withDefault(Bytes.ofInt(-2, 2), Bytes.fromText("")), Option.withDefault(Bytes.ofUint(65535, 2), Bytes.fromText("")), Option.withDefault(Bytes.ofInt(-1, 4), Bytes.fromText("")), Option.withDefault(Bytes.ofUint(9007199254740991, 8), Bytes.fromText(""))]);
  [Bytes.readInt(b, 0, 2), Bytes.readUint(b, 0, 2), Bytes.readUint(b, 2, 2), Bytes.readInt(b, 2, 2), Bytes.readInt(b, 4, 4), Bytes.readUint(b, 4, 4), Bytes.readInt(b, 8, 8), Bytes.readInt(b, 14, 4), Bytes.readInt(b, 0, 3), Bytes.readInt(b, -1, 1)]
}
fn tooBig(): List<Bool> {
  [Bytes.ofInt(128, 1) == None, Bytes.ofInt(-129, 1) == None, Bytes.ofInt(-128, 1) != None, Bytes.ofUint(256, 1) == None, Bytes.ofUint(-1, 4) == None, Bytes.ofInt(1, 3) == None]
}
fn found(): List<Option<Int>> {
  let z = Option.withDefault(Bytes.ofUint(0, 1), Bytes.fromText(""));
  let b = Bytes.join([Bytes.fromText("user"), z, Bytes.fromText("ada"), z]);
  [Bytes.find(b, z, 0), Bytes.find(b, z, 5), Bytes.find(b, Bytes.fromText("zz"), 0)]
}
"#;

fn net_src(port: u16, other: u16) -> String {
    format!(
        r#"
origin echo = "tcp://127.0.0.1:{port}"
origin elsewhere = "tcp://127.0.0.1:{other}"
origin secure = "tcp://localhost:{port}"
origin web = "https://example.com"

fn talk(): Result<Text, Text> / {{Net}} {{
  let s = Net.connect(echo)?;
  Net.send(s, Bytes.fromText("ping"))?;
  let got = Net.recv(s, 100)?;
  Net.close(s);
  Ok(Option.withDefault(Bytes.toText(got), "?"))
}}
fn other(): Result<Text, Text> / {{Net}} {{
  let s = Net.connect(elsewhere)?;
  Ok("connected")
}}
fn webSocket(): Result<Text, Text> / {{Net}} {{
  let s = Net.connect(web)?;
  Ok("connected")
}}
fn afterClose(): Result<Text, Text> / {{Net}} {{
  let s = Net.connect(echo)?;
  Net.close(s);
  Net.send(s, Bytes.fromText("x"))?;
  Ok("sent")
}}
fn tls(): Result<Text, Text> / {{Net}} {{
  let s = Net.connect(secure)?;
  Net.send(s, Bytes.fromText("S?"))?;
  let yes = Net.recv(s, 1)?;
  Net.startTls(s)?;
  Net.send(s, Bytes.fromText("hello over tls"))?;
  let got = Net.recv(s, 100)?;
  Net.close(s);
  Ok("${{Option.withDefault(Bytes.toText(yes), "?")}} ${{Option.withDefault(Bytes.toText(got), "?")}}")
}}
"#
    )
}

/// The source's definitions, and each name's hash.
async fn defs_for(src: &str) -> (Arc<dyn Defs>, std::collections::HashMap<String, String>) {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    if let Err(e) = cb.edit("main", &req).await {
        panic!("{e}");
    }
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let names = ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    (defs, names)
}

/// Run `name` on a blocking thread of the test's runtime, where sockets can wait.
async fn run(defs: &Arc<dyn Defs>, h: String, net: NetSockets, granted: Option<HashSet<String>>, compiled: bool) -> J {
    let defs = defs.clone();
    tokio::task::spawn_blocking(move || {
        let handler = Arc::new(NetHandler { test: TestHandler::new(Some(defs.clone())), net });
        let rt = Runtime::new(defs, RuntimeOptions { handler, granted, fuel: Some(1_000_000) }).compiled(compiled);
        match rt.call(&h, vec![]) {
            Ok(v) => to_json(&v),
            Err(e) => json!({"error": e.message()}),
        }
    })
    .await
    .unwrap()
}

fn ctor(j: &J) -> (String, J) {
    (j["c"].as_str().unwrap_or_default().to_string(), j["a"][0].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bytes_read_and_write_big_endian_integers() {
    let (defs, cb) = defs_for(BYTES).await;
    for compiled in [false, true] {
        let ints = run(&defs, cb["ints"].clone(), NetSockets::default(), None, compiled).await;
        let shown: Vec<J> = ints.as_array().unwrap().iter().map(|o| if o["c"] == "Some" { o["a"][0].clone() } else { J::Null }).collect();
        assert_eq!(
            shown,
            vec![json!(-2), json!(65534), json!(65535), json!(-1), json!(-1), json!(4294967295i64), json!(9007199254740991i64), J::Null, J::Null, J::Null],
            "{ints}"
        );
        let big = run(&defs, cb["tooBig"].clone(), NetSockets::default(), None, compiled).await;
        assert!(big.as_array().unwrap().iter().all(|b| b == &json!(true)), "{big}");
        let found = run(&defs, cb["found"].clone(), NetSockets::default(), None, compiled).await;
        let shown: Vec<J> = found.as_array().unwrap().iter().map(|o| if o["c"] == "Some" { o["a"][0].clone() } else { J::Null }).collect();
        assert_eq!(shown, vec![json!(4), json!(8), J::Null]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn net_talks_to_its_origin_only() {
    // An echo server, and a port nothing listens on.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = [0u8; 100];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = free.local_addr().unwrap().port();
    drop(free);
    let (defs, cb) = defs_for(&net_src(port, other)).await;
    let echo = format!("tcp://127.0.0.1:{port}");

    for compiled in [false, true] {
        let r = run(&defs, cb["talk"].clone(), NetSockets::default(), None, compiled).await;
        assert_eq!(ctor(&r), ("Ok".into(), json!("ping")), "{r}");

        // A grant narrowed to the echo origin covers its socket's every operation, and no other origin.
        let only: HashSet<String> = [format!("Net<{echo}>")].into();
        let r = run(&defs, cb["talk"].clone(), NetSockets::default(), Some(only.clone()), compiled).await;
        assert_eq!(ctor(&r), ("Ok".into(), json!("ping")), "{r}");
        let r = run(&defs, cb["other"].clone(), NetSockets::default(), Some(only.clone()), compiled).await;
        assert!(r["error"].as_str().unwrap().contains(&format!("effect Net<tcp://127.0.0.1:{other}> is not granted")), "{r}");
        let r = run(&defs, cb["talk"].clone(), NetSockets::default(), Some(["Http".to_string()].into()), compiled).await;
        assert!(r["error"].as_str().unwrap().contains("is not granted"), "{r}");

        // Nothing listening is an Err the program handles; an https origin is not for Net.
        let r = run(&defs, cb["other"].clone(), NetSockets::default(), None, compiled).await;
        assert_eq!(ctor(&r).0, "Err", "{r}");
        assert!(ctor(&r).1.as_str().unwrap().contains("could not connect"), "{r}");
        let r = run(&defs, cb["webSocket"].clone(), NetSockets::default(), None, compiled).await;
        assert!(r["error"].as_str().unwrap().contains("Net.connect opens tcp:// origins"), "{r}");
        let r = run(&defs, cb["afterClose"].clone(), NetSockets::default(), None, compiled).await;
        assert_eq!(ctor(&r), ("Err".into(), json!("that socket is closed")), "{r}");
    }
}

/// A grant that names a private address lets code there that says so: by its name, or as a bare `Net` for whatever it is
/// given. Under `Net<public>` it is as far away as any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signature_says_whether_code_reaches_a_private_address() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let here = format!("tcp://{}", l.local_addr().unwrap());
    let src = format!(
        r#"
origin here = "{here}"
fn said(r: Result<Socket, Text>): Text {{ match r {{ Ok(_) => "connected", Err(why) => why }} }}
fn any(o: Origin): Text / {{Net}} {{ said(Net.connect(o)) }}
fn outside(o: Origin): Text / {{Net<public>}} {{ said(Net.connect(o)) }}
trait Opens<a> {{ fn any(x: a, o: Origin): Text / {{Net}} fn outside(x: a, o: Origin): Text / {{Net<public>}} fn named(x: a): Text / {{Net<here>}} }}
impl Opens<Int> {{
  fn any(_x: Int, o: Origin): Text / {{Net}} {{ said(Net.connect(o)) }}
  fn outside(_x: Int, o: Origin): Text / {{Net<public>}} {{ said(Net.connect(o)) }}
  fn named(_x: Int): Text / {{Net<here>}} {{ said(Net.connect(here)) }}
}}
fn yes.named(): Text / {{Net<here>}} {{ said(Net.connect(here)) }}
fn yes.beside(): Text / {{Net<public>, Net<here>}} {{ said(Net.connect(here)) }}
fn yes.given(): Text / {{Net}} {{ any(here) }}
fn yes.function(): Text / {{Net}} {{ List.fold(List.map([here], fn(o) => said(Net.connect(o))), "", fn(_a, t) => t) }}
fn yes.method(): Text / {{Net}} {{ Opens.any(1, here) }}
fn yes.methodNamed(): Text / {{Net<here>}} {{ Opens.named(1) }}
type Client = {{ open: fn() -> Text / {{Net<here>}} }}
fn client(): Client {{ Client {{ open: fn() => said(Net.connect(here)) }} }}
fn yes.client(): Text / {{Net<here>}} {{ let c = client(); c.open() }}
fn no.given(): Text / {{Net<public>}} {{ outside(here) }}
fn no.beside(): Text / {{Net<public>, Net<here>}} {{ let o = here; said(Net.connect(o)) }}
fn no.function(): Text / {{Net<public>}} {{ List.fold(List.map([here], fn(o) => said(Net.connect(o))), "", fn(_a, t) => t) }}
fn no.method(): Text / {{Net<public>}} {{ Opens.outside(1, here) }}
"#
    );
    let (defs, names) = defs_for(&src).await;
    let granted: HashSet<String> = [format!("Net<{here}>"), "Net".into(), "Net<public>".into()].into();
    for compiled in [false, true] {
        for (name, h) in names.iter().filter(|(n, _)| n.starts_with("yes.") || n.starts_with("no.")) {
            let said = run(&defs, h.clone(), NetSockets::default(), Some(granted.clone()), compiled).await;
            let said = said.as_str().unwrap_or_else(|| panic!("{name}: {said}"));
            assert_eq!(said == "connected", name.starts_with("yes."), "{name}: {said}");
            assert!(said == "connected" || said.contains("127.0.0.1"), "{name}: {said}");
        }
    }
    // Code from before the checker held it to the origin that it names.
    let Def::Fn(t) = &*defs.get(&names["yes.named"]).unwrap() else { panic!("not a function") };
    let mut t = (**t).clone();
    if let Type::Fn { eff, .. } = &mut t.sig {
        *eff = vec!["Net<public>".into()];
    }
    let old: Arc<dyn Defs> = Arc::new(WithOld { defs, old: Arc::new(Def::Fn(Arc::new(t))) });
    for compiled in [false, true] {
        let said = run(&old, "old".into(), NetSockets::default(), Some(granted.clone()), compiled).await;
        assert!(said.as_str().unwrap().contains("is not on the public internet"), "{said}");
    }
}

/// The definitions, and one more by the hash `old`.
struct WithOld {
    defs: Arc<dyn Defs>,
    old: Arc<Def>,
}

impl Defs for WithOld {
    fn get(&self, h: &str) -> Result<Arc<Def>, shadow_runtime::Error> {
        if h == "old" { Ok(self.old.clone()) } else { self.defs.get(h) }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_is_started_on_an_open_socket_and_checked_by_the_runtime() {
    let ca = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = ca.cert.der().clone();
    let key = rustls::pki_types::PrivateKeyDer::try_from(ca.key_pair.serialize_der()).unwrap();
    #[expect(deprecated, reason = "the runtime's own provider (src/net.rs)")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                // Like Postgres: a plain request for TLS, a one-byte yes, then the handshake.
                let mut ask = [0u8; 2];
                if s.read_exact(&mut ask).await.is_err() || s.write_all(b"S").await.is_err() {
                    return;
                }
                let Ok(mut t) = acceptor.accept(s).await else { return };
                let mut buf = [0u8; 100];
                if let Ok(n) = t.read(&mut buf).await {
                    let _ = t.write_all(&buf[..n]).await;
                    let _ = t.flush().await;
                }
            });
        }
    });
    let (defs, cb) = defs_for(&net_src(port, 1)).await;
    let h = cb["tls"].clone();

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).unwrap();
    let r = run(&defs, h.clone(), NetSockets::with_roots(roots), None, false).await;
    assert_eq!(ctor(&r), ("Ok".into(), json!("S hello over tls")), "{r}");

    // With the web's roots the self-signed certificate is refused, and the program sees an Err.
    let r = run(&defs, h, NetSockets::default(), None, false).await;
    assert_eq!(ctor(&r).0, "Err", "{r}");
    assert!(ctor(&r).1.as_str().unwrap().contains("start TLS"), "{r}");
}

/// What a pool of connections asks of one that nobody uses, and how long one waits for the other
/// side.
#[test]
fn a_socket_is_quiet_until_the_other_side_speaks_or_hangs_up() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = Value::Origin(Arc::new(OriginVal { h: String::new(), url: format!("tcp://{}", l.local_addr().unwrap()), public: false }));
    let net = NetSockets::default();
    let ask = |op: &str, args: &[Value]| net.perform(op, args).unwrap_or_else(|e| panic!("{}", e.message()));
    let connect = || {
        let Value::Ctor(ok) = ask("Net.connect", std::slice::from_ref(&origin)) else { panic!("not a Result") };
        (ok.a[0].clone(), l.accept().unwrap().0)
    };
    let recv = |s: &Value| ctor(&to_json(&ask("Net.recv", &[s.clone(), Value::Int(10)])));
    // What the other side does takes a moment to arrive.
    let speaks = || {
        for _ in 0..400 {
            if !net.quiet() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    };

    let (s, mut other) = connect();
    assert!(net.quiet());
    other.write_all(b"hi").unwrap();
    assert!(speaks());
    assert_eq!(recv(&s).0, "Ok");
    assert!(net.quiet());
    drop(other);
    assert!(speaks());
    ask("Net.close", &[s]);

    let (s, _other) = connect();
    net.wait_for(Some(Duration::from_millis(1_500)));
    let t0 = Instant::now();
    let (c, why) = recv(&s);
    assert!(c == "Err" && why.as_str().unwrap().contains("timed out after 1s"), "{c} {why}");
    assert!(t0.elapsed() < Duration::from_secs(10));
}
