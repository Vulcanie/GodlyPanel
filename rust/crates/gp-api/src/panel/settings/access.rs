//! Where the panel can be opened from (Node's `GET /api/settings/access`, `services/firewallCheck.js` `lanAddresses` and
//! `services/tailscale.js`). Tailscale is read from its own `status --json`; nothing here changes it.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

/// This PC's address on the network it routes outside through. Node lists every interface; the standard library has no
/// interface list, so this is the primary address only (a known gap, listed in the report).
pub fn lan_addresses() -> Vec<(String, String)> {
    let probe = UdpSocket::bind("0.0.0.0:0").and_then(|socket| {
        socket.connect("192.0.2.1:9")?;
        socket.local_addr()
    });
    match probe.map(|addr| addr.ip()) {
        Ok(IpAddr::V4(ip)) if !ip.is_unspecified() && !is_link_local(ip) => {
            vec![("primary".to_string(), ip.to_string())]
        }
        _ => Vec::new(),
    }
}

fn is_link_local(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 169 && b == 254
}

/// Node's `inMesh`: the 100.64.0.0/10 range that Tailscale and ZeroTier use.
pub fn in_mesh(address: &str) -> bool {
    let parts: Vec<u32> = address.split('.').filter_map(|p| p.parse().ok()).collect();
    matches!(parts.as_slice(), [100, b, ..] if (64..=127).contains(b))
}

/// The panel's public port: `GP_PUBLIC_PORT`, then `GHP_PORT`, then `http.port` (Node's `panelPort`).
pub fn panel_port(config_port: u16) -> u16 {
    let from_env = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .filter(|p| *p != 0)
    };
    from_env("GP_PUBLIC_PORT")
        .or_else(|| from_env("GHP_PORT"))
        .unwrap_or(config_port)
}

/// The Tailscale executable, where its installer puts it.
fn tailscale_exe() -> Option<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .map(|name| {
            let base = std::env::var(name).unwrap_or_else(|_| {
                if *name == "ProgramFiles" {
                    "C:\\Program Files".into()
                } else {
                    "C:\\Program Files (x86)".into()
                }
            });
            PathBuf::from(base).join("Tailscale").join("tailscale.exe")
        })
        .find(|p| p.exists())
}

/// Node's `parseTailscale`: the few fields the panel uses, from `tailscale status --json`.
pub fn parse_tailscale(json: &Value) -> Value {
    let self_node = json.get("Self").cloned().unwrap_or(Value::Null);
    let ips_source = self_node
        .get("TailscaleIPs")
        .or_else(|| json.get("TailscaleIPs"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ips: Vec<Value> = ips_source
        .iter()
        .filter_map(Value::as_str)
        .filter(|ip| ip.parse::<Ipv4Addr>().is_ok())
        .map(|ip| json!(ip))
        .collect();
    let dns = self_node
        .get("DNSName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_end_matches('.')
        .to_lowercase();
    let state = json
        .get("BackendState")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string();
    let short = dns
        .split('.')
        .next()
        .filter(|_| !dns.is_empty())
        .map(str::to_string);
    json!({
        "state": state,
        "running": state == "Running",
        "ips": ips,
        "dnsName": if dns.is_empty() { Value::Null } else { json!(dns) },
        "shortName": short.map_or(Value::Null, |s| json!(s)),
        "tailnet": json.pointer("/CurrentTailnet/Name").cloned().unwrap_or(Value::Null),
        "peers": json.get("Peer").and_then(Value::as_object).map_or(0, |m| m.len()),
    })
}

/// `{ installed: false }`, or the parsed status. An install that does not answer is reported as unavailable, as Node does.
pub async fn tailscale_status() -> Value {
    let Some(exe) = tailscale_exe() else {
        return json!({ "installed": false });
    };
    let run = tokio::task::spawn_blocking(move || {
        std::process::Command::new(exe)
            .args(["status", "--json"])
            .output()
    });
    let output = tokio::time::timeout(Duration::from_secs(8), run).await;
    let parsed = match output {
        Ok(Ok(Ok(out))) => serde_json::from_slice::<Value>(&out.stdout).ok(),
        _ => None,
    };
    match parsed {
        Some(json) => {
            let mut value = json!({ "installed": true });
            if let (Some(map), Value::Object(fields)) =
                (value.as_object_mut(), parse_tailscale(&json))
            {
                map.extend(fields);
            }
            value
        }
        None => json!({
            "installed": true,
            "running": false,
            "state": "Unavailable",
            "ips": [],
            "dnsName": null,
            "shortName": null,
            "tailnet": null,
            "peers": 0,
            "error": "no answer",
        }),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn mesh_range_is_100_64_to_127() {
        assert!(in_mesh("100.64.0.1"));
        assert!(in_mesh("100.127.255.254"));
        assert!(!in_mesh("100.128.0.1"));
        assert!(!in_mesh("100.63.0.1"));
        assert!(!in_mesh("192.168.1.5"));
    }

    #[test]
    fn port_precedence_follows_node() {
        assert_eq!(panel_port(8765), 8765);
    }

    #[test]
    fn parses_tailscale_status_like_node() {
        let raw = json!({
            "BackendState": "Running",
            "Self": { "TailscaleIPs": ["100.80.1.2", "fd7a::1"], "DNSName": "Desk.Tail1234.ts.net." },
            "CurrentTailnet": { "Name": "example.com" },
            "Peer": { "a": {}, "b": {} }
        });
        let value = parse_tailscale(&raw);
        assert_eq!(value["state"], json!("Running"));
        assert_eq!(value["running"], json!(true));
        assert_eq!(value["ips"], json!(["100.80.1.2"]));
        assert_eq!(value["dnsName"], json!("desk.tail1234.ts.net"));
        assert_eq!(value["shortName"], json!("desk"));
        assert_eq!(value["tailnet"], json!("example.com"));
        assert_eq!(value["peers"], json!(2));
    }

    #[test]
    fn link_local_is_not_a_lan_address() {
        assert!(is_link_local(Ipv4Addr::new(169, 254, 3, 4)));
        assert!(!is_link_local(Ipv4Addr::new(192, 168, 3, 4)));
    }
}
