//! Replacing a server's RCON password with a fresh one, everywhere the game and the panel keep it (Node's `services/rconRotation.js`
//! and the two RCON routes of `routes/api.js`). The password lives in the panel's record and in the game's own files, so the
//! change only runs on a stopped server, changes every place together, and puts everything back if a step fails. Servers that
//! share a password and a file are rotated together, to one new password.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use serde_json::{json, Map, Value};

use super::{admin_and_server, entry_of, is_fully_stopped, log, name_of, PlayersHost};
use crate::routes::{error_response, json_body, json_response, Caller};
use gp_process::activity::Level;

/// Below this length a "password" could be a common word that appears in files for other reasons (Node's `MIN_SWEEP_LENGTH`).
const MIN_SWEEP_LENGTH: usize = 8;
/// Text files bigger than this are not searched (Node's `MAX_TEXT_BYTES`).
const MAX_TEXT_BYTES: u64 = 1024 * 1024;
/// How deep the search for stray copies of the password goes.
const MAX_DEPTH: u32 = 7;

/// A text file the password may be kept in (Node's `TEXT_FILE`).
fn is_text_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".ini",
        ".json",
        ".xml",
        ".properties",
        ".cfg",
        ".conf",
        ".txt",
        ".bat",
        ".cmd",
        ".yaml",
        ".yml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// The game's own history file, which records what was typed, passwords included (Node's `HISTORY_FILE`).
fn is_history_file(name: &str) -> bool {
    name.eq_ignore_ascii_case("ConsoleHistory.ini")
}

/// Folders the search for stray copies skips (Node's `SKIP_DIRS`).
fn skip_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "steamapps",
        "binaries",
        "content",
        "engine",
        "node_modules",
        "mods",
        "world",
        "libraries",
        "backup",
        "backups",
        "log",
        "logs",
        "crash-reports",
        "savegames",
    ]
    .contains(&lower.as_str())
}

/// A path as a key that two spellings of one file share (Node's `norm`).
fn norm(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn text_of(value: Option<&Value>) -> String {
    crate::routes::js_string(value)
}

/// The paths a server's record names as its settings files (Node's `configsOf`).
fn configs_of(server: &Value) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |v: &Value| {
        if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
            out.push(PathBuf::from(s));
        }
    };
    if let Some(v) = server.get("configPath") {
        push(v);
    }
    if let Some(Value::Object(map)) = server.get("configPaths") {
        for v in map.values() {
            push(v);
        }
    }
    out
}

fn script_of(server: &Value) -> Option<PathBuf> {
    server
        .get("startScriptPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Node's `rotationGroup`: the servers that have the same password and share a file with it, growing until nothing joins.
fn rotation_group(server: &Value, servers: &[Value]) -> Vec<Value> {
    let password = text_of(server.get("rconPassword"));
    let same: Vec<&Value> = servers
        .iter()
        .filter(|s| {
            !text_of(s.get("rconPassword")).is_empty() && text_of(s.get("rconPassword")) == password
        })
        .collect();
    let files_of = |s: &Value| -> Vec<String> {
        let mut files: Vec<String> = Vec::new();
        if let Some(script) = script_of(s) {
            files.push(norm(&script));
        }
        for c in configs_of(s) {
            files.push(norm(&c));
        }
        files
    };
    let mut group: Vec<String> = vec![name_of(server)];
    loop {
        let held: Vec<String> = group
            .iter()
            .filter_map(|n| same.iter().find(|s| name_of(s) == *n))
            .flat_map(|s| files_of(s))
            .collect();
        let before = group.len();
        for s in &same {
            let name = name_of(s);
            if group.contains(&name) {
                continue;
            }
            if files_of(s).iter().any(|f| held.contains(f)) {
                group.push(name);
            }
        }
        if group.len() == before {
            break;
        }
    }
    same.into_iter()
        .filter(|s| group.contains(&name_of(s)))
        .cloned()
        .collect()
}

/// The files of a rotation, in the order Node sweeps them: named by the record, beside a settings file, then history.
struct Plan {
    old: String,
    group: Vec<Value>,
    exact: Vec<PathBuf>,
    beside: Vec<PathBuf>,
    history: Vec<PathBuf>,
}

fn text_files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_file && is_text_file(&name) {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    out
}

fn plan(server: &Value, servers: &[Value]) -> Result<Plan, Failure> {
    let old = text_of(server.get("rconPassword"));
    if old.is_empty() {
        return Err(Failure::new(
            400,
            "no_password",
            "This server has no RCON password recorded, so there is nothing to rotate.",
        ));
    }
    let group = rotation_group(server, servers);
    let mut exact: Vec<PathBuf> = Vec::new();
    let mut beside: Vec<PathBuf> = Vec::new();
    let mut history: Vec<PathBuf> = Vec::new();
    for s in &group {
        if let Some(script) = script_of(s) {
            exact.push(script);
        }
        for c in configs_of(s) {
            exact.push(c.clone());
            let dir = c.parent().map(Path::to_path_buf).unwrap_or_default();
            if old.len() >= MIN_SWEEP_LENGTH {
                beside.extend(text_files_in(&dir));
            }
            if let Some(grand) = dir.parent() {
                history.extend(text_files_in(grand).into_iter().filter(|f| {
                    f.file_name()
                        .is_some_and(|n| is_history_file(&n.to_string_lossy()))
                }));
            }
        }
    }
    // A file reached by two routes counts once, under the strongest reason it is there.
    let mut taken: Vec<String> = Vec::new();
    let mut once = |files: Vec<PathBuf>| -> Vec<PathBuf> {
        let mut out = Vec::new();
        for f in files {
            let key = norm(&f);
            if !taken.contains(&key) {
                taken.push(key);
                out.push(f);
            }
        }
        out
    };
    let exact = once(exact);
    let beside = once(beside);
    let history = once(history);
    Ok(Plan {
        old,
        group,
        exact,
        beside,
        history,
    })
}

/// A text file's content, if it is a small enough file that can be read as text.
fn read_text(file: &Path) -> Option<String> {
    let meta = std::fs::metadata(file).ok()?;
    if !meta.is_file() || meta.len() > MAX_TEXT_BYTES {
        return None;
    }
    std::fs::read_to_string(file).ok()
}

/// Node's `findRemaining`: text files under the servers' folders that still hold the old password.
fn find_remaining(
    group: &[Value],
    old: &str,
    depth: u32,
    dirs: Option<Vec<PathBuf>>,
) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = dirs.unwrap_or_else(|| {
        let mut roots: Vec<PathBuf> = Vec::new();
        for s in group {
            let install = text_of(s.get("installDir"));
            if !install.is_empty() {
                roots.push(PathBuf::from(install));
            }
            if let Some(script) = script_of(s).and_then(|p| p.parent().map(Path::to_path_buf)) {
                roots.push(script);
            }
        }
        let mut unique: Vec<PathBuf> = Vec::new();
        for r in roots {
            if !unique.iter().any(|u| norm(u) == norm(&r)) {
                unique.push(r);
            }
        }
        unique
    });
    let mut found: Vec<PathBuf> = Vec::new();
    for dir in roots {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let full = dir.join(&name);
            let file_type = entry.file_type();
            if file_type.as_ref().is_ok_and(|t| t.is_dir()) {
                if depth < MAX_DEPTH && !skip_dir(&name) {
                    found.extend(find_remaining(group, old, depth + 1, Some(vec![full])));
                }
            } else if is_text_file(&name) && read_text(&full).is_some_and(|t| t.contains(old)) {
                found.push(full);
            }
        }
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for f in found {
        if !unique.iter().any(|u| norm(u) == norm(&f)) {
            unique.push(f);
        }
    }
    unique
}

/// Node's `rewrite`: replaces `from` in every string of a value (the panel's record of a server).
fn rewrite(value: &Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(s) => Value::String(s.replace(from, to)),
        Value::Array(items) => Value::Array(items.iter().map(|v| rewrite(v, from, to)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), rewrite(v, from, to)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A rotation's refusal or its failure (Node's `RotationError`).
struct Failure {
    status: u16,
    code: &'static str,
    message: String,
}

impl Failure {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Failure {
        Failure {
            status,
            code,
            message: message.into(),
        }
    }

    fn respond(self) -> Response {
        error_response(self.status, &self.message, Some(self.code))
    }
}

fn paths_json(files: &[PathBuf]) -> Value {
    json!(files
        .iter()
        .map(|f| f.to_string_lossy().into_owned())
        .collect::<Vec<_>>())
}

/// `GET /api/server/:serverName/rcon-password/rotation`: what would change, before anything does.
pub async fn describe(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let servers = p.panel.content.servers.all().await;
    let planned = match plan(&server, &servers) {
        Ok(planned) => planned,
        Err(refused) => return refused.respond(),
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for f in planned
        .exact
        .iter()
        .chain(&planned.beside)
        .chain(&planned.history)
    {
        if read_text(f).is_some_and(|t| t.contains(&planned.old)) {
            files.push(f.clone());
        }
    }
    json_response(
        200,
        &json!({
            "servers": planned.group.iter().map(name_of).collect::<Vec<_>>(),
            "files": paths_json(&files),
        }),
    )
}

/// `POST /api/server/:serverName/rcon-password/rotate`: rotates the password, once confirmed.
pub async fn rotate(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    if fields.get("confirm") != Some(&json!(true)) {
        return error_response(
            400,
            "Confirm the change to rotate the password.",
            Some("not_confirmed"),
        );
    }
    match rotate_password(&p, &server).await {
        Ok(out) => json_response(200, &out),
        Err(failure) => failure.respond(),
    }
}

/// A fresh password: 24 random bytes, base64url (Node's `newRconPassword`).
fn new_password() -> Result<String, Failure> {
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| Failure::new(500, "rotation_failed", e.to_string()))?;
    Ok(base64_url(&bytes))
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Node's `rotateRconPassword`: the files first, then the panel's record, with everything put back if any step fails.
async fn rotate_password(p: &PlayersHost, server: &Value) -> Result<Value, Failure> {
    let servers = p.panel.content.servers.all().await;
    let planned = plan(server, &servers)?;
    let mut running: Vec<String> = Vec::new();
    for s in &planned.group {
        if let Some(entry) = entry_of(s) {
            if !is_fully_stopped(p, &entry).await {
                running.push(name_of(s));
            }
        }
    }
    if !running.is_empty() {
        let who = if running.len() == 1 {
            running[0].clone()
        } else {
            format!("these servers: {}", running.join(", "))
        };
        return Err(Failure::new(
            409,
            "server_running",
            format!("Stop {who} first. A running game keeps the password it started with, so the panel would lose its connection."),
        ));
    }

    let next = new_password()?;
    let mut originals: Vec<(PathBuf, String)> = Vec::new();
    let mut changed: Vec<PathBuf> = Vec::new();
    let mut scrubbed: Vec<PathBuf> = Vec::new();
    let mut records_changed: Vec<(String, Map<String, Value>)> = Vec::new();

    let mut files: Vec<PathBuf> = Vec::new();
    for f in planned
        .exact
        .iter()
        .chain(&planned.beside)
        .chain(&planned.history)
    {
        if !files.iter().any(|x| norm(x) == norm(f)) {
            files.push(f.clone());
        }
    }

    let outcome: Result<(), String> = (|| {
        for file in &files {
            let Some(text) = read_text(file) else {
                continue;
            };
            if !text.contains(&planned.old) {
                continue;
            }
            let is_history = planned.history.iter().any(|h| norm(h) == norm(file))
                && !planned.exact.iter().any(|e| norm(e) == norm(file))
                && !planned.beside.iter().any(|b| norm(b) == norm(file));
            let replacement = if is_history {
                "[rotated]"
            } else {
                next.as_str()
            };
            originals.push((file.clone(), text.clone()));
            // Written directly, with no .bak: a backup copy would keep the password that is being retired.
            std::fs::write(file, text.replace(&planned.old, replacement))
                .map_err(|e| e.to_string())?;
            if is_history {
                scrubbed.push(file.clone());
            } else {
                changed.push(file.clone());
            }
        }
        for file in &changed {
            let text = read_text(file).unwrap_or_default();
            if text.contains(&planned.old) || !text.contains(&next) {
                return Err(format!(
                    "{} didn't take the change.",
                    file.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
        }
        Ok(())
    })();
    if let Err(message) = outcome {
        restore_files(&originals);
        return Err(Failure::new(
            500,
            "rotation_failed",
            format!("The password was not changed ({message}). Everything was put back."),
        ));
    }

    // The panel's record last: if anything above failed, it still holds the old, working password.
    let record_result: Result<(), String> = async {
        for s in &planned.group {
            let record = rewrite(s, &planned.old, &next);
            let mut patch = Map::new();
            let mut undo = Map::new();
            if let (Value::Object(old_map), Value::Object(new_map)) = (s, &record) {
                for (key, new_value) in new_map {
                    if old_map.get(key) != Some(new_value) {
                        patch.insert(key.clone(), new_value.clone());
                        undo.insert(
                            key.clone(),
                            old_map.get(key).cloned().unwrap_or(Value::Null),
                        );
                    }
                }
            }
            if patch.is_empty() {
                continue;
            }
            let name = name_of(s);
            p.panel
                .content
                .servers
                .update(&name, Value::Object(patch))
                .await
                .map_err(|e| e.to_string())?;
            records_changed.push((name, undo));
        }
        Ok(())
    }
    .await;
    if let Err(message) = record_result {
        restore_files(&originals);
        for (name, undo) in &records_changed {
            let _ = p
                .panel
                .content
                .servers
                .update(name, Value::Object(undo.clone()))
                .await;
        }
        return Err(Failure::new(
            500,
            "rotation_failed",
            format!("The password was not changed ({message}). Everything was put back."),
        ));
    }

    let remaining = find_remaining(&planned.group, &planned.old, 0, None);
    let names: Vec<String> = planned.group.iter().map(name_of).collect();
    let server_name = name_of(server);
    log(
        p,
        "server.rcon_rotated",
        Some(&server_name),
        if remaining.is_empty() {
            Level::Info
        } else {
            Level::Warn
        },
        format!("The RCON password was changed for {}.", names.join(", ")),
        Some(json!({ "servers": names, "files": changed.len(), "remaining": remaining.len() })),
    );
    Ok(json!({
        "servers": names,
        "changed": paths_json(&changed),
        "scrubbed": paths_json(&scrubbed),
        "remaining": paths_json(&remaining),
    }))
}

/// Puts the files back as they were before the change.
fn restore_files(originals: &[(PathBuf, String)]) {
    for (file, text) in originals {
        let _ = std::fs::write(file, text);
    }
}
