//! The loopback routes Node calls under `GP_INTEGRATIONS_OWNER=rust` (ADR-015), behind the proxy key like the other internal routes.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde_json::json;

use super::host::IntegrationsHost;
use crate::internal::require_key_for;
use crate::routes::{json_body, json_response};

async fn require_key(
    State(host): State<Arc<IntegrationsHost>>,
    req: Request,
    next: Next,
) -> Response {
    require_key_for(&host.ops.content.state, req, next).await
}

pub fn router(host: Arc<IntegrationsHost>) -> Router {
    Router::new()
        .route("/internal/integrations/event", post(event))
        .route("/internal/integrations/apply", post(apply))
        .route("/internal/integrations/bot", get(bot))
        .route("/internal/integrations/test", post(test))
        .route("/internal/integrations/update-alert", post(update_alert))
        .layer(from_fn_with_state(host.clone(), require_key))
        .with_state(host)
}

/// An event Node wrote (a sign-in, an admin action). Answered at once; the posting happens in the background.
async fn event(State(host): State<Arc<IntegrationsHost>>, body: Bytes) -> Response {
    host.route(&serde_json::Value::Object(json_body(&body)));
    json_response(200, &json!({ "ok": true }))
}

/// Settings or secrets changed: the bot starts, stops or restarts to match.
async fn apply(State(host): State<Arc<IntegrationsHost>>) -> Response {
    host.apply();
    json_response(200, &json!({ "ok": true }))
}

async fn bot(State(host): State<Arc<IntegrationsHost>>) -> Response {
    json_response(
        200,
        &serde_json::to_value(host.bot_state()).unwrap_or(serde_json::Value::Null),
    )
}

/// A message for the update channel (the rollout's, or Node's own update flow's). Answered at once; posted in the background.
async fn update_alert(State(host): State<Arc<IntegrationsHost>>, body: Bytes) -> Response {
    let message = json_body(&body)
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !message.is_empty() {
        tokio::spawn(async move {
            if let Err(error) = host.status.send_update_alert(&message).await {
                tracing::warn!("the update alert was not sent: {error}");
            }
        });
    }
    json_response(200, &json!({ "ok": true }))
}

/// A real test through the webhook and email; Node adds its desktop result.
async fn test(State(host): State<Arc<IntegrationsHost>>) -> Response {
    json_response(200, &host.notifier.send_test().await)
}
