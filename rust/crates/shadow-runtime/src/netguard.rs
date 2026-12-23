//! Which addresses a call may reach when the environment grants only `Http<public>` or
//! `Net<public>` (or a bare `Http` or `Net`): those on the public internet. A program that sends
//! to an address it was given as it runs (a webhook URL a user typed) can't be turned against the
//! machine it runs on, its private network or its cloud's metadata service. The name is resolved
//! once, here, and the connection goes to an address that was checked, so a second DNS answer
//! can't swap in a private one.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Is this an address on the public internet: not loopback, private, link-local (cloud metadata),
/// shared, documentation, multicast, reserved or unspecified, in IPv4 or IPv6 (and IPv4 inside IPv6).
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0                                    // "this network"
        || a == 10                              // private
        || a == 127                             // loopback
        || (a == 100 && (64..128).contains(&b)) // shared (carrier NAT)
        || (a == 169 && b == 254)               // link-local, cloud metadata
        || (a == 172 && (16..32).contains(&b))  // private
        || (a == 192 && b == 0 && c == 0)       // protocol assignments
        || (a == 192 && b == 0 && c == 2)       // documentation
        || (a == 192 && b == 88 && c == 99)     // 6to4 relay
        || (a == 192 && b == 168)               // private
        || (a == 198 && (18..20).contains(&b))  // benchmarking
        || (a == 198 && b == 51 && c == 100)    // documentation
        || (a == 203 && b == 0 && c == 113)     // documentation
        || a >= 224) // multicast, reserved, broadcast
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    // NAT64 (64:ff9b::/96) carries an IPv4 address in its last 32 bits.
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        return public_v4(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
    }
    // Global unicast only (2000::/3), less documentation, Teredo and 6to4, which tunnel elsewhere.
    (s[0] & 0xe000) == 0x2000 && !(s[0] == 0x2001 && (s[1] == 0x0db8 || s[1] == 0)) && s[0] != 0x2002
}

/// The addresses of `host` (a name or an IP literal) a public-only call may connect to on `port`,
/// or why there are none.
pub async fn resolve_public(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return if is_public(ip) { Ok(vec![SocketAddr::new(ip, port)]) } else { Err(blocked(host)) };
    }
    let found = look_up(bare, port).await.map_err(|e| format!("{host}: {e}"))?;
    if found.is_empty() {
        return Err(format!("{host}: no address"));
    }
    let public: Vec<SocketAddr> = found.into_iter().filter(|a| is_public(a.ip())).collect();
    if public.is_empty() { Err(blocked(host)) } else { Ok(public) }
}

#[cfg(not(target_family = "wasm"))]
async fn look_up(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host, port)).await?.collect())
}

/// WebAssembly has no sockets, and so nobody to ask for a name's addresses.
#[cfg(target_family = "wasm")]
async fn look_up(_host: &str, _port: u16) -> std::io::Result<Vec<SocketAddr>> {
    Ok(vec![])
}

/// Why a public-only call was refused.
pub fn blocked(host: &str) -> String {
    format!(
        "{host} is not on the public internet; a private address needs a grant naming this origin (not Net<public> or a bare grant), and code whose signature names it too, or says a bare Net"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_special_addresses_are_not_public() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "fdaa:0:1::2",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "2001:db8::1",
            "ff02::1",
        ] {
            assert!(!is_public(a.parse().unwrap()), "{a} should not be public");
        }
        for a in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808"] {
            assert!(is_public(a.parse().unwrap()), "{a} should be public");
        }
    }
}
