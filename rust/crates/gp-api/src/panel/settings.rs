//! Panel area: the settings routes under `/api/settings` (Node's `routes/settings.js`), admin only. The config and secrets
//! writers, folder checks, the Discord bot state, the test notification and the servers list. Routes still to port: `access`,
//! `checklist`, `server-locations`, `steamcmd/install` and the legacy import and scan (ADR-017).

mod access;
mod folder;
mod legacy;
mod lockdown;
mod overview;
mod schema;
mod store;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::Router;
use serde_json::{json, Map, Value};

use self::overview as settings_overview;
use super::PanelHost;
use crate::audit::one_line;
use crate::routes::{
    error_response, finish_admin, js_string, json_body, json_response, require_admin, Caller,
};

/// The routes of this area, merged in when the daemon owns the panel.
pub fn routes(host: Arc<PanelHost>) -> Router {
    Router::new()
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/settings/secrets", put(put_secrets))
        .route("/api/settings/check-folder", post(check_folder))
        .route("/api/settings/notifications/test", post(test_notifications))
        .route("/api/settings/discord-bot", get(discord_bot))
        .route("/api/settings/access", get(get_access))
        .route("/api/settings/checklist", get(get_checklist))
        .route("/api/settings/server-locations", get(get_locations))
        .route("/api/settings/import/legacy/preview", post(legacy_preview))
        .route("/api/settings/import/legacy", post(import_legacy))
        .route("/api/settings/import/scan", post(import_scan))
        .route("/api/settings/steamcmd/install", post(steamcmd_install))
        .route("/api/settings/servers", get(list_servers))
        .route("/api/settings/servers/{name}", delete(delete_server))
        .with_state(host)
}

/// Background work of this area; called once when the panel owner starts. The settings have none.
pub fn start(host: &Arc<PanelHost>) {
    let dirs = &host.content.dirs;
    // Node locks the secrets folder down only when it is kept outside the data folder.
    if dirs.secrets_dir != dirs.data_dir {
        if let Err(err) = lockdown::lock_down(&dirs.secrets_dir) {
            tracing::warn!("[secrets] Couldn't make the secrets folder private: {err}");
        }
    }
}

/// Node's `keysOf`: the top-level keys, with the keys of a nested object written as `section.key`, at most twelve.
fn keys_text(body: &Bytes) -> String {
    let map = json_body(body);
    let mut keys: Vec<String> = Vec::new();
    for (key, value) in &map {
        match value {
            Value::Object(inner) => keys.extend(inner.keys().map(|s| format!("{key}.{s}"))),
            _ => keys.push(key.clone()),
        }
    }
    keys.truncate(12);
    if keys.is_empty() {
        "none".into()
    } else {
        keys.join(", ")
    }
}

/// `GET /api/settings`: the config as stored and resolved, the field table, which secrets are set and the paths.
async fn get_settings(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let dirs = &host.content.dirs;
    let config = store::current(dirs);
    let resolved = schema::resolved(&config, &dirs.data_dir);
    let fields: Vec<Value> = schema::field_specs()
        .iter()
        .map(schema::Spec::to_json)
        .collect();
    let events: Map<String, Value> = gp_integrations::notify::EVENT_LABELS
        .iter()
        .map(|(id, label)| (id.to_string(), json!(label)))
        .collect();
    let steamcmd = resolved["paths"]["steamCmdPath"]
        .as_str()
        .is_some_and(|p| Path::new(p).exists());
    json_response(
        200,
        &json!({
            "config": config,
            "resolved": resolved,
            "fields": fields,
            "secrets": store::describe_secrets(dirs),
            "paths": {
                "dataDir": dirs.data_dir.to_string_lossy(),
                "configFile": dirs.config_path().to_string_lossy(),
            },
            "steamCmdInstalled": steamcmd,
            "notificationEvents": events,
        }),
    )
}

#[allow(clippy::result_large_err)]
fn put_settings_checked(host: &PanelHost, caller: &Caller, body: &Bytes) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let map = match parse_body(body) {
        Ok(map) => map,
        Err(refused) => return refused,
    };
    let dirs = &host.content.dirs;
    let new_root = map
        .get("paths")
        .and_then(|paths| paths.get("serversRoot"))
        .and_then(Value::as_str);
    if let Some(root) = new_root.filter(|r| !r.trim().is_empty()) {
        let check = folder::inspect(root, &dirs.data_dir);
        if check["ok"] != json!(true) {
            let first = check["errors"][0].as_str().unwrap_or("").to_string();
            return error_response(400, &first, None);
        }
    }
    match store::patch(dirs, &map) {
        Ok(patched) => {
            host.integrations.apply();
            json_response(
                200,
                &json!({
                    "success": true,
                    "config": patched.config,
                    "issues": patched.issues,
                    "restartRequired": patched.restart_required,
                }),
            )
        }
        Err(message) => error_response(400, &message, None),
    }
}

/// `PUT /api/settings`: merges the body into the config, after checking a new servers folder.
async fn put_settings(State(host): State<Arc<PanelHost>>, caller: Caller, body: Bytes) -> Response {
    let res = put_settings_checked(&host, &caller, &body);
    let what = format!("changed settings ({})", keys_text(&body));
    finish_admin(&host.state, &caller, "PUT", "/settings", &what, res)
}

#[allow(clippy::result_large_err)]
fn put_secrets_checked(host: &PanelHost, caller: &Caller, body: &Bytes) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let map = match parse_body(body) {
        Ok(map) => map,
        Err(refused) => return refused,
    };
    let mut patch = Map::new();
    for key in store::SETTABLE_SECRETS {
        if let Some(Value::String(value)) = map.get(key) {
            patch.insert(key.to_string(), json!(value));
        }
    }
    if patch.is_empty() {
        return error_response(400, "No recognised secret fields supplied.", None);
    }
    let dirs = &host.content.dirs;
    match store::patch_secrets(dirs, &patch) {
        Ok(()) => {
            host.integrations.apply();
            json_response(
                200,
                &json!({ "success": true, "secrets": store::describe_secrets(dirs) }),
            )
        }
        Err(message) => error_response(500, &message, None),
    }
}

/// `PUT /api/settings/secrets`: only the secret fields named in the list are set, and the values are never sent back.
async fn put_secrets(State(host): State<Arc<PanelHost>>, caller: Caller, body: Bytes) -> Response {
    let res = put_secrets_checked(&host, &caller, &body);
    let what = format!("changed secrets ({})", keys_text(&body));
    finish_admin(&host.state, &caller, "PUT", "/settings/secrets", &what, res)
}

/// `POST /api/settings/check-folder`: looks at a folder without changing anything. A blank box means the configured servers
/// folder, or the backup folder inside the data folder, depending on what the form says.
async fn check_folder(State(host): State<Arc<PanelHost>>, caller: Caller, body: Bytes) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let map = match parse_body(&body) {
        Ok(map) => map,
        Err(refused) => return refused,
    };
    let blank_uses_configured = map.get("blankUsesConfigured") == Some(&Value::Bool(true));
    let blank_is_backups = map.get("blankUses").and_then(Value::as_str) == Some("backups");
    let typed = js_string(map.get("path")).trim().to_string();
    let dirs = &host.content.dirs;
    if typed.is_empty() && blank_is_backups {
        let backups = dirs.data_dir.join("backups");
        return json_response(
            200,
            &folder::inspect(&backups.to_string_lossy(), &dirs.data_dir),
        );
    }
    let target = if typed.is_empty() && blank_uses_configured {
        let config = store::current(dirs);
        let resolved = schema::resolved(&config, &dirs.data_dir);
        resolved["paths"]["serversRoot"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    } else {
        typed
    };
    json_response(200, &folder::inspect(&target, &dirs.data_dir))
}

/// `POST /api/settings/notifications/test`: sends a real test through every channel that is set up.
async fn test_notifications(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &host.integrations.notifier.send_test().await)
}

/// `GET /api/settings/discord-bot`: what the settings screen shows of the bot.
async fn discord_bot(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let state = serde_json::to_value(host.integrations.bot_state()).unwrap_or(Value::Null);
    json_response(200, &state)
}

/// `GET /api/settings/servers`: every server the panel knows, as stored.
async fn list_servers(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &Value::Array(host.content.servers.all().await))
}

/// `GET /api/settings/access`: where the panel can be opened from (this PC, the network, a mesh VPN).
async fn get_access(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let dirs = &host.content.dirs;
    let config = store::current(dirs);
    let config_port = config["http"]["port"].as_u64().unwrap_or(8765) as u16;
    let port = access::panel_port(config_port);
    let bind_all = config["http"]["bindAll"].as_bool().unwrap_or(true);
    let addresses: Vec<Value> = if bind_all {
        access::lan_addresses()
            .into_iter()
            .map(|(name, address)| {
                json!({
                    "name": name,
                    "address": address,
                    "url": format!("http://{address}:{port}/"),
                    "mesh": access::in_mesh(&address),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let tailscale = access::tailscale_status().await;
    json_response(
        200,
        &json!({
            "port": port,
            "bindAll": bind_all,
            "local": format!("http://127.0.0.1:{port}/"),
            "addresses": addresses,
            "allowCgnat": config["network"]["allowCgnat"] != json!(false),
            "tailscale": tailscale,
        }),
    )
}

/// `POST /api/settings/steamcmd/install`: installs SteamCMD where the config says, if it is not there. Admin only, audited.
async fn steamcmd_install(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => {
            let dirs = &host.content.dirs;
            let config = store::current(dirs);
            let resolved = schema::resolved(&config, &dirs.data_dir);
            let managed = PathBuf::from(
                resolved["paths"]["steamCmdPath"]
                    .as_str()
                    .unwrap_or_default(),
            );
            let provisioner = gp_install::steamcmd::Provisioner::new(
                gp_install::steamcmd::Provisioner::default_client(),
            );
            let log = |line: &str| tracing::info!("[steamcmd] {line}");
            match provisioner.ensure(&managed, &log).await {
                Ok(path) => json_response(
                    200,
                    &json!({ "success": true, "path": path.to_string_lossy() }),
                ),
                Err(err) => error_response(500, &err.to_string(), None),
            }
        }
    };
    finish_admin(
        &host.state,
        &caller,
        "POST",
        "/settings/steamcmd/install",
        "POST /settings/steamcmd/install",
        res,
    )
}

/// `DELETE /api/settings/servers/:name`: removes a server from the list (its files stay). Any failure is a 404, as Node has it.
/// Node also removes the server's community pack link here; that is the community area's to port, so this does not do it yet.
async fn delete_server(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => match host.content.servers.remove(&name).await {
            Ok(()) => json_response(200, &json!({ "success": true })),
            Err(err) => error_response(404, &err.to_string(), None),
        },
    };
    let what = format!("DELETE /settings/servers/{}", one_line(&name, 60));
    finish_admin(
        &host.state,
        &caller,
        "DELETE",
        "/settings/servers/:name",
        &what,
        res,
    )
}

/// A request body as an object. Empty is an empty object; a body that is not JSON is Node's 400.
#[allow(clippy::result_large_err)]
fn parse_body(body: &Bytes) -> Result<Map<String, Value>, Response> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(Value::Array(_)) => Ok(Map::new()),
        // Node's JSON parser is strict: a bare string, number or literal is refused like malformed text.
        Ok(_) | Err(_) => Err(error_response(400, "That request wasn't valid JSON.", None)),
    }
}

/// The `filePath` a legacy request names, when it is set (Node's `!filePath` check).
fn file_path(map: &Map<String, Value>) -> Option<String> {
    map.get("filePath")
        .filter(|v| crate::routes::truthy(Some(v)))
        .map(|v| js_string(Some(v)))
}

async fn existing_servers(host: &PanelHost) -> Vec<Value> {
    host.content.servers.all().await
}

/// `GET /api/settings/checklist`: what is worth doing, with each line's status and where to go to change it.
async fn get_checklist(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &settings_overview::checklist(&host).await)
}

/// `GET /api/settings/server-locations`: where each server's files are, beside the new servers folder.
async fn get_locations(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &settings_overview::locations(&host).await)
}

/// `POST /api/settings/import/legacy/preview`: what importing the legacy file would do, without writing.
async fn legacy_preview(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    body: Bytes,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let map = match parse_body(&body) {
        Ok(map) => map,
        Err(refused) => return refused,
    };
    let Some(path) = file_path(&map) else {
        return error_response(400, "filePath is required.", None);
    };
    match legacy::preview(Path::new(&path), &existing_servers(&host).await) {
        Ok(preview) => json_response(200, &preview),
        Err(message) => error_response(400, &message, None),
    }
}

async fn import_legacy_checked(host: &PanelHost, map: &Map<String, Value>) -> Response {
    let Some(path) = file_path(map) else {
        return error_response(400, "filePath is required.", None);
    };
    let only: Option<Vec<Value>> = map.get("only").and_then(Value::as_array).cloned();
    let existing = existing_servers(host).await;
    let preview = match legacy::preview(Path::new(&path), &existing) {
        Ok(preview) => preview,
        Err(message) => return error_response(400, &message, None),
    };
    // Node's addMany skips a name the panel already has.
    let taken: Vec<String> = existing
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    let entries: Vec<Value> = legacy::chosen(&preview, only.as_deref())
        .into_iter()
        .filter(|s| {
            !s["name"]
                .as_str()
                .is_some_and(|n| taken.iter().any(|t| t == n))
        })
        .map(|mut s| {
            s["source"] = json!("imported");
            s
        })
        .collect();
    match host.content.servers.add_many(entries).await {
        Ok(added) => {
            let imported: Vec<Value> = added.iter().map(|s| s["name"].clone()).collect();
            json_response(
                200,
                &json!({
                    "imported": imported,
                    "skipped": preview["rejected"],
                    "needsAttention": preview["needsAttention"],
                }),
            )
        }
        Err(err) => error_response(400, &err.to_string(), None),
    }
}

/// `POST /api/settings/import/legacy`: adds the chosen servers from a legacy file. Audited, as Node audits it.
async fn import_legacy(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => match parse_body(&body) {
            Ok(map) => import_legacy_checked(&host, &map).await,
            Err(refused) => refused,
        },
    };
    finish_admin(
        &host.state,
        &caller,
        "POST",
        "/settings/import/legacy",
        "POST /settings/import/legacy",
        res,
    )
}

/// `POST /api/settings/import/scan`: suggests servers in a folder (one level down). Adds nothing.
async fn import_scan(State(host): State<Arc<PanelHost>>, caller: Caller, body: Bytes) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let map = match parse_body(&body) {
        Ok(map) => map,
        Err(refused) => return refused,
    };
    let dir = match map.get("dir").filter(|v| crate::routes::truthy(Some(v))) {
        Some(value) => js_string(Some(value)),
        None => {
            let dirs = &host.content.dirs;
            let config = store::current(dirs);
            let resolved = schema::resolved(&config, &dirs.data_dir);
            resolved["paths"]["serversRoot"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        }
    };
    match legacy::scan(Path::new(&dir), &existing_servers(&host).await) {
        Ok(found) => json_response(200, &found),
        Err(message) => error_response(400, &message, None),
    }
}
