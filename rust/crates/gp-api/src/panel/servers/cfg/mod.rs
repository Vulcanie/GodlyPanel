//! The settings files of a server (ADR-017): `GET` and `POST /api/config/:serverName` (Node's `routes/api.js`), the version
//! history of each settings and start-script file, and the per-server copies of the shared ARK settings. The files are read
//! and written as text; the byte-order mark is kept out of the form and put back on save. Ported from `routes/api.js`,
//! `util/managedFiles.js`, `services/{configHistory,perServerConfig}.js` and `data/configSync.js`.
//!
//! The routes sit behind the administrator role, as Node mounts `api.js`. A server name is looked up after the role check.

mod config_sync;
mod history;
pub(crate) mod managed;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_process::entry::ServerEntry;
use gp_process::poll::probe;
use gp_process::state as proc_state;
use serde_json::{json, Value};

use super::detail::{launch_option_games, LAUNCH_OPTIONS_FILE};
use crate::panel::PanelHost;
use crate::routes::{error_response, json_body, json_response, require_admin, Caller};

// What the other parts of the servers area call: the start step (`apply_server_config`, `adopt_missing_config`, the ASA
// migration at start-up), the history (`record_version`, which every managed write makes) and the managed file helpers.
#[allow(unused_imports)]
pub(crate) use config_sync::{
    adopt_missing_config, apply_server_config, asa_config_sync, migrate_shared_configs, ConfigHold,
    ASA_APP_ID, CONFIG_FOLDER,
};
#[allow(unused_imports)]
pub(crate) use history::{list_versions, read_version, record_version, Version};
#[allow(unused_imports)]
pub(crate) use managed::{file_error_response, read_managed, write_managed, FileError};

use managed::BOM;

/// What the settings routes share: the panel host and the game types whose start script holds their launch options.
pub(crate) struct CfgHost {
    pub(crate) panel: Arc<PanelHost>,
    launch_games: HashSet<String>,
}

/// The routes of this part, merged into the servers area.
pub fn routes(host: Arc<PanelHost>) -> Router {
    // The packs are read from GP_GAMES_DIR, or `games` beside the daemon, as the other areas read them.
    let games = std::env::var("GP_GAMES_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map_or_else(|| PathBuf::from("games"), PathBuf::from);
    let state = Arc::new(CfgHost {
        launch_games: launch_option_games(&games),
        panel: host,
    });
    Router::new()
        .route(
            "/api/config/{serverName}",
            get(config_get).post(config_post),
        )
        .route("/api/server/{serverName}/history", get(history::list_all))
        .route(
            "/api/server/{serverName}/history/{key}",
            get(history::list_key),
        )
        .route(
            "/api/server/{serverName}/history/{key}/{id}",
            get(history::show_version),
        )
        .route(
            "/api/server/{serverName}/history/{key}/{id}/restore",
            post(history::restore),
        )
        .with_state(state)
}

/// A non-empty string field of the record (a JavaScript truthy string).
fn str_field<'a>(server: &'a Value, key: &str) -> Option<&'a str> {
    server
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The record's name, as the messages name it.
fn name_of(server: &Value) -> String {
    server
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Node's `requireRole("admin")`, then `router.param("serverName")`: the caller first, then the server or a 404.
#[allow(clippy::result_large_err)]
async fn admin_and_server(host: &CfgHost, caller: &Caller, name: &str) -> Result<Value, Response> {
    require_admin(caller)?;
    host.panel
        .content
        .servers
        .get(name)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// The folders the panel may read and write under, from the stored servers and the configured servers root.
pub(crate) async fn roots_of(host: &PanelHost) -> Vec<String> {
    managed::allowed_roots(
        &host.content.servers.all().await,
        &host.ops.config.document(),
    )
}

/// Node's `isServerRunning`, as the removal route answers it.
async fn is_running(host: &PanelHost, server: &Value) -> bool {
    let Ok(entry) = serde_json::from_value::<ServerEntry>(server.clone()) else {
        return false;
    };
    let engine = &host.process.engine;
    let polled = host
        .process
        .poller
        .status(&entry.name)
        .is_some_and(|s| s.online);
    let seen_online = polled
        && probe(engine, &entry, proc_state::shared_snapshot())
            .await
            .online;
    proc_state::is_server_running(engine, &entry, seen_online).await
        || (polled && proc_state::is_program_alive(engine, &entry, false).await == Some(true))
}

/// Node's `launchOptionsFile`: the start script, when the game's type takes launch options and the server has one.
fn launch_options_file(host: &CfgHost, server: &Value) -> Option<String> {
    let kind = server
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    if !host.launch_games.contains(&kind) {
        return None;
    }
    str_field(server, "startScriptPath").map(str::to_string)
}

/// A pack server starts from the launch stored in its record, not from its script, so saving the script has to carry the
/// arguments across. `Ok(None)` when `target` is not such a script; an error when no line in it starts the program.
pub(crate) fn launch_from_script(
    server: &Value,
    target: &str,
    text: &str,
) -> Result<Option<Value>, Box<Response>> {
    let Some(launch) = server.get("launch").filter(|l| l["fromPack"] == true) else {
        return Ok(None);
    };
    if str_field(server, "startScriptPath") != Some(target) {
        return Ok(None);
    }
    let exe = launch["exe"].as_str().unwrap_or_default();
    let Some(args) = gp_games::script_args(text, exe) else {
        let name = exe.rsplit(['/', '\\']).next().unwrap_or(exe);
        return Err(Box::new(error_response(
            400,
            &format!("The panel couldn't find the line that starts {name}, so nothing was saved. Keep that line and change only what follows the program's name."),
            None,
        )));
    };
    let mut next = launch.clone();
    next["args"] = json!(args);
    Ok(Some(next))
}

/// Stores the launch [`launch_from_script`] made, once the script is on disk.
pub(crate) async fn store_launch(
    host: &PanelHost,
    server: &Value,
    launch: Option<Value>,
) -> Result<(), Box<Response>> {
    let Some(launch) = launch else {
        return Ok(());
    };
    host.content
        .servers
        .update(&name_of(server), json!({ "launch": launch }))
        .await
        .map(|_| ())
        .map_err(|err| {
            Box::new(error_response(
                500,
                &format!("The script was saved, but the server's start settings weren't: {err}"),
                None,
            ))
        })
}

/// The record's `configPaths` object, when it has one (a JavaScript truthy object).
fn config_map(server: &Value) -> Option<&serde_json::Map<String, Value>> {
    server.get("configPaths").and_then(Value::as_object)
}

/// Node's `configPathFor`: the file a request means, by its name, or the server's single file. The name `Launch options`
/// is the start script, and a name of the server's own only.
fn config_path_for(host: &CfgHost, server: &Value, name: Option<&str>) -> Option<String> {
    if name == Some(LAUNCH_OPTIONS_FILE) {
        return launch_options_file(host, server);
    }
    if let Some(map) = config_map(server) {
        let wanted = name?;
        return map
            .get(wanted)
            .and_then(Value::as_str)
            .filter(|f| !f.is_empty())
            .map(str::to_string);
    }
    str_field(server, "configPath").map(str::to_string)
}

/// Node's `historyFiles`: the settings files a server has (each with its key), then its start script. A game whose settings
/// file is its start script lists it once, under the name the settings page uses.
fn history_files(host: &CfgHost, server: &Value) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = Vec::new();
    if let Some(map) = config_map(server) {
        for (key, file) in map {
            if let Some(file) = file.as_str().filter(|f| !f.is_empty()) {
                files.push((key.clone(), file.to_string()));
            }
        }
    } else if let Some(file) = str_field(server, "configPath") {
        files.push(("config".to_string(), file.to_string()));
    }
    let owns_no_config = config_map(server).is_none() && str_field(server, "configPath").is_none();
    match launch_options_file(host, server).filter(|_| owns_no_config) {
        Some(script) => files.push((LAUNCH_OPTIONS_FILE.to_string(), script)),
        None => {
            if let Some(script) = str_field(server, "startScriptPath") {
                files.push(("start script".to_string(), script.to_string()));
            }
        }
    }
    files
}

/// The file of one history key (the first file of that key, as Node's `find`).
fn history_file(host: &CfgHost, server: &Value, key: &str) -> Option<String> {
    history_files(host, server)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, file)| file)
}

/// `GET /api/config/:serverName?file=`: the text of one settings file, without its byte-order mark.
async fn config_get(
    State(host): State<Arc<CfgHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(target) = config_path_for(&host, &server, query.get("file").map(String::as_str))
    else {
        return error_response(400, "Valid config file must be specified.", None);
    };
    let roots = roots_of(&host.panel).await;
    match read_managed(&target, &roots) {
        Ok(text) => {
            let content = text.strip_prefix(BOM).unwrap_or(&text);
            json_response(200, &json!({ "content": content }))
        }
        Err(err) => file_error_response(err, &format!("the config for {}", name_of(&server))),
    }
}

/// `POST /api/config/:serverName`: saves one settings file. A file that had a byte-order mark keeps it.
async fn config_post(
    State(host): State<Arc<CfgHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let body = json_body(&body);
    let file_name = body.get("fileName");
    let Some(target) = config_path_for(&host, &server, file_name.and_then(Value::as_str)) else {
        return error_response(400, "A valid fileName must be provided.", None);
    };
    let Some(content) = body.get("content").and_then(Value::as_str) else {
        return error_response(
            400,
            "The file could not be saved because its text wasn't sent in the expected form. Reload the page and try again.",
            None,
        );
    };
    let label = match file_name {
        None | Some(Value::Null) => "Config".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    let launch = match launch_from_script(&server, &target, content.trim_start_matches(BOM)) {
        Ok(launch) => launch,
        Err(refused) => return *refused,
    };
    let roots = roots_of(&host.panel).await;
    let had_mark = matches!(read_managed(&target, &roots), Ok(text) if text.starts_with(BOM));
    let text = if had_mark && !content.starts_with(BOM) {
        format!("{BOM}{content}")
    } else {
        content.to_string()
    };
    match write_managed(&host.panel, &target, &text, "settings editor", &roots).await {
        Ok(()) => match store_launch(&host.panel, &server, launch).await {
            Ok(()) => json_response(
                200,
                &json!({ "success": true, "message": format!("{label} saved successfully!") }),
            ),
            Err(failed) => *failed,
        },
        Err(err) => file_error_response(err, &format!("the config for {}", name_of(&server))),
    }
}
