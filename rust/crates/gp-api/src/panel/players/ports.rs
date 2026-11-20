//! The ports of each server (Node's `services/serverPorts.js`, and the port routes of `routes/api.js`): what a server uses, what its
//! game keeps beside the game port, the check that a change is safe, and the list of who has which port.
//!
//! Not ported yet: the rewrite of a created server's start script and game config files when its ports change (Node's
//! `applyPorts` file half, with `SCRIPT_FLAGS` and `CONFIG_BINDINGS`). Such a change is refused with `not_ported` rather than
//! recorded without the files. Reading ports out of start scripts (ARK) is also not ported: the record's ports are used.

use std::collections::BTreeMap;
use std::net::{TcpListener, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use serde_json::{json, Map, Value};

use super::{admin_and_server, entry_of, is_running, name_of, status_of, PlayersHost};
use crate::routes::{error_response, js_string, json_body, json_response, Caller};

/// The port keys a server records, in Node's `PORT_LABELS` order.
const KEYS: [&str; 4] = ["port", "queryPort", "rconPort", "telnetPort"];

/// What each port key is called to people (Node's `PORT_LABELS`).
fn label_of(key: &str) -> &str {
    match key {
        "port" => "Game port",
        "queryPort" => "Query port",
        "rconPort" => "RCON port",
        "telnetPort" => "Telnet port",
        other => other,
    }
}

/// The directory the packs are read from (`GP_GAMES_DIR`, else `games` beside the daemon).
fn games_dir() -> PathBuf {
    std::env::var("GP_GAMES_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map_or_else(|| PathBuf::from("games"), PathBuf::from)
}

/// The game's pack for a server's type, if it has one.
fn pack_of(server: &Value) -> Option<Value> {
    let kind = js_string(server.get("type"));
    gp_games::load_all_packs(&games_dir())
        .ok()?
        .into_iter()
        .map(|pack| pack.value)
        .find(|value| value.pointer("/game/type").and_then(Value::as_str) == Some(kind.as_str()))
}

/// The built-in templates (the same list the look area serves), read once.
fn inline_templates() -> &'static Vec<Value> {
    static TEMPLATES: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    TEMPLATES.get_or_init(|| {
        serde_json::from_str::<Vec<Value>>(include_str!("../look/inline_templates.json"))
            .unwrap_or_default()
    })
}

/// The built-in template for a server's type, if there is one (Node's `templateOfServer`).
fn template_of(server: &Value) -> Option<&'static Value> {
    let kind = js_string(server.get("type"));
    let same: Vec<&Value> = inline_templates()
        .iter()
        .filter(|t| t.get("type").and_then(Value::as_str) == Some(kind.as_str()))
        .collect();
    // Two templates can share a type (the two ARKs); the update app id settles which.
    let app = js_string(server.get("updateAppId"));
    same.iter()
        .copied()
        .find(|t| {
            !app.is_empty() && t.get("updateAppId").and_then(Value::as_str) == Some(app.as_str())
        })
        .or_else(|| same.first().copied())
}

/// The game's name for people (Node's `templateOfServer(server)?.displayName`): the built-in template's, else the pack's.
fn game_name_of(server: &Value) -> Option<String> {
    if let Some(name) = template_of(server)
        .and_then(|t| t.get("displayName"))
        .and_then(Value::as_str)
    {
        return Some(name.to_string());
    }
    pack_of(server)?
        .pointer("/game/name")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The ports a game keeps beside its game port, with the companion port included (Node's `implicitPortsOf`), as
/// `{offset, label, precaution}`. The built-in template's list is used, else the pack's.
pub fn implicit_of(server: &Value) -> Vec<Value> {
    let list: Vec<gp_install::plan::Implicit> = match template_of(server) {
        Some(template) => template
            .get("implicitPorts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|i| gp_install::plan::Implicit {
                        offset: i.get("offset").and_then(Value::as_u64).unwrap_or(0) as u32,
                        label: js_string(i.get("label")),
                        precaution: i.get("precaution").and_then(Value::as_bool),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        None => match pack_of(server) {
            Some(pack) => gp_install::plan::implicit_ports_from_pack(&pack),
            None => Vec::new(),
        },
    };
    gp_install::plan::implicit_ports_of(&list)
        .into_iter()
        .map(|i| {
            // Node leaves `precaution` out when the template doesn't say it.
            let mut row = json!({ "offset": i.offset, "label": i.label });
            if let Some(precaution) = i.precaution {
                row["precaution"] = json!(precaution);
            }
            row
        })
        .collect()
}

/// The ports a start script sets, for the games whose record doesn't give them (Node's `detectFromScript`).
fn script_ports(server: &Value) -> BTreeMap<&'static str, i64> {
    let mut out = BTreeMap::new();
    let Some(path) = text_field_of(server, "startScriptPath") else {
        return out;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return out;
    };
    for key in ["port", "queryPort", "rconPort"] {
        let Some(flags) = script_flags(key) else {
            continue;
        };
        let pattern = format!(
            r"(?im)(?:(?:^|\s)-|\?)(?:{})(?:=|\s+)(\d+)",
            flags.join("|")
        );
        let found = regex::Regex::new(&pattern)
            .ok()
            .and_then(|re| re.captures(&text))
            .and_then(|caps| caps[1].parse::<i64>().ok());
        if let Some(port) = found {
            out.insert(key, port);
        }
    }
    out
}

/// The ports the server has: its record, and for what the record doesn't give, its start script (Node's `describePorts`).
fn current_of(server: &Value) -> BTreeMap<&'static str, i64> {
    let script = script_ports(server);
    let mut out = BTreeMap::new();
    for key in KEYS {
        let value = server
            .get(key)
            .and_then(Value::as_i64)
            .or_else(|| script.get(key).copied());
        if let Some(value) = value {
            out.insert(key, value);
        }
    }
    out
}

/// Node's `describePorts`: the ports, the game's name, what it keeps beside the game port, and the panel's own port.
fn describe(p: &PlayersHost, server: &Value) -> Value {
    let current = current_of(server);
    let mut current_json = Map::new();
    for key in KEYS {
        if let Some(v) = current.get(key) {
            current_json.insert(key.into(), json!(v));
        }
    }
    json!({
        "current": current_json,
        "gameName": game_name_of(server).map_or(Value::Null, |n| json!(n)),
        "implicit": implicit_of(server),
        "panelPort": panel_port(p),
        // Only a server the panel created has files it is allowed to rewrite.
        "canEditFiles": server.get("source").and_then(Value::as_str) == Some("created"),
    })
}

/// The panel's public port: `GP_PUBLIC_PORT`, then `GHP_PORT`, then `http.port` in the settings (Node's `panelPort`).
fn panel_port(p: &PlayersHost) -> i64 {
    for var in ["GP_PUBLIC_PORT", "GHP_PORT"] {
        if let Some(port) = std::env::var(var)
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
        {
            return port;
        }
    }
    p.panel
        .ops
        .config
        .document()
        .pointer("/http/port")
        .and_then(Value::as_i64)
        .unwrap_or(8765)
}

/// Node's `reservedPorts` from the settings.
fn reserved_ports(p: &PlayersHost) -> Vec<i64> {
    let mut reserved: Vec<i64> = p
        .panel
        .ops
        .config
        .document()
        .pointer("/portAllocation/reservedPorts")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    reserved.sort_unstable();
    reserved
}

/// Node's `impliedPortsFor`: the ports the game keeps beside a game port, as numbers.
fn implied_for(implicit: &[Value], game_port: Option<i64>) -> Vec<(i64, i64, String, bool)> {
    let Some(base) = game_port.filter(|p| *p != 0) else {
        return Vec::new();
    };
    implicit
        .iter()
        .map(|i| {
            let offset = i["offset"].as_i64().unwrap_or(0);
            (
                base + offset,
                offset,
                i["label"].as_str().unwrap_or_default().to_string(),
                i["precaution"] == json!(true),
            )
        })
        .collect()
}

fn tcp_free(port: u16) -> bool {
    match TcpListener::bind(("0.0.0.0", port)) {
        Ok(_) => true,
        Err(err) => err.kind() != std::io::ErrorKind::AddrInUse,
    }
}

fn udp_free(port: u16) -> bool {
    match UdpSocket::bind(("0.0.0.0", port)) {
        Ok(_) => true,
        Err(err) => err.kind() != std::io::ErrorKind::AddrInUse,
    }
}

/// Node's `describeOwners`: `"A" (game port) and "B" (query port)`.
fn describe_owners(list: &[(String, String)]) -> String {
    let mut by_server: Vec<(String, Vec<String>)> = Vec::new();
    for (server, what) in list {
        match by_server.iter_mut().find(|(s, _)| s == server) {
            Some((_, uses)) => uses.push(what.clone()),
            None => by_server.push((server.clone(), vec![what.clone()])),
        }
    }
    if by_server.is_empty() {
        return "another server".into();
    }
    by_server
        .iter()
        .map(|(server, uses)| format!("\"{server}\" ({})", uses.join(", ")))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Who holds each port, as the creation checks print it (Node's `describeOwners` over `portOwners`).
pub(crate) fn port_owners(servers: &[Value]) -> std::collections::HashMap<u16, String> {
    owners_except(servers, "", None)
        .into_iter()
        .filter_map(|(port, list)| Some((u16::try_from(port).ok()?, describe_owners(&list))))
        .collect()
}

/// Every server's own ports and what its game keeps beside them, as `(port, server, what)` claims (Node's `portOwners`).
fn owners_except(
    servers: &[Value],
    exclude: &str,
    exclude_script: Option<&Value>,
) -> BTreeMap<i64, Vec<(String, String)>> {
    let mut owners: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
    let mut add = |port: i64, server: &str, what: &str| {
        let list = owners.entry(port).or_default();
        if !list.iter().any(|(s, w)| s == server && w == what) {
            list.push((server.to_string(), what.to_string()));
        }
    };
    let script_pattern = regex::Regex::new(r"(?i)-(Port|QueryPort|RCONPort)=(\d+)").ok();
    for s in servers {
        let name = name_of(s);
        if name == exclude {
            continue;
        }
        for (key, label) in [
            ("port", "game port"),
            ("queryPort", "query port"),
            ("rconPort", "RCON port"),
        ] {
            if let Some(v) = s.get(key).and_then(Value::as_i64).filter(|v| *v != 0) {
                add(v, &name, label);
            }
        }
        let current = current_of(s);
        for (port, _offset, label, precaution) in
            implied_for(&implicit_of(s), current.get("port").copied())
        {
            let what = if precaution {
                "kept free next to its game port".to_string()
            } else {
                label.clone()
            };
            add(port, &name, &what);
        }
        // ARK keeps its ports in its start script only: those count as taken too (Node's `addScriptPorts`), unless the
        // script is the one being checked.
        if s.get("type").and_then(Value::as_str) == Some("ark")
            && s.get("startScriptPath").is_some()
            && s.get("startScriptPath") != exclude_script
        {
            if let Some(path) = text_field_of(s, "startScriptPath") {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    let Some(pattern) = &script_pattern else {
                        continue;
                    };
                    for caps in pattern.captures_iter(&text) {
                        let label = match caps[1].to_ascii_lowercase().as_str() {
                            "port" => "game port",
                            "queryport" => "query port",
                            _ => "RCON port",
                        };
                        if let Ok(port) = caps[2].parse::<i64>() {
                            add(port, &name, label);
                        }
                    }
                }
            }
        }
    }
    owners
}

/// Node's `checkPorts`: whether the proposed ports can be used, against everything that could clash.
async fn check(p: &PlayersHost, server: &Value, proposed: Option<&Value>) -> Value {
    let current = current_of(server);
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut changes: Vec<(&'static str, i64, i64)> = Vec::new();
    let mut proposed_entries: Vec<(String, Value)> = match proposed {
        Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        _ => Vec::new(),
    };
    let key_of = |key: &str| KEYS.iter().copied().find(|k| *k == key);
    for (key, raw) in proposed_entries.drain(..) {
        let Some(known) = key_of(&key).filter(|k| current.contains_key(k)) else {
            errors.push(format!(
                "This server has no {}.",
                label_of(&key).to_lowercase()
            ));
            continue;
        };
        let number = super::lists::js_number(Some(&raw));
        if number.fract() != 0.0 || !(1024.0..=65535.0).contains(&number) {
            errors.push(format!(
                "{} must be a whole number from 1024 to 65535.",
                label_of(known)
            ));
            continue;
        }
        let to = number as i64;
        let from = current[known];
        if to != from {
            changes.push((known, from, to));
        }
    }
    if !errors.is_empty() || changes.is_empty() {
        return result_json(errors.is_empty(), &errors, &warnings, &changes, &current);
    }

    let mut final_ports = current.clone();
    for (key, _, to) in &changes {
        final_ports.insert(*key, *to);
    }

    // The server's own ports against each other.
    let mut by_value: BTreeMap<i64, &str> = BTreeMap::new();
    for key in KEYS {
        if let Some(value) = final_ports.get(key) {
            if let Some(other) = by_value.get(value) {
                errors.push(format!(
                    "{} and {} are both {value}. Each needs its own port.",
                    label_of(other),
                    label_of(key).to_lowercase()
                ));
            }
            by_value.insert(*value, key);
        }
    }

    // The panel's own port.
    let panel = panel_port(p);
    for (key, _, to) in &changes {
        if *to == panel {
            errors.push(format!(
                "{to} is the port GodlyPanel itself uses, so {} can't be {to}.",
                label_of(key).to_lowercase()
            ));
        }
    }

    // The ports the game takes for itself, next to the game port.
    let implicit = implicit_of(server);
    let game_name = game_name_of(server).unwrap_or_else(|| "This game".into());
    let implied = implied_for(&implicit, final_ports.get("port").copied());
    for (port, offset, label, precaution) in &implied {
        let clash = KEYS
            .iter()
            .copied()
            .find(|k| *k != "port" && final_ports.get(k) == Some(port));
        if let Some(clash) = clash {
            let usage = if *precaution {
                format!("{game_name} may use for a companion port, so it's kept free")
            } else {
                format!("{game_name} uses for {label}")
            };
            errors.push(format!(
                "{} {port} is the game port + {offset}, which {usage}. Choose another.",
                label_of(clash)
            ));
        }
    }

    // Every other server, including the ports they take for themselves.
    let servers = p.panel.content.servers.all().await;
    let owners = owners_except(&servers, &name_of(server), server.get("startScriptPath"));
    let mut claimed: Vec<(String, i64)> = changes
        .iter()
        .map(|(k, _, to)| (label_of(k).to_string(), *to))
        .collect();
    if changes.iter().any(|(k, _, _)| *k == "port") {
        for (port, _, label, precaution) in &implied {
            let what = if *precaution {
                "companion port".to_string()
            } else {
                label.clone()
            };
            claimed.push((format!("{game_name}'s {what}"), *port));
        }
    }
    for (what, value) in &claimed {
        if let Some(list) = owners.get(value) {
            errors.push(format!(
                "{what} {value} is already used by {}.",
                describe_owners(list)
            ));
        }
    }

    // Ports reserved in Settings.
    let reserved = reserved_ports(p);
    for (key, _, to) in &changes {
        if reserved.contains(to) {
            errors.push(format!(
                "{to} is on the reserved list in Settings, so {} can't use it.",
                label_of(key).to_lowercase()
            ));
        }
    }

    // Something on this PC listening right now is a warning, not a block.
    if errors.is_empty() {
        for (_, _, to) in &changes {
            let Ok(port) = u16::try_from(*to) else {
                continue;
            };
            let (tcp, udp) = (tcp_free(port), udp_free(port));
            if !tcp || !udp {
                warnings.push(format!(
                    "Something on this PC is already using port {to} ({}) right now. If it isn't this server, choose another.",
                    if tcp { "UDP" } else { "TCP" }
                ));
            }
        }
    }
    result_json(errors.is_empty(), &errors, &warnings, &changes, &current)
}

fn result_json(
    ok: bool,
    errors: &[String],
    warnings: &[String],
    changes: &[(&'static str, i64, i64)],
    current: &BTreeMap<&'static str, i64>,
) -> Value {
    let mut change_map = Map::new();
    for (key, from, to) in changes {
        change_map.insert((*key).into(), json!({ "from": from, "to": to }));
    }
    let mut current_map = Map::new();
    for key in KEYS {
        if let Some(v) = current.get(key) {
            current_map.insert(key.into(), json!(v));
        }
    }
    json!({
        "ok": ok,
        "errors": errors,
        "warnings": warnings,
        "changes": change_map,
        "current": current_map,
    })
}

/// `GET /api/ports`: every server and the ports it uses, for the "who has which port" list.
pub async fn overview(State(p): State<Arc<PlayersHost>>, caller: Caller) -> Response {
    if let Err(refused) = crate::routes::require_admin(&caller) {
        return refused;
    }
    let servers = p.panel.content.servers.all().await;
    let mut rows: Vec<(String, Value)> = Vec::new();
    let mut claims: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for server in &servers {
        let name = name_of(server);
        let current = current_of(server);
        let mut ports: Vec<Value> = KEYS
            .iter()
            .filter_map(|key| {
                current
                    .get(key)
                    .map(|port| json!({ "label": label_of(key), "port": port, "kind": "own" }))
            })
            .collect();
        for (port, _offset, label, precaution) in
            implied_for(&implicit_of(server), current.get("port").copied())
        {
            let shown = if precaution {
                "Kept free next to the game port".to_string()
            } else {
                label
            };
            let kind = if precaution {
                "kept-free"
            } else {
                "game-takes"
            };
            ports.push(json!({ "label": shown, "port": port, "kind": kind }));
        }
        for row in &ports {
            if let Some(port) = row["port"].as_i64() {
                let list = claims.entry(port).or_default();
                if !list.contains(&name) {
                    list.push(name.clone());
                }
            }
        }
        ports.sort_by_key(|row| row["port"].as_i64().unwrap_or(0));
        let game = game_name_of(server).unwrap_or_else(|| js_string(server.get("type")));
        let online = status_of(&p, &name).is_some_and(|s| s.online);
        rows.push((
            name.clone(),
            json!({ "name": name, "game": game, "online": online, "ports": ports }),
        ));
    }
    for (_, row) in rows.iter_mut() {
        let name = row["name"].as_str().unwrap_or_default().to_string();
        if let Some(ports) = row["ports"].as_array_mut() {
            for port in ports.iter_mut() {
                let number = port["port"].as_i64().unwrap_or(0);
                let others: Vec<String> = claims
                    .get(&number)
                    .map(|names| names.iter().filter(|n| **n != name).cloned().collect())
                    .unwrap_or_default();
                if !others.is_empty() {
                    port["sharedWith"] = json!(others);
                }
            }
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut reserved = reserved_ports(&p);
    reserved.sort_unstable();
    json_response(
        200,
        &json!({
            "servers": rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
            "panelPort": panel_port(&p),
            "reserved": reserved,
        }),
    )
}

/// `GET /api/server/:serverName/ports`.
pub async fn show(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let mut out = describe(&p, &server);
    out["running"] = json!(running(&p, &server).await);
    json_response(200, &out)
}

async fn running(p: &PlayersHost, server: &Value) -> bool {
    match entry_of(server) {
        Some(entry) => is_running(p, &entry).await,
        None => false,
    }
}

/// `POST /api/server/:serverName/ports/check`: the same check the save runs, for the form.
pub async fn check_ports(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    json_response(200, &check(&p, &server, fields.get("ports")).await)
}

/// `PUT /api/server/:serverName/ports`: applies a change once the check passes, with the server stopped.
pub async fn apply(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    if running(&p, &server).await {
        return error_response(
            409,
            "Stop the server first: a running game keeps the ports it started with.",
            Some("server_running"),
        );
    }
    let fields = json_body(&body);
    let verdict = check(&p, &server, fields.get("ports")).await;
    if verdict["ok"] != json!(true) {
        let errors: Vec<String> = verdict["errors"]
            .as_array()
            .map(|e| {
                e.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        return error_response(400, &errors.join(" "), Some("port_conflict"));
    }
    let changes = verdict["changes"].as_object().cloned().unwrap_or_default();
    if changes.is_empty() {
        return json_response(
            200,
            &json!({ "success": true, "changes": {}, "filesChanged": [], "warnings": ["Nothing changed."] }),
        );
    }
    let mut warnings: Vec<Value> = verdict["warnings"].as_array().cloned().unwrap_or_default();
    let mut files_changed: Vec<String> = Vec::new();
    let mut patch = Map::new();
    if server.get("source").and_then(Value::as_str) == Some("created") {
        match rewrite_files(&server, &changes) {
            Ok(rewrite) => {
                files_changed = rewrite.files;
                warnings.extend(rewrite.warnings.into_iter().map(|w| json!(w)));
                patch = rewrite.patch;
            }
            Err(message) => {
                return error_response(500, &format!("Couldn't change the ports: {message}"), None);
            }
        }
    } else {
        warnings.push(json!("This server was imported, so only the panel's record of its ports was changed. Its own start script and settings weren't touched; change the ports there too, or the game will keep using the old ones."));
    }
    for (key, change) in &changes {
        if server.get(key).is_some() {
            patch.insert(key.clone(), change["to"].clone());
        }
    }
    let updated = if patch.is_empty() {
        server.clone()
    } else {
        match p
            .panel
            .content
            .servers
            .update(&name_of(&server), Value::Object(patch))
            .await
        {
            Ok(updated) => updated,
            Err(err) => {
                return error_response(500, &format!("Couldn't change the ports: {err}"), None);
            }
        }
    };
    let mut out = json!({
        "success": true,
        "changes": changes,
        "filesChanged": files_changed,
        "warnings": warnings,
    });
    if let (Value::Object(target), Value::Object(extra)) = (&mut out, describe(&p, &updated)) {
        for (k, v) in extra {
            target.insert(k, v);
        }
    }
    json_response(200, &out)
}

/// What a created server's port change writes: the files, the warnings, and the record's launch line.
struct Rewrite {
    files: Vec<String>,
    warnings: Vec<String>,
    patch: Map<String, Value>,
}

/// The start-script flags of a port key (Node's `SCRIPT_FLAGS`).
fn script_flags(key: &str) -> Option<&'static [&'static str]> {
    match key {
        "port" => Some(&["port", "publicport", "serverport"]),
        "queryPort" => Some(&["queryport", "reliableport"]),
        "rconPort" => Some(&["rconport"]),
        _ => None,
    }
}

/// Replaces every `-Port=<from>` style flag with `to` (Node's `flagPattern`). Returns the text and whether any flag matched.
fn replace_flags(text: &str, key: &str, from: i64, to: i64) -> (String, bool) {
    let Some(flags) = script_flags(key) else {
        return (text.to_string(), false);
    };
    let pattern = format!(
        r"(?im)((?:(?:^|\s)-|\?)(?:{})(?:=|\s+))(\d+)",
        flags.join("|")
    );
    let Ok(re) = regex::Regex::new(&pattern) else {
        return (text.to_string(), false);
    };
    let mut hit = false;
    let out = re
        .replace_all(text, |caps: &regex::Captures| {
            if caps[2] == from.to_string() {
                hit = true;
                format!("{}{to}", &caps[1])
            } else {
                caps[0].to_string()
            }
        })
        .into_owned();
    (out, hit)
}

/// The game's own config bindings: the key, the file beside the settings file (none: the settings file itself), and the
/// pattern whose second group is the port (Node's `CONFIG_BINDINGS`).
fn config_bindings(kind: &str) -> Vec<(&'static str, Option<&'static str>, &'static str)> {
    match kind {
        "minecraft" => vec![
            ("port", None, r"(?m)^(server-port\s*=\s*)(\d+)"),
            ("port", None, r"(?m)^(query\.port\s*=\s*)(\d+)"),
            ("rconPort", None, r"(?m)^(rcon\.port\s*=\s*)(\d+)"),
        ],
        "conan" => vec![(
            "rconPort",
            Some("Game.ini"),
            r"(?im)^(RconPort\s*=\s*)(\d+)",
        )],
        "7days" => vec![
            (
                "port",
                None,
                r#"(?i)(<property\s+name="ServerPort"\s+value=")(\d+)"#,
            ),
            (
                "telnetPort",
                None,
                r#"(?i)(<property\s+name="TelnetPort"\s+value=")(\d+)"#,
            ),
        ],
        "enshrouded" => vec![("port", None, r#"("queryPort"\s*:\s*)(\d+)"#)],
        "subsistence" => vec![
            ("port", Some("UDKEngine.ini"), r"(?m)^(Port\s*=\s*)(\d+)"),
            (
                "queryPort",
                Some("UDKEngine.ini"),
                r"(?m)^(QueryPort\s*=\s*)(\d+)",
            ),
        ],
        "Palword" => vec![
            ("rconPort", None, r"(RCONPort\s*=\s*)(\d+)"),
            ("port", None, r"(PublicPort\s*=\s*)(\d+)"),
            ("queryPort", None, r"(RESTAPIPort\s*=\s*)(\d+)"),
        ],
        _ => Vec::new(),
    }
}

/// Replaces the first match of a config pattern, if its port is the one being changed (Node's non-global `replace`).
fn replace_first(text: &str, pattern: &str, from: i64, to: i64) -> Option<String> {
    let re = regex::Regex::new(pattern).ok()?;
    let caps = re.captures(text)?;
    let digits = caps.get(2)?;
    if digits.as_str() != from.to_string() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..digits.start()]);
    out.push_str(&to.to_string());
    out.push_str(&text[digits.end()..]);
    Some(out)
}

/// A non-empty text field of a record, as a path.
fn text_field_of(server: &Value, key: &str) -> Option<PathBuf> {
    server
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// The file half of a created server's port change (Node's `applyPorts`): the start script and its launch line, then the game's
/// own config files. Everything is read first; a missing config file is reported, not created.
fn rewrite_files(server: &Value, changes: &Map<String, Value>) -> Result<Rewrite, String> {
    let mut warnings: Vec<String> = Vec::new();
    let mut patch = Map::new();
    let mut applied: Vec<String> = Vec::new();
    let mut writes: Vec<(PathBuf, String)> = Vec::new();

    let script_path = text_field_of(server, "startScriptPath");
    let script_original = script_path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok());
    let mut script_next = script_original.clone();
    let original_args = server
        .get("launch")
        .and_then(|l| l.get("args"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut launch_args = original_args.clone();
    for (key, change) in changes {
        let (Some(from), Some(to)) = (change["from"].as_i64(), change["to"].as_i64()) else {
            continue;
        };
        if script_flags(key).is_none() {
            continue;
        }
        if let Some(text) = &script_next {
            let (next, hit) = replace_flags(text, key, from, to);
            if hit {
                script_next = Some(next);
                applied.push(key.clone());
            }
        }
        if let Some(args) = &launch_args {
            launch_args = Some(replace_flags(args, key, from, to).0);
        }
    }
    if let (Some(path), Some(original), Some(next)) = (&script_path, &script_original, &script_next)
    {
        if next != original {
            writes.push((path.clone(), next.clone()));
        }
    }
    if let (Some(args), Some(original)) = (&launch_args, &original_args) {
        if args != original {
            let mut launch = server.get("launch").cloned().unwrap_or(Value::Null);
            launch["args"] = json!(args);
            patch.insert("launch".into(), launch);
        }
    }

    let kind = crate::routes::js_string(server.get("type"));
    if let Some(config) = text_field_of(server, "configPath") {
        let mut targets: Vec<(PathBuf, Vec<(&'static str, &'static str)>)> = Vec::new();
        for (key, file, pattern) in config_bindings(&kind) {
            if !changes.contains_key(key) {
                continue;
            }
            let target = match file {
                Some(name) => config
                    .parent()
                    .unwrap_or(std::path::Path::new(""))
                    .join(name),
                None => config.clone(),
            };
            match targets.iter_mut().find(|(t, _)| *t == target) {
                Some((_, list)) => list.push((key, pattern)),
                None => targets.push((target, vec![(key, pattern)])),
            }
        }
        for (target, list) in targets {
            let Ok(text) = std::fs::read_to_string(&target) else {
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                warnings.push(format!(
                    "{name} doesn't exist yet (the game may create it the first time the server runs), so the ports in it were not changed."
                ));
                continue;
            };
            let mut next = text.clone();
            for (key, pattern) in list {
                let Some(change) = changes.get(key) else {
                    continue;
                };
                let (Some(from), Some(to)) = (change["from"].as_i64(), change["to"].as_i64())
                else {
                    continue;
                };
                if let Some(replaced) = replace_first(&next, pattern, from, to) {
                    next = replaced;
                    applied.push(key.to_string());
                }
            }
            if next != text {
                writes.push((target, next));
            }
        }
    }

    let mut files: Vec<String> = Vec::new();
    for (file, content) in &writes {
        gp_fs::atomic::write_atomic(file, content.as_bytes(), true).map_err(|e| e.to_string())?;
        files.push(file.to_string_lossy().into_owned());
    }
    for (key, change) in changes {
        if key == "telnetPort" || applied.contains(key) {
            continue;
        }
        warnings.push(format!(
            "{} {} wasn't found in this server's files, so only the panel's record was changed. Check the game's own settings.",
            label_of(key),
            change["from"]
        ));
    }
    Ok(Rewrite {
        files,
        warnings,
        patch,
    })
}

/// Node's `applyPorts` for a copy the panel has just made (clone): the ports that differ from the copy's are checked the way a
/// change is, then the files and the record are written. Returns the warnings, or the failed check's message.
pub(crate) async fn apply_to_copy(
    p: &PlayersHost,
    server: &Value,
    wanted: &Map<String, Value>,
) -> Result<Vec<String>, String> {
    let have = current_of(server);
    let mut proposed = Map::new();
    for (key, value) in wanted {
        if let Some(current) = have.get(key.as_str()) {
            if value.as_i64() != Some(*current) {
                proposed.insert(key.clone(), value.clone());
            }
        }
    }
    if proposed.is_empty() {
        return Ok(Vec::new());
    }
    let verdict = check(p, server, Some(&Value::Object(proposed))).await;
    if verdict["ok"] != json!(true) {
        let errors: Vec<String> = verdict["errors"]
            .as_array()
            .map(|e| {
                e.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        return Err(errors.join(" "));
    }
    let changes = verdict["changes"].as_object().cloned().unwrap_or_default();
    if changes.is_empty() {
        return Ok(vec!["Nothing changed.".to_string()]);
    }
    let mut warnings: Vec<String> = verdict["warnings"]
        .as_array()
        .map(|w| {
            w.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let rewrite = rewrite_files(server, &changes)?;
    warnings.extend(rewrite.warnings);
    let mut patch = rewrite.patch;
    for key in changes.keys() {
        if server.get(key.as_str()).is_some() {
            patch.insert(key.clone(), changes[key]["to"].clone());
        }
    }
    if !patch.is_empty() {
        let name = server
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        p.panel
            .content
            .servers
            .update(name, Value::Object(patch))
            .await
            .map_err(|err| err.to_string())?;
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_are_described_per_server() {
        let list = vec![
            ("Valheim".to_string(), "game port".to_string()),
            ("Valheim".to_string(), "query port".to_string()),
            ("Ark".to_string(), "RCON port".to_string()),
        ];
        assert_eq!(
            describe_owners(&list),
            "\"Valheim\" (game port, query port) and \"Ark\" (RCON port)"
        );
        assert_eq!(describe_owners(&[]), "another server");
    }

    #[test]
    fn implied_ports_follow_the_game_port() {
        let implicit = vec![json!({ "offset": 1, "label": "Companion", "precaution": true })];
        assert_eq!(
            implied_for(&implicit, Some(7777)),
            vec![(7778, 1, "Companion".into(), true)]
        );
        assert!(implied_for(&implicit, None).is_empty());
    }
}
