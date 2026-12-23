//! What a server tells the Hub its environment is on: which version it serves, where, and what keeps it
//! on that one when there is a newer. It goes along with every read of the environment's record
//! (`shadow_store::http::SERVING`), so the Hub knows what runs and not only what should.

use crate::server::State;
use serde_json::{Value, json};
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

/// Where a server that listens `on` an address is for a Hub that is `there`, on a machine that is
/// `here` for it. Its port alone (`http://*:8080`) when a translation of addresses stands between
/// the two: only the Hub sees the address that this machine has outside. None: not reachable.
fn seen_from(there: Option<IpAddr>, on: &SocketAddr, here: Option<IpAddr>, scheme: &str) -> Option<String> {
    let ip = if on.ip().is_unspecified() { here } else { Some(on.ip()) };
    match ip {
        Some(ip) if ip.is_loopback() && !there.is_some_and(|t| t.is_loopback()) => None,
        Some(ip) if is_public(ip) || !there.is_none_or(is_public) => Some(address(scheme, ip, on.port())),
        _ => Some(format!("{scheme}://*:{}", on.port())),
    }
}

/// From now on `st` says what it serves with each read of its environment's record.
pub(crate) async fn start(st: &Arc<State>, t: Tells, scheme: &'static str) {
    let url = t.hub.url.clone();
    let own = tokio::task::spawn_blocking(move || own_address(&url)).await.ok().flatten();
    let (here, there) = own.unzip();
    let at = t.at.as_deref().and_then(|u| url::Url::parse(u).ok()).filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.to_string());
    let st: Weak<State> = Arc::downgrade(st);
    t.hub.say(move || {
        let st = st.upgrade()?;
        let at = at.clone().or_else(|| st.listens.get().and_then(|on| seen_from(there, on, here, scheme)));
        let (ns, seq) = st.current().map(|h| (h.rec.ns.clone(), h.rec.seq)).unzip();
        let newest = st.newest();
        let mut says = json!({ "host": t.host, "ns": ns.flatten(), "seq": seq, "at": at, "shared": t.shared, "newest": newest, "stays": st.stays() });
        let without = ascii(&says);
        says["why"] = json!(st.why());
        Some(ascii(&says)).filter(|s| s.len() <= LONGEST).or(Some(without))
    });
}

/// The most that a Hub reads of what a server says.
const LONGEST: usize = 1024;

/// As JSON that can go into a header.
fn ascii(says: &Value) -> String {
    let mut out = String::new();
    for c in says.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out += &format!("\\u{u:04x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_names_an_address_that_its_hub_can_reach() {
        let at = |there: &str, on: &str, here: &str| {
            let ip = |s: &str| s.parse().ok();
            seen_from(ip(there), &on.parse().unwrap(), ip(here), "http").unwrap_or_else(|| "none".into())
        };
        // Both on the internet, both in one network, both on one machine.
        assert_eq!(at("1.1.1.1", "[::]:8080", "1.2.3.4"), "http://1.2.3.4:8080");
        assert_eq!(at("10.0.0.2", "[::]:8080", "10.0.0.7"), "http://10.0.0.7:8080");
        assert_eq!(at("127.0.0.1", "127.0.0.1:8080", "127.0.0.1"), "http://localhost:8080");
        // A cloud's machine has a private address, and only the outside knows the public one.
        assert_eq!(at("1.1.1.1", "[::]:8080", "10.0.0.7"), "http://*:8080");
        assert_eq!(at("1.1.1.1", "10.0.0.7:8080", "10.0.0.7"), "http://*:8080");
        assert_eq!(at("1.1.1.1", "[2606:4700::1111]:8080", "10.0.0.7"), "http://[2606:4700::1111]:8080");
        // Behind a proxy on its own machine nobody else reaches it. And no way to the Hub was found.
        assert_eq!(at("1.1.1.1", "127.0.0.1:8080", "1.2.3.4"), "none");
        assert_eq!(at("", "[::]:8080", ""), "http://*:8080");
    }

    #[test]
    fn what_a_server_says_fits_a_header() {
        let says = json!({ "why": "table größen: 2 rows have the same `名` as another row 👍" });
        let sent = ascii(&says);
        assert!(sent.is_ascii(), "{sent}");
        assert_eq!(serde_json::from_str::<Value>(&sent).unwrap(), says);
    }
}
