//! Server creation and settings writes (S5 wave 9), answered by the daemon when it owns content (ADR-013).
//!
//! Ported here (the job polling route moved to the panel owner, `panel::jobs::creation`):
//! - `POST /api/servers` for a game that has a pack. A port the form leaves out takes the first free one (`suggest`, Node's
//!   `suggestParams`). The job runs in the daemon and its id starts with `rs_`. Anything else (a game without a pack) is
//!   forwarded to Node unchanged.
//! - `POST /api/servers/create/{jobId}/cancel` (new, not in Node): stops a running `rs_` job. Other ids are forwarded.
//! - `POST /api/server/{serverName}/auto-update` (Node's `routes/api.js`).
//!
//! Still answered by Node through the proxy: `GET /api/templates`, `GET /api/templates/{id}/suggest`, the update routes under
//! `/api/control`, the config, ports, options and history routes, and the backup routes. A route that is not registered
//! here reaches the proxy unchanged, so nothing answers 501.

pub mod internal;
mod loopback;
pub mod services;
pub mod suggest;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::Method;
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use gp_core::config::Config;
use gp_core::paths::DataDirs;
use gp_install::creation::{
    Consent, CreateError, CreateErrorKind, CreateRequest, CreationConfig, CreationManager, Deps,
    NetDownloader, ServerSpec, SteamCmdRunner,
};
use gp_install::prereq::{MsiexecUnpacker, PowerShellSignature};
use gp_install::{auto_update, plan, steamcmd};
use serde_json::{json, Map, Value};

use crate::audit::one_line;
use crate::content::ContentHost;
use crate::proxy::{proxy, ProxyState};
use crate::routes::{
    error_response, finish_admin, json_body, json_response, require_admin, truthy, Caller,
};

/// The request body limit of Node's `express.json()` (its default).
const BODY_LIMIT: usize = 100 * 1024;
/// The prefix of the job ids this daemon makes. Node's job ids never start with it.
const JOB_PREFIX: &str = "rs_";

/// The prefix on job ids: only when Node still owns part of the panel, so the proxy can tell whose job an id is.
pub(crate) fn job_prefix() -> &'static str {
    if std::env::var("GP_PANEL_OWNER").as_deref() != Ok("node") {
        ""
    } else {
        JOB_PREFIX
    }
}
/// Where Node listens when `GP_UPSTREAM` is not set (the same default godlyd uses).
const DEFAULT_UPSTREAM: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8766);
/// The route as Node's audit trail names it.
const AUTO_UPDATE_ROUTE: &str = "/server/:serverName/auto-update";

/// Packs this daemon can create a server from, by game id.
pub type Packs = HashMap<String, Value>;

/// What the routes need: the content host, the proxy to Node, the creation manager and the packs it creates from.
struct Creation {
    host: Arc<ContentHost>,
    upstream: ProxyState,
    manager: CreationManager,
    packs: Packs,
}

/// The creation and settings routes, merged in front of the proxy when the daemon owns content.
pub fn routes(host: Arc<ContentHost>) -> Router {
    let packs = load_packs();
    let upstream = host
        .upstream
        .get()
        .copied()
        .unwrap_or_else(upstream_from_env);
    routes_with(host, upstream, packs)
}

/// The same routes, forwarding to `upstream` and creating only from `packs` (tests point these at a stub and a fixture).
pub fn routes_with(host: Arc<ContentHost>, upstream: SocketAddr, packs: Packs) -> Router {
    let proxy_state =
        ProxyState::with_identity(upstream, &host.state.secrets.proxy_key.to_string());
    let _ = services::services(&host);
    let manager = host
        .creation
        .get_or_init(|| CreationManager::new(creation_config(&host.dirs), deps(&host)))
        .clone();
    let state = Arc::new(Creation {
        host,
        upstream: proxy_state,
        manager,
        packs,
    });
    Router::new()
        .route("/api/servers", any(servers))
        .route("/api/servers/create/{jobId}/cancel", any(cancel))
        .route("/api/server/{serverName}/auto-update", any(auto_update))
        .route(
            "/api/control/{serverName}/update/status",
            any(update_status),
        )
        .with_state(state)
}

/// `GP_UPSTREAM` as godlyd reads it, or the default when unset or not an address.
fn upstream_from_env() -> SocketAddr {
    std::env::var("GP_UPSTREAM")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_UPSTREAM)
}

/// The packs the daemon creates from: every shipped pack that runs on this platform. A pack folder that does not load
/// leaves none, so every creation goes to Node, which still works.
pub(crate) fn load_packs() -> Packs {
    let dir = std::env::var("GP_GAMES_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map_or_else(|| PathBuf::from("games"), PathBuf::from);
    let Ok(loaded) = gp_games::load_all_packs(&dir) else {
        tracing::warn!(dir = %dir.display(), "the game packs did not load; creation stays in Node");
        return Packs::new();
    };
    loaded
        .into_iter()
        .filter(|p| gp_games::supports_os(&p.value, plan::CURRENT_OS))
        .map(|p| (p.id, p.value))
        .collect()
}

/// Where the creation manager keeps its folders, from `config.json` (the same keys Node reads), with Node's defaults.
pub(crate) fn creation_config(dirs: &DataDirs) -> CreationConfig {
    let mut config = read_creation_config(dirs);
    let again = dirs.clone();
    config.refresh = Some(gp_install::creation::ConfigSource(Arc::new(move || {
        read_creation_config(&again)
    })));
    config
}

fn read_creation_config(dirs: &DataDirs) -> CreationConfig {
    let raw = std::fs::read_to_string(dirs.config_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    let text = |pointer: &str| {
        raw.pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let reserved = raw
        .pointer("/portAllocation/reservedPorts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_u64().and_then(|p| u16::try_from(p).ok()))
                .collect()
        })
        .unwrap_or_default();
    let config = Config::load(&dirs.config_path()).unwrap_or_default();
    let env_port = std::env::var("GHP_PORT").ok();
    let configured = text("/paths/serversRoot");
    let servers_root = configured
        .clone()
        .unwrap_or_else(|| dirs.data_dir.join("servers"));
    // The default folder is made when it is first needed, as Node did at boot; a folder the person chose is never made.
    if configured.is_none() {
        let _ = std::fs::create_dir_all(&servers_root);
    }
    CreationConfig {
        servers_root,
        jobs_dir: dirs.data_dir.join("jobs").join("creation"),
        steamcmd_managed: steamcmd::managed_exe(&dirs.data_dir),
        steamcmd_recorded: text("/paths/steamCmdPath"),
        panel_port: config.effective_port(env_port.as_deref()),
        reserved_ports: reserved,
        port_owners: Some(gp_install::creation::PortOwners(Arc::new(|servers| {
            crate::panel::players::ports::port_owners(servers)
        }))),
        refresh: None,
    }
}

/// The real collaborators: SteamCMD, the GitHub and maker downloads, and the Windows prerequisite checks.
fn deps(host: &ContentHost) -> Deps {
    Deps {
        store: host.servers.clone(),
        steam: Arc::new(SteamCmdRunner::live(
            steamcmd::managed_exe(&host.dirs.data_dir),
            {
                let dirs = host.dirs.clone();
                Arc::new(move || creation_config(&dirs).steamcmd_recorded)
            },
        )),
        downloader: Arc::new(NetDownloader::new()),
        signature: Arc::new(PowerShellSignature),
        msi: Arc::new(MsiexecUnpacker),
        windows: cfg!(windows),
    }
}

/// Hands a request to Node unchanged, with the identity the proxy adds.
async fn forward(upstream: &ProxyState, req: Request) -> Response {
    let peer = peer_of(&req);
    proxy(State(upstream.clone()), ConnectInfo(peer), req).await
}

/// Node's answer for a request rebuilt from its parts and an already-read body.
async fn forward_bytes(
    upstream: &ProxyState,
    parts: axum::http::request::Parts,
    bytes: axum::body::Bytes,
) -> Response {
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), |c| c.0);
    let req = Request::from_parts(parts, Body::from(bytes));
    proxy(State(upstream.clone()), ConnectInfo(peer), req).await
}

fn peer_of(req: &Request) -> SocketAddr {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), |c| c.0)
}

/// `POST /api/servers`: creates a pack game here; every other request goes to Node.
async fn servers(State(st): State<Arc<Creation>>, caller: Caller, req: Request) -> Response {
    if req.method() != Method::POST {
        return forward(&st.upstream, req).await;
    }
    if let Err(refused) = require_admin(&caller) {
        return finish_admin(
            &st.host.state,
            &caller,
            "POST",
            "/servers",
            "created a server",
            refused,
        );
    }
    let (parts, body) = req.into_parts();
    let Ok(bytes) = to_bytes(body, BODY_LIMIT).await else {
        return error_response(413, "The request body is too large.", None);
    };
    let fields = json_body(&bytes);
    let pack = fields
        .get("templateId")
        .and_then(Value::as_str)
        .and_then(|id| st.packs.get(id).map(|p| (id.to_string(), p.clone())));
    let Some((_, pack)) = pack else {
        return forward_bytes(&st.upstream, parts, bytes).await;
    };
    let mut params = fields.clone();
    params.remove("templateId");
    // Node's createServer: a port the form leaves out (or sends blank or zero) takes the first free one.
    let keys = plan_ports(&pack);
    if keys.iter().any(|key| !suggest::is_given(params.get(key))) {
        let template_id = fields
            .get("templateId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let template = suggest::template_of_pack(template_id, &pack);
        match suggest::suggest(&st.host, &template).await {
            Ok(found) => suggest::fill_ports(&mut params, &keys, &found.ports),
            Err(message) => return error_response(400, &message, None),
        }
    }
    if let Some(session) = suggest::auto_session(&pack, &st.host, &params) {
        params.insert("sessionName".into(), Value::from(session));
    }
    let res = create(&st, &pack, params).await;
    let name = fields
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let what = format!("created a server{}", named(name));
    finish_admin(&st.host.state, &caller, "POST", "/servers", &what, res)
}

/// The ids the modpack upload hands out: `modpack-<digits>-<8 lowercase hex>`.
fn is_modpack_upload_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    matches!(parts.as_slice(), ["modpack", ms, hex]
        if !ms.is_empty()
            && ms.bytes().all(|b| b.is_ascii_digit())
            && hex.len() == 8
            && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// The port keys a pack takes, in the form's own names.
fn plan_ports(pack: &Value) -> Vec<String> {
    pack.get("port")
        .and_then(Value::as_array)
        .map(|ports| {
            ports
                .iter()
                .filter_map(|p| p.get("key").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Node's ` (name)` suffix for an audit line, one line and short.
fn named(name: &str) -> String {
    if name.is_empty() {
        String::new()
    } else {
        format!(" ({})", one_line(name, 80))
    }
}

/// The form's values checked the way Node checks them, then the creation handed to the manager.
async fn create(st: &Creation, pack: &Value, params: Map<String, Value>) -> Response {
    // An upload id is one the panel handed out (`modpack-<digits>-<8 hex>`), never a path.
    if let Some(id) = params.get("uploadId") {
        if !id.as_str().is_some_and(is_modpack_upload_id) {
            return error_response(
                400,
                "That modpack upload isn't valid. Upload the zip again.",
                None,
            );
        }
    }
    for (key, value) in &params {
        if let Value::String(text) = value {
            if text.contains(['\r', '\n', '\0']) {
                return error_response(
                    400,
                    &format!("\"{key}\" can't contain a line break."),
                    None,
                );
            }
        }
        if value.is_object() || value.is_array() {
            return error_response(400, &format!("\"{key}\" has to be text or a number."), None);
        }
    }
    let spec = match ServerSpec::from_pack(pack) {
        Ok(spec) => spec,
        Err(err) => return error_response(400, &err.0, None),
    };
    let text_of = |key: &str| {
        params
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let flag = |key: &str| params.get(key).and_then(Value::as_bool) == Some(true);
    let install_parent = text_of("installParent").trim().to_string();
    let slug = text_of("slug");
    let req = CreateRequest {
        name: text_of("name"),
        slug: (!slug.is_empty()).then_some(slug),
        install_parent: (!install_parent.is_empty()).then(|| PathBuf::from(install_parent)),
        params: params.clone(),
        consent: Consent {
            steamcmd: flag("acceptSteamCmdDownload"),
            zip: flag("acceptZipDownload"),
            web: flag("acceptWebDownload"),
        },
        eula_accepted: flag("eulaAccepted"),
    };
    match st.manager.create(spec, req).await {
        Ok(job) => json_response(
            200,
            &json!({ "success": true, "jobId": format!("{}{job}", job_prefix()) }),
        ),
        Err(err) => creation_error(&err),
    }
}

/// A refused creation as Node answers it: 409 when the person has to agree to a download, else 400.
fn creation_error(err: &CreateError) -> Response {
    let mut body = Map::new();
    body.insert("error".into(), Value::from(err.message.clone()));
    if let Some(code) = err.code {
        body.insert("code".into(), Value::from(code));
    }
    if let Some(details) = &err.details {
        body.insert("details".into(), details.clone());
    }
    let status = match err.kind {
        CreateErrorKind::NotAccepted => 409,
        CreateErrorKind::Invalid | CreateErrorKind::Conflict => 400,
    };
    json_response(status, &Value::Object(body))
}

/// The job id without the prefix, when it is one of this daemon's.
fn own_job(job_id: &str) -> Option<&str> {
    job_id.strip_prefix(job_prefix())
}

/// `POST /api/servers/create/{jobId}/cancel`: stops one of this daemon's running jobs.
async fn cancel(
    State(st): State<Arc<Creation>>,
    Path(job_id): Path<String>,
    caller: Caller,
    req: Request,
) -> Response {
    if req.method() != Method::POST {
        return forward(&st.upstream, req).await;
    }
    let Some(inner) = own_job(&job_id) else {
        return forward(&st.upstream, req).await;
    };
    if let Err(refused) = require_admin(&caller) {
        return finish_admin(
            &st.host.state,
            &caller,
            "POST",
            "/servers/create/:jobId/cancel",
            "cancelled a server creation",
            refused,
        );
    }
    let res = if st.manager.cancel(inner) {
        json_response(200, &json!({ "success": true }))
    } else {
        error_response(409, "That job isn't running.", None)
    };
    finish_admin(
        &st.host.state,
        &caller,
        "POST",
        "/servers/create/:jobId/cancel",
        "cancelled a server creation",
        res,
    )
}

/// `GET /api/control/{serverName}/update/status`: the newest game updates of a server and whether the newest can be rolled
/// back. Read from the update history the daemon shares with Node. Administrators only here; any other caller, and every other
/// method, goes to Node, which applies the per-server permissions.
async fn update_status(
    State(st): State<Arc<Creation>>,
    Path(name): Path<String>,
    caller: Caller,
    req: Request,
) -> Response {
    if req.method() != Method::GET || require_admin(&caller).is_err() {
        return forward(&st.upstream, req).await;
    }
    if st.host.servers.get(&name).await.is_none() {
        return error_response(404, "Server not found", None);
    }
    let service = services::services(&st.host).update.clone();
    let history = service.history_list(&name);
    let latest = history.last().cloned().unwrap_or(Value::Null);
    let newest_first: Vec<Value> = history.iter().rev().take(5).cloned().collect();
    let rollback = service.rollback_state(&name).await;
    let health = config_pointer_u64(&st.host, "/gameUpdates/healthTimeoutMin").unwrap_or(10);
    json_response(
        200,
        &json!({
            "history": newest_first,
            "latest": latest,
            "healthTimeoutMin": health,
            "rollback": {
                "available": rollback.available,
                "reason": rollback.reason,
                "backupId": rollback.backup_id,
            },
        }),
    )
}

fn config_pointer_u64(host: &ContentHost, pointer: &str) -> Option<u64> {
    services::config_of(&host.dirs)
        .pointer(pointer)
        .and_then(Value::as_u64)
}

/// `POST /api/server/{serverName}/auto-update`: turns the server's Steam-build auto-update on or off. Other methods on the
/// path go to Node.
async fn auto_update(
    State(st): State<Arc<Creation>>,
    Path(name): Path<String>,
    caller: Caller,
    req: Request,
) -> Response {
    if req.method() != Method::POST {
        return forward(&st.upstream, req).await;
    }
    let state = st.host.state.clone();
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => change_auto_update(&st.host, &name, req.into_body()).await,
    };
    let what = format!("POST /server/{}/auto-update", one_line(&name, 80));
    finish_admin(&state, &caller, "POST", AUTO_UPDATE_ROUTE, &what, res)
}

/// The body of the toggle, once the caller is known to be an administrator.
async fn change_auto_update(host: &ContentHost, name: &str, body: Body) -> Response {
    let Some(server) = host.servers.get(name).await else {
        return error_response(404, "Server not found", None);
    };
    let bytes = match to_bytes(body, BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => return error_response(413, "The request body is too large.", None),
    };
    // Node reads the body as an object or nothing at all, so anything else is treated as empty.
    let fields = json_body(&bytes);
    if !truthy(server.get("updateAppId")) {
        return error_response(400, "This server has no update configured.", None);
    }
    let Some(enabled) = fields.get("enabled").and_then(Value::as_bool) else {
        return error_response(400, "`enabled` (boolean) is required.", None);
    };
    let path = host
        .dirs
        .data_dir
        .join("state")
        .join("auto-update-settings.json");
    match auto_update::set_enabled(&path, name, enabled) {
        Ok(()) => json_response(
            200,
            &json!({ "success": true, "autoUpdateEnabled": enabled }),
        ),
        Err(err) => error_response(500, &err, None),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::Path;

    use axum::body::to_bytes as read_body;
    use axum::http::StatusCode;
    use gp_install::servers_store::ServerStore;
    use serde_json::json;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use crate::host::Feed;
    use crate::identity::{Auth, Identity};
    use crate::state::AppState;

    struct Fixture {
        _dir: tempfile::TempDir,
        data: PathBuf,
        host: Arc<ContentHost>,
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let dirs = DataDirs {
            data_dir: data.clone(),
            secrets_dir: dir.path().join("secrets"),
            ui_dir: None,
        };
        let state = Arc::new(AppState::open(dirs.clone()).unwrap());
        let servers = ServerStore::open(data.join("servers.json")).await.unwrap();
        servers
            .add(json!({ "name": "alpha", "type": "minecraft", "updateAppId": "1234" }))
            .await
            .unwrap();
        servers
            .add(json!({ "name": "beta", "type": "minecraft" }))
            .await
            .unwrap();
        let host = ContentHost::new(state, dirs, servers, Arc::new(Feed::default()));
        Fixture {
            _dir: dir,
            data,
            host,
        }
    }

    /// A stub Node: answers every request with "from-node" and the method it saw.
    async fn stub_upstream() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .fallback(|req: Request| async move { format!("from-node {}", req.method()) });
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        addr
    }

    fn admin() -> Auth {
        Auth(Some(Identity {
            id: "u1".into(),
            username: "admin".into(),
            role: "admin".into(),
            servers: None,
            server_roles: None,
            sid: "s1".into(),
        }))
    }

    /// A pack with one port and nothing to install: a creation that needs no download.
    fn fixture_pack() -> Value {
        json!({
            "game": { "id": "fakegame", "name": "Fake game" },
            "port": [{ "key": "port", "label": "Game port" }],
        })
    }

    fn packs() -> Packs {
        HashMap::from([("fakegame".to_string(), fixture_pack())])
    }

    fn request(method: &str, path: &str, body: &str, auth: Option<Auth>) -> Request {
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if let Some(auth) = auth {
            req.extensions_mut().insert(auth);
        }
        req
    }

    async fn text(res: Response) -> (StatusCode, String) {
        let status = res.status();
        let bytes = read_body(res.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn app(fx: &Fixture, upstream: SocketAddr, packs: Packs) -> Router {
        routes_with(fx.host.clone(), upstream, packs)
    }

    #[tokio::test]
    async fn other_methods_are_forwarded_to_node() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, Packs::new());
        let (status, body) = text(
            app.oneshot(request("GET", "/api/server/alpha/auto-update", "", None))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "from-node GET");
    }

    #[tokio::test]
    async fn anonymous_callers_are_refused_before_anything_changes() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, Packs::new());
        let (status, body) = text(
            app.oneshot(request(
                "POST",
                "/api/server/alpha/auto-update",
                r#"{"enabled":true}"#,
                None,
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.contains("unauthenticated"), "{body}");
        assert!(!fx.data.join("state").exists());
    }

    #[tokio::test]
    async fn a_server_without_an_update_is_refused() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, Packs::new());
        let (status, body) = text(
            app.oneshot(request(
                "POST",
                "/api/server/beta/auto-update",
                r#"{"enabled":true}"#,
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body.contains("This server has no update configured."),
            "{body}"
        );
    }

    #[tokio::test]
    async fn an_unknown_server_is_404_with_node_text() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, Packs::new());
        let (status, body) = text(
            app.oneshot(request(
                "POST",
                "/api/server/ghost/auto-update",
                r#"{"enabled":true}"#,
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, r#"{"error":"Server not found"}"#);
    }

    #[tokio::test]
    async fn enabled_must_be_a_boolean() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, Packs::new());
        for body in [r#"{"enabled":"yes"}"#, "not json", "{}"] {
            let (status, reply) = text(
                app.clone()
                    .oneshot(request(
                        "POST",
                        "/api/server/alpha/auto-update",
                        body,
                        Some(admin()),
                    ))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(
                reply.contains("`enabled` (boolean) is required."),
                "{reply}"
            );
        }
    }

    #[tokio::test]
    async fn the_toggle_is_saved_in_nodes_settings_file() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, Packs::new());
        let (status, body) = text(
            app.clone()
                .oneshot(request(
                    "POST",
                    "/api/server/alpha/auto-update",
                    r#"{"enabled":true}"#,
                    Some(admin()),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"{"success":true,"autoUpdateEnabled":true}"#);
        let file = fx.data.join("state").join("auto-update-settings.json");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "{\n  \"alpha\": true\n}"
        );

        let (status, _) = text(
            app.oneshot(request(
                "POST",
                "/api/server/alpha/auto-update",
                r#"{"enabled":false}"#,
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "{\n  \"alpha\": false\n}"
        );
    }

    #[tokio::test]
    async fn a_game_without_a_pack_is_forwarded_to_node_with_its_body() {
        let fx = fixture().await;
        let upstream = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = Router::new().fallback(|req: Request| async move {
                let (_, body) = req.into_parts();
                let bytes = read_body(body, 1 << 20).await.unwrap();
                format!("node got {}", String::from_utf8_lossy(&bytes))
            });
            tokio::spawn(async move {
                axum::serve(listener, app).await.ok();
            });
            addr
        };
        let app = app(&fx, upstream, packs());
        let (status, body) = text(
            app.oneshot(request(
                "POST",
                "/api/servers",
                r#"{"templateId":"valheim","name":"x"}"#,
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"node got {"templateId":"valheim","name":"x"}"#);
    }

    #[tokio::test]
    async fn a_pack_game_without_its_ports_gets_free_ones_here() {
        let fx = fixture().await;
        std::fs::create_dir_all(fx.data.join("servers")).unwrap();
        let app = app(&fx, stub_upstream().await, packs());
        let (status, body) = text(
            app.oneshot(request(
                "POST",
                "/api/servers",
                r#"{"templateId":"fakegame","name":"Suggested"}"#,
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("rs_suggested-"), "{body}");
    }

    #[tokio::test]
    async fn anonymous_creation_is_refused() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, packs());
        let (status, _) = text(
            app.oneshot(request(
                "POST",
                "/api/servers",
                r#"{"templateId":"fakegame"}"#,
                None,
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_line_break_in_the_form_is_refused_before_the_job_starts() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, packs());
        let (status, body) = text(
            app.oneshot(request(
                "POST",
                "/api/servers",
                r#"{"templateId":"fakegame","name":"x","port":25565,"motd":"a\nb"}"#,
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("motd"), "{body}");
        assert!(body.contains("can't contain a line break."), "{body}");
    }

    #[tokio::test]
    async fn a_creation_runs_as_a_job_that_polls_to_its_end() {
        let fx = fixture().await;
        std::fs::create_dir_all(fx.data.join("servers")).unwrap();
        let app = app(&fx, stub_upstream().await, packs());
        let (status, body) = text(
            app.clone()
                .oneshot(request(
                    "POST",
                    "/api/servers",
                    r#"{"templateId":"fakegame","name":"Fake One","port":25565}"#,
                    Some(admin()),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let started: Value = serde_json::from_str(&body).unwrap();
        let job_id = started["jobId"].as_str().unwrap().to_string();
        assert!(job_id.starts_with("rs_fake-one-"), "{job_id}");

        let mut status_text = String::new();
        for _ in 0..200 {
            let (_, body) = text(
                app.clone()
                    .oneshot(request(
                        "GET",
                        &format!("/api/servers/create/{job_id}"),
                        "",
                        Some(admin()),
                    ))
                    .await
                    .unwrap(),
            )
            .await;
            status_text = body;
            if status_text.contains("\"status\":\"done\"")
                || status_text.contains("\"status\":\"error\"")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // The fixture pack has no launch, so the job ends in error and takes its folder with it; the poll must say why.
        assert!(
            status_text.contains("has no launch for windows"),
            "{status_text}"
        );
        assert!(fx.host.servers.get("Fake One").await.is_none());

        let (status, body) = text(
            app.oneshot(request(
                "POST",
                &format!("/api/servers/create/{job_id}/cancel"),
                "",
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    }

    #[tokio::test]
    async fn cancel_refuses_unknown_jobs_and_forwards_node_jobs() {
        let fx = fixture().await;
        let app = app(&fx, stub_upstream().await, packs());
        let (status, body) = text(
            app.clone()
                .oneshot(request(
                    "POST",
                    "/api/servers/create/rs_ghost-9/cancel",
                    "",
                    Some(admin()),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body, r#"{"error":"That job isn't running."}"#);
        let (status, body) = text(
            app.oneshot(request(
                "POST",
                "/api/servers/create/plain-9/cancel",
                "",
                Some(admin()),
            ))
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "from-node POST");
    }

    #[test]
    fn creation_config_reads_node_keys_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = DataDirs {
            data_dir: dir.path().to_path_buf(),
            secrets_dir: dir.path().join("secrets"),
            ui_dir: None,
        };
        let config = creation_config(&dirs);
        assert_eq!(config.servers_root, dir.path().join("servers"));
        assert_eq!(config.steamcmd_recorded, None);
        std::fs::write(
            dirs.config_path(),
            r#"{"paths":{"serversRoot":"D:/games","steamCmdPath":"E:/steam.exe"},"portAllocation":{"reservedPorts":[9000,70000]}}"#,
        )
        .unwrap();
        let config = creation_config(&dirs);
        assert_eq!(config.servers_root, Path::new("D:/games"));
        assert_eq!(
            config.steamcmd_recorded,
            Some(PathBuf::from("E:/steam.exe"))
        );
        assert_eq!(config.reserved_ports, vec![9000]);
    }
}
