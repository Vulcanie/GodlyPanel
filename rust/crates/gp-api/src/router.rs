//! Assembles the daemon's HTTP app: the middleware stack, the `/api` proxy and the static UI.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::any;
use axum::Router;

use crate::identity::attach_user;
use crate::lan_only::{lan_only, LanPolicy, SharedLanPolicy};
use crate::proxy::{proxy, ProxyState};
use crate::same_origin::same_origin;
use crate::security_headers::security_headers;
use crate::state::AppState;
use crate::static_ui::static_ui;

/// Everything [`build_app`] needs.
pub struct AppConfig {
    /// The Node backend that receives every `/api` request the daemon does not own.
    pub upstream: SocketAddr,
    /// Live LAN gate policy.
    pub lan_policy: SharedLanPolicy,
    /// Extra origins accepted by the same-origin check (`GHP_ALLOW_ORIGINS`).
    pub allowed_origins: Vec<String>,
    /// A built UI directory, or `None` for the "not built" 503.
    pub ui_dir: Option<PathBuf>,
    /// Accounts, sessions and keys. With it the daemon signs requests in and forwards the identity to Node (ADR-010).
    pub state: Option<Arc<AppState>>,
    /// The process engine, when the daemon owns it (`GP_PROCESS_OWNER=rust`): adds the live-update stream.
    pub host: Option<Arc<crate::host::ProcessHost>>,
    /// The content owner, when the daemon has it (`GP_CONTENT_OWNER=rust`): adds the S5 routes.
    pub content: Option<Arc<crate::content::ContentHost>>,
    /// The ops owner, when the daemon has it (`GP_OPS_OWNER=rust`): adds the backup routes and the rest of the ops routes.
    pub ops: Option<Arc<crate::ops_routes::OpsHost>>,
    /// The panel owner, when the daemon has it (`GP_PANEL_OWNER=rust`, ADR-017): the rest of the routes, and no proxy.
    pub panel: Option<Arc<crate::panel::PanelHost>>,
}

impl AppConfig {
    /// Adds the shared state, turning on sign-in and identity forwarding.
    pub fn with_state(mut self, state: Arc<AppState>) -> AppConfig {
        self.state = Some(state);
        self
    }

    /// Adds the process engine.
    pub fn with_host(mut self, host: Arc<crate::host::ProcessHost>) -> AppConfig {
        self.host = Some(host);
        self
    }

    /// Adds the content owner and its routes.
    pub fn with_content(mut self, content: Arc<crate::content::ContentHost>) -> AppConfig {
        self.content = Some(content);
        self
    }

    /// Adds the ops owner and its routes.
    pub fn with_ops(mut self, ops: Arc<crate::ops_routes::OpsHost>) -> AppConfig {
        self.ops = Some(ops);
        self
    }

    /// Adds the panel owner: the daemon answers every route itself, and an unknown `/api` path is a 404.
    pub fn with_panel(mut self, panel: Arc<crate::panel::PanelHost>) -> AppConfig {
        self.panel = Some(panel);
        self
    }

    /// Convenience for callers holding a plain policy.
    pub fn with_policy(
        upstream: SocketAddr,
        policy: LanPolicy,
        allowed_origins: Vec<String>,
        ui_dir: Option<PathBuf>,
    ) -> AppConfig {
        AppConfig {
            upstream,
            lan_policy: Arc::new(RwLock::new(policy)),
            allowed_origins,
            ui_dir,
            state: None,
            host: None,
            content: None,
            ops: None,
            panel: None,
        }
    }
}

async fn api_not_found() -> axum::response::Response {
    crate::routes::error_response(404, "API route not found", None)
}

/// Builds the app. Serve it with `into_make_service_with_connect_info::<SocketAddr>()`.
///
/// Order, outermost first: LAN gate, security headers, same-origin check, then routes. The security
/// headers sit inside the LAN gate because the Node app gave LAN refusals none.
pub fn build_app(config: AppConfig) -> Router {
    let proxy_state = match &config.state {
        Some(state) => ProxyState::with_identity(config.upstream, &state.secrets.proxy_key),
        None => ProxyState::new(config.upstream),
    };
    // With the panel owner there is no Node app behind the daemon: unknown API paths answer as Node's last route did.
    let api = if config.panel.is_some() {
        Router::new()
            .route("/api", any(api_not_found))
            .route("/api/{*rest}", any(api_not_found))
    } else {
        Router::new()
            .route("/api", any(proxy))
            .route("/api/{*rest}", any(proxy))
            .with_state(proxy_state)
    };

    let mut app = api.fallback_service(static_ui(config.ui_dir));
    if let Some(state) = config.state {
        let mut owned = crate::routes::owned_routes(state.clone());
        if let Some(host) = config.host {
            owned = owned.merge(crate::events::routes(host));
        }
        if let Some(content) = config.content {
            owned = owned.merge(crate::content_routes::routes(content));
        }
        if let Some(ops) = config.ops {
            owned = owned.merge(crate::ops_routes::routes(ops));
        }
        if let Some(panel) = &config.panel {
            owned = owned.merge(crate::panel::routes(panel));
        }
        let merged = owned.merge(app);
        // With the panel owner nothing is proxied, so only the loopback rule of the gate applies.
        let merged = if config.panel.is_some() {
            merged.layer(from_fn(crate::routes::setup_gate_local))
        } else {
            merged.layer(from_fn_with_state(state.clone(), crate::routes::setup_gate))
        };
        app = merged.layer(from_fn_with_state(state, attach_user));
    }
    app.layer(from_fn_with_state(
        Arc::new(config.allowed_origins),
        same_origin,
    ))
    .layer(from_fn(security_headers))
    .layer(from_fn_with_state(config.lan_policy, lan_only))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn serve(app: Router) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .ok();
        });
        addr
    }

    async fn request(addr: SocketAddr, raw: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    async fn app(policy: LanPolicy, ui: Option<PathBuf>) -> SocketAddr {
        let upstream = serve(Router::new().fallback(|| async { "from-node" })).await;
        serve(build_app(AppConfig::with_policy(
            upstream,
            policy,
            Vec::new(),
            ui,
        )))
        .await
    }

    fn get(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
    }

    #[tokio::test]
    async fn api_goes_to_the_proxy_with_security_headers() {
        let addr = app(LanPolicy::default(), None).await;
        let res = request(addr, &get("/api/anything")).await;
        assert!(res.starts_with("HTTP/1.1 200"), "{res}");
        assert!(res.contains("from-node"));
        assert!(res.to_ascii_lowercase().contains("content-security-policy"));
    }

    #[tokio::test]
    async fn with_state_the_app_forwards_no_identity_to_anonymous_callers() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = gp_core::paths::DataDirs {
            data_dir: dir.path().to_path_buf(),
            secrets_dir: dir.path().join("secrets"),
            ui_dir: None,
        };
        let state = Arc::new(AppState::open(dirs).unwrap());
        let upstream = serve(
            Router::new().fallback(|req: axum::extract::Request| async move {
                let h = req.headers();
                format!(
                    "id={} key={}",
                    h.contains_key("x-gp-identity"),
                    h.contains_key("x-gp-proxy-key")
                )
            }),
        )
        .await;
        let addr = serve(build_app(
            AppConfig::with_policy(upstream, LanPolicy::default(), Vec::new(), None)
                .with_state(state),
        ))
        .await;
        let raw = "GET /api/x HTTP/1.1\r\nHost: localhost\r\nX-GP-Identity: {\"id\":\"x\"}\r\nConnection: close\r\n\r\n";
        let res = request(addr, raw).await;
        assert!(res.contains("id=false key=false"), "{res}");
    }

    #[tokio::test]
    async fn cross_site_write_is_refused() {
        let addr = app(LanPolicy::default(), None).await;
        let raw = "POST /api/x HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: cross-site\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let res = request(addr, raw).await;
        assert!(res.starts_with("HTTP/1.1 403"), "{res}");
    }

    #[tokio::test]
    async fn non_api_paths_get_the_ui_fallback() {
        let addr = app(LanPolicy::default(), None).await;
        let res = request(addr, &get("/dashboard")).await;
        assert!(res.starts_with("HTTP/1.1 503"), "{res}");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<html>ui</html>").unwrap();
        let addr = app(LanPolicy::default(), Some(dir.path().to_path_buf())).await;
        let res = request(addr, &get("/dashboard")).await;
        assert!(res.starts_with("HTTP/1.1 200") && res.contains("<html>ui</html>"));
    }
}
