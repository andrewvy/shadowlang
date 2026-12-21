//! The Net effect: raw TCP connections to declared `tcp://host:port` origins, with TLS
//! done by the runtime. Database drivers written in Shadowlang speak their wire protocol
//! over these; app code gets no Net unless an environment grants it.
//!
//! A socket is a handle (`{$: "socket", id, origin}`) into the sockets one handler holds.
//! Its I/O waits through [`co_await`], so a request waiting on its database holds no OS
//! thread. The runtime, not the program, checks certificates: `Net.startTls` upgrades an
//! open socket (Postgres asks for that after an `SSLRequest`) against the web's root
//! certificates and the origin's host name.

use crate::co::co_await;
use crate::eval::{Error, rt_error};
use crate::value::{Fields, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

/// Sockets one handler may hold open at once.
pub const MAX_SOCKETS: usize = 32;
/// The most bytes one `Net.recv` returns.
pub const MAX_RECV: usize = 1024 * 1024;
/// How long a connect, a TLS handshake, a send or a receive may wait.
pub const IO_TIMEOUT: Duration = Duration::from_secs(30);

enum Conn {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

struct Entry {
    origin: String,
    host: String,
    conn: Option<Conn>,
}

/// The open sockets of one handler, and how it checks servers' certificates.
pub struct NetSockets {
    open: Arc<Mutex<HashMap<u64, Entry>>>,
    next: AtomicU64,
    tls: Arc<rustls::ClientConfig>,
}

impl Default for NetSockets {
    fn default() -> Self {
        static WEB: std::sync::OnceLock<Arc<rustls::ClientConfig>> = std::sync::OnceLock::new();
        let tls = WEB.get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            client_config(roots)
        });
        NetSockets { open: Arc::new(Mutex::new(HashMap::new())), next: AtomicU64::new(1), tls: tls.clone() }
    }
}

fn client_config(roots: rustls::RootCertStore) -> Arc<rustls::ClientConfig> {
    // ring, as reqwest's rustls and `shadow serve --tls-cert`: no C toolchain to build.
    #[expect(deprecated, reason = "ring is deprecated only for lacking post-quantum key exchange")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("rustls protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

impl NetSockets {
    /// Sockets whose TLS trusts only these roots (tests use their own certificate authority).
    pub fn with_roots(roots: rustls::RootCertStore) -> NetSockets {
        NetSockets { open: Arc::new(Mutex::new(HashMap::new())), next: AtomicU64::new(1), tls: client_config(roots) }
    }

    /// Run a Net operation. The evaluator has already checked the grant for the socket's origin.
    pub fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        Ok(match op {
            "Net.connect" => result(self.connect(args.first(), matches!(args.get(1), Some(Value::Bool(true))))),
            "Net.send" => {
                let data = match args.get(1) {
                    Some(Value::Bytes(b)) => b.clone(),
                    _ => return Err(rt_error("runtime", "Net.send sends Bytes")),
                };
                result(self.with_conn(args.first(), "send", move |mut c| async move {
                    let r = match &mut c {
                        Conn::Plain(s) => s.write_all(&data).await.and(s.flush().await),
                        Conn::Tls(s) => s.write_all(&data).await.and(s.flush().await),
                    };
                    (Some(c), r.map(|_| Value::Unit))
                }))
            }
            "Net.recv" => {
                let max = args.get(1).and_then(|v| v.as_int()).unwrap_or(0).clamp(1, MAX_RECV as i64) as usize;
                result(self.with_conn(args.first(), "receive", move |mut c| async move {
                    let mut buf = vec![0u8; max];
                    let r = match &mut c {
                        Conn::Plain(s) => s.read(&mut buf).await,
                        Conn::Tls(s) => s.read(&mut buf).await,
                    };
                    let r = r.map(|n| {
                        buf.truncate(n);
                        Value::Bytes(Arc::new(buf))
                    });
                    (Some(c), r)
                }))
            }
            "Net.startTls" => {
                let host = self.entry(args.first())?.1;
                let Ok(name) = rustls::pki_types::ServerName::try_from(host.clone()) else {
                    return Ok(result(Err(format!("{host} is not a name TLS can check"))));
                };
                let tls = tokio_rustls::TlsConnector::from(self.tls.clone());
                result(self.with_conn(args.first(), "start TLS", move |c| async move {
                    match c {
                        Conn::Plain(s) => match tls.connect(name, s).await {
                            Ok(t) => (Some(Conn::Tls(Box::new(t))), Ok(Value::Unit)),
                            // A failed handshake leaves the socket unusable: it is closed.
                            Err(e) => (None, Err(e)),
                        },
                        Conn::Tls(t) => (Some(Conn::Tls(t)), Err(std::io::Error::other("this socket already uses TLS"))),
                    }
                }))
            }
            "Net.close" => {
                if let Ok((id, _)) = self.entry(args.first()) {
                    let gone = self.open.lock().unwrap().remove(&id);
                    if let Some(Entry { conn: Some(c), .. }) = gone {
                        co_await(async move {
                            let _ = tokio::time::timeout(Duration::from_secs(1), async move {
                                match c {
                                    Conn::Plain(mut s) => s.shutdown().await,
                                    Conn::Tls(mut s) => s.shutdown().await,
                                }
                            })
                            .await;
                        });
                    }
                }
                Value::Unit
            }
            _ => return Err(rt_error("runtime", format!("unknown operation {op}"))),
        })
    }

    /// Connect to a tcp:// origin; with `public_only`, only to an address on the public internet.
    fn connect(&self, origin: Option<&Value>, public_only: bool) -> Result<Value, String> {
        let url = match origin {
            Some(Value::Origin(o)) => o.url.clone(),
            _ => return Err("Net.connect needs an origin".into()),
        };
        let Some(addr) = url.strip_prefix("tcp://").map(str::to_string) else {
            return Err(format!("Net.connect connects to tcp:// origins, not {url}"));
        };
        let host = addr.rsplit_once(':').map(|(h, _)| h.trim_start_matches('[').trim_end_matches(']').to_string()).unwrap_or_default();
        if self.open.lock().unwrap().len() >= MAX_SOCKETS {
            return Err(format!("at most {MAX_SOCKETS} sockets may be open at once"));
        }
        let target = addr.clone();
        let port: u16 = addr.rsplit_once(':').and_then(|(_, p)| p.parse().ok()).unwrap_or(0);
        let checked_host = host.clone();
        let s = co_await(async move {
            tokio::time::timeout(IO_TIMEOUT, async move {
                if public_only {
                    let addrs = crate::netguard::resolve_public(&checked_host, port).await.map_err(std::io::Error::other)?;
                    TcpStream::connect(&addrs[..]).await
                } else {
                    TcpStream::connect(target).await
                }
            })
            .await
        })
        .map_err(|_| format!("connecting to {addr} timed out"))?
        .map_err(|e| format!("could not connect to {addr}: {e}"))?;
        let _ = s.set_nodelay(true);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.open.lock().unwrap().insert(id, Entry { origin: url.clone(), host, conn: Some(Conn::Plain(s)) });
        Ok(socket_value(id, &url))
    }

    /// The socket's id and host, if it is one of this handler's.
    fn entry(&self, s: Option<&Value>) -> Result<(u64, String), Error> {
        let id = s.and_then(socket_id).ok_or_else(|| rt_error("runtime", "expected a Socket"))?;
        let open = self.open.lock().unwrap();
        let e = open.get(&id).ok_or_else(|| rt_error("runtime", "that socket is closed"))?;
        Ok((id, e.host.clone()))
    }

    /// Take the socket's connection out, run `f` on it while the request waits, and put it back.
    fn with_conn<F, Fut>(&self, s: Option<&Value>, what: &str, f: F) -> Result<Value, String>
    where
        F: FnOnce(Conn) -> Fut,
        Fut: std::future::Future<Output = (Option<Conn>, std::io::Result<Value>)> + 'static,
    {
        let id = s.and_then(socket_id).ok_or("expected a Socket")?;
        let (origin, conn) = {
            let mut open = self.open.lock().unwrap();
            let e = open.get_mut(&id).ok_or("that socket is closed")?;
            (e.origin.clone(), e.conn.take().ok_or("that socket is busy")?)
        };
        let fut = f(conn);
        let out = co_await(async move { tokio::time::timeout(IO_TIMEOUT, fut).await });
        let mut open = self.open.lock().unwrap();
        match out {
            Ok((back, r)) => {
                match back {
                    Some(c) => {
                        if let Some(e) = open.get_mut(&id) {
                            e.conn = Some(c);
                        }
                    }
                    None => {
                        open.remove(&id);
                    }
                }
                r.map_err(|e| format!("could not {what} on {origin}: {e}"))
            }
            Err(_) => {
                // The connection is in an unknown state after a timeout: it is dropped.
                open.remove(&id);
                Err(format!("{what} on {origin} timed out after {}s; the socket is closed", IO_TIMEOUT.as_secs()))
            }
        }
    }
}

fn result(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => Value::ctor("Ok", vec![v]),
        Err(e) => Value::ctor("Err", vec![Value::text(e)]),
    }
}

fn socket_value(id: u64, origin: &str) -> Value {
    let mut f = Fields::new();
    f.insert("$".into(), Value::text("socket"));
    f.insert("id".into(), Value::Int(id as i64));
    f.insert("origin".into(), Value::text(origin));
    Value::obj(f)
}

fn socket_id(v: &Value) -> Option<u64> {
    (v.tag() == Some("socket")).then(|| v.field("id").and_then(|i| i.as_int())).flatten().map(|i| i as u64)
}

/// The origin a socket was opened to: what its operations' grant is checked against.
pub fn socket_origin(v: &Value) -> Option<&str> {
    (v.tag() == Some("socket")).then(|| v.field("origin").and_then(|o| o.as_str())).flatten()
}
