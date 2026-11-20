//! Panel area: the community view (ADR-017). Its settings and switch (`/api/community`), cloudflared (found, downloaded on request,
//! run as a child), the small listener that the tunnel publishes, and the mod pack link on that listener. Behaviour is Node's
//! (`routes/community.js`, `services/{communityView,communityListener,cloudflared}.js`); the files are the ones Node keeps:
//! `state/community-view.json`, `state/cloudflared-*.yml` and the tunnel token in `secrets.json`.
//!
//! The listener serves the guest page, guest sign-in and a guest's reads, the live-update stream and the mod pack link. Staff
//! (administrators and moderators) are signed out there unless the owner allows staff sign-in; then they get the panel's own
//! routes, with their own role checks (see [`listener`]).

mod listener;
mod pack;
mod tunnel;
mod view;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_process::activity::{Activity, ActivityEvent, Level};
use serde_json::{json, Map, Value};

use super::PanelHost;
use crate::identity::now_ms;
use crate::ops_routes::adapters::activity_listener;
use crate::routes::{error_response, json_body, json_response, require_admin, Caller};
use listener::Listener;
use tunnel::{Spec, Tunnel};
use view::View;

/// What the community area keeps while the panel runs: the choices, the tunnel, the listener and the install log.
pub struct CommunityHost {
    panel: Arc<PanelHost>,
    view_path: PathBuf,
    view: Mutex<View>,
    /// One change of the choices at a time (Node's write queue).
    turn: tokio::sync::Mutex<()>,
    /// One download of cloudflared at a time.
    install_turn: tokio::sync::Mutex<()>,
    last_error: Mutex<Option<String>>,
    install: Mutex<InstallLog>,
    tunnel: Arc<Tunnel>,
    listener: tokio::sync::Mutex<Option<Listener>>,
    activity: Activity,
}

#[derive(Default)]
struct InstallLog {
    lines: Vec<String>,
    error: Option<String>,
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

impl CommunityHost {
    fn new(panel: Arc<PanelHost>) -> CommunityHost {
        let data = panel.state.dirs.data_dir.clone();
        let view_path = data.join("state").join("community-view.json");
        let view = View::load(&view_path);
        let activity = Activity::new(
            data.join("state").join("activity.jsonl"),
            Some(activity_listener(panel.process.clone())),
        );
        CommunityHost {
            panel,
            view_path,
            view: Mutex::new(view),
            turn: tokio::sync::Mutex::new(()),
            install_turn: tokio::sync::Mutex::new(()),
            last_error: Mutex::new(None),
            install: Mutex::new(InstallLog::default()),
            tunnel: Arc::new(Tunnel::default()),
            listener: tokio::sync::Mutex::new(None),
            activity,
        }
    }

    /// Whether the listener answers to this `Host` header under the current choices.
    pub fn view_allows(&self, host_header: &str) -> bool {
        lock(&self.view).host_allowed(host_header)
    }

    fn data_dir(&self) -> PathBuf {
        self.panel.state.dirs.data_dir.clone()
    }

    fn log(&self, kind: &str, level: Level, message: &str) {
        self.activity.log(ActivityEvent {
            kind: kind.to_string(),
            server: None,
            level,
            message: message.to_string(),
            data: None,
        });
    }

    fn save_view(&self, next: &View) -> Result<(), String> {
        next.save(&self.view_path)?;
        *lock(&self.view) = next.clone();
        Ok(())
    }

    fn secrets_token(&self) -> Option<String> {
        let secrets = gp_store::atomic::read_json(&self.panel.state.dirs.secrets_path())
            .ok()
            .flatten()?;
        secrets
            .get("cloudflareTunnelToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    }

    /// Sets secrets the way Node's `patchSecrets` does: the other keys are kept as they are.
    fn patch_secrets(&self, key: &str, value: &str) -> Result<(), String> {
        let path = self.panel.state.dirs.secrets_path();
        let mut doc = match gp_store::atomic::read_json(&path).ok().flatten() {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        doc.insert(key.to_string(), Value::String(value.to_string()));
        gp_store::atomic::write_json_atomic(&path, &Value::Object(doc)).map_err(|e| e.to_string())
    }

    /// Node's `communityStatus`: what the settings screen shows. Never the token.
    async fn status(&self) -> Value {
        let view = lock(&self.view).clone();
        let tunnel = self.tunnel.snapshot();
        let found = tunnel::find(&self.data_dir());
        let detected = tunnel::existing_tunnel();
        let warnings = self.warnings(&view, &tunnel).await;
        let listener_port = match &*self.listener.lock().await {
            Some(running) => Value::from(running.port),
            None => Value::Null,
        };
        let install = lock(&self.install);
        let public = if view.enabled() {
            match view.mode().as_str() {
                "quick" => self.tunnel.url().map(|u| format!("{u}/")),
                _ => Some(view.hostname())
                    .filter(|h| !h.is_empty())
                    .map(|h| format!("https://{h}/")),
            }
        } else {
            None
        };
        let installing = self.install_turn.try_lock().is_err();
        let log_tail: Vec<&String> = install
            .lines
            .iter()
            .skip(install.lines.len().saturating_sub(12))
            .collect();
        json!({
            "enabled": view.enabled(),
            "mode": view.mode(),
            "hostname": view.hostname(),
            "port": view.port(),
            "existing": view.existing_value(),
            "staffSignIn": view.staff_sign_in(),
            "tokenSaved": self.secrets_token().is_some(),
            "cloudflared": {
                "found": found.is_some(),
                "source": found.as_ref().map(|f| f.source),
                "installing": installing,
                "installLog": log_tail,
                "installError": install.error,
            },
            "detectedTunnel": detected.as_ref().map(|d| json!({
                "tunnel": d.tunnel,
                "credentialsFile": d.credentials_file,
                "hostnames": d.hostnames,
                "credentialsFound": d.credentials_found,
                "configFile": d.config_file,
            })),
            "listener": { "running": !listener_port.is_null(), "port": listener_port },
            "tunnel": tunnel,
            "publicUrl": public,
            "error": lock(&self.last_error).clone(),
            "warnings": warnings,
        })
    }

    /// Two programs serving one tunnel share its visitors, so a second one running is worth a warning.
    async fn warnings(&self, view: &View, tunnel: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        let Some((name, _)) = view
            .existing()
            .filter(|_| view.enabled() && view.mode() == "existing")
        else {
            return out;
        };
        let own = tunnel.get("pid").and_then(Value::as_u64);
        let others = tokio::task::spawn_blocking(|| {
            let mut found = gp_platform::find_by_name("cloudflared.exe");
            found.extend(gp_platform::find_by_name("cloudflared"));
            found
        })
        .await
        .unwrap_or_default();
        let clash = others
            .iter()
            .filter(|p| Some(u64::from(p.pid)) != own)
            .any(|p| p.command_line.as_deref().is_some_and(|c| c.contains(&name)));
        if clash {
            out.push(json!({
                "code": "other-connector",
                "message": format!("Another cloudflared on this PC is also running the tunnel \"{name}\" (started outside the panel). Stop it, or about half of your visitors will reach it instead of this panel."),
            }));
        }
        out
    }

    /// Node's `applyState`: brings the listener and the tunnel in line with the choices. On a failure both stop and the
    /// reason is kept for the settings screen.
    async fn apply(&self) -> Result<(), String> {
        *lock(&self.last_error) = None;
        let view = lock(&self.view).clone();
        if !view.enabled() {
            self.tunnel.stop().await;
            self.stop_listener().await;
            return Ok(());
        }
        let result = self.start_all(&view).await;
        if let Err(message) = &result {
            *lock(&self.last_error) = Some(message.clone());
            self.tunnel.stop().await;
            self.stop_listener().await;
        }
        result
    }

    async fn start_all(&self, view: &View) -> Result<(), String> {
        self.check_ready(view)?;
        let port = u16::try_from(view.port())
            .map_err(|_| "Choose a port from 1024 to 65535.".to_string())?;
        let found = tunnel::find(&self.data_dir()).ok_or("cloudflared isn't installed yet.")?;
        {
            let mut listener = self.listener.lock().await;
            if listener.as_ref().is_some_and(|l| l.port != port) {
                if let Some(old) = listener.take() {
                    listener::stop(old).await;
                }
            }
            if listener.is_none() {
                let host = self.self_arc()?;
                *listener = Some(listener::start(host, port).await?);
            }
        }
        let state = self.data_dir().join("state");
        let pid_file = state.join("cloudflared-pid.json");
        let (args, token) = match view.mode().as_str() {
            "quick" => {
                let file = state.join("cloudflared-quick.yml");
                write_text(
                    &file,
                    "# GodlyPanel: temporary link. Deliberately empty so no other tunnel settings apply.\n",
                )?;
                (
                    vec![
                        "tunnel".into(),
                        "--no-autoupdate".into(),
                        "--config".into(),
                        file.to_string_lossy().into_owned(),
                        "--url".into(),
                        format!("http://127.0.0.1:{port}"),
                    ],
                    None,
                )
            }
            "token" => {
                let token = self.secrets_token().ok_or("A tunnel token is needed.")?;
                (
                    vec!["tunnel".into(), "--no-autoupdate".into(), "run".into()],
                    Some(token),
                )
            }
            "existing" => {
                let (tunnel_name, creds) =
                    view.existing().ok_or("No existing tunnel was chosen.")?;
                let file = state.join("cloudflared-community.yml");
                let text = view::community_config_text(
                    &tunnel_name,
                    &creds,
                    &view.hostname(),
                    u64::from(port),
                )?;
                write_text(&file, &text)?;
                (
                    vec![
                        "tunnel".into(),
                        "--no-autoupdate".into(),
                        "--config".into(),
                        file.to_string_lossy().into_owned(),
                        "run".into(),
                    ],
                    None,
                )
            }
            _ => return Err("Unknown tunnel type.".into()),
        };
        self.tunnel
            .start(Spec {
                found,
                args,
                token,
                pid_file,
            })
            .await;
        Ok(())
    }

    /// Whether administrators and moderators may sign in at the public address (the owner's choice).
    pub fn staff_sign_in_on(&self) -> bool {
        lock(&self.view).staff_sign_in()
    }

    /// Ends the live-update streams that staff opened at the public address (Node's `dropClientsWhere` when staff sign-in goes off).
    /// Only streams whose sign-in was made at the public address are cut; the panel's own are not.
    fn drop_community_staff_streams(&self) {
        let state = self.panel.state.clone();
        let now = now_ms();
        self.panel.process.hub.drop_where(|viewer| {
            viewer.role.as_deref().is_some_and(|role| role != "guest")
                && viewer
                    .sid
                    .as_deref()
                    .and_then(|sid| state.sessions.find(sid, now))
                    .is_some_and(|session| session.via == "community")
        });
    }

    /// The listener must be started with a handle to this host, so the host lives in an `Arc` the area keeps.
    fn self_arc(&self) -> Result<Arc<CommunityHost>, String> {
        self.panel
            .get::<Arc<CommunityHost>>()
            .map(|h| (*h).clone())
            .ok_or_else(|| "The community view isn't ready.".to_string())
    }

    fn check_ready(&self, view: &View) -> Result<(), String> {
        if tunnel::find(&self.data_dir()).is_none() {
            return Err("cloudflared isn't installed yet. Download it first.".into());
        }
        if view.mode() == "token" && self.secrets_token().is_none() {
            return Err("Paste the tunnel token first.".into());
        }
        if view.mode() == "existing" && view.existing().is_none() {
            return Err("Choose which existing tunnel to use.".into());
        }
        if view.mode() != "quick" && view.hostname().is_empty() {
            return Err("Enter the public address this tunnel serves.".into());
        }
        Ok(())
    }

    async fn stop_listener(&self) {
        if let Some(old) = self.listener.lock().await.take() {
            listener::stop(old).await;
        }
    }
}

fn write_text(path: &std::path::Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, text).map_err(|e| e.to_string())
}

/// The community area's state, made once and shared with the routes and the start-up work.
fn host_of(panel: &Arc<PanelHost>) -> Arc<CommunityHost> {
    if let Some(host) = panel.get::<Arc<CommunityHost>>() {
        return (*host).clone();
    }
    let host = Arc::new(CommunityHost::new(panel.clone()));
    panel.provide(Arc::new(host.clone()));
    host
}

/// The routes of this area: the administrator's community settings.
pub fn routes(panel: Arc<PanelHost>) -> Router {
    let host = host_of(&panel);
    Router::new()
        .route("/api/community", get(status_route).put(save_route))
        .route("/api/community/cloudflared/install", post(install_route))
        .route("/api/community/enable", post(enable_route))
        .route("/api/community/disable", post(disable_route))
        .with_state(host)
}

/// Background work: brings the community view back if the owner had it on. A problem is kept for the settings screen and does
/// not stop the panel.
pub fn start(panel: &Arc<PanelHost>) {
    let host = host_of(panel);
    if !lock(&host.view).enabled() {
        return;
    }
    tokio::spawn(async move {
        match host.apply().await {
            Ok(()) => tracing::info!("the community view is on"),
            Err(err) => tracing::warn!("couldn't start the community view: {err}"),
        }
    });
}

/// Turns the answer of a failed change into Node's `{error}` with status 400.
fn fail(message: &str) -> Response {
    json_response(400, &json!({ "error": message }))
}

/// `GET /api/community`
async fn status_route(State(host): State<Arc<CommunityHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &host.status().await)
}

/// `PUT /api/community`: changes the choices. The view is restarted if it is on.
async fn save_route(
    State(host): State<Arc<CommunityHost>>,
    caller: Caller,
    body: Bytes,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let patch = json_body(&body);
    match save(&host, &patch).await {
        Ok(()) => json_response(200, &host.status().await),
        Err(message) => fail(&message),
    }
}

/// Node's `saveCommunitySettings`.
async fn save(host: &CommunityHost, patch: &Map<String, Value>) -> Result<(), String> {
    let _turn = host.turn.lock().await;
    let mut next = lock(&host.view).clone();
    if let Some(value) = patch.get("mode") {
        let mode = value.as_str().unwrap_or("");
        if !["quick", "token", "existing"].contains(&mode) {
            return Err("Choose a temporary link, a tunnel token or an existing tunnel.".into());
        }
        next.set("mode", Value::from(mode));
    }
    if let Some(value) = patch.get("hostname") {
        let raw = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        let trimmed = raw.trim().to_lowercase();
        let without = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .unwrap_or(&trimmed);
        let name = without.split('/').next().unwrap_or("").to_string();
        if !name.is_empty() && !view::valid_hostname(&name) {
            return Err(
                "That isn't a valid web address (use a name such as panel.example.com).".into(),
            );
        }
        next.set("hostname", Value::from(name));
    }
    if let Some(value) = patch.get("port") {
        let port = value
            .as_f64()
            .filter(|p| p.fract() == 0.0 && (1024.0..=65535.0).contains(p));
        match port {
            Some(p) => next.set("port", Value::from(p as u64)),
            None => return Err("Choose a port from 1024 to 65535.".into()),
        }
    }
    if let Some(value) = patch.get("existing") {
        if value.is_null() {
            next.set("existing", Value::Null);
        } else {
            let wanted = value.get("tunnel").and_then(Value::as_str).unwrap_or("");
            let found = tunnel::existing_tunnel()
                .filter(|d| d.tunnel == wanted)
                .ok_or("That tunnel wasn't found on this PC.")?;
            if !found.credentials_found {
                return Err(
                    "That tunnel's credentials file is missing, so it can't be run from here."
                        .into(),
                );
            }
            next.set(
                "existing",
                json!({ "tunnel": found.tunnel, "credentialsFile": found.credentials_file }),
            );
        }
    }
    let mut staff_changed = None;
    if let Some(value) = patch.get("staffSignIn") {
        let on = value.as_bool().ok_or("Staff sign-in must be on or off.")?;
        if on != next.staff_sign_in() {
            staff_changed = Some(on);
        }
        next.set("staffSignIn", Value::Bool(on));
    }
    if let Some(token) = patch.get("token").and_then(Value::as_str) {
        let token = token.trim();
        if !token.is_empty() {
            if !view::looks_like_token(token) {
                return Err("That doesn't look like a tunnel token. Copy it whole from the Cloudflare dashboard.".into());
            }
            host.patch_secrets("cloudflareTunnelToken", token)?;
        }
    }
    if patch.get("clearToken") == Some(&Value::Bool(true)) {
        host.patch_secrets("cloudflareTunnelToken", "")?;
    }
    host.save_view(&next)?;
    if let Some(on) = staff_changed {
        if !on {
            host.drop_community_staff_streams();
        }
        if on {
            host.log(
                "community.staff-on",
                Level::Warn,
                "Administrators and moderators can now sign in at the public address.",
            );
        } else {
            host.log(
                "community.staff-off",
                Level::Info,
                "Administrators and moderators can no longer sign in at the public address.",
            );
        }
    }
    if next.enabled() {
        host.apply().await?;
    }
    Ok(())
}

/// `POST /api/community/cloudflared/install`: downloads cloudflared, once the owner has agreed to it.
async fn install_route(
    State(host): State<Arc<CommunityHost>>,
    caller: Caller,
    body: Bytes,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    if tunnel::find(&host.data_dir()).is_some() {
        return json_response(200, &host.status().await);
    }
    let accepted = json_body(&body).get("acceptDownload") == Some(&Value::Bool(true));
    if !accepted {
        return error_response(
            409,
            "cloudflared isn't installed. It can be downloaded from Cloudflare once, on request.",
            Some("cloudflared-not-installed"),
        );
    }
    let _turn = host.install_turn.lock().await;
    {
        let mut log = lock(&host.install);
        log.lines.clear();
        log.error = None;
    }
    let logger = host.clone();
    let progress = move |line: String| lock(&logger.install).lines.push(line);
    let result = tunnel::install(&host.data_dir(), &progress).await;
    match result {
        Ok(_) => json_response(200, &host.status().await),
        Err(message) => {
            {
                let mut log = lock(&host.install);
                log.error = Some(message.clone());
                log.lines.push(format!("Failed: {message}"));
            }
            json_response(502, &json!({ "error": message }))
        }
    }
}

/// `POST /api/community/enable`
async fn enable_route(State(host): State<Arc<CommunityHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    match set_enabled(&host, true).await {
        Ok(()) => json_response(200, &host.status().await),
        Err(message) => fail(&message),
    }
}

/// `POST /api/community/disable`
async fn disable_route(State(host): State<Arc<CommunityHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    match set_enabled(&host, false).await {
        Ok(()) => json_response(200, &host.status().await),
        Err(message) => fail(&message),
    }
}

/// Node's `setCommunityEnabled`: switching on checks what is missing first; a view that will not start is switched off again.
async fn set_enabled(host: &CommunityHost, on: bool) -> Result<(), String> {
    let _turn = host.turn.lock().await;
    let mut next = lock(&host.view).clone();
    if on {
        host.check_ready(&next)?;
    }
    next.set_enabled(on);
    host.save_view(&next)?;
    if let Err(err) = host.apply().await {
        let mut off = next.clone();
        off.set_enabled(false);
        host.save_view(&off)?;
        return Err(err);
    }
    if on {
        host.log(
            "community.on",
            Level::Info,
            "The community view was switched on.",
        );
    } else {
        host.log(
            "community.off",
            Level::Info,
            "The community view was switched off.",
        );
    }
    Ok(())
}
