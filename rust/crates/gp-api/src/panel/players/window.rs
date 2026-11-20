//! How a game server's window behaves (Node's `routes/serverWindowRoutes.js` window part and `services/serverWindows.js`): the
//! mode (minimized, hidden or windowless), hiding the windows now, and bringing back the ones the panel hid. The work is the same
//! PowerShell script Node ran (`scripts/window-control.ps1`); only Windows has windows to hide.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use serde_json::{json, Value};

use super::{admin_and_server, entry_of, status_of, PlayersHost};
use crate::routes::{error_response, json_body, json_response, Caller};

/// The modes a server's window can have (Node's `WINDOW_MODES`).
const WINDOW_MODES: [&str; 3] = ["minimized", "hidden", "windowless"];

/// Whether this platform has windows the panel can hide (Node's `platform.features.windowControl`).
fn window_control() -> bool {
    cfg!(windows)
}

/// The folder of the bundled scripts: `GHP_RESOURCE_ROOT`, else `resources` beside the daemon (as the engine finds them).
fn script_path(name: &str) -> PathBuf {
    std::env::var_os("GHP_RESOURCE_ROOT")
        .map_or_else(|| PathBuf::from("resources"), PathBuf::from)
        .join("scripts")
        .join(name)
}

/// The panel's state folder (`state` in the data folder).
fn state_dir(p: &PlayersHost) -> PathBuf {
    p.panel.state.dirs.data_dir.join("state")
}

/// A server whose window the panel can manage: every game but Minecraft, whose start chain is already hidden.
fn uses_windows(server: &Value) -> bool {
    server.get("type").and_then(Value::as_str) != Some("minecraft")
}

fn text(value: Option<&Value>) -> String {
    crate::routes::js_string(value)
}

/// Node's `requestedWindowMode`: the server's own choice, else the panel default.
fn requested_mode(p: &PlayersHost, server: &Value) -> String {
    server
        .get("windowMode")
        .and_then(Value::as_str)
        .filter(|m| WINDOW_MODES.contains(m))
        .map_or_else(|| default_mode(p), str::to_string)
}

fn default_mode(p: &PlayersHost) -> String {
    (p.panel.process.engine.default_window_mode)()
}

/// Node's `effectiveWindowMode`: what will actually happen. Windowless needs a launch definition; without one it is hidden.
fn effective_mode(p: &PlayersHost, server: &Value) -> String {
    let requested = requested_mode(p, server);
    let has_launch = crate::routes::truthy(server.get("launch"));
    if !uses_windows(server) {
        return if requested == "windowless" && has_launch {
            "windowless".into()
        } else {
            "hidden".into()
        };
    }
    if requested == "windowless" && !has_launch {
        return "hidden".into();
    }
    requested
}

/// Node's `describe`: what the window page shows for a server.
fn describe(p: &PlayersHost, server: &Value) -> Value {
    let requested = server
        .get("windowMode")
        .and_then(Value::as_str)
        .filter(|m| WINDOW_MODES.contains(m))
        .map_or(Value::Null, |m| json!(m));
    let launch = server.get("launch").cloned().unwrap_or(Value::Null);
    let entry = entry_of(server);
    let launch_problem = match (&launch, &entry) {
        (Value::Null, _) => Value::Null,
        (_, Some(entry)) => entry
            .launch
            .as_ref()
            .and_then(gp_games::Launch::problem)
            .map_or(Value::Null, |m| json!(m)),
        _ => Value::Null,
    };
    let has_log = entry
        .as_ref()
        .is_some_and(|e| p.panel.process.engine.log_path(e).exists());
    json!({
        "hasWindows": uses_windows(server),
        "requested": requested,
        "effective": effective_mode(p, server),
        "defaultMode": default_mode(p),
        "launch": launch,
        "launchProblem": launch_problem,
        "hasScript": crate::routes::truthy(server.get("startScriptPath")),
        "hasLog": has_log,
    })
}

/// `GET /api/server/:serverName/window`.
pub async fn show(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    json_response(200, &describe(&p, &server))
}

/// `PUT /api/server/:serverName/window-mode`: the mode, applied now when the server is running.
pub async fn set_mode(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let mode = text(json_body(&body).get("mode"));
    if mode != "default" && !WINDOW_MODES.contains(&mode.as_str()) {
        return error_response(400, "Unknown window mode.", None);
    }
    let server_name = super::name_of(&server);
    // Windowless needs a launch definition. Reading one out of the start script is the servers area's job (batchLaunch),
    // so a server without one is refused here with Node's "no launch" answer.
    if mode == "windowless" && !crate::routes::truthy(server.get("launch")) {
        return error_response(
            400,
            "The start script couldn't be found. If the server is running, \"Copy from the running server\" can read how it was started instead.",
            Some("no_launch"),
        );
    }
    if mode == "windowless" {
        if let Some(problem) =
            entry_of(&server).and_then(|e| e.launch.as_ref().and_then(gp_games::Launch::problem))
        {
            return error_response(400, &problem, Some("bad_launch"));
        }
    }
    let patch = json!({ "windowMode": if mode == "default" { Value::Null } else { json!(mode) } });
    let updated = match p.panel.content.servers.update(&server_name, patch).await {
        Ok(updated) => updated,
        Err(err) => return error_response(500, &err.to_string(), None),
    };
    let mut applied_now = false;
    if status_of(&p, &server_name).is_some_and(|s| s.online) && uses_windows(&updated) {
        if effective_mode(&p, &updated) == "minimized" {
            let _ = show_windows(&p, std::slice::from_ref(&updated)).await;
        } else {
            hide_windows(&p, std::slice::from_ref(&updated), 20);
        }
        applied_now = true;
    }
    let mut out = describe(&p, &updated);
    out["skipped"] = json!([]);
    out["appliedNow"] = json!(applied_now);
    out["requestedMode"] = json!(requested_mode(&p, &updated));
    json_response(200, &out)
}

/// `POST /api/server/:serverName/windows/:action` with `hide` or `show`.
pub async fn hide_or_show(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path((name, action)): Path<(String, String)>,
) -> Response {
    let server = match admin_and_server(&p, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    match action.as_str() {
        "hide" => {
            hide_windows(&p, &[server], 20);
            json_response(200, &json!({ "success": true }))
        }
        "show" => match show_windows(&p, &[server]).await {
            Ok(restored) => json_response(200, &json!({ "success": true, "restored": restored })),
            Err(message) => error_response(500, &message, None),
        },
        _ => error_response(404, "API route not found", None),
    }
}

// ---- the watcher and the spec file ----------------------------------------------------

/// Node's `processSpec`: the names and folders that identify a server's program and window.
fn process_spec(server: &Value, cancel_dir: &std::path::Path) -> Option<Value> {
    if !uses_windows(server) {
        return None;
    }
    let mut names: Vec<String> = Vec::new();
    push_name(text(server.get("processName")), &mut names);
    let launch_exe = server
        .get("launch")
        .and_then(|l| l.get("exe"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !launch_exe.is_empty() {
        let base = launch_exe.rsplit(['\\', '/']).next().unwrap_or(launch_exe);
        push_name(base.to_string(), &mut names);
    }
    let mut cmd_contains: Option<String> = None;
    let kind = text(server.get("type"));
    if kind == "ark" {
        push_name("ArkAscendedServer.exe".into(), &mut names);
        push_name("ShooterGameServer.exe".into(), &mut names);
        if crate::routes::truthy(server.get("rconPort")) {
            cmd_contains = Some(format!("-RCONPort={}", text(server.get("rconPort"))));
        }
    }
    if names.is_empty() {
        return None;
    }
    let shared = names.iter().any(|n| {
        let lower = n.to_ascii_lowercase();
        lower == "java.exe" || lower == "javaw.exe" || lower == "java" || lower == "javaw"
    });
    let mut roots: Vec<String> = Vec::new();
    if !shared {
        for key in ["installDir", "workingDir"] {
            let dir = text(server.get(key));
            if dir.is_empty() {
                continue;
            }
            let trimmed = dir.trim_end_matches(['\\', '/']).to_lowercase();
            let root = format!("{trimmed}\\");
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    let key = text(server.get("name"));
    Some(json!({
        "key": key,
        "names": names,
        "cmdContains": cmd_contains,
        "roots": roots,
        "cancelFlag": cancel_dir.join(cancel_flag(&key)).to_string_lossy(),
    }))
}

/// Node's `cancelFlag`: a file per server, in the cancel folder, named by a short hash of the name.
fn cancel_flag(name: &str) -> PathBuf {
    use sha1::{Digest, Sha1};
    let digest = Sha1::digest(name.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    PathBuf::from(format!("{}.flag", &hex[..16]))
}

fn cancel_dir(p: &PlayersHost) -> PathBuf {
    state_dir(p).join("window-cancel")
}

/// Tells any watcher still hiding these servers' windows to stop: the owner asked for them back (Node's `cancelHiding`).
fn cancel_hiding(p: &PlayersHost, servers: &[Value]) {
    let dir = cancel_dir(p);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let now = crate::identity::now_ms();
    for server in servers {
        let file = dir.join(cancel_flag(&text(server.get("name"))));
        let _ = std::fs::write(file, now.to_string());
    }
}

/// Node's `writeSpec`: the spec file the script reads, or `None` when no server has a window to manage.
fn write_spec(p: &PlayersHost, servers: &[Value]) -> Option<PathBuf> {
    let specs: Vec<Value> = servers
        .iter()
        .filter_map(|server| process_spec(server, &cancel_dir(p)))
        .collect();
    if specs.is_empty() {
        return None;
    }
    let dir = state_dir(p);
    std::fs::create_dir_all(&dir).ok()?;
    let mut salt = [0u8; 4];
    getrandom::getrandom(&mut salt).ok()?;
    let hex: String = salt.iter().map(|b| format!("{b:02x}")).collect();
    let file = dir.join(format!("window-spec-{hex}.json"));
    std::fs::write(&file, serde_json::to_string(&specs).ok()?).ok()?;
    Some(file)
}

fn state_file(p: &PlayersHost) -> PathBuf {
    state_dir(p).join("hidden-windows.json")
}

/// The script's command line (Node's `baseArgs`).
fn script_args(p: &PlayersHost, spec: &std::path::Path, action: &str, seconds: u32) -> Vec<String> {
    vec![
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-ExecutionPolicy".into(),
        "Bypass".into(),
        "-File".into(),
        script_path("window-control.ps1")
            .to_string_lossy()
            .into_owned(),
        "-SpecFile".into(),
        spec.to_string_lossy().into_owned(),
        "-Action".into(),
        action.into(),
        "-Seconds".into(),
        seconds.to_string(),
        "-StateFile".into(),
        state_file(p).to_string_lossy().into_owned(),
    ]
}

/// Node's `hideWindows`: hides these servers' windows now and keeps watching for `seconds`; it does not wait.
pub fn hide_windows(p: &PlayersHost, servers: &[Value], seconds: u32) {
    if !window_control() {
        return;
    }
    let managed: Vec<Value> = servers
        .iter()
        .filter(|s| uses_windows(s))
        .cloned()
        .collect();
    let Some(spec) = write_spec(p, &managed) else {
        return;
    };
    let mut command = Command::new("powershell.exe");
    command
        .args(script_args(p, &spec, "hide", seconds))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(child) = command.spawn() {
        // The watcher runs on its own; the panel does not wait for it.
        drop(child);
    }
}

/// Node's `showWindows`: brings back the windows this panel hid. Resolves with how many were restored.
pub async fn show_windows(p: &PlayersHost, servers: &[Value]) -> Result<u64, String> {
    if !window_control() {
        return Ok(0);
    }
    cancel_hiding(p, servers);
    let managed: Vec<Value> = servers
        .iter()
        .filter(|s| uses_windows(s))
        .cloned()
        .collect();
    let Some(spec) = write_spec(p, &managed) else {
        return Ok(0);
    };
    let args = script_args(p, &spec, "show", 0);
    let run = tokio::task::spawn_blocking(move || {
        Command::new("powershell.exe")
            .args(args)
            .stdin(Stdio::null())
            .output()
    });
    let output = match tokio::time::timeout(Duration::from_secs(20), run).await {
        Ok(Ok(Ok(output))) => output,
        Ok(Ok(Err(err))) => return Err(err.to_string()),
        Ok(Err(err)) => return Err(err.to_string()),
        Err(_) => return Err("The window helper didn't answer in time.".into()),
    };
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .and_then(|v| v["changed"].as_u64())
        .unwrap_or(0))
}

/// Adds a process name once, in its own letters (names are compared as the script compares them, in lower case).
fn push_name(name: String, names: &mut Vec<String>) {
    if !name.is_empty() && !names.contains(&name) {
        names.push(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn minecraft_has_no_window_to_manage() {
        assert!(process_spec(
            &json!({ "type": "minecraft", "name": "A", "processName": "java.exe" }),
            Path::new("c")
        )
        .is_none());
    }

    #[test]
    fn ark_names_its_programs_and_rcon_port() {
        let spec = process_spec(
            &json!({
                "type": "ark",
                "name": "Ark A",
                "processName": "ArkAscendedServer.exe",
                "installDir": "C:\\Games\\Ark",
                "rconPort": 27020,
            }),
            Path::new("c"),
        )
        .unwrap();
        assert_eq!(spec["cmdContains"], json!("-RCONPort=27020"));
        assert_eq!(spec["roots"], json!(["c:\\games\\ark\\"]));
        assert!(spec["names"]
            .as_array()
            .unwrap()
            .contains(&json!("ShooterGameServer.exe")));
    }

    #[test]
    fn a_shared_java_program_has_no_folder() {
        let spec = process_spec(
            &json!({
                "type": "rust",
                "name": "R",
                "processName": "java.exe",
                "installDir": "C:\\Games\\R",
            }),
            Path::new("c"),
        )
        .unwrap();
        assert_eq!(spec["roots"], json!([]));
    }
}
