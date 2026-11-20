//! The launch part of the servers area (ADR-017): `PUT /api/server/:serverName/launch` (the launch details set by hand), and
//! `POST .../launch/detect` (read what the start script runs) and `POST .../launch/capture` (copy it from the running program).
//! Ported from Node's `routes/serverWindowRoutes.js`, `services/batchLaunch.js` and `services/launchCapture.js`. All three sit
//! behind the administrator role, as Node mounts them under `api.js`.
//!
//! `derive_launch` is the script reader the players area's window routes use, to start a server with no window.

mod capture;
mod derive;

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use axum::routing::{post, put};
use axum::Router;
use serde_json::{json, Map, Value};

pub(crate) use derive::derive_launch;

use crate::panel::PanelHost;
use crate::routes::{error_response, json_body, json_response, require_admin, truthy, Caller};

/// The window modes Node's `WINDOW_MODES` lists.
const WINDOW_MODES: &[&str] = &["minimized", "hidden", "windowless"];

/// The priorities a launch may name (Node's `PRIORITIES` in `serverWindowRoutes.js`).
const PRIORITIES: &[&str] = &[
    "low",
    "belowNormal",
    "normal",
    "aboveNormal",
    "high",
    "realtime",
];

/// The longest argument line a launch may carry.
const MAX_ARGS: usize = 8000;

/// The routes of this part, merged into the servers area.
pub fn routes(host: Arc<PanelHost>) -> Router {
    Router::new()
        .route("/api/server/{serverName}/launch", put(set_launch))
        .route("/api/server/{serverName}/launch/detect", post(detect))
        .route("/api/server/{serverName}/launch/capture", post(capture))
        .with_state(host)
}

/// Node's `requireRole("admin")`, then `router.param("serverName")`: the caller first, then the server or a 404.
#[allow(clippy::result_large_err)]
async fn admin_server(host: &PanelHost, caller: &Caller, name: &str) -> Result<Value, Response> {
    require_admin(caller)?;
    host.content
        .servers
        .get(name)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// `PUT /api/server/:serverName/launch`: the program, its arguments and folder, typed in by the owner.
async fn set_launch(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match admin_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    match checked_launch(&host, &server, &fields).await {
        Ok(launch) => {
            let stored = server
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&name)
                .to_string();
            if let Err(err) = host
                .content
                .servers
                .update(&stored, json!({ "launch": launch }))
                .await
            {
                return error_response(400, &err.to_string(), None);
            }
            let mut view = server.clone();
            if let Some(object) = view.as_object_mut() {
                object.insert("launch".into(), launch);
            }
            json_response(200, &describe(&host, &view))
        }
        Err(message) => error_response(400, &message, None),
    }
}

/// Node's checks on a launch typed in by hand, in Node's order. The answer is the record to store; `Err` is the message to show.
async fn checked_launch(
    host: &PanelHost,
    server: &Value,
    fields: &Map<String, Value>,
) -> Result<Value, String> {
    let exe = match fields.get("exe") {
        Some(Value::String(exe))
            if Path::new(exe).is_absolute() && exe.to_ascii_lowercase().ends_with(".exe") =>
        {
            exe.clone()
        }
        _ => return Err("The program must be a full path to an .exe file.".to_string()),
    };
    if !Path::new(&exe).exists() {
        return Err("That program doesn't exist.".to_string());
    }

    let folder = match fields.get("cwd") {
        Some(Value::String(cwd)) if !cwd.trim().is_empty() => cwd.trim().to_string(),
        _ => Path::new(&exe)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    };
    if !Path::new(&folder).is_dir() {
        return Err("That folder doesn't exist.".to_string());
    }
    let roots = allowed_roots(host).await;
    if !within_roots(&folder, &roots) {
        return Err(
            "That file is outside the folders GodlyPanel manages, so it wasn't touched."
                .to_string(),
        );
    }

    // An absent argument line is empty; a value that is not text is refused as a multi-line one would be.
    let args = match fields.get("args") {
        None => String::new(),
        Some(Value::String(args)) => args.clone(),
        Some(_) => return Err("Arguments must be a single line of text.".to_string()),
    };
    if args.encode_utf16().count() > MAX_ARGS || args.contains(['\r', '\n']) {
        return Err("Arguments must be a single line of text.".to_string());
    }

    let priority = fields.get("priority");
    if truthy(priority) {
        let known = priority
            .and_then(Value::as_str)
            .is_some_and(|p| PRIORITIES.contains(&p));
        if !known {
            return Err("Unknown priority.".to_string());
        }
    }

    let mut launch = Map::new();
    launch.insert("exe".into(), json!(exe));
    launch.insert("args".into(), json!(args.trim()));
    launch.insert("cwd".into(), json!(folder));
    if truthy(priority) {
        launch.insert("priority".into(), priority.cloned().unwrap_or(Value::Null));
    }
    // Environment variables read out of the script are kept.
    if let Some(env) = server
        .get("launch")
        .and_then(|l| l.get("env"))
        .filter(|e| truthy(Some(e)))
    {
        launch.insert("env".into(), env.clone());
    }
    Ok(Value::Object(launch))
}

/// The folders the panel may read and write under (Node's `allowedRoots`): the servers root and each server's folders.
async fn allowed_roots(host: &PanelHost) -> Vec<String> {
    let config = host.ops.config.document();
    let mut roots = Vec::new();
    if let Some(root) = config
        .pointer("/paths/serversRoot")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty())
    {
        roots.push(folder_key(root));
    }
    for server in host.content.servers.all().await {
        for field in ["installDir", "workingDir"] {
            if let Some(dir) = server
                .get(field)
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                roots.push(folder_key(dir));
            }
        }
    }
    roots
}

/// A folder as the comparison of allowed roots reads it: lower case, `.` and `..` taken out, forward slashes.
fn folder_key(text: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in text.replace('\\', "/").split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_ascii_lowercase()),
        }
    }
    let drive_rooted = text.starts_with('/') || text.starts_with('\\');
    let joined = parts.join("/");
    if drive_rooted {
        format!("/{joined}")
    } else {
        joined
    }
}

/// Node's `isWithinAllowedRoots`: the folder is a root or sits under one.
fn within_roots(folder: &str, roots: &[String]) -> bool {
    let target = folder_key(folder);
    roots.iter().any(|root| {
        !root.is_empty() && (target == *root || target.starts_with(&format!("{root}/")))
    })
}

/// Node's `describe` of the window page, for the launch the answer carries. The players area answers `GET .../window` the same way.
fn describe(host: &PanelHost, server: &Value) -> Value {
    let uses_windows = server.get("type").and_then(Value::as_str) != Some("minecraft");
    let has_launch = truthy(server.get("launch"));
    let requested = server
        .get("windowMode")
        .and_then(Value::as_str)
        .filter(|m| WINDOW_MODES.contains(m));
    let default_mode = (host.process.engine.default_window_mode)();
    // Node's requestedWindowMode: the server's own choice, else the panel default.
    let wanted = requested.map_or_else(|| default_mode.clone(), str::to_string);
    // Node's effectiveWindowMode: windowless needs a launch definition; without one it is hidden.
    let effective = if !uses_windows {
        if wanted == "windowless" && has_launch {
            "windowless".to_string()
        } else {
            "hidden".to_string()
        }
    } else if wanted == "windowless" && !has_launch {
        "hidden".to_string()
    } else {
        wanted
    };
    let launch = server.get("launch").cloned().unwrap_or(Value::Null);
    let launch_problem = if has_launch {
        serde_json::from_value::<gp_games::Launch>(launch.clone())
            .ok()
            .and_then(|l| l.problem())
            .map_or(Value::Null, Value::from)
    } else {
        Value::Null
    };
    let log = server
        .get("name")
        .and_then(Value::as_str)
        .map(|name| gp_process::logs::server_log_path(&host.process.engine.logs_dir, name));
    json!({
        "hasWindows": uses_windows,
        "requested": requested.map_or(Value::Null, |m| json!(m)),
        "effective": effective,
        "defaultMode": default_mode,
        "launch": launch,
        "launchProblem": launch_problem,
        "hasScript": truthy(server.get("startScriptPath")),
        "hasLog": log.is_some_and(|p| p.exists()),
    })
}

/// `POST /api/server/:serverName/launch/detect`: what the start script runs, read without saving anything.
async fn detect(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match admin_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let script = server
        .get("startScriptPath")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let working_dir = server
        .get("workingDir")
        .and_then(Value::as_str)
        .map(str::to_string);
    let answer = match derive_launch(&script, working_dir.as_deref()) {
        Ok(found) => json!({ "ok": true, "launch": found.launch, "skipped": found.skipped }),
        Err(reason) => json!({ "ok": false, "reason": reason }),
    };
    json_response(200, &answer)
}

/// `POST /api/server/:serverName/launch/capture`: the launch copied out of the running program. Nothing is saved.
async fn capture(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match admin_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    // Listing the programs and their ports is a system call that can take a while: it runs off the request's task.
    match tokio::task::spawn_blocking(move || capture::capture_launch(&server)).await {
        Ok(answer) => json_response(200, &answer),
        Err(_) => error_response(500, "Couldn't read the running programs.", None),
    }
}
