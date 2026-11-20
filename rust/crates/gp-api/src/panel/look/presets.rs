//! Presets (Node's `services/presetService.js` and the preset routes of `routes/api.js`): a game's settings files saved under a
//! name, so "PvE" or "hardcore" can be applied to any server of the same game. Applying one keeps the target's own name,
//! passwords and ports by default, and keeps a `.bak` of each file it replaces.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as AxPath, State};
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::Router;
use serde_json::{json, Map, Value};

use super::util::{audited, js_or_empty, log_activity, resolve_path, uuid_v4};
use super::LookHost;
use crate::identity::now_ms;
use crate::routes::{error_response, json_body, json_response, require_admin, truthy, Caller};

/// Settings that say who a server is, not how it plays. Matched the way Node's `keyPattern` matches them.
const IDENTITY_KEYS: [&str; 20] = [
    "ServerName",
    "SessionName",
    "ServerPassword",
    "AdminPassword",
    "ServerAdminPassword",
    "RconPassword",
    "RCONPassword",
    "RconPort",
    "RCONPort",
    "ServerPort",
    "PublicPort",
    "PublicIP",
    "QueryPort",
    "Port",
    "server-port",
    "query.port",
    "rcon.port",
    "rcon.password",
    "motd",
    "level-name",
];

/// The routes: the list, delete, save and apply. Administrators only, as the Node mount is.
pub fn routes(look: Arc<LookHost>) -> Router {
    Router::new()
        .route("/api/presets", get(list))
        .route("/api/presets/{id}", delete(remove))
        .route("/api/server/{serverName}/presets", post(save))
        .route("/api/server/{serverName}/presets/{id}/apply", post(apply))
        .with_state(look)
}

/// A refusal with its status, Node's message and, for the ones Node names, its code.
#[derive(Debug)]
struct Refusal {
    status: u16,
    message: String,
    code: Option<&'static str>,
}

impl Refusal {
    fn new(status: u16, message: impl Into<String>, code: &'static str) -> Refusal {
        Refusal {
            status,
            message: message.into(),
            code: Some(code),
        }
    }

    /// An unexpected failure: Node answers it with the message alone.
    fn broken(message: impl Into<String>) -> Refusal {
        Refusal {
            status: 500,
            message: message.into(),
            code: None,
        }
    }

    fn response(&self) -> Response {
        match self.code {
            Some(code) => error_response(self.status, &self.message, Some(code)),
            None => error_response(self.status, &self.message, None),
        }
    }
}

/// The stored presets (Node's `initPresets`): an absent or unreadable file is none.
fn load(look: &LookHost) -> Vec<Value> {
    match gp_store::atomic::read_json(&look.presets_path()) {
        Ok(Some(stored)) => stored
            .get("presets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn persist(look: &LookHost, presets: &[Value]) -> Result<(), Refusal> {
    let path = look.presets_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Refusal::broken(e.to_string()))?;
    }
    let body = json!({ "schemaVersion": 1, "presets": presets });
    gp_store::atomic::write_json_atomic(&path, &body).map_err(|e| Refusal::broken(e.to_string()))
}

/// The list as Node sends it: each preset without its files, and the files' sizes in bytes.
pub fn list_view(presets: &[Value]) -> Vec<Value> {
    presets
        .iter()
        .map(|preset| {
            let mut out = Map::new();
            if let Some(obj) = preset.as_object() {
                for (key, value) in obj {
                    if key != "files" {
                        out.insert(key.clone(), value.clone());
                    }
                }
            }
            let mut files = Map::new();
            if let Some(stored) = preset.get("files").and_then(Value::as_object) {
                for (key, content) in stored {
                    let bytes = content.as_str().map_or(0, str::len);
                    files.insert(key.clone(), json!({ "bytes": bytes }));
                }
            }
            out.insert("files".into(), Value::Object(files));
            Value::Object(out)
        })
        .collect()
}

/// The settings files a server keeps: its named ones, or its single one, as (name, path) pairs (Node's `configFilesOf`).
fn config_files_of(server: &Value) -> Vec<(String, String)> {
    if truthy(server.get("configPaths")) {
        return server
            .get("configPaths")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(key, file)| file.as_str().map(|f| (key.clone(), f.to_string())))
                    .collect()
            })
            .unwrap_or_default();
    }
    match server.get("configPath").and_then(Value::as_str) {
        Some(file) if !file.is_empty() => vec![("config".into(), file.to_string())],
        _ => Vec::new(),
    }
}

/// The folders the panel may read and write under (Node's `allowedRoots`): the servers root and each server's folders.
fn allowed_roots(servers: &[Value], config: &Value) -> Vec<String> {
    let mut roots = Vec::new();
    if let Some(root) = config
        .pointer("/paths/serversRoot")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty())
    {
        roots.push(normalise(root));
    }
    for server in servers {
        for field in ["installDir", "workingDir"] {
            if let Some(dir) = server
                .get(field)
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                roots.push(normalise(dir));
            }
        }
    }
    roots
}

/// Node's `normalise`: resolved, lower case, no trailing separator.
fn normalise(text: &str) -> String {
    resolve_path(text)
        .to_lowercase()
        .trim_end_matches(['/', '\\'])
        .to_string()
}

/// Whether a file sits inside one of the roots (Node's `isWithinAllowedRoots`).
fn within_roots(candidate: &str, roots: &[String]) -> bool {
    if candidate.is_empty() {
        return false;
    }
    let target = normalise(candidate);
    let sep = std::path::MAIN_SEPARATOR;
    roots
        .iter()
        .any(|root| target == *root || target.starts_with(&format!("{root}{sep}")))
}

const OUTSIDE: &str = "That file is outside the folders GodlyPanel manages, so it wasn't touched.";

fn read_managed(file: &str, roots: &[String]) -> Result<String, Refusal> {
    if !within_roots(file, roots) {
        return Err(Refusal::broken(OUTSIDE));
    }
    std::fs::read_to_string(file).map_err(|e| Refusal::broken(e.to_string()))
}

/// Keeps a copy of the file as `.bak`, then replaces it in one step (Node's `writeManagedFile`, without the history record).
fn write_managed(file: &str, content: &str, roots: &[String]) -> Result<(), Refusal> {
    if !within_roots(file, roots) {
        return Err(Refusal::broken(OUTSIDE));
    }
    let target = PathBuf::from(file);
    let bak = PathBuf::from(format!("{file}.bak"));
    match std::fs::copy(&target, &bak) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(Refusal::broken(err.to_string())),
    }
    let temp = PathBuf::from(format!("{file}.{}.tmp", std::process::id()));
    let replaced = std::fs::write(&temp, content).and_then(|()| std::fs::rename(&temp, &target));
    match replaced {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&temp);
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                // A program has the old file open: write it in place, as Node does.
                std::fs::write(&target, content).map_err(|e| Refusal::broken(e.to_string()))
            } else {
                Err(Refusal::broken(err.to_string()))
            }
        }
    }
}

/// Whether the server has really stopped (Node's `isFullyStopped`, the engine's answer).
async fn fully_stopped(look: &LookHost, name: &str) -> bool {
    match look.panel.process.engine.servers.get(name) {
        Some(entry) => {
            gp_process::state::is_fully_stopped(&look.panel.process.engine, &entry).await
        }
        None => true,
    }
}

fn is_js_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn is_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
}

/// One `Key = value` in a settings text: where the key starts, where the `=` part ends, and where the value ends.
struct Hit {
    start: usize,
    key_end: usize,
    eq_end: usize,
    value_end: usize,
}

/// The value after the `=`: a quoted one on the same line, or everything up to a line break, comma or closing bracket.
fn value_end(b: &[u8], start: usize) -> usize {
    if b.get(start) == Some(&b'"') {
        let mut i = start + 1;
        while i < b.len() && !matches!(b[i], b'"' | b'\r' | b'\n') {
            i += 1;
        }
        if i < b.len() && b[i] == b'"' {
            return i + 1;
        }
    }
    let mut i = start;
    while i < b.len() && !matches!(b[i], b'\r' | b'\n' | b',' | b')') {
        i += 1;
    }
    i
}

/// The first `key = value` at or after `from`, the key matched without regard to case and not preceded by a key character
/// (Node's `keyPattern`, which uses a look-behind the regex crate does not have).
fn find_key(text: &str, key: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let k = key.as_bytes();
    let mut p = from;
    while p + k.len() <= b.len() {
        let preceded_ok = p == 0 || !is_key_char(b[p - 1]);
        if preceded_ok && b[p..p + k.len()].eq_ignore_ascii_case(k) {
            let key_end = p + k.len();
            let mut q = key_end;
            while q < b.len() && is_js_space(b[q]) {
                q += 1;
            }
            if b.get(q) == Some(&b'=') {
                q += 1;
                while q < b.len() && is_js_space(b[q]) {
                    q += 1;
                }
                let value_stop = value_end(b, q);
                return Some(Hit {
                    start: p,
                    key_end,
                    eq_end: q,
                    value_end: value_stop,
                });
            }
        }
        p += 1;
    }
    None
}

/// Every match of a key in `text`, each replaced by its own key and `=` with the value given.
fn replace_key(text: &str, key: &str, value: &str) -> String {
    let mut out = String::new();
    let mut pos = 0;
    while let Some(hit) = find_key(text, key, pos) {
        out.push_str(&text[pos..hit.start]);
        out.push_str(&text[hit.start..hit.key_end]);
        out.push_str(&text[hit.key_end..hit.eq_end]);
        out.push_str(value);
        pos = hit.value_end;
    }
    out.push_str(&text[pos..]);
    out
}

/// Puts the target's own values for the identity settings into a preset's text. Settings in other formats are left as they are.
pub fn keep_identity(preset_text: &str, current_text: &str) -> String {
    let mut out = preset_text.to_string();
    for key in IDENTITY_KEYS {
        let Some(mine) = find_key(current_text, key, 0) else {
            continue;
        };
        let value = &current_text[mine.eq_end..mine.value_end];
        out = replace_key(&out, key, value);
    }
    out
}

/// The server's entry from the content store, by name.
async fn server_entry(look: &LookHost, name: &str) -> Option<Value> {
    look.panel.content.servers.get(name).await
}

async fn list(State(look): State<Arc<LookHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &Value::Array(list_view(&load(&look))))
}

async fn remove(
    State(look): State<Arc<LookHost>>,
    AxPath(id): AxPath<String>,
    caller: Caller,
) -> Response {
    let res = remove_inner(&look, &id, &caller).await;
    audited(&look, &caller, "DELETE", "/presets/:id", None, true, res)
}

async fn remove_inner(look: &LookHost, id: &str, caller: &Caller) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let _guard = look.presets_lock.lock().await;
    let mut presets = load(look);
    let before = presets.len();
    presets.retain(|p| p.get("id").and_then(Value::as_str) != Some(id));
    if presets.len() == before {
        return error_response(404, "No such preset.", None);
    }
    match persist(look, &presets) {
        Ok(()) => json_response(200, &json!({ "success": true })),
        Err(refusal) => refusal.response(),
    }
}

async fn save(
    State(look): State<Arc<LookHost>>,
    AxPath(name): AxPath<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let res = save_inner(&look, &name, &caller, &body).await;
    let server = Some(name.as_str());
    audited(
        &look,
        &caller,
        "POST",
        "/server/:serverName/presets",
        server,
        true,
        res,
    )
}

async fn save_inner(look: &LookHost, server_name: &str, caller: &Caller, body: &Bytes) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let Some(server) = server_entry(look, server_name).await else {
        return error_response(404, "Server not found", None);
    };
    let input = json_body(body);
    match save_preset(look, &server, input.get("name")).await {
        Ok(view) => json_response(200, &view),
        Err(refusal) => refusal.response(),
    }
}

async fn save_preset(
    look: &LookHost,
    server: &Value,
    name: Option<&Value>,
) -> Result<Value, Refusal> {
    let clean: String = js_or_empty(name).trim().chars().take(60).collect();
    if clean.is_empty() {
        return Err(Refusal::new(400, "Give the preset a name.", "no_name"));
    }
    let Some(template) = look.catalog.of_server(server).cloned() else {
        return Err(Refusal::new(
            400,
            "This server's game isn't one the panel has presets for.",
            "unknown_game",
        ));
    };
    let sources = config_files_of(server);
    if sources.is_empty() {
        return Err(Refusal::new(
            400,
            "This server has no settings files to save.",
            "no_files",
        ));
    }
    let config = look.panel.ops.config.document();
    let roots = allowed_roots(&look.panel.content.servers.all().await, &config);
    let mut files = Map::new();
    for (key, file) in &sources {
        // A file that does not exist yet (the game makes it on first run) is left out, as Node does.
        if let Ok(text) = read_managed(file, &roots) {
            files.insert(key.clone(), Value::from(text));
        }
    }
    if files.is_empty() {
        return Err(Refusal::new(
            400,
            "None of this server's settings files exist yet. Start the server once so the game creates them.",
            "no_files",
        ));
    }
    let server_name = js_or_empty(server.get("name"));
    let preset = json!({
        "id": uuid_v4(),
        "name": clean,
        "templateId": template.id,
        "game": template.name,
        "fromServer": server_name,
        "createdAt": gp_auth::users::iso_from_millis(now_ms()),
        "files": Value::Object(files),
    });
    let _guard = look.presets_lock.lock().await;
    let mut presets = load(look);
    presets.push(preset.clone());
    persist(look, &presets)?;
    log_activity(
        look,
        "preset.saved",
        Some(&server_name),
        format!("Saved {server_name}'s settings as the preset \"{clean}\"."),
        None,
    );
    let id = preset.get("id").and_then(Value::as_str).unwrap_or_default();
    list_view(&presets)
        .into_iter()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(id))
        .ok_or_else(|| Refusal::broken("The preset could not be listed."))
}

async fn apply(
    State(look): State<Arc<LookHost>>,
    AxPath((server_name, id)): AxPath<(String, String)>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let res = apply_inner(&look, &server_name, &id, &caller, &body).await;
    audited(
        &look,
        &caller,
        "POST",
        "/server/:serverName/presets/:id/apply",
        Some(&server_name),
        true,
        res,
    )
}

async fn apply_inner(
    look: &LookHost,
    server_name: &str,
    id: &str,
    caller: &Caller,
    body: &Bytes,
) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let Some(server) = server_entry(look, server_name).await else {
        return error_response(404, "Server not found", None);
    };
    // Node keeps the identity unless the body says `keepIdentity: false`.
    let keep = json_body(body).get("keepIdentity") != Some(&Value::Bool(false));
    match apply_preset(look, &server, id, keep).await {
        Ok((written, skipped)) => json_response(
            200,
            &json!({ "success": true, "files": written, "skipped": skipped }),
        ),
        Err(refusal) => refusal.response(),
    }
}

async fn apply_preset(
    look: &LookHost,
    server: &Value,
    id: &str,
    keep: bool,
) -> Result<(Vec<String>, Vec<String>), Refusal> {
    let presets = load(look);
    let Some(preset) = presets
        .iter()
        .find(|p| p.get("id").and_then(Value::as_str) == Some(id))
        .cloned()
    else {
        return Err(Refusal::new(404, "No such preset.", "not_found"));
    };
    let game = js_or_empty(preset.get("game"));
    let preset_template = js_or_empty(preset.get("templateId"));
    let template = look.catalog.of_server(server);
    if template.is_none_or(|t| t.id != preset_template) {
        return Err(Refusal::new(
            400,
            format!("That preset is for {game}, not for this server's game."),
            "wrong_game",
        ));
    }
    let server_name = js_or_empty(server.get("name"));
    if !fully_stopped(look, &server_name).await {
        return Err(Refusal::new(
            409,
            "Stop the server first: a running game overwrites its settings when it stops.",
            "server_running",
        ));
    }
    let config = look.panel.ops.config.document();
    let roots = allowed_roots(&look.panel.content.servers.all().await, &config);
    let targets = config_files_of(server);
    let preset_name = js_or_empty(preset.get("name"));
    let mut written = Vec::new();
    let mut skipped = Vec::new();
    let files = preset
        .get("files")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, content) in &files {
        let Some((_, file)) = targets.iter().find(|(k, _)| k == key) else {
            skipped.push(key.clone());
            continue;
        };
        let text = content.as_str().unwrap_or_default();
        let next = if keep {
            match read_managed(file, &roots) {
                Ok(current) => keep_identity(text, &current),
                Err(_) => text.to_string(),
            }
        } else {
            text.to_string()
        };
        write_managed(file, &next, &roots)?;
        written.push(key.clone());
    }
    if written.is_empty() {
        return Err(Refusal::new(
            400,
            "None of the preset's files belong to this server.",
            "no_matching_files",
        ));
    }
    log_activity(
        look,
        "preset.applied",
        Some(&server_name),
        format!(
            "Applied the preset \"{preset_name}\" to {server_name} ({}).",
            written.join(", ")
        ),
        None,
    );
    Ok((written, skipped))
}

impl LookHost {
    /// Where the presets are kept (`presets.json` in the data folder).
    pub fn presets_path(&self) -> PathBuf {
        self.panel.state.dirs.data_dir.join("presets.json")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn identity_values_are_carried_over_and_the_rest_is_left_alone() {
        let preset = "ServerName=Old Name\nSessionName=\"Old\"\nMaxPlayers=10\nRCONPort=1\n";
        let current = "ServerName=Mine\nSessionName=\"Mine Too\"\nRCONPort=2222\nMaxPlayers=99\n";
        let out = keep_identity(preset, current);
        assert_eq!(
            out,
            "ServerName=Mine\nSessionName=\"Mine Too\"\nMaxPlayers=10\nRCONPort=2222\n"
        );
    }

    #[test]
    fn a_key_inside_another_name_is_not_matched() {
        let out = keep_identity("QueryPort=1\nServerPort=2\n", "Port=9\n");
        assert_eq!(
            out, "QueryPort=1\nServerPort=2\n",
            "Port is not a suffix match of ServerPort"
        );
    }

    #[test]
    fn struct_values_stop_at_a_comma_or_bracket() {
        let preset = "(ServerName=\"a\",MaxPlayers=4)";
        let out = keep_identity(preset, "(ServerName=\"Mine\",MaxPlayers=8)");
        assert_eq!(out, "(ServerName=\"Mine\",MaxPlayers=4)");
    }

    #[test]
    fn a_name_is_trimmed_and_cut_to_sixty() {
        let clean: String = "  x".repeat(40).trim().chars().take(60).collect();
        assert_eq!(clean.chars().count(), 60);
    }

    #[test]
    fn the_list_shows_sizes_and_no_contents() {
        let presets = vec![json!({
            "id": "p1", "name": "Hardcore", "templateId": "t", "game": "G", "fromServer": "A",
            "createdAt": "x", "files": { "config": "héllo" }
        })];
        let view = list_view(&presets);
        assert_eq!(
            view[0]["files"]["config"]["bytes"], 6,
            "UTF-8 bytes, not characters"
        );
        assert!(view[0].get("files").is_some());
        assert_eq!(view[0]["name"], "Hardcore");
    }

    #[test]
    fn the_roots_keep_a_server_inside_its_own_folders() {
        let roots = vec![normalise("C:\\games\\ark")];
        assert!(within_roots("C:\\games\\ark\\Config\\Game.ini", &roots));
        assert!(
            !within_roots("C:\\games\\arkish\\x.ini", &roots),
            "a sibling with a longer name is outside"
        );
    }
}
