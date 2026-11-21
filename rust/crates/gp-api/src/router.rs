//! Assembles the daemon's HTTP app: the middleware stack, the routes the daemon answers itself and the static UI.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::any;
use axum::Router;

use crate::identity::attach_user;
use crate::lan_only::{lan_only, LanPolicy, SharedLanPolicy};
use crate::same_origin::same_origin;
use crate::security_headers::security_headers;
use crate::state::AppState;
use crate::static_ui::static_ui;

/// Everything [`build_app`] needs.
pub struct AppConfig {
    /// Live LAN gate policy.
    pub lan_policy: SharedLanPolicy,
    /// Extra origins accepted by the same-origin check (`GHP_ALLOW_ORIGINS`).
    pub allowed_origins: Vec<String>,
    /// A built UI directory, or `None` for the "not built" 503.
    pub ui_dir: Option<PathBuf>,
    /// Accounts, sessions and keys. With it the daemon signs requests in and serves the sign-in routes.
    pub state: Option<Arc<AppState>>,
    /// The process engine, when the daemon owns it: adds the live-update stream.
    pub host: Option<Arc<crate::host::ProcessHost>>,
    /// The content owner, when the daemon has it: adds the S5 routes.
    pub content: Option<Arc<crate::content::ContentHost>>,
    /// The ops owner, when the daemon has it: adds the backup routes and the rest of the ops routes.
    pub ops: Option<Arc<crate::ops_routes::OpsHost>>,
    /// The panel owner, when the daemon has it (ADR-017): the rest of the routes.
    pub panel: Option<Arc<crate::panel::PanelHost>>,
}

impl AppConfig {
    /// Adds the shared state, turning on sign-in.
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
        policy: LanPolicy,
        allowed_origins: Vec<String>,
        ui_dir: Option<PathBuf>,
    ) -> AppConfig {
        AppConfig {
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
/// headers sit inside the LAN gate so LAN refusals carry them too.
pub fn build_app(config: AppConfig) -> Router {
    // Every `/api` path the daemon does not answer is a JSON 404; the UI takes everything else.
    let api = Router::new()
        .route("/api", any(api_not_found))
        .route("/api/{*rest}", any(api_not_found));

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
        let merged = owned
            .merge(app)
            .layer(from_fn(crate::routes::setup_gate_local));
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
    use std::net::SocketAddr;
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
        serve(build_app(AppConfig::with_policy(policy, Vec::new(), ui))).await
    }

    fn get(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
    }

    #[tokio::test]
    async fn unknown_api_path_is_a_json_404_with_security_headers() {
        let addr = app(LanPolicy::default(), None).await;
        let res = request(addr, &get("/api/anything")).await;
        assert!(res.starts_with("HTTP/1.1 404"), "{res}");
        assert!(res.contains(r#"{"error":"API route not found"}"#), "{res}");
        assert!(res.to_ascii_lowercase().contains("content-security-policy"));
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
