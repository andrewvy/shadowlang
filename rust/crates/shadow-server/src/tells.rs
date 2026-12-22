//! What a server tells the Hub its environment is on: which version it serves, where, and what keeps it
//! on that one when there is a newer. It goes along with every read of the environment's record
//! (`shadow_store::http::SERVING`), so the Hub knows what runs and not only what should.

use crate::server::State;
use serde_json::json;
use shadow_runtime::netguard::is_public;
use shadow_store::http::HttpStore;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::{Arc, Weak};

/// Who is told, and what this server can't see for itself.
pub struct Tells {
    pub hub: Arc<HttpStore>,
    /// What this machine is called.
    pub host: String,
    /// The address people use. None: this machine's own, if it is one the Hub's side can reach.
    pub at: Option<String>,
    /// Whether its rows are in a database that other servers can use too.
    pub shared: bool,
}

/// This machine's address on the network that leads to `url`, and the address there.
pub fn own_address(url: &str) -> Option<(IpAddr, IpAddr)> {
    let mut there = url::Url::parse(url).ok()?.socket_addrs(|| None).ok()?;
    there.sort_by_key(SocketAddr::is_ipv6);
    there.into_iter().find_map(|to| {
        let any = if to.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
        // Connecting a UDP socket sends nothing: it only picks the way out.
        let s = UdpSocket::bind(any).ok()?;
        s.connect(to).ok()?;
        Some((s.local_addr().ok()?.ip(), to.ip()))
    })
}

/// `http://203.0.113.7:8080`, or `localhost` for this machine itself.
pub fn address(scheme: &str, ip: IpAddr, port: u16) -> String {
    match ip {
        ip if ip.is_loopback() => format!("{scheme}://localhost:{port}"),
        IpAddr::V6(ip) => format!("{scheme}://[{ip}]:{port}"),
        ip => format!("{scheme}://{ip}:{port}"),
    }
}

/// From now on `st` says what it serves with each read of its environment's record.
pub(crate) async fn start(st: &Arc<State>, t: Tells, scheme: &'static str) {
    let url = t.hub.url.clone();
    let own = tokio::task::spawn_blocking(move || own_address(&url)).await.ok().flatten();
    let same_machine = own.is_some_and(|(_, there)| there.is_loopback());
    // Between a private address here and a public one there is a translation nobody here knows.
    let own = own.filter(|(here, there)| is_public(*here) || !is_public(*there)).map(|(here, _)| here);
    let at = t.at.as_deref().and_then(|u| url::Url::parse(u).ok()).filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.to_string());
    let st: Weak<State> = Arc::downgrade(st);
    t.hub.say(move || {
        let st = st.upgrade()?;
        let at = at.clone().or_else(|| {
            let on = st.listens.get()?;
            let ip = if on.ip().is_unspecified() { own? } else { on.ip() };
            (same_machine || !ip.is_loopback()).then(|| address(scheme, ip, on.port()))
        });
        let ns = st.current().and_then(|h| h.rec.ns.clone());
        let says = json!({ "host": t.host, "ns": ns, "at": at, "shared": t.shared, "stays": st.stays() }).to_string();
        says.is_ascii().then_some(says)
    });
}
