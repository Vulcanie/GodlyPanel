//! The address guard: which hosts and addresses a request may reach, decided before anything is requested.
//!
//! A name is resolved here, every address it returns is checked, and the checked addresses are handed back to the
//! caller so the connection is pinned to them. The connection never looks the name up again, so a second answer from
//! DNS can't move the request somewhere the check never saw.

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::sync::Arc;

use reqwest::Url;

use crate::error::NetError;

/// The boxed future a [`Resolver`] returns.
pub type ResolveFuture<'a> = Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send + 'a>>;

/// Looks up the addresses of a host name. The client calls this once per request hop and pins the answer; tests inject
/// their own to show that the pinned answer is the one used.
pub trait Resolver: Send + Sync {
    /// The addresses `host` (already lower-case, without brackets) resolves to.
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a>;
}

/// The operating system's resolver, through tokio.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host, 0)).await?;
            Ok(addrs.map(|a| a.ip()).collect())
        })
    }
}

/// True when an address is one the client never requests: this machine, the local network, link-local (which holds the
/// cloud metadata service), carrier-grade NAT, multicast, reserved and documentation ranges. IPv4-mapped and
/// IPv4-embedding IPv6 forms are judged by the IPv4 address they carry.
pub fn is_blocked_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0 // 0/8: "this network", and the unspecified address 0.0.0.0
        || a == 10 // 10/8: private
        || a == 127 // 127/8: loopback
        || (a == 100 && (64..=127).contains(&b)) // 100.64/10: carrier-grade NAT (100.100.100.200 is a cloud metadata address here)
        || (a == 169 && b == 254) // 169.254/16: link-local, which holds 169.254.169.254 cloud metadata
        || (a == 172 && (16..=31).contains(&b)) // 172.16/12: private
        || (a == 192 && b == 0 && c == 0) // 192.0.0/24: IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // 192.0.2/24: documentation
        || (a == 192 && b == 168) // 192.168/16: private
        || (a == 198 && (18..=19).contains(&b)) // 198.18/15: benchmarking
        || (a == 198 && b == 51 && c == 100) // 198.51.100/24: documentation
        || (a == 203 && b == 0 && c == 113) // 203.0.113/24: documentation
        || a >= 224 // 224/4 multicast, 240/4 reserved, and the broadcast address
}

fn is_blocked_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // ::/96 covers the unspecified address, loopback ::1 and the deprecated IPv4-compatible forms. None is public.
    if s[..6] == [0, 0, 0, 0, 0, 0] {
        return true;
    }
    // ::ffff:a.b.c.d (IPv4-mapped) is judged by the IPv4 address it carries.
    if s[..5] == [0, 0, 0, 0, 0] && s[5] == 0xffff {
        return is_blocked_v4(embedded_v4(s[6], s[7]));
    }
    // ::ffff:0:a.b.c.d (IPv4-translated) is not a form a public destination uses.
    if s[..4] == [0, 0, 0, 0] && s[4] == 0xffff && s[5] == 0 {
        return true;
    }
    // 64:ff9b::/96 (NAT64) and 2002::/16 (6to4) carry an IPv4 address that decides where the traffic goes.
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_blocked_v4(embedded_v4(s[6], s[7]));
    }
    if s[0] == 0x2002 {
        return is_blocked_v4(embedded_v4(s[1], s[2]));
    }
    // 2001::/32 (Teredo) hides an IPv4 address in an obfuscated form; refused whole.
    if s[0] == 0x2001 && s[1] == 0 {
        return true;
    }
    if (s[0] & 0xfe00) == 0xfc00 {
        return true; // fc00::/7: unique local, which includes the AWS metadata address fd00:ec2::254
    }
    if (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xffc0) == 0xfec0 {
        return true; // fe80::/10 link-local, fec0::/10 site-local (deprecated)
    }
    (s[0] & 0xff00) == 0xff00 // ff00::/8: multicast
}

fn embedded_v4(hi: u16, lo: u16) -> Ipv4Addr {
    Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
}

/// Whether one checked address may be connected to. Plain http is the test-only loopback exception: it is allowed
/// only to the exact loopback addresses 127.0.0.1 and ::1, and only when the builder allowed it.
fn address_allowed(ip: IpAddr, loopback_http: bool) -> bool {
    let is_loopback =
        ip == IpAddr::V4(Ipv4Addr::LOCALHOST) || ip == IpAddr::V6(Ipv6Addr::LOCALHOST);
    if loopback_http && is_loopback {
        return true;
    }
    !is_blocked_address(ip)
}

/// What the guard decided about one hop: the URL to request and, for a host name, the addresses to pin the connection to.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub(crate) url: Url,
    /// The host as the URL names it, lower-case, for the connection pin.
    pub(crate) host: String,
    pub(crate) port: u16,
    /// Pinned addresses, present only when the host was a name rather than a literal address.
    pub(crate) pinned: Option<Vec<IpAddr>>,
}

/// The rules every hop is checked against.
#[derive(Clone)]
pub(crate) struct Policy {
    pub(crate) allow_http_loopback: bool,
    /// Lower-case host names. A host matches when it equals an entry or ends in ".<entry>". Empty means any host.
    pub(crate) allowed_hosts: Arc<Vec<String>>,
    pub(crate) resolver: Arc<dyn Resolver>,
}

impl Policy {
    /// Checks one hop in full: scheme, user info, port, host allow-list, then every address the host resolves to.
    pub(crate) async fn check(&self, url: &Url) -> Result<Target, NetError> {
        let http = match url.scheme() {
            "https" => false,
            "http" if self.allow_http_loopback => true,
            other => return Err(NetError::BlockedScheme(other.to_owned())),
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err(NetError::BlockedUrl(
                "the address carries a user name or password".into(),
            ));
        }
        // The URL parser drops a port that is the scheme's default, so any port left here is an unusual one.
        if url.port().is_some() && !self.allow_http_loopback {
            return Err(NetError::BlockedUrl(
                "the address names a port other than the default".into(),
            ));
        }
        let raw_host = url
            .host_str()
            .ok_or_else(|| NetError::InvalidUrl(url.to_string()))?;
        let host = raw_host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if !self.allowed_hosts.is_empty() && !self.allowed_hosts.contains(&host) {
            return Err(NetError::BlockedHost(host));
        }
        let port = url.port_or_known_default().unwrap_or(443);

        let (addrs, pinned) = match host.parse::<IpAddr>() {
            Ok(ip) => (vec![ip], None),
            Err(_) => {
                let found = self
                    .resolver
                    .resolve(&host)
                    .await
                    .map_err(|_| NetError::DnsFailed(host.clone()))?;
                if found.is_empty() {
                    return Err(NetError::DnsFailed(host.clone()));
                }
                (found.clone(), Some(found))
            }
        };
        // Every address is checked, so one private answer among public ones refuses the whole name.
        for ip in &addrs {
            if !address_allowed(*ip, http) {
                return Err(NetError::BlockedAddress(ip.to_string()));
            }
        }
        Ok(Target {
            url: url.clone(),
            host,
            port,
            pinned,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn blocks_the_ipv4_ranges_the_node_guard_blocks() {
        for a in [
            "0.0.0.0",
            "0.255.255.255",
            "10.0.0.1",
            "10.255.255.255",
            "127.0.0.1",
            "127.255.0.9",
            "100.64.0.1",
            "100.127.255.255",
            "169.254.169.254",
            "169.254.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            assert!(is_blocked_address(ip(a)), "{a} should be blocked");
        }
    }

    #[test]
    fn blocks_the_extra_ipv4_ranges() {
        for a in [
            "100.100.100.200",
            "192.0.0.8",
            "192.0.2.1",
            "198.18.0.1",
            "198.19.255.1",
            "198.51.100.7",
            "203.0.113.7",
        ] {
            assert!(is_blocked_address(ip(a)), "{a} should be blocked");
        }
    }

    #[test]
    fn allows_public_ipv4_next_to_the_blocked_ranges() {
        for a in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "169.253.0.1",
            "192.167.1.1",
            "198.17.255.255",
            "223.255.255.255",
        ] {
            assert!(!is_blocked_address(ip(a)), "{a} should be allowed");
        }
    }

    #[test]
    fn blocks_ipv6_loopback_unspecified_and_compatible_forms() {
        for a in ["::", "::1", "::2", "::10.0.0.1", "::8.8.8.8"] {
            assert!(is_blocked_address(ip(a)), "{a} should be blocked");
        }
    }

    #[test]
    fn blocks_ipv4_mapped_ipv6_by_the_ipv4_it_carries() {
        assert!(is_blocked_address(ip("::ffff:10.0.0.1")));
        assert!(is_blocked_address(ip("::ffff:127.0.0.1")));
        assert!(is_blocked_address(ip("::ffff:169.254.169.254")));
        assert!(is_blocked_address(ip("::ffff:100.64.0.1")));
        assert!(is_blocked_address(ip("::ffff:192.168.0.1")));
        assert!(!is_blocked_address(ip("::ffff:8.8.8.8")));
    }

    #[test]
    fn blocks_ipv6_private_link_local_multicast_and_metadata_ranges() {
        for a in [
            "fc00::1",
            "fd00:ec2::254", // AWS metadata, unique local
            "fdff::1",
            "fe80::1",
            "febf::1",
            "fec0::1", // site-local (deprecated)
            "ff02::1",
            "ff00::fb",
            "2001::1",           // Teredo
            "::ffff:0:10.0.0.1", // IPv4-translated
            "2002:0a00:0001::1", // 6to4 embedding 10.0.0.1
            "2002:7f00:0001::1", // 6to4 embedding 127.0.0.1
            "64:ff9b::a00:1",    // NAT64 embedding 10.0.0.1
        ] {
            assert!(is_blocked_address(ip(a)), "{a} should be blocked");
        }
    }

    #[test]
    fn allows_public_ipv6() {
        for a in [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2002:0808:0808::1",
            "64:ff9b::808:808",
        ] {
            assert!(!is_blocked_address(ip(a)), "{a} should be allowed");
        }
    }

    #[test]
    fn loopback_exception_is_exact_and_http_only() {
        assert!(address_allowed(ip("127.0.0.1"), true));
        assert!(address_allowed(ip("::1"), true));
        assert!(!address_allowed(ip("127.0.0.1"), false));
        assert!(!address_allowed(ip("::1"), false));
        assert!(!address_allowed(ip("127.0.0.2"), true));
        assert!(!address_allowed(ip("::ffff:127.0.0.1"), true));
        assert!(!address_allowed(ip("10.0.0.1"), true));
    }
}
