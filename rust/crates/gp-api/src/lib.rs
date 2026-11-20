//! HTTP surface of the GodlyPanel daemon: middleware, reverse proxy to the Node app, static UI.

pub mod access;
pub mod audit;
pub mod content;
pub mod content_routes;
pub mod events;
pub mod host;
pub mod hub;
pub mod identity;
pub mod integrations;
pub mod internal;
pub mod internal_servers;
pub mod lan_only;
pub mod ops_routes;
pub mod panel;
pub mod proxy;
pub mod router;
pub mod routes;
pub mod same_origin;
pub mod security_headers;
pub mod state;
pub mod static_ui;

use std::future::Future;
use std::net::SocketAddr;

/// Serves `app` on `listener` until `shutdown` completes, with the peer address available to the middleware.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}
