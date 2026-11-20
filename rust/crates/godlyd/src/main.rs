//! The GodlyPanel daemon. Serves the public port, owns the routes ported to Rust and
//! reverse-proxies the rest to the Node app (`GP_UPSTREAM`, default `127.0.0.1:8766`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use gp_api::content::ContentHost;
use gp_api::host::ProcessHost;
use gp_api::integrations::{internal as integrations_internal, IntegrationsHost};
use gp_api::internal;
use gp_api::internal_servers;
use gp_api::lan_only::LanPolicy;
use gp_api::ops_routes::{internal as ops_internal, OpsHost};
use gp_api::panel::PanelHost;
use gp_api::router::{build_app, AppConfig};
use gp_api::state::AppState;
use gp_core::config::Config;
use gp_core::paths::DataDirs;

const DEFAULT_UPSTREAM: &str = "127.0.0.1:8766";
const SESSION_FLUSH_EVERY: Duration = Duration::from_secs(60);
const DEFAULT_INTERNAL_PORT: u16 = 8767;

/// Whether the daemon owns an area (`GP_<AREA>_OWNER`). Since S9 it owns every area unless the variable says `node`, which keeps
/// the area with the old Node app behind the proxy (only until the proxy is removed).
fn owner_on(name: &str) -> bool {
    env(name).as_deref() != Some("node")
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn own_hostnames() -> Vec<String> {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .filter_map(|n| env(n))
        .collect()
}

fn allowed_origins() -> Vec<String> {
    env("GHP_ALLOW_ORIGINS")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

/// Whether this process runs as root (Linux: the effective user id is the first number of `Uid:` in /proc/self/status).
/// Windows and macOS have no such rule here.
fn running_as_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|ids| ids.split_whitespace().nth(1).map(str::to_string))
        })
        .is_some_and(|euid| euid == "0")
}

async fn run() -> Result<(), String> {
    // ADR-008: a panel that runs game servers and edits files must not run as root unless the owner says so.
    if running_as_root()
        && !std::env::args().any(|a| a == "--allow-root")
        && env("GHP_ALLOW_ROOT").as_deref() != Some("1")
    {
        return Err("godlyd will not run as root (the games it starts would too). Run it as its own user, or pass --allow-root (or set GHP_ALLOW_ROOT=1) if you really mean it.".into());
    }
    let dirs = DataDirs::from_env();
    let config = Config::load(&dirs.config_path()).map_err(|e| e.to_string())?;
    let port = config.effective_port(env("GHP_PORT").as_deref());
    let ip = if config.http.bind_all {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    };
    let upstream: SocketAddr = env("GP_UPSTREAM")
        .unwrap_or_else(|| DEFAULT_UPSTREAM.to_string())
        .parse()
        .map_err(|e| format!("GP_UPSTREAM is not a host:port address: {e}"))?;

    let policy = LanPolicy {
        allow_cgnat: config.network.allow_cgnat,
        allow_link_local: config.network.allow_link_local,
        extra_cidrs: config.network.extra_allowed_cidrs.clone(),
        extra_ips: config.network.extra_allowed_ips.clone(),
        extra_hosts: config.network.extra_allowed_hosts.clone(),
        own_hostnames: own_hostnames(),
    };
    let ui_dir = dirs.ui_dir.clone();
    let state = Arc::new(AppState::open(dirs)?);
    let mut app_config = AppConfig::with_policy(upstream, policy, allowed_origins(), ui_dir)
        .with_state(state.clone());
    let host = if owner_on("GP_PROCESS_OWNER") {
        let host = start_process_host(&state)?;
        app_config = app_config.with_host(host.clone());
        Some(host)
    } else {
        None
    };
    // Content (ADR-013): with GP_CONTENT_OWNER=rust the daemon writes servers.json and serves the content routes; with anything
    // else it does not open the file at all.
    let content = if owner_on("GP_CONTENT_OWNER") {
        // The mod and update routes take their locks and stops from the process engine, so content needs it too (runbook).
        if host.is_none() {
            return Err("GP_CONTENT_OWNER=rust needs GP_PROCESS_OWNER=rust as well".into());
        }
        let feed = host.as_ref().map(|h| h.feed.clone()).unwrap_or_default();
        let content = ContentHost::open(state.clone(), feed)
            .await
            .map_err(|e| format!("cannot open servers.json: {e}"))?;
        content.spawn_background();
        let _ = content.upstream.set(upstream);
        if let Some(h) = &host {
            let _ = content.process.set(h.clone());
        }
        app_config = app_config.with_content(content.clone());
        tracing::info!(
            "the content owner is on (GP_CONTENT_OWNER=rust): godlyd writes servers.json"
        );
        Some(content)
    } else {
        None
    };
    // Ops (ADR-014): with GP_OPS_OWNER=rust the daemon answers the backup routes and runs the ops timers. It needs the content
    // owner (the servers and their folders) and the process engine (the locks and the stops a backup makes).
    let ops = if owner_on("GP_OPS_OWNER") {
        let (Some(content), Some(process)) = (content.clone(), host.clone()) else {
            return Err(
                "GP_OPS_OWNER=rust needs GP_CONTENT_OWNER=rust and GP_PROCESS_OWNER=rust as well"
                    .into(),
            );
        };
        let games = std::path::PathBuf::from(env("GP_GAMES_DIR").unwrap_or_else(|| "games".into()));
        let ops = OpsHost::open(content.clone(), process, &games).await?;
        let _ = content.ops.set(ops.clone());
        app_config = app_config.with_ops(ops.clone());
        ops.spawn_background();
        tracing::info!("the ops owner is on (GP_OPS_OWNER=rust): godlyd answers the backup routes and runs the ops timers");
        Some(ops)
    } else {
        None
    };
    // Integrations (ADR-015): with GP_INTEGRATIONS_OWNER=rust the daemon posts the webhooks, sends the mail, runs the audit feed and the
    // Discord bot. It needs the ops owner (and so the content and process owners).
    let integrations = if owner_on("GP_INTEGRATIONS_OWNER") {
        let Some(ops) = ops.clone() else {
            return Err("GP_INTEGRATIONS_OWNER=rust needs GP_OPS_OWNER=rust (and so the content and process owners) as well".into());
        };
        let integrations = IntegrationsHost::open(ops)?;
        integrations.spawn_background();
        // The panel's own events (sign-ins, admin actions) go to the alert channels and the audit webhook as well.
        let routed = integrations.clone();
        state
            .audit
            .set_sink(Arc::new(move |event| routed.route(event)));
        tracing::info!("the integrations owner is on (GP_INTEGRATIONS_OWNER=rust): godlyd posts the webhooks, sends the mail and runs the Discord bot");
        Some(integrations)
    } else {
        None
    };
    // Panel (ADR-017): with GP_PANEL_OWNER=rust the daemon answers every route and the Node app is not needed at all.
    if owner_on("GP_PANEL_OWNER") {
        let (Some(content), Some(process), Some(ops), Some(integrations)) = (
            content.clone(),
            host.clone(),
            ops.clone(),
            integrations.clone(),
        ) else {
            return Err("GP_PANEL_OWNER=rust needs GP_INTEGRATIONS_OWNER=rust (and so the ops, content and process owners) as well".into());
        };
        let panel = PanelHost::new(state.clone(), content, process, ops, integrations);
        panel.start();
        app_config = app_config.with_panel(panel);
        tracing::info!("the panel owner is on (GP_PANEL_OWNER=rust): godlyd answers every route and needs no Node app");
    }
    let app = build_app(app_config);

    let addr = SocketAddr::new(ip, port);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
    tracing::info!(%addr, %upstream, "godlyd listening");

    let flusher = tokio::spawn(flush_sessions_every(state.clone(), SESSION_FLUSH_EVERY));
    let internal = if host.is_some() || content.is_some() || ops.is_some() {
        Some(serve_internal(internal_app(host.clone(), content, ops, integrations)).await?)
    } else {
        None
    };
    let served = gp_api::serve(listener, app, shutdown()).await;
    flusher.abort();
    if let Some(task) = internal {
        task.abort();
    }
    if let Err(err) = state.sessions.flush() {
        tracing::warn!(error = %err, "could not save sessions at shutdown");
    }
    served.map_err(|e| e.to_string())
}

/// The process engine: where the game profiles are, then everything that runs in the background. Servers keep running when the
/// daemon stops; they are adopted again at the next start (ADR-012).
fn start_process_host(state: &Arc<AppState>) -> Result<Arc<ProcessHost>, String> {
    let path = env("GP_PROFILES").map_or_else(
        || {
            std::path::PathBuf::from(env("GP_GAMES_DIR").unwrap_or_else(|| "games".into()))
                .join("runtime")
                .join("profiles.toml")
        },
        std::path::PathBuf::from,
    );
    let profiles = gp_games::Profiles::load(&path)
        .map_err(|e| format!("cannot load the game profiles from {}: {e}", path.display()))?;
    let host = ProcessHost::new(state.clone(), Arc::new(profiles));
    host.spawn_background();
    tracing::info!(profiles = %path.display(), "the process engine is on (GP_PROCESS_OWNER=rust)");
    Ok(host)
}

/// The routes on the loopback listener: the process engine's when it runs, the content routes when the daemon owns content.
fn internal_app(
    host: Option<Arc<ProcessHost>>,
    content: Option<Arc<ContentHost>>,
    ops: Option<Arc<OpsHost>>,
    integrations: Option<Arc<IntegrationsHost>>,
) -> Router {
    let base = host.map_or_else(Router::new, internal::router);
    let app = internal_servers::mount(content, base);
    let app = match ops {
        Some(ops) => app.merge(ops_internal::router(ops)),
        None => app,
    };
    match integrations {
        Some(integrations) => app.merge(integrations_internal::router(integrations)),
        None => app,
    }
}

/// The loopback API the Node app drives the engine and the content through. Never on the public port.
async fn serve_internal(app: Router) -> Result<tokio::task::JoinHandle<()>, String> {
    let port = env("GP_INTERNAL_PORT")
        .map(|p| {
            p.parse::<u16>()
                .map_err(|e| format!("GP_INTERNAL_PORT is not a port: {e}"))
        })
        .transpose()?
        .unwrap_or(DEFAULT_INTERNAL_PORT);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
    tracing::info!(%addr, "internal API listening");
    Ok(tokio::spawn(async move {
        if let Err(err) = gp_api::internal::serve_router(listener, app).await {
            tracing::warn!(error = %err, "the internal API stopped");
        }
    }))
}

/// Sign-in records note "last used" on every request; they are written out on a timer, not each time.
async fn flush_sessions_every(state: Arc<AppState>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.tick().await;
    loop {
        tick.tick().await;
        if let Err(err) = state.sessions.flush() {
            tracing::warn!(error = %err, "could not save sessions");
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt().init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            tracing::error!("{msg}");
            ExitCode::FAILURE
        }
    }
}
