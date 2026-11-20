//! Panel area: the mod routes the daemon answers itself (Node's `routes/mods.js`): the client's manifest, the pack a player takes,
//! and adding a mod by its number to a game's start script (`addScriptId` of `modService.js`). Administrators only.
//! The pack itself is built in [`super::client_pack`].

#![allow(clippy::result_large_err)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path as AxPath, RawQuery, State};
use axum::http::header;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_mods::{Adapter, ModError, ModLocks, ModTemplate};
use serde_json::{json, Map, Value};

use super::client_pack::{build_pack, default_format, gather, manifest, mods_folder, verify};
use crate::content_routes::mods::list::script_ids;
use crate::content_routes::mods::target::{install_context, template_of};
use crate::identity::now_ms;
use crate::panel::PanelHost;
use crate::routes::{
    error_response, finish_admin, json_body, json_response, require_admin, Caller,
};

/// The routes of the mod pack, merged in front of the 404.
pub fn routes(host: Arc<PanelHost>) -> Router {
    Router::new()
        .route(
            "/api/server/{serverName}/mods/manifest",
            get(manifest_route),
        )
        .route("/api/server/{serverName}/mods/client-pack", get(pack_route))
        .route(
            "/api/server/{serverName}/mods/script-id",
            post(script_id_route),
        )
        .with_state(host)
}

/// Node's `requireRole("admin")`, then `router.param("serverName")`: the caller first, then the server or a 404.
async fn gate(host: &PanelHost, caller: &Caller, name: &str) -> Result<Value, Response> {
    require_admin(caller)?;
    host.content
        .servers
        .get(name)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// A mod error as Node's `fail` answers it.
fn fail(err: &ModError) -> Response {
    let (status, body) = crate::content_routes::mods::target::mod_error_body(err);
    json_response(status, &body)
}

/// `GET /api/server/:serverName/mods/manifest`: what a player's client should have, from the lock. Works while the game runs.
async fn manifest_route(
    State(host): State<Arc<PanelHost>>,
    AxPath(name): AxPath<String>,
    caller: Caller,
) -> Response {
    let server = match gate(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let template = template_of(&server);
    let result = async {
        let mods_dir = mods_folder(&name, template, &server, &host.content.dirs)?;
        let locks = ModLocks::new(host.content.dirs.data_dir.clone());
        let mut rows = gather(&locks, &name, &mods_dir);
        let rows = tokio::task::spawn_blocking(move || {
            verify(&mut rows, false);
            rows
        })
        .await
        .map_err(|_| ModError::new("io", 500, "Reading the mod manifest failed."))?;
        let template = template.ok_or_else(super::client_pack::unsupported)?;
        let ctx = install_context(template, &server, &host.content.dirs);
        Ok::<Value, ModError>(manifest(template, &ctx, &rows))
    }
    .await;
    match result {
        Ok(body) => json_response(200, &body),
        Err(err) => fail(&err),
    }
}

/// The `format` values of a query string, in order (a repeated key gives several, as Express's parser does).
fn format_values(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key == "format").then(|| value.replace('+', " "))
        })
        .collect()
}

/// `GET /api/server/:serverName/mods/client-pack?format=`: the pack a player takes (zip, list or mrpack).
async fn pack_route(
    State(host): State<Arc<PanelHost>>,
    AxPath(name): AxPath<String>,
    caller: Caller,
    RawQuery(raw): RawQuery,
) -> Response {
    let server = match gate(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let format = match format_values(raw.as_deref()).as_slice() {
        [] => default_format(template_of(&server)).to_owned(),
        [one] => one.clone(),
        _ => {
            return error_response(
                400,
                "format must be zip, list or mrpack.",
                Some("bad_format"),
            )
        }
    };
    let template = template_of(&server);
    let built = build_pack(&name, &server, template, &host.content.dirs, &format).await;
    let pack = match built {
        Ok(pack) => pack,
        Err(err) => return fail(&err),
    };
    let read = tokio::fs::read(&pack.file).await;
    let _ = tokio::fs::remove_dir_all(&pack.dir).await;
    let Ok(bytes) = read else {
        return error_response(500, "Sending the mod pack failed.", None);
    };
    let mime = match pack.name.rsplit('.').next() {
        Some("zip") => "application/zip",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    match Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, mime)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", pack.name),
        )
        .body(Body::from(bytes))
    {
        Ok(response) => response,
        Err(_) => error_response(500, "Sending the mod pack failed.", None),
    }
}

/// `POST /api/server/:serverName/mods/script-id`: adds a mod number to the start script of a game that takes them.
async fn script_id_route(
    State(host): State<Arc<PanelHost>>,
    AxPath(name): AxPath<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let server = match gate(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let res = script_id_change(&host, &name, &server, &body).await;
    finish_admin(
        &host.state,
        &caller,
        "POST",
        "/server/:serverName/mods/script-id",
        &format!("POST /server/{name}/mods/script-id"),
        res,
    )
}

/// Node's `runOperation` ("changing mods") and `isFullyStopped`, then `addScriptId`.
async fn script_id_change(host: &PanelHost, name: &str, server: &Value, body: &Bytes) -> Response {
    let _guard = match host.process.engine.ops.try_acquire(name, "changing mods") {
        Ok(guard) => guard,
        Err(err) => {
            return error_response(
                409,
                &format!(
                    "{} is busy ({}). Try again when it has finished.",
                    err.name, err.op
                ),
                Some("server_busy"),
            )
        }
    };
    let stopped = match serde_json::from_value::<gp_process::entry::ServerEntry>(server.clone()) {
        Ok(entry) => gp_process::state::is_fully_stopped(&host.process.engine, &entry).await,
        Err(_) => false,
    };
    if !stopped {
        return error_response(
            409,
            "Stop the server first: a game reads its mods when it starts.",
            Some("server_running"),
        );
    }
    match add_script_id(host, name, server, body) {
        Ok(fields) => {
            let mut out = Map::new();
            out.insert("success".into(), Value::Bool(true));
            out.extend(fields);
            json_response(200, &Value::Object(out))
        }
        Err(err) => fail(&err),
    }
}

/// The work of `addScriptId`: the id is checked, then the start script gets it, and the activity line is written.
fn add_script_id(
    host: &PanelHost,
    name: &str,
    server: &Value,
    body: &Bytes,
) -> Result<Map<String, Value>, ModError> {
    let template = template_of(server)
        .filter(|t| t.adapter == Adapter::ScriptIds)
        .ok_or_else(|| {
            ModError::bad(
                "unsupported",
                "This game doesn't take mod numbers in its start script.",
            )
        })?;
    let id = match json_body(body).get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    if !(3..=12).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ModError::bad("bad_id", "A mod number is digits only."));
    }
    let script = server
        .get("startScriptPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ModError::bad("no_script", "This server has no start script recorded."))?;
    let roots = [
        server.get("installDir").and_then(Value::as_str),
        server.get("workingDir").and_then(Value::as_str),
    ];
    let roots: Vec<PathBuf> = roots.into_iter().flatten().map(PathBuf::from).collect();
    let script = Path::new(script);
    if !roots.iter().any(|root| script.starts_with(root)) {
        return Err(ModError::new(
            "path_not_allowed",
            400,
            "That file isn't in this server's folder.",
        ));
    }
    let text = fs::read(script)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|_| ModError::bad("no_script", "The start script could not be read."))?;
    let flag = template.flag;
    let mut ids = script_ids(&text, flag);
    if !ids.contains(&id) {
        ids.push(id.clone());
    }
    let next = with_script_ids(&text, flag, &ids);
    write_script(script, &text, &next).map_err(|_| {
        ModError::new(
            "io",
            500,
            "The start script could not be written. The panel's log has the details.",
        )
    })?;
    let mut data = Map::new();
    data.insert("server".into(), Value::from(name));
    host.state.audit.record(
        now_ms(),
        "mods.installed",
        "info",
        &format!("Added mod {id} to {name}."),
        Some(data),
    );
    let mut out = Map::new();
    out.insert("installed".into(), json!([id]));
    out.insert("ids".into(), json!(ids));
    Ok(out)
}

/// Node's `withScriptIds`: the id list written into the start script, in the form its flag takes. The patterns are Node's.
fn with_script_ids(text: &str, flag: Option<&str>, ids: &[String]) -> String {
    let joined = ids.join(",");
    if flag == Some("GameModIds") {
        let mut out = text.to_owned();
        if has_match(&out, r"(?i)\?GameModIds=[0-9,]*") {
            let rep = if ids.is_empty() {
                String::new()
            } else {
                format!("?GameModIds={joined}")
            };
            out = replace_first_with(&out, r"(?i)\?GameModIds=[0-9,]*", &rep);
        } else if !ids.is_empty() {
            out = replace_first_with(
                &out,
                r"(?i)(\?listen)",
                &format!("${{1}}?GameModIds={joined}"),
            );
        }
        let managed = has_match(&out, r"(?i)\s-automanagedmods\b");
        if !ids.is_empty() && !managed {
            out = replace_first_with(
                &out,
                r"(?i)(ShooterGameServer\.exe\s+\S+)",
                "${1} -automanagedmods",
            );
        }
        if ids.is_empty() && managed {
            out = replace_first_with(&out, r"(?i)\s-automanagedmods\b", "");
        }
        return out;
    }
    if has_match(text, r"(?i)(^|\s)-mods=[0-9,]*") {
        return if ids.is_empty() {
            replace_first_with(text, r"(?i)\s-mods=[0-9,]*", "")
        } else {
            replace_first_with(
                text,
                r"(?i)(^|\s)-mods=[0-9,]*",
                &format!("${{1}}-mods={joined}"),
            )
        };
    }
    if ids.is_empty() {
        return text.to_owned();
    }
    replace_first_with(
        text,
        r"(?im)^(.*start .*?)(\r?)$",
        &format!("${{1}} -mods={joined}${{2}}"),
    )
}

/// Whether a pattern (a constant of this file) matches.
fn has_match(text: &str, pattern: &str) -> bool {
    regex::Regex::new(pattern).is_ok_and(|re| re.is_match(text))
}

/// The first match replaced. A pattern that does not compile (none does) leaves the text as it is.
fn replace_first_with(text: &str, pattern: &str, replacement: &str) -> String {
    match regex::Regex::new(pattern) {
        Ok(re) => re.replacen(text, 1, replacement).into_owned(),
        Err(_) => text.to_owned(),
    }
}

/// Writes the start script: a `.bak` copy of the old text, then the new text through a temp file and a rename.
fn write_script(path: &Path, before: &str, after: &str) -> std::io::Result<()> {
    if before == after {
        return Ok(());
    }
    fs::write(format!("{}.bak", path.display()), before)?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, after)?;
    fs::rename(&tmp, path)
}

/// Node's `removeMod` for a game whose mods are numbers in its start script: the number is taken out and the script rewritten.
pub fn remove_script_id(server: &Value, template: &ModTemplate, id: &str) -> Result<(), ModError> {
    let script = server
        .get("startScriptPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ModError::bad("no_script", "This server has no start script recorded."))?;
    let script = Path::new(script);
    let roots: Vec<PathBuf> = [
        server.get("installDir").and_then(Value::as_str),
        server.get("workingDir").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .map(PathBuf::from)
    .collect();
    if !roots.iter().any(|root| script.starts_with(root)) {
        return Err(ModError::new(
            "path_not_allowed",
            400,
            "That file isn't in this server's folder.",
        ));
    }
    let text = fs::read(script)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|_| ModError::bad("no_script", "The start script could not be read."))?;
    let ids: Vec<String> = script_ids(&text, template.flag)
        .into_iter()
        .filter(|x| x != id)
        .collect();
    let next = with_script_ids(&text, template.flag, &ids);
    write_script(script, &text, &next).map_err(|_| {
        ModError::new(
            "io",
            500,
            "The start script could not be written. The panel's log has the details.",
        )
    })
}
