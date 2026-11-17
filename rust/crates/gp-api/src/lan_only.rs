//! Refuses any connection that does not come from a local network address (port of `middleware/lanOnly.js`).
//!
//! The listener binds every interface and this layer filters, so the panel keeps working through DHCP renewals and
//! adapter changes. Anything that is not local is refused, including requests that a tunnel forwarded.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, PoisonError, RwLock};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

/// What the LAN gate allows. Read live per request through [`SharedLanPolicy`], so toggles apply without a restart.
#[derive(Debug, Clone)]
pub struct LanPolicy {
    /// Allow 100.64.0.0/10 (Tailscale and ZeroTier addresses). Default true, as the JS `!== false` check.
    pub allow_cgnat: bool,
    /// Allow 169.254.0.0/16 and fe80::/10. Default true.
    pub allow_link_local: bool,
    /// Extra IPv4 CIDRs. An entry without a `/` is an exact address. Checked for IPv4 peers only, as in the JS.
    pub extra_cidrs: Vec<String>,
    /// Extra exact IPv4 addresses. Checked for IPv4 peers only, as in the JS.
    pub extra_ips: Vec<String>,
    /// Extra Host header names that are accepted (compared case-insensitively, port stripped).
    pub extra_hosts: Vec<String>,
    /// This PC's own names: the OS hostname and any mesh VPN names. Each is accepted as `name` and as `name.local`.
    pub own_hostnames: Vec<String>,
}

impl Default for LanPolicy {
    fn default() -> Self {
        Self {
            allow_cgnat: true,
            allow_link_local: true,
            extra_cidrs: Vec::new(),
            extra_ips: Vec::new(),
            extra_hosts: Vec::new(),
            own_hostnames: Vec::new(),
        }
    }
}

/// The policy shared by the middleware and whatever changes it at runtime.
pub type SharedLanPolicy = Arc<RwLock<LanPolicy>>;

/// Strips a `%scope` suffix and surrounding spaces, and turns `::ffff:1.2.3.4` into `1.2.3.4` (as `normaliseIp`).
pub fn normalise_ip(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let trimmed = raw.trim();
    let unscoped = match trimmed.find('%') {
        Some(i) => trimmed.get(..i).unwrap_or(trimmed),
        None => trimmed,
    };
    let mapped_prefix = unscoped
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("::ffff:"));
    if mapped_prefix && unscoped.contains('.') {
        return unscoped.get(7..).unwrap_or(unscoped).to_string();
    }
    unscoped.to_string()
}

/// True when the peer address is on this PC's network. An IPv4-mapped IPv6 address is judged as its IPv4 form.
pub fn is_allowed(ip: IpAddr, policy: &LanPolicy) -> bool {
    match ip {
        IpAddr::V4(v4) => allowed_v4(v4, policy),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => allowed_v4(v4, policy),
            None => allowed_v6(v6, policy),
        },
    }
}

fn allowed_v4(ip: Ipv4Addr, policy: &LanPolicy) -> bool {
    if in_v4_cidr(ip, Ipv4Addr::new(127, 0, 0, 0), 8)
        || in_v4_cidr(ip, Ipv4Addr::new(10, 0, 0, 0), 8)
        || in_v4_cidr(ip, Ipv4Addr::new(172, 16, 0, 0), 12)
        || in_v4_cidr(ip, Ipv4Addr::new(192, 168, 0, 0), 16)
    {
        return true;
    }
    // Tailscale and ZeroTier hand out CGNAT addresses; a mesh network is a reasonable way to reach your own panel.
    if policy.allow_cgnat && in_v4_cidr(ip, Ipv4Addr::new(100, 64, 0, 0), 10) {
        return true;
    }
    if policy.allow_link_local && in_v4_cidr(ip, Ipv4Addr::new(169, 254, 0, 0), 16) {
        return true;
    }
    matches_extra_v4(ip, policy)
}

fn allowed_v6(ip: Ipv6Addr, policy: &LanPolicy) -> bool {
    if ip == Ipv6Addr::LOCALHOST {
        return true;
    }
    let first = ip.segments()[0];
    // fc00::/7, unique local addresses.
    if (first & 0xfe00) == 0xfc00 {
        return true;
    }
    // fe80::/10, link-local. Everything else over IPv6 is refused, including global addresses.
    policy.allow_link_local && (first & 0xffc0) == 0xfe80
}

fn in_v4_cidr(ip: Ipv4Addr, base: Ipv4Addr, bits: u32) -> bool {
    // bits is at most 32. A zero-length prefix gives a zero mask, which matches everything.
    let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
    (u32::from(ip) & mask) == (u32::from(base) & mask)
}

fn parse_v4_cidr(cidr: &str) -> Option<(Ipv4Addr, u32)> {
    let (base, bits) = cidr.split_once('/')?;
    let base = base.trim().parse::<Ipv4Addr>().ok()?;
    let bits = bits.trim().parse::<u32>().ok().filter(|b| *b <= 32)?;
    Some((base, bits))
}

fn matches_extra_v4(ip: Ipv4Addr, policy: &LanPolicy) -> bool {
    let cidr_hit = policy
        .extra_cidrs
        .iter()
        .any(|entry| match parse_v4_cidr(entry) {
            Some((base, bits)) => in_v4_cidr(ip, base, bits),
            None => entry
                .trim()
                .parse::<Ipv4Addr>()
                .is_ok_and(|exact| exact == ip),
        });
    cidr_hit
        || policy.extra_ips.iter().any(|entry| {
            entry
                .trim()
                .parse::<Ipv4Addr>()
                .is_ok_and(|exact| exact == ip)
        })
}

/// True for an IP literal (bracketed IPv6 included), `localhost`, one of this PC's own names (or `<name>.local`),
/// or an extra host the owner listed. The port is stripped first. Anything else is a DNS name someone else controls.
pub fn is_expected_host(host_header: Option<&str>, policy: &LanPolicy) -> bool {
    let Some(raw) = host_header.filter(|h| !h.is_empty()) else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    let host = strip_port(&lower);
    if host.starts_with('[') {
        return true;
    }
    if is_dotted_quad_shape(host) {
        return true;
    }
    if host == "localhost" {
        return true;
    }
    let own_match = policy.own_hostnames.iter().any(|own| {
        let own = own.to_ascii_lowercase();
        !own.is_empty() && (host == own.as_str() || host == format!("{own}.local").as_str())
    });
    if own_match {
        return true;
    }
    policy
        .extra_hosts
        .iter()
        .any(|h| h.eq_ignore_ascii_case(host))
}

/// Removes a trailing `:digits`, as `replace(/:\d+$/, "")` does.
fn strip_port(host: &str) -> &str {
    match host.rfind(':') {
        Some(i)
            if i + 1 < host.len()
                && host
                    .get(i + 1..)
                    .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit())) =>
        {
            host.get(..i).unwrap_or(host)
        }
        _ => host,
    }
}

/// Four dot-separated groups of one to three ASCII digits. The value is not range-checked, as in the JS.
fn is_dotted_quad_shape(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

enum Gate {
    Pass,
    BadHost,
    NotLocal,
}

fn decide(policy: &LanPolicy, client_ip: &str, host: Option<&str>) -> Gate {
    let allowed = client_ip
        .parse::<IpAddr>()
        .is_ok_and(|ip| is_allowed(ip, policy));
    if !allowed {
        Gate::NotLocal
    } else if is_expected_host(host, policy) {
        Gate::Pass
    } else {
        Gate::BadHost
    }
}

struct Refusal {
    status: StatusCode,
    error: &'static str,
    code: &'static str,
    title: &'static str,
    steps: &'static [&'static str],
    client_ip: Option<String>,
}

const TUNNEL_ERROR: &str =
    "This panel can't be opened through a tunnel. Use the community view's address instead.";
const TUNNEL_TITLE: &str = "Not available through a tunnel";
const TUNNEL_STEPS: &[&str] = &[
    "This is the panel itself, which stays on the owner's own network. The public address is a separate, smaller page.",
    "If you are a guest, use the community view's address you were given.",
    "If you run this PC and see this by mistake, point your tunnel at the community view's port (shown in Settings → Community view), not at the panel.",
];

const BAD_HOST_ERROR: &str = "Open GodlyPanel using this computer's IP address or name.";
const BAD_HOST_TITLE: &str = "Open it by this PC's address";
const BAD_HOST_STEPS: &[&str] = &[
    "GodlyPanel only answers when it is opened by the address of the PC it runs on (for example http://192.168.1.20:8765), not by some other web name pointed at it. This protects it from a trick that makes a website you visit talk to your panel.",
    "Use the address shown in the GodlyPanel window on that PC, or this PC's name on your network.",
    "If you set up your own name for it on purpose, the owner can add it in Settings, under 'Additional allowed names'.",
];

const LAN_ERROR: &str = "GodlyPanel only accepts connections from the local network it runs on, and you are connecting from somewhere else.";
const LAN_TITLE: &str = "This panel is private";
const LAN_STEPS: &[&str] = &[
    "If you are a guest or a friend: ask the owner for the community address (a separate public page where you can see the servers), and sign in there.",
    "If you are an administrator or moderator away from home: sign in at the community address if the owner has allowed staff sign-in there, or connect through the owner's VPN (such as Tailscale) and open the panel by its VPN address.",
    "If you are the owner and you are at home: make sure this device is on the same network as the PC running GodlyPanel (not a guest Wi-Fi, and not mobile data).",
];

const PAGE_CSS: &str = r#"body{font:16px/1.5 system-ui,Segoe UI,sans-serif;background:#10141a;color:#e6e9ee;margin:0;padding:24px}
main{max-width:34rem;margin:8vh auto 0;background:#1a2029;border:1px solid #2a3340;border-radius:10px;padding:28px}
h1{font-size:1.3rem;margin:0 0 .6rem}p{margin:.5rem 0}ul{padding-left:1.2rem}li{margin:.4rem 0}
small{color:#98a2b0}
@media (prefers-color-scheme:light){body{background:#f3f5f8;color:#1b2430}main{background:#fff;border-color:#d8dee6}small{color:#5b6573}}"#;

/// Refusals answer with a JSON body, or with an HTML page when a browser asked for a page outside /api.
fn refuse(r: Refusal, wants_page: bool) -> Response {
    if !wants_page {
        let mut body = serde_json::Map::new();
        body.insert("error".into(), Value::from(r.error));
        body.insert("code".into(), Value::from(r.code));
        if let Some(ip) = &r.client_ip {
            body.insert("clientIp".into(), Value::from(ip.as_str()));
        }
        return json_no_store(r.status, &Value::Object(body));
    }
    let list: String = r
        .steps
        .iter()
        .map(|step| format!("<li>{step}</li>"))
        .collect();
    let ip_part = match r.client_ip.as_deref().filter(|ip| !ip.is_empty()) {
        Some(ip) => format!(" · your address as seen by the panel: {}", escape_html(ip)),
        None => String::new(),
    };
    let html = format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<title>GodlyPanel: {title}</title>\n<style>\n{css}\n</style></head><body><main>\n\
<h1>{title}</h1>\n<p>{error}</p>\n<ul>{list}</ul>\n\
<p><small>Reference: {code}{ip_part}</small></p>\n</main></body></html>",
        title = escape_html(r.title),
        css = PAGE_CSS,
        error = escape_html(r.error),
        code = escape_html(r.code),
    );
    no_store(r.status, "text/html; charset=utf-8", html.into_bytes())
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// A JSON response with `Cache-Control: no-store`. Shared with the other middleware in this crate.
pub(crate) fn json_no_store(status: StatusCode, body: &Value) -> Response {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    no_store(status, "application/json; charset=utf-8", bytes)
}

fn no_store(status: StatusCode, content_type: &'static str, body: Vec<u8>) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Express's `req.path.startsWith('/api')` plus an Accept header that asks for HTML.
fn prefers_page(path: &str, headers: &HeaderMap) -> bool {
    !path.starts_with("/api")
        && headers
            .get_all(header::ACCEPT)
            .iter()
            .any(|v| v.to_str().is_ok_and(|s| s.contains("text/html")))
}

/// A header counts only when present and non-empty, as the JS truthiness check does.
fn has_value(headers: &HeaderMap, name: &str) -> bool {
    headers.get(name).is_some_and(|v| !v.as_bytes().is_empty())
}

/// Axum middleware. Use with `axum::middleware::from_fn_with_state(policy, lan_only)`, and serve with
/// `into_make_service_with_connect_info::<SocketAddr>()`.
pub async fn lan_only(
    State(policy): State<SharedLanPolicy>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    // Never trust forwarding headers: nothing legitimate sits in front of this, and honouring them would let a
    // caller spoof a LAN address.
    for name in ["x-forwarded-for", "x-real-ip", "x-forwarded-host"] {
        req.headers_mut().remove(name);
    }
    let path = req.uri().path().to_owned();
    let wants_page = prefers_page(&path, req.headers());

    // A tunnel runs on this PC, so its visitors would look like this PC itself. Cloudflare marks what it forwards.
    if has_value(req.headers(), "cf-connecting-ip") || has_value(req.headers(), "cf-ray") {
        return refuse(
            Refusal {
                status: StatusCode::FORBIDDEN,
                error: TUNNEL_ERROR,
                code: "tunnel_refused",
                title: TUNNEL_TITLE,
                steps: TUNNEL_STEPS,
                client_ip: None,
            },
            wants_page,
        );
    }

    let client_ip = normalise_ip(&peer.ip().to_string());
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    let gate = {
        let guard = policy.read().unwrap_or_else(PoisonError::into_inner);
        decide(&guard, &client_ip, host)
    };

    match gate {
        Gate::Pass => next.run(req).await,
        Gate::BadHost => refuse(
            Refusal {
                status: StatusCode::BAD_REQUEST,
                error: BAD_HOST_ERROR,
                code: "bad_host",
                title: BAD_HOST_TITLE,
                steps: BAD_HOST_STEPS,
                client_ip: None,
            },
            wants_page,
        ),
        Gate::NotLocal => refuse(
            Refusal {
                status: StatusCode::FORBIDDEN,
                error: LAN_ERROR,
                code: "lan_only",
                title: LAN_TITLE,
                steps: LAN_STEPS,
                client_ip: Some(client_ip),
            },
            wants_page,
        ),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use axum::http::Request as HttpRequest;
    use axum::routing::get;
    use axum::Router;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn v4(s: &str) -> IpAddr {
        IpAddr::V4(s.parse().unwrap())
    }

    fn v6(s: &str) -> IpAddr {
        IpAddr::V6(s.parse().unwrap())
    }

    fn policy_with(f: impl FnOnce(&mut LanPolicy)) -> LanPolicy {
        let mut p = LanPolicy::default();
        f(&mut p);
        p
    }

    #[test]
    fn normalise_strips_mapped_prefix_and_scope() {
        assert_eq!(normalise_ip("::ffff:192.168.1.5"), "192.168.1.5");
        assert_eq!(normalise_ip("::FFFF:10.0.0.1"), "10.0.0.1");
        assert_eq!(normalise_ip("fe80::1%eth0"), "fe80::1");
        assert_eq!(normalise_ip("  10.1.1.1 "), "10.1.1.1");
        assert_eq!(normalise_ip(""), "");
        assert_eq!(normalise_ip("2001:db8::1"), "2001:db8::1");
        // Without a dot the mapped prefix is kept, as in the JS.
        assert_eq!(normalise_ip("::ffff:7f00:1"), "::ffff:7f00:1");
    }

    #[test]
    fn default_policy_allows_the_documented_v4_ranges() {
        let p = LanPolicy::default();
        for ip in [
            "127.0.0.1",
            "127.255.255.255",
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.0",
            "192.168.255.255",
            "100.64.0.0",
            "100.127.255.255",
            "169.254.0.1",
            "169.254.255.254",
        ] {
            assert!(is_allowed(v4(ip), &p), "{ip} should be allowed");
        }
    }

    #[test]
    fn default_policy_refuses_v4_edges_outside_the_ranges() {
        let p = LanPolicy::default();
        for ip in [
            "126.255.255.255",
            "128.0.0.0",
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "8.8.8.8",
            "0.0.0.0",
            "255.255.255.255",
        ] {
            assert!(!is_allowed(v4(ip), &p), "{ip} should be refused");
        }
    }

    #[test]
    fn cgnat_and_link_local_can_be_switched_off() {
        let p = policy_with(|p| {
            p.allow_cgnat = false;
            p.allow_link_local = false;
        });
        assert!(!is_allowed(v4("100.64.0.1"), &p));
        assert!(!is_allowed(v4("169.254.1.1"), &p));
        assert!(is_allowed(v4("10.1.2.3"), &p));
        assert!(!is_allowed(v6("fe80::1"), &p));
        assert!(is_allowed(v6("fd00::1"), &p));
    }

    #[test]
    fn extra_cidrs_and_ips_apply_to_v4_only() {
        let p = policy_with(|p| {
            p.extra_cidrs = vec![
                "203.0.113.0/24".into(),
                "198.51.100.200".into(),
                "0.0.0.0/0".into(),
            ];
            p.extra_ips = vec!["192.0.2.7".into()];
        });
        assert!(is_allowed(v4("203.0.113.9"), &p));
        assert!(is_allowed(v4("198.51.100.200"), &p));
        assert!(is_allowed(v4("192.0.2.7"), &p));
        // 0.0.0.0/0 matches everything, as the JS zero-length prefix does.
        assert!(is_allowed(v4("8.8.8.8"), &p));

        let narrow = policy_with(|p| {
            p.extra_cidrs = vec![
                "203.0.113.0/24".into(),
                "198.51.100.200".into(),
                "garbage/99".into(),
            ];
            p.extra_ips = vec!["192.0.2.7".into()];
        });
        assert!(!is_allowed(v4("203.0.114.1"), &narrow));
        assert!(!is_allowed(v4("198.51.100.201"), &narrow));
        assert!(!is_allowed(v4("192.0.2.8"), &narrow));
        assert!(!is_allowed(v4("8.8.8.8"), &narrow));
    }

    #[test]
    fn ipv6_allows_only_loopback_ula_and_link_local() {
        let p = LanPolicy::default();
        assert!(is_allowed(v6("::1"), &p));
        assert!(is_allowed(v6("fc00::1"), &p));
        assert!(is_allowed(v6("fdff:ffff::1"), &p));
        assert!(is_allowed(v6("fe80::1"), &p));
        assert!(is_allowed(v6("febf::1"), &p));

        assert!(!is_allowed(v6("::"), &p));
        assert!(!is_allowed(v6("::2"), &p));
        assert!(!is_allowed(v6("fbff::1"), &p));
        assert!(!is_allowed(v6("fe00::1"), &p));
        assert!(!is_allowed(v6("fec0::1"), &p));
        assert!(!is_allowed(v6("2001:db8::1"), &p));
        assert!(!is_allowed(v6("2606:4700::1111"), &p));
    }

    #[test]
    fn extra_entries_do_not_apply_to_ipv6() {
        let p = policy_with(|p| {
            p.extra_cidrs = vec!["2001:db8::/32".into()];
            p.extra_ips = vec!["2001:db8::5".into()];
        });
        assert!(!is_allowed(v6("2001:db8::5"), &p));
    }

    #[test]
    fn mapped_ipv6_is_judged_as_ipv4() {
        let p = LanPolicy::default();
        assert!(is_allowed(v6("::ffff:127.0.0.1"), &p));
        assert!(is_allowed(v6("::ffff:192.168.1.5"), &p));
        assert!(is_allowed(v6("::ffff:100.64.0.1"), &p));
        assert!(is_allowed(v6("::ffff:7f00:1"), &p));
        assert!(!is_allowed(v6("::ffff:8.8.8.8"), &p));
        assert!(!is_allowed(v6("::ffff:11.0.0.1"), &p));
    }

    #[test]
    fn host_accepts_ip_literals_with_and_without_port() {
        let p = LanPolicy::default();
        assert!(is_expected_host(Some("192.168.1.20:8765"), &p));
        assert!(is_expected_host(Some("192.168.1.20"), &p));
        assert!(is_expected_host(Some("[::1]:8765"), &p));
        assert!(is_expected_host(Some("[fe80::1]"), &p));
        assert!(is_expected_host(Some("999.1.1.1"), &p));
    }

    #[test]
    fn host_rejects_names_and_malformed_ip_shapes() {
        let p = LanPolicy::default();
        assert!(!is_expected_host(None, &p));
        assert!(!is_expected_host(Some(""), &p));
        assert!(!is_expected_host(Some("evil.example"), &p));
        assert!(!is_expected_host(Some("evil.example:8765"), &p));
        assert!(!is_expected_host(Some("localhost.evil.com"), &p));
        assert!(!is_expected_host(Some("1.2.3"), &p));
        assert!(!is_expected_host(Some("1.2.3.4.5"), &p));
        assert!(!is_expected_host(Some("1234.1.1.1"), &p));
        assert!(!is_expected_host(Some("a.b.c.d"), &p));
        assert!(!is_expected_host(Some("1..2.3"), &p));
    }

    #[test]
    fn host_accepts_localhost_in_any_case() {
        let p = LanPolicy::default();
        assert!(is_expected_host(Some("localhost"), &p));
        assert!(is_expected_host(Some("LOCALHOST:8765"), &p));
    }

    #[test]
    fn host_accepts_own_names_and_their_local_form() {
        let p = policy_with(|p| p.own_hostnames = vec!["MyPC".into(), "pc.tail1234.ts.net".into()]);
        assert!(is_expected_host(Some("mypc"), &p));
        assert!(is_expected_host(Some("MYPC:8765"), &p));
        assert!(is_expected_host(Some("mypc.local:8765"), &p));
        assert!(is_expected_host(Some("pc.tail1234.ts.net:8765"), &p));
        assert!(!is_expected_host(Some("mypc.evil"), &p));
        assert!(!is_expected_host(Some("other.local"), &p));
    }

    #[test]
    fn host_accepts_extra_hosts_case_insensitively() {
        let p = policy_with(|p| p.extra_hosts = vec!["Panel.lan".into()]);
        assert!(is_expected_host(Some("PANEL.lan:8765"), &p));
        assert!(is_expected_host(Some("panel.LAN"), &p));
        assert!(!is_expected_host(Some("panel.lan.evil"), &p));
    }

    #[test]
    fn decide_orders_peer_check_before_host_check() {
        let p = LanPolicy::default();
        assert!(matches!(
            decide(&p, "8.8.8.8", Some("192.168.1.20")),
            Gate::NotLocal
        ));
        assert!(matches!(
            decide(&p, "192.168.1.5", Some("evil.example")),
            Gate::BadHost
        ));
        assert!(matches!(
            decide(&p, "192.168.1.5", Some("192.168.1.20:8765")),
            Gate::Pass
        ));
        assert!(matches!(
            decide(&p, "", Some("192.168.1.20")),
            Gate::NotLocal
        ));
    }

    fn shared(p: LanPolicy) -> SharedLanPolicy {
        Arc::new(RwLock::new(p))
    }

    async fn echo_forwarded(headers: HeaderMap) -> String {
        headers.contains_key("x-forwarded-for").to_string()
    }

    fn app(policy: SharedLanPolicy) -> Router {
        Router::new()
            .route("/", get(|| async { "ok" }))
            .route("/api/thing", get(|| async { "ok" }))
            .route("/echo", get(echo_forwarded))
            .layer(axum::middleware::from_fn_with_state(policy, lan_only))
    }

    fn request(path: &str, peer: &str, headers: &[(&str, &str)]) -> axum::http::Request<Body> {
        let mut builder = HttpRequest::builder().uri(path);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let mut req = builder.body(Body::empty()).unwrap();
        let addr = SocketAddr::new(peer.parse().unwrap(), 5000);
        req.extensions_mut().insert(ConnectInfo(addr));
        req
    }

    async fn send(app: Router, req: axum::http::Request<Body>) -> (StatusCode, HeaderMap, String) {
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn lan_peer_with_expected_host_passes() {
        let (status, _, body) = send(
            app(shared(LanPolicy::default())),
            request("/", "192.168.1.5", &[("host", "192.168.1.20:8765")]),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn forwarding_headers_are_removed_before_the_handler() {
        let (status, _, body) = send(
            app(shared(LanPolicy::default())),
            request(
                "/echo",
                "192.168.1.5",
                &[("host", "localhost"), ("x-forwarded-for", "8.8.8.8")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "false");
    }

    #[tokio::test]
    async fn non_local_peer_gets_json_lan_only_refusal() {
        let (status, headers, body) = send(
            app(shared(LanPolicy::default())),
            request("/api/thing", "8.8.8.8", &[("host", "localhost")]),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["code"], "lan_only");
        assert_eq!(v["clientIp"], "8.8.8.8");
        assert!(v["error"].as_str().unwrap().contains("somewhere else"));
    }

    #[tokio::test]
    async fn mapped_public_peer_is_refused_with_normalised_address() {
        let (status, _, body) = send(
            app(shared(LanPolicy::default())),
            request("/api/thing", "::ffff:8.8.8.8", &[("host", "localhost")]),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["clientIp"], "8.8.8.8");
    }

    #[tokio::test]
    async fn browser_page_request_outside_api_gets_html_refusal() {
        let (status, headers, body) = send(
            app(shared(LanPolicy::default())),
            request(
                "/",
                "8.8.8.8",
                &[
                    ("host", "localhost"),
                    ("accept", "text/html,application/xhtml+xml"),
                ],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert!(body.starts_with("<!doctype html>\n<html lang=\"en\">"));
        assert!(body.contains("<title>GodlyPanel: This panel is private</title>"));
        assert!(body.contains("<h1>This panel is private</h1>"));
        assert!(body
            .contains("Reference: lan_only · your address as seen by the panel: 8.8.8.8</small>"));
        assert!(body.ends_with("</main></body></html>"));
    }

    #[tokio::test]
    async fn html_accept_on_api_path_still_gets_json() {
        let (status, headers, _) = send(
            app(shared(LanPolicy::default())),
            request(
                "/api/thing",
                "8.8.8.8",
                &[("host", "localhost"), ("accept", "text/html")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
    }

    #[tokio::test]
    async fn cloudflare_markers_are_refused_as_tunnel() {
        let (status, _, body) = send(
            app(shared(LanPolicy::default())),
            request(
                "/api/thing",
                "192.168.1.5",
                &[("host", "localhost"), ("cf-ray", "abc")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body,
            r#"{"error":"This panel can't be opened through a tunnel. Use the community view's address instead.","code":"tunnel_refused"}"#
        );

        let (status, _, _) = send(
            app(shared(LanPolicy::default())),
            request(
                "/api/thing",
                "192.168.1.5",
                &[("host", "localhost"), ("cf-connecting-ip", "1.2.3.4")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn empty_cloudflare_header_is_not_a_tunnel() {
        let (status, _, _) = send(
            app(shared(LanPolicy::default())),
            request(
                "/api/thing",
                "192.168.1.5",
                &[("host", "localhost"), ("cf-ray", "")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn bad_host_from_local_peer_gets_400() {
        let (status, _, body) = send(
            app(shared(LanPolicy::default())),
            request(
                "/api/thing",
                "192.168.1.5",
                &[("host", "evil.example:8765")],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["code"], "bad_host");
        assert!(v.get("clientIp").is_none());
    }

    #[tokio::test]
    async fn policy_changes_apply_to_the_next_request() {
        let policy = shared(LanPolicy::default());
        let refused = send(
            app(policy.clone()),
            request("/api/thing", "203.0.113.9", &[("host", "localhost")]),
        )
        .await;
        assert_eq!(refused.0, StatusCode::FORBIDDEN);

        policy
            .write()
            .unwrap()
            .extra_cidrs
            .push("203.0.113.0/24".into());
        let allowed = send(
            app(policy.clone()),
            request("/api/thing", "203.0.113.9", &[("host", "localhost")]),
        )
        .await;
        assert_eq!(allowed.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn poisoned_lock_still_answers() {
        let policy = shared(LanPolicy::default());
        let poisoner = policy.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.write().unwrap();
            panic!("poison the lock");
        })
        .join();
        assert!(policy.is_poisoned());
        let (status, _, _) = send(
            app(policy),
            request("/api/thing", "192.168.1.5", &[("host", "localhost")]),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
}
