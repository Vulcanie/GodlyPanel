//! `GET /api/server/:serverName`: the server's basic facts for the panel (Node's `routes/api.js`), and the settings files it
//! has, with "Launch options" when the game keeps its settings in the start script.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use gp_install::auto_update::{is_enabled, read_settings};
use serde_json::{json, Map, Value};

use super::{admin_and_server, ServersHost};
use crate::routes::{js_string, json_response, truthy, Caller};

/// The game types that take settings in their launch line, besides the packs that say so and Terraria (Node's fixed list).
const LAUNCH_OPTION_GAMES: [&str; 8] = [
    "valheim",
    "rust",
    "corekeeper",
    "satisfactory",
    "7days",
    "vrising",
    "sotf",
    "zomboid",
];

/// The name the start script is offered under as a settings file.
pub const LAUNCH_OPTIONS_FILE: &str = "Launch options";

/// The game types whose start script is a settings file: the fixed list, Terraria, and each pack with `launch_options`.
pub fn launch_option_games(games: &Path) -> HashSet<String> {
    let mut set: HashSet<String> = LAUNCH_OPTION_GAMES.iter().map(|s| s.to_string()).collect();
    set.insert("terraria".to_string());
    if let Ok(packs) = gp_games::load_all_packs(games) {
        for pack in packs {
            let launch = pack
                .value
                .pointer("/game/launch_options")
                .and_then(Value::as_str);
            if launch == Some("true") {
                if let Some(kind) = pack.value.pointer("/game/type").and_then(Value::as_str) {
                    set.insert(kind.to_string());
                }
            }
        }
    }
    set
}

/// Node's `launchOptionsFile`: the start script, when the game's type takes launch options and the server has one.
fn launch_options_file(games: &HashSet<String>, server: &Value) -> Option<String> {
    let kind = js_string(server.get("type")).to_lowercase();
    let start = server.get("startScriptPath");
    (games.contains(&kind) && truthy(start)).then(|| js_string(start))
}

/// Node's `configNamesOf`: the server's settings file names, then "Launch options" when it has a start script to edit.
pub fn config_names(games: &HashSet<String>, server: &Value) -> Vec<String> {
    let mut names: Vec<String> = match server.get("configPaths") {
        Some(Value::Object(map)) => map.keys().cloned().collect(),
        _ if truthy(server.get("configPath")) => vec!["config".to_string()],
        _ => Vec::new(),
    };
    if launch_options_file(games, server).is_some() {
        names.push(LAUNCH_OPTIONS_FILE.to_string());
    }
    names
}

/// `GET /api/server/:serverName`.
pub async fn show(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let has_update = truthy(server.get("updateAppId"));
    let auto_update = has_update && {
        let path = host
            .panel
            .state
            .dirs
            .data_dir
            .join("state")
            .join("auto-update-settings.json");
        is_enabled(&read_settings(&path), &server)
    };
    let mut out = Map::new();
    out.insert(
        "name".into(),
        server.get("name").cloned().unwrap_or(Value::Null),
    );
    if let Some(kind) = server.get("type") {
        out.insert("type".into(), kind.clone());
    }
    out.insert(
        "configNames".into(),
        json!(config_names(&host.launch_games, &server)),
    );
    out.insert("hasUpdate".into(), json!(has_update));
    out.insert(
        "hasRcon".into(),
        json!(truthy(server.get("rconPort")) && truthy(server.get("rconPassword"))),
    );
    out.insert("hasAutoUpdate".into(), json!(has_update));
    out.insert("autoUpdateEnabled".into(), json!(auto_update));
    json_response(200, &Value::Object(out))
}
