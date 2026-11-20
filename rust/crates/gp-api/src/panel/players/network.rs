//! "Can my friends actually join?" (Node's `services/firewallCheck.js` and the network routes of `routes/operations.js`): the
//! ports the players need, whether Windows Firewall lets them in, this PC's addresses, and adding the missing rules (with
//! Windows' own permission prompt). The firewall is read with the same PowerShell script Node ran.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::response::Response;
use base64::Engine;
use serde_json::{json, Value};

use super::{require_operator, require_permission, server_of, PlayersHost};
use crate::routes::{error_response, json_body, json_response, Caller};

/// How long a read of the firewall stays good (Node's `CACHE_MS`).
const CACHE: Duration = Duration::from_secs(30);

/// One port players need, and the protocol they use.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Need {
    port: u32,
    protocol: &'static str,
    label: String,
}

impl Need {
    fn json(&self) -> Value {
        json!({ "port": self.port, "protocol": self.protocol, "label": self.label })
    }
}

/// The record's port field, as a whole number above zero.
fn port_field(server: &Value, key: &str) -> Option<u32> {
    server
        .get(key)
        .and_then(Value::as_u64)
        .filter(|p| *p > 0)
        .and_then(|p| u32::try_from(p).ok())
}

/// Node's `portsPlayersNeed`: the ports other people need to reach to join this server, with the protocol each uses.
fn ports_players_need(p: &PlayersHost, server: &Value) -> Vec<Need> {
    let mut needs: Vec<Need> = Vec::new();
    let mut add = |port: Option<u32>, protocol: &'static str, label: &str| {
        if let Some(port) = port.filter(|p| *p > 0) {
            if !needs
                .iter()
                .any(|n| n.port == port && n.protocol == protocol)
            {
                needs.push(Need {
                    port,
                    protocol,
                    label: label.to_string(),
                });
            }
        }
    };
    let port = port_field(server, "port");
    let query = port_field(server, "queryPort");
    let kind = server
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "minecraft" => add(port, "TCP", "Game port"),
        "7days" => {
            add(port, "TCP", "Game port");
            for offset in 0..=2 {
                add(Some(port.unwrap_or(0) + offset), "UDP", "Game port");
            }
        }
        "satisfactory" => {
            add(port, "UDP", "Game port");
            add(port, "TCP", "Game port");
            add(query, "TCP", "Reliable messaging port");
        }
        // Windrose's servers run in invite-code mode: players join through the game's own relay, on no port of the server's.
        "windrose" => {}
        _ => {
            add(port, "UDP", "Game port");
            // Palworld's query port is its REST API, which only the panel uses.
            if kind != "Palword" {
                for implicit in implicit_of(p, server) {
                    let precaution = implicit
                        .get("precaution")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let offset = implicit.get("offset").and_then(Value::as_u64).unwrap_or(0);
                    let label = implicit
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !precaution {
                        if let Some(base) = port {
                            add(
                                Some(base + u32::try_from(offset).unwrap_or(0)),
                                "UDP",
                                label,
                            );
                        }
                    }
                }
                if let Some(q) = query {
                    if Some(q) != port {
                        add(Some(q), "UDP", "Query port");
                    }
                }
            }
        }
    }
    needs
}

/// The ports a game keeps beside its game port, from its template (Node's `implicitPortsOf(templateOfServer(server))`).
fn implicit_of(_p: &PlayersHost, server: &Value) -> Vec<Value> {
    super::ports::implicit_of(server)
}

/// Node's `noteFor`: something to tell the owner about a game whose ports work differently.
fn note_for(server: &Value) -> Value {
    if server.get("type").and_then(Value::as_str) == Some("windrose") {
        return json!("Windrose players join with the server's invite code, through the game's own relay, so no port needs opening. (If you turn on direct connection in the server's settings, that changes: open the port you choose there.)");
    }
    Value::Null
}

/// Node's `UNSET`: a filter field that limits nothing (blank, "Any" or "*").
fn unset(text: &str) -> bool {
    let t = text.trim();
    t.is_empty() || t.eq_ignore_ascii_case("any") || t == "*"
}

/// Node's `setOrAny`: a rule's list (adapters, local addresses) limits nothing.
fn set_or_any(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => items
            .iter()
            .all(|v| unset(&crate::routes::js_string(Some(v)))),
        Some(other) => unset(&crate::routes::js_string(Some(other))),
    }
}

/// Node's `portCovered`: does a rule's port list ("Any", "8892", "8892-8895", "1,2") include this port?
fn port_covered(spec: Option<&Value>, port: u32) -> bool {
    let list: Vec<String> = match spec {
        None | Some(Value::Null) => vec![String::new()],
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| crate::routes::js_string(Some(v)))
            .collect(),
        Some(other) => vec![crate::routes::js_string(Some(other))],
    };
    if list.is_empty() {
        return true;
    }
    list.iter().any(|item| {
        item.split(',').any(|part| {
            let p = part.trim();
            if p.is_empty() || p.eq_ignore_ascii_case("any") {
                return true;
            }
            if let Some((a, b)) = p.split_once('-') {
                if let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>()) {
                    return port >= a && port <= b;
                }
                return false;
            }
            p.parse::<u32>().is_ok_and(|n| n == port)
        })
    })
}

/// Node's `protocolCovered`.
fn protocol_covered(rule: Option<&Value>, wanted: &str) -> bool {
    let p = crate::routes::js_string(rule).to_ascii_uppercase();
    p == "ANY"
        || p.is_empty()
        || p == wanted
        || (wanted == "TCP" && p == "6")
        || (wanted == "UDP" && p == "17")
}

/// Node's `expandEnv` and `samePath`: a program path, with `%VAR%` filled in, compared without case.
fn same_path(a: &str, b: &str) -> bool {
    let expand = |text: &str| {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find('%') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            match after.find('%') {
                Some(end) => {
                    let key = &after[..end];
                    match std::env::var(key) {
                        Ok(value) => out.push_str(&value),
                        Err(_) => out.push_str(&format!("%{key}%")),
                    }
                    rest = &after[end + 1..];
                }
                None => {
                    out.push('%');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out.replace('/', "\\").trim_end_matches('\\').to_lowercase()
    };
    expand(a) == expand(b)
}

/// Node's `profilesOf`: the networks a rule applies to.
fn profiles_of(rule: &Value) -> String {
    let p = crate::routes::js_string(rule.get("profile"));
    let p = if p.is_empty() { "Any".to_string() } else { p };
    if p.to_ascii_lowercase().contains("any") || p.to_ascii_lowercase().contains("all") {
        return "all networks".into();
    }
    p.split(',')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Node's `evaluateFirewall`: for each port a server needs, whether a rule lets it in.
fn evaluate(needs: &[Need], programs: &[String], rules: &[Value]) -> Vec<Value> {
    needs
        .iter()
        .map(|need| {
            let hit = rules.iter().find(|rule| {
                if crate::routes::truthy(rule.get("restricted")) {
                    return false;
                }
                if rule
                    .get("service")
                    .is_some_and(|s| !unset(&crate::routes::js_string(Some(s))))
                {
                    return false;
                }
                if rule
                    .get("package")
                    .is_some_and(|s| !unset(&crate::routes::js_string(Some(s))))
                {
                    return false;
                }
                let interface_type = crate::routes::js_string(rule.get("interfaceType"));
                let interface_ok = interface_type.is_empty()
                    || interface_type.eq_ignore_ascii_case("any")
                    || interface_type.eq_ignore_ascii_case("all");
                if !set_or_any(rule.get("interfaces")) || !interface_ok {
                    return false;
                }
                if !set_or_any(rule.get("localAddress")) {
                    return false;
                }
                if !protocol_covered(rule.get("protocol"), need.protocol) {
                    return false;
                }
                let program = match rule.get("program") {
                    None | Some(Value::Null) => "Any".to_string(),
                    Some(v) => crate::routes::js_string(Some(v)),
                };
                let program_matches = program.eq_ignore_ascii_case("any")
                    || programs.iter().any(|exe| same_path(&program, exe));
                program_matches && port_covered(rule.get("localPort"), need.port)
            });
            let remote: Vec<String> = match hit.and_then(|h| h.get("remote")) {
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|v| crate::routes::js_string(Some(v)))
                    .collect(),
                Some(other) => vec![crate::routes::js_string(Some(other))],
                None => Vec::new(),
            };
            let remote: Vec<String> = remote.into_iter().filter(|r| !r.is_empty()).collect();
            let lan_only = hit.is_some()
                && !remote.is_empty()
                && !remote
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case("any") || r == "*");
            let (rule_name, networks, public_too) = match hit {
                Some(rule) => {
                    let profile = crate::routes::js_string(rule.get("profile"));
                    let public = profile.to_ascii_lowercase().contains("any")
                        || profile.to_ascii_lowercase().contains("public");
                    (
                        rule.get("name")
                            .map_or(Value::Null, |n| json!(crate::routes::js_string(Some(n)))),
                        json!(profiles_of(rule)),
                        public,
                    )
                }
                None => (Value::Null, Value::Null, false),
            };
            let mut row = need.json();
            row["open"] = json!(hit.is_some());
            row["lanOnly"] = json!(lan_only);
            row["rule"] = rule_name;
            row["networks"] = networks;
            row["publicToo"] = json!(public_too);
            row
        })
        .collect()
}

/// Node's `readFirewallRules`: every enabled inbound allow rule, from the script. Cached for 30 seconds unless forced.
fn read_rules(p: &PlayersHost, force: bool) -> Result<Vec<Value>, String> {
    if let Ok(cache) = p.firewall.lock() {
        if let Some((at, rules)) = cache.as_ref() {
            if !force && at.elapsed() < CACHE {
                return Ok(rules.clone());
            }
        }
    }
    let script = script_path("firewall-rules.ps1");
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't read Windows Firewall: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() && stdout.trim().is_empty() {
        return Err(format!(
            "Couldn't read Windows Firewall: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let parsed: Value = serde_json::from_str(stdout.trim())
        .map_err(|_| "Couldn't understand what Windows Firewall returned.".to_string())?;
    let rules: Vec<Value> = match parsed {
        Value::Array(items) => items,
        Value::Null => Vec::new(),
        other => vec![other],
    }
    .into_iter()
    .filter(|v| crate::routes::truthy(Some(v)))
    .collect();
    if let Ok(mut cache) = p.firewall.lock() {
        *cache = Some((Instant::now(), rules.clone()));
    }
    Ok(rules)
}

/// Node's `programsOf`: the game's own program paths (its running processes, its start program, its launch program).
async fn programs_of(p: &PlayersHost, server: &Value) -> Vec<String> {
    let mut programs: Vec<String> = Vec::new();
    if let Some(entry) = super::entry_of(server) {
        let found = p.panel.process.engine.find_processes(&entry).await;
        for proc_info in found.owned {
            if let Some(exe) = proc_info.exe {
                programs.push(exe.to_string_lossy().into_owned());
            }
        }
        if let Some(name) = entry.process_name.as_deref().filter(|n| !n.is_empty()) {
            if let Some(dir) = entry
                .install_dir
                .as_deref()
                .filter(|d| !d.is_empty())
                .map(|_| {
                    entry
                        .working_dir
                        .clone()
                        .filter(|w| !w.is_empty())
                        .or_else(|| entry.install_dir.clone())
                        .unwrap_or_default()
                })
            {
                programs.push(PathBuf::from(dir).join(name).to_string_lossy().into_owned());
            }
        }
        if let Some(launch) = entry.launch.as_ref() {
            programs.push(launch.exe.clone());
        }
    }
    programs.sort();
    programs.dedup();
    programs
}

/// Node's `firewallReport`: the needs, and for each whether the firewall lets it in.
pub(crate) async fn firewall_report(p: &PlayersHost, server: &Value, force: bool) -> Value {
    let needs = ports_players_need(p, server);
    let needs_json: Vec<Value> = needs.iter().map(Need::json).collect();
    let unknown_ports = |needs: &[Need]| -> Vec<Value> {
        needs
            .iter()
            .map(|n| {
                let mut row = n.json();
                row["open"] = Value::Null;
                row
            })
            .collect()
    };
    if !cfg!(windows) {
        // This daemon can't read or change the firewall here: it says so, and has no commands to offer.
        return json!({
            "readable": false,
            "unsupported": true,
            "error": "The panel doesn't manage this machine's firewall. Open the ports with the commands below.",
            "needs": needs_json,
            "note": note_for(server),
            "advice": { "tool": "none", "commands": [] },
            "ports": unknown_ports(&needs),
        });
    }
    let rules = match read_rules(p, force) {
        Ok(rules) => rules,
        Err(message) => {
            return json!({
                "readable": false,
                "error": message,
                "needs": needs_json,
                "note": note_for(server),
                "ports": unknown_ports(&needs),
            });
        }
    };
    let programs = programs_of(p, server).await;
    let ports = evaluate(&needs, &programs, &rules);
    let all_open = !ports.is_empty() && ports.iter().all(|p| p["open"] == json!(true));
    let missing: Vec<Value> = ports
        .iter()
        .filter(|p| p["open"] != json!(true))
        .cloned()
        .collect();
    json!({
        "readable": true,
        "needs": needs_json,
        "ports": ports,
        "note": note_for(server),
        "allOpen": all_open,
        "missing": missing,
    })
}

/// Node's `ruleNameFor`.
fn rule_name(server: &Value) -> String {
    let raw = crate::routes::js_string(server.get("name"));
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        .collect();
    let cut: String = cleaned.trim().chars().take(60).collect();
    format!(
        "GodlyPanel - {}",
        if cut.is_empty() { "server" } else { &cut }
    )
}

/// Node's `ruleCommands`: the commands that would open the ports. Nothing here runs them.
fn rule_commands(server: &Value, ports: &[Value], public_networks: bool) -> Result<Value, String> {
    let name = rule_name(server);
    let profile = if public_networks {
        "Any"
    } else {
        "Private,Domain"
    };
    let mut tcp: Vec<u32> = Vec::new();
    let mut udp: Vec<u32> = Vec::new();
    for port in ports {
        let number = port["port"].as_u64().unwrap_or(0);
        if !(1..=65535).contains(&number) {
            return Err("A port in that list isn't valid.".into());
        }
        let number = number as u32;
        let list = match port["protocol"].as_str() {
            Some("TCP") => &mut tcp,
            Some("UDP") => &mut udp,
            _ => continue,
        };
        if !list.contains(&number) {
            list.push(number);
        }
    }
    let mut commands: Vec<String> = Vec::new();
    for (protocol, mut list) in [("TCP", tcp), ("UDP", udp)] {
        if list.is_empty() {
            continue;
        }
        list.sort_unstable();
        let joined: Vec<String> = list.iter().map(u32::to_string).collect();
        commands.push(format!(
            "New-NetFirewallRule -DisplayName '{name} ({protocol})' -Direction Inbound -Action Allow -Protocol {protocol} -LocalPort {} -Profile {profile} | Out-Null",
            joined.join(",")
        ));
    }
    Ok(json!({ "name": name, "profile": profile, "commands": commands }))
}

/// Node's `runElevated`: runs the commands with administrator rights; Windows shows its usual prompt.
fn run_elevated(commands: &[String]) -> Result<(), String> {
    let script = commands.join("; ");
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let argument = format!(
        "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-EncodedCommand','{encoded}'"
    );
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &argument])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't add the rule: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.to_ascii_lowercase().contains("cancel") {
        return Err("The permission prompt was declined, so nothing was changed.".into());
    }
    Err(format!("Couldn't add the rule: {stderr}"))
}

fn script_path(name: &str) -> PathBuf {
    std::env::var_os("GHP_RESOURCE_ROOT")
        .map_or_else(|| PathBuf::from("resources"), PathBuf::from)
        .join("scripts")
        .join(name)
}

/// `GET /api/server/:serverName/network`: this PC's addresses, what the firewall does about the ports, and what the router needs.
pub async fn show(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let identity = match require_operator(&p, &caller) {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let server = match server_of(&p, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    if let Err(refused) =
        require_permission(&p, &identity, &super::name_of(&server), "server.control")
    {
        return refused;
    }
    let force = query_has(query.as_deref(), "refresh", "1");
    let firewall = firewall_report(&p, &server, force).await;
    let needs = firewall["needs"].as_array().cloned().unwrap_or_default();
    let game_port = needs
        .iter()
        .find(|n| n["label"] == json!("Game port"))
        .or_else(|| needs.first())
        .and_then(|n| n["port"].as_u64());
    let lan: Vec<Value> = lan_addresses()
        .into_iter()
        .map(|(name, address)| {
            let join = match game_port {
                Some(port) => format!("{address}:{port}"),
                None => address.clone(),
            };
            json!({ "name": name, "address": address, "join": join })
        })
        .collect();
    json_response(
        200,
        &json!({ "lan": lan, "firewall": firewall, "router": needs }),
    )
}

/// Whether a query string has `key=value`.
fn query_has(query: Option<&str>, key: &str, value: &str) -> bool {
    query.is_some_and(|q| q.split('&').any(|pair| pair == format!("{key}={value}")))
}

/// The addresses this PC has on its local networks (Node's `lanAddresses`).
fn lan_addresses() -> Vec<(String, String)> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|socket| {
        socket.connect("192.0.2.1:9")?;
        socket.local_addr()
    });
    match probe.map(|addr| addr.ip()) {
        Ok(std::net::IpAddr::V4(ip))
            if !ip.is_unspecified() && !(ip.octets()[0] == 169 && ip.octets()[1] == 254) =>
        {
            vec![("primary".to_string(), ip.to_string())]
        }
        _ => Vec::new(),
    }
}

/// `POST /api/server/:serverName/network/firewall-rule`: opens the server's ports in Windows Firewall, for an administrator.
pub async fn add_rule(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let identity = match require_operator(&p, &caller) {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let server = match server_of(&p, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    if identity.role != "admin" {
        return error_response(
            403,
            "Only an administrator can change the firewall.",
            Some("forbidden"),
        );
    }
    let fields = json_body(&body);
    let firewall = firewall_report(&p, &server, true).await;
    if firewall["unsupported"] == json!(true) {
        return json_response(
            200,
            &json!({
                "changed": false,
                "unsupported": true,
                "message": firewall["error"],
                "advice": firewall["advice"],
            }),
        );
    }
    let candidates: Vec<Value> = match firewall.get("missing").and_then(Value::as_array) {
        Some(list) => list.clone(),
        None => firewall["needs"].as_array().cloned().unwrap_or_default(),
    };
    let missing: Vec<Value> = candidates
        .into_iter()
        .filter(|p| p.get("open") != Some(&json!(true)))
        .collect();
    if missing.is_empty() {
        return json_response(
            200,
            &json!({ "changed": false, "message": "Every port is already allowed." }),
        );
    }
    let public = fields.get("publicNetworks") == Some(&json!(true));
    let plan = match rule_commands(&server, &missing, public) {
        Ok(plan) => plan,
        Err(message) => return error_response(500, &message, None),
    };
    if fields.get("dryRun") == Some(&json!(true)) {
        let mut out = json!({ "changed": false });
        merge_into(&mut out, &plan);
        return json_response(200, &out);
    }
    let commands: Vec<String> = plan["commands"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let elevated = tokio::task::spawn_blocking(move || run_elevated(&commands)).await;
    match elevated {
        Ok(Ok(())) => {}
        Ok(Err(message)) => return error_response(500, &message, None),
        Err(err) => return error_response(500, &err.to_string(), None),
    }
    if let Ok(mut cache) = p.firewall.lock() {
        *cache = None;
    }
    let server_name = super::name_of(&server);
    let opened: Vec<String> = missing
        .iter()
        .map(|p| {
            format!(
                "{}/{}",
                p["port"],
                p["protocol"].as_str().unwrap_or_default()
            )
        })
        .collect();
    super::log(
        &p,
        "firewall.rule_added",
        Some(&server_name),
        gp_process::activity::Level::Info,
        format!(
            "{}: Opened {} in Windows Firewall for {server_name}.",
            identity.username,
            opened.join(", ")
        ),
        None,
    );
    let after = firewall_report(&p, &server, true).await;
    let mut out = json!({ "changed": true });
    merge_into(&mut out, &plan);
    out["firewall"] = after;
    json_response(200, &out)
}

/// Adds every key of `source` to `target`, in order (Node's spread).
fn merge_into(target: &mut Value, source: &Value) {
    if let (Value::Object(t), Value::Object(s)) = (target, source) {
        for (k, v) in s {
            t.insert(k.clone(), v.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_lists_cover_single_ports_ranges_and_any() {
        assert!(port_covered(Some(&json!("8892")), 8892));
        assert!(port_covered(Some(&json!("8890-8895")), 8893));
        assert!(!port_covered(Some(&json!("8890-8895")), 8896));
        assert!(port_covered(Some(&json!("Any")), 1));
        assert!(port_covered(Some(&json!(["1,2", "3"])), 3));
        assert!(port_covered(None, 9));
    }

    #[test]
    fn unlimited_filters_are_recognised() {
        assert!(set_or_any(Some(&json!(["Any"]))));
        assert!(set_or_any(Some(&json!("*"))));
        assert!(!set_or_any(Some(&json!(["10.0.0.1"]))));
    }

    #[test]
    fn a_rule_for_the_port_opens_it() {
        let needs = vec![Need {
            port: 25565,
            protocol: "TCP",
            label: "Game port".into(),
        }];
        let rules = vec![json!({
            "name": "Java",
            "profile": "Private, Domain",
            "protocol": "TCP",
            "localPort": ["25565"],
            "program": "Any",
            "interfaces": ["Any"],
            "interfaceType": "Any",
            "localAddress": ["Any"],
            "remote": ["Any"],
        })];
        let got = evaluate(&needs, &[], &rules);
        assert_eq!(got[0]["open"], json!(true));
        assert_eq!(got[0]["rule"], json!("Java"));
        assert_eq!(got[0]["networks"], json!("Private and Domain"));
        assert_eq!(got[0]["lanOnly"], json!(false));
    }

    #[test]
    fn rule_commands_sort_ports_and_name_the_server() {
        let server = json!({ "name": "Valheim #1!" });
        let plan = rule_commands(
            &server,
            &[
                json!({ "port": 2457, "protocol": "UDP", "label": "x" }),
                json!({ "port": 2456, "protocol": "UDP", "label": "y" }),
            ],
            false,
        )
        .unwrap();
        assert_eq!(plan["name"], json!("GodlyPanel - Valheim 1"));
        assert_eq!(plan["profile"], json!("Private,Domain"));
        assert_eq!(
            plan["commands"][0],
            json!("New-NetFirewallRule -DisplayName 'GodlyPanel - Valheim 1 (UDP)' -Direction Inbound -Action Allow -Protocol UDP -LocalPort 2456,2457 -Profile Private,Domain | Out-Null")
        );
    }
}
