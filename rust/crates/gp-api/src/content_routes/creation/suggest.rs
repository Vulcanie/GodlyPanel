//! Port suggestion for a new server (Node's `suggestParams` and `suggestPorts` in `services/serverCreationService.js`): the first
//! free run of game ports and the first free RCON ports, skipping the ports the servers take, the reserved ones and anything
//! busy on this PC. Creation uses it for every port a form leaves out, and clone for the copy's ports.

use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::content::ContentHost;
use crate::panel::look::templates::{
    implicit_ports_of, suggest_ports, used_ports, Allocation, Catalog, Template,
};
use crate::routes::truthy;

/// The games folder the packs load from (`GP_GAMES_DIR`, else `games` beside the daemon).
pub(crate) fn games_dir() -> PathBuf {
    std::env::var("GP_GAMES_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map_or_else(|| PathBuf::from("games"), PathBuf::from)
}

/// The template a pack describes, as the port suggestion reads it (the fields `templates::from_pack` takes).
pub(crate) fn template_of_pack(id: &str, pack: &Value) -> Template {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let game = pack.get("game");
    let install = pack.get("install");
    let ports: Vec<Value> = pack
        .get("port")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let implicit: Vec<Value> = pack
        .get("implicit_port")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Template {
        id: text(game.and_then(|g| g.get("id"))).unwrap_or_else(|| id.to_string()),
        name: text(game.and_then(|g| g.get("name"))).unwrap_or_default(),
        kind: text(game.and_then(|g| g.get("type"))).unwrap_or_default(),
        shared: truthy(install.and_then(|i| i.get("shared"))),
        update_app_id: text(install.and_then(|i| i.get("steam_app_id"))),
        store_app_id: text(install.and_then(|i| i.get("store_app_id"))),
        port_keys: ports
            .iter()
            .filter_map(|p| p.get("key").and_then(Value::as_str).map(str::to_string))
            .collect(),
        implicit: implicit_ports_of(&implicit),
        listing: None,
        runs_here: true,
    }
}

/// What a new server of a template is offered: its ports.
pub(crate) struct Suggestion {
    pub ports: Map<String, Value>,
}

/// Node's `suggestParams` ports: every port the template takes, from the Settings' starts.
pub(crate) async fn suggest(host: &ContentHost, template: &Template) -> Result<Suggestion, String> {
    let config = read_config(host);
    let servers = host.servers.all().await;
    let shared = if template.shared {
        shared_install_dir(template, &servers)
    } else {
        None
    };
    let scan = shared.clone().map(PathBuf::from);
    let reserved: Vec<u64> = config
        .pointer("/portAllocation/reservedPorts")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    let alloc = Allocation::from_config(&config);
    let template = template.clone();
    let ports = tokio::task::spawn_blocking(move || {
        let catalog = Catalog::load(&games_dir());
        let mut taken = used_ports(&catalog, &servers, scan.as_deref());
        taken.extend(reserved);
        suggest_ports(&template, taken, alloc)
    })
    .await
    .map_err(|_| "The ports could not be suggested.".to_string())??;
    Ok(Suggestion { ports })
}

/// Node's automatic session name: a game whose session is its address, given no session name, takes the public address and
/// the game port (`publicAddress:port`). Returns the name to use, when there is one.
pub(crate) fn auto_session(
    pack: &Value,
    host: &ContentHost,
    params: &Map<String, Value>,
) -> Option<String> {
    if !truthy(pack.get("ui").and_then(|ui| ui.get("session_is_address"))) {
        return None;
    }
    let given = match params.get("sessionName") {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    };
    if !given.is_empty() {
        return None;
    }
    let config = read_config(host);
    let address = config
        .pointer("/network/publicAddress")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())?;
    let port = params
        .get("port")
        .and_then(Value::as_i64)
        .filter(|p| *p != 0)?;
    Some(format!("{address}:{port}"))
}

/// The config file as a value (Null when it is missing or unreadable), read the way creation reads it.
fn read_config(host: &ContentHost) -> Value {
    std::fs::read_to_string(host.dirs.config_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null)
}

/// The install folder of the first server of the same type and app id, without a trailing separator (Node's `suggestParams`).
fn shared_install_dir(template: &Template, servers: &[Value]) -> Option<String> {
    let sibling = servers.iter().find(|s| {
        s.get("type").and_then(Value::as_str) == Some(template.kind.as_str())
            && s.get("updateAppId").and_then(Value::as_str) == template.update_app_id.as_deref()
    })?;
    let dir = sibling.get("installDir").and_then(Value::as_str)?;
    Some(dir.strip_suffix(['/', '\\']).unwrap_or(dir).to_string())
}

/// Whether a form's port counts as given: Node's `Number(raw) || suggested`, so a missing, blank, zero or non-numeric value
/// does not.
pub(crate) fn is_given(value: Option<&Value>) -> bool {
    let number = match value {
        None | Some(Value::Null) => return false,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                0.0
            } else {
                text.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Some(_) => f64::NAN,
    };
    number.is_finite() && number != 0.0
}

/// Gives every port the form does not supply its suggested value (Node's `Number(raw) || suggested.ports[key]`).
pub(crate) fn fill_ports(
    params: &mut Map<String, Value>,
    keys: &[String],
    suggested: &Map<String, Value>,
) {
    for key in keys {
        if is_given(params.get(key)) {
            continue;
        }
        if let Some(value) = suggested.get(key) {
            params.insert(key.clone(), value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde_json::json;

    #[test]
    fn a_port_counts_as_given_only_when_it_is_a_non_zero_number() {
        assert!(is_given(Some(&json!(25565))));
        assert!(is_given(Some(&json!("25565"))));
        assert!(!is_given(None));
        assert!(!is_given(Some(&Value::Null)));
        assert!(!is_given(Some(&json!(""))));
        assert!(!is_given(Some(&json!(0))));
        assert!(!is_given(Some(&json!("abc"))));
        assert!(!is_given(Some(&json!({ "a": 1 }))));
    }

    #[test]
    fn only_the_missing_ports_take_the_suggestion() {
        let mut params = Map::new();
        params.insert("port".into(), json!(9000));
        params.insert("rconPort".into(), json!(""));
        let suggested = json!({ "port": 8000, "rconPort": 26000 });
        let keys = vec!["port".to_string(), "rconPort".to_string()];
        fill_ports(&mut params, &keys, suggested.as_object().unwrap());
        assert_eq!(params["port"], json!(9000));
        assert_eq!(params["rconPort"], json!(26000));
    }

    #[test]
    fn a_pack_becomes_its_template() {
        let pack = json!({
            "game": { "id": "conan", "name": "Conan", "type": "conan" },
            "install": { "steam_app_id": "443030", "shared": false },
            "port": [{ "key": "port" }, { "key": "rconPort" }],
        });
        let t = template_of_pack("conan", &pack);
        assert_eq!(t.id, "conan");
        assert_eq!(t.kind, "conan");
        assert_eq!(t.update_app_id.as_deref(), Some("443030"));
        assert_eq!(
            t.port_keys,
            vec!["port".to_string(), "rconPort".to_string()]
        );
        assert!(!t.shared);
    }
}
