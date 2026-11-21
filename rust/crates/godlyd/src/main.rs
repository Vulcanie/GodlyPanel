//! The GodlyPanel daemon. Serves the public port and answers every `/api` route itself; the static UI is served from the
//! data folder's build.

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

const SESSION_FLUSH_EVERY: Duration = Duration::from_secs(60);
const DEFAULT_INTERNAL_PORT: u16 = 8767;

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
    let mut app_config =
        AppConfig::with_policy(policy, allowed_origins(), ui_dir).with_state(state.clone());

    // Process (ADR-012): the process engine, which runs every server.
    let host = start_process_host(&state)?;
    app_config = app_config.with_host(host.clone());

    // Content (ADR-013): the daemon writes servers.json and serves the content routes.
    let content = ContentHost::open(state.clone(), host.feed.clone())
        .await
        .map_err(|e| format!("cannot open servers.json: {e}"))?;
    content.spawn_background();
    let _ = content.process.set(host.clone());
    app_config = app_config.with_content(content.clone());

    // Ops (ADR-014): the backup routes and the ops timers.
    let games = std::path::PathBuf::from(env("GP_GAMES_DIR").unwrap_or_else(|| "games".into()));
    let ops = OpsHost::open(content.clone(), host.clone(), &games).await?;
    let _ = content.ops.set(ops.clone());
    app_config = app_config.with_ops(ops.clone());
    ops.spawn_background();

    // Integrations (ADR-015): the webhooks, the mail, the audit feed and the Discord bot.
    let integrations = IntegrationsHost::open(ops.clone())?;
    integrations.spawn_background();
    // The panel's own events (sign-ins, admin actions) go to the alert channels and the audit webhook as well.
    let routed = integrations.clone();
    state
        .audit
        .set_sink(Arc::new(move |event| routed.route(event)));

    // Panel (ADR-017): the rest of the routes and their background work.
    let panel = PanelHost::new(
        state.clone(),
        content.clone(),
        host.clone(),
        ops.clone(),
        integrations.clone(),
    );
    panel.start();
    app_config = app_config.with_panel(panel);

    let app = build_app(app_config);

    let addr = SocketAddr::new(ip, port);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
    tracing::info!(%addr, "godlyd listening");

    let flusher = tokio::spawn(flush_sessions_every(state.clone(), SESSION_FLUSH_EVERY));
    let internal = serve_internal(internal_app(host, content, ops, integrations)).await?;
    let served = gp_api::serve(listener, app, shutdown()).await;
    flusher.abort();
    internal.abort();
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
    tracing::info!(profiles = %path.display(), "the process engine is on");
    Ok(host)
}

/// The routes on the loopback listener, guarded by the proxy key.
fn internal_app(
    host: Arc<ProcessHost>,
    content: Arc<ContentHost>,
    ops: Arc<OpsHost>,
    integrations: Arc<IntegrationsHost>,
) -> Router {
    internal_servers::mount(content, internal::router(host))
        .merge(ops_internal::router(ops))
        .merge(integrations_internal::router(integrations))
}

/// The loopback API the daemon's own helpers drive the engine and the content through. Never on the public port.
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
