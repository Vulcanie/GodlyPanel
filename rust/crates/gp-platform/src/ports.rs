//! Which process listens (TCP) on which port. A server's own ports are a sure way to tell which of several Java programs is its own.

use std::collections::HashMap;

/// Ids of the programs listening on any of these ports.
pub fn port_owners(ports: &[u16]) -> Vec<u32> {
    let wanted: Vec<u16> = ports.iter().copied().filter(|p| *p > 0).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut owners: Vec<u32> = listening_ports_by_pid()
        .into_iter()
        .filter(|(_, list)| list.iter().any(|p| wanted.contains(p)))
        .map(|(pid, _)| pid)
        .collect();
    owners.sort_unstable();
    owners
}

/// Every process that listens on TCP, with the ports it listens on. Empty when the system would not say.
pub fn listening_ports_by_pid() -> HashMap<u32, Vec<u16>> {
    let mut map = platform_listeners();
    for ports in map.values_mut() {
        ports.sort_unstable();
        ports.dedup();
    }
    map
}

#[cfg(windows)]
fn platform_listeners() -> HashMap<u32, Vec<u16>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // `netstat` ships with every Windows and needs no elevation for `-o`.
    let output = std::process::Command::new("netstat")
        .args(["-ano", "-p", "tcp"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let mut map = parse_netstat(&output.map_or_else(
        |_| String::new(),
        |o| String::from_utf8_lossy(&o.stdout).into_owned(),
    ));
    // IPv6 listeners are listed separately.
    if let Ok(o) = std::process::Command::new("netstat")
        .args(["-ano", "-p", "tcpv6"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        for (pid, ports) in parse_netstat(&String::from_utf8_lossy(&o.stdout)) {
            map.entry(pid).or_default().extend(ports);
        }
    }
    map
}

#[cfg(unix)]
fn platform_listeners() -> HashMap<u32, Vec<u16>> {
    use std::fs;
    let mut by_inode: HashMap<String, u16> = HashMap::new();
    for file in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = fs::read_to_string(file) {
            for (port, inode) in parse_proc_net_tcp(&text) {
                by_inode.insert(inode, port);
            }
        }
    }
    let mut map: HashMap<u32, Vec<u16>> = HashMap::new();
    if by_inode.is_empty() {
        return map;
    }
    let Ok(entries) = fs::read_dir("/proc") else {
        return map;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        // Other users' processes refuse to show their sockets; that is fine, the servers are ours.
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(target) = fs::read_link(fd.path()) else {
                continue;
            };
            let target = target.to_string_lossy();
            let inode = target
                .strip_prefix("socket:[")
                .and_then(|t| t.strip_suffix(']'));
            if let Some(port) = inode.and_then(|i| by_inode.get(i)) {
                map.entry(pid).or_default().push(*port);
            }
        }
    }
    map
}

/// Parse `netstat -ano` output into pid → listening ports. Lines look like
/// `  TCP    0.0.0.0:25565    0.0.0.0:0    LISTENING    1234`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_netstat(text: &str) -> HashMap<u32, Vec<u16>> {
    let mut map: HashMap<u32, Vec<u16>> = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5
            || !f[0].eq_ignore_ascii_case("TCP")
            || !f[3].eq_ignore_ascii_case("LISTENING")
        {
            continue;
        }
        // The port is after the last colon, which also handles `[::]:25565`.
        let port = f[1].rsplit(':').next().and_then(|p| p.parse::<u16>().ok());
        let pid = f[4].parse::<u32>().ok();
        if let (Some(port), Some(pid)) = (port, pid) {
            map.entry(pid).or_default().push(port);
        }
    }
    map
}

/// Parse `/proc/net/tcp{,6}` into (port, socket inode) for sockets in the listen state (`0A`).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn parse_proc_net_tcp(text: &str) -> Vec<(u16, String)> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 || f[3] != "0A" {
            continue;
        }
        let port = f[1]
            .rsplit(':')
            .next()
            .and_then(|p| u16::from_str_radix(p, 16).ok());
        if let Some(port) = port {
            out.push((port, f[9].to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn parses_netstat_listeners_only() {
        let text = "\nActive Connections\n\n  Proto  Local Address          Foreign Address        State           PID\n  TCP    0.0.0.0:25565          0.0.0.0:0              LISTENING       1234\n  TCP    [::]:27015             [::]:0                 LISTENING       1234\n  TCP    10.0.0.2:5000          1.2.3.4:443            ESTABLISHED     99\n";
        let map = parse_netstat(text);
        assert_eq!(map.len(), 1);
        assert_eq!(map[&1234], vec![25565, 27015]);
    }

    #[test]
    fn parses_proc_net_tcp_listen_state() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 00000000:63DD 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 55555 1 0000000000000000 100 0 0 10 0\n   1: 0100007F:1F90 0100007F:D2A4 01 00000000:00000000 00:00000000 00000000  1000        0 66666 1 0000000000000000 20 4 30 10 -1\n";
        assert_eq!(parse_proc_net_tcp(text), vec![(25565, "55555".to_string())]);
    }

    #[test]
    fn finds_the_owner_of_a_port_we_hold() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let owners = port_owners(&[port]);
        assert!(owners.contains(&std::process::id()), "owners: {owners:?}");
        assert!(port_owners(&[]).is_empty());
    }
}
