//! The metrics history routes (Node's `routes/operations.js` and `services/metrics.js`): the PC's chart and each server's. The
//! files are the same as Node's, so `player-stats` (still Node) reads what Rust writes.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, RawQuery, State};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use gp_ops::metrics::{Metrics, RANGES};
use gp_ops::util::ms_now;

use super::backups::gate;
use super::host::OpsHost;
use super::logs::query_map;
use crate::routes::{error_response, json_response, Caller};

/// The metrics routes (public listener), merged in when the daemon owns ops.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route("/api/metrics/system", get(system))
        .route("/api/server/{serverName}/metrics", get(server))
        .with_state(host)
}

/// `range` from the query when it is one of the known ranges, else 24 hours (Node's `rangeOf`).
fn range_of(query: &HashMap<String, String>) -> String {
    query
        .get("range")
        .filter(|r| RANGES.iter().any(|(name, _)| name == r))
        .cloned()
        .unwrap_or_else(|| "24h".to_string())
}

/// A signed-in caller whose role has a global permission (Node's `requirePermission` without a server).
#[allow(clippy::result_large_err)]
pub(crate) fn global_gate(
    host: &OpsHost,
    caller: &Caller,
    permission: &str,
) -> Result<(), Response> {
    let identity = caller
        .identity
        .as_ref()
        .ok_or_else(|| error_response(401, "Sign in required.", Some("unauthenticated")))?;
    if host.content.state.roles().can(&identity.role, permission) {
        Ok(())
    } else {
        Err(error_response(
            403,
            "You don't have access to that.",
            Some("forbidden"),
        ))
    }
}

async fn read(host: &OpsHost, key: &str, range: &str) -> Response {
    let metrics: Arc<Metrics> = host.runtime.metrics.clone();
    let key = key.to_string();
    let range = range.to_string();
    match metrics.read_series(&key, &range, ms_now()).await {
        Ok(series) => json_response(
            200,
            &serde_json::to_value(&series).unwrap_or(serde_json::Value::Null),
        ),
        Err(_) => error_response(500, "Reading the metrics failed.", None),
    }
}

async fn system(
    State(host): State<Arc<OpsHost>>,
    RawQuery(raw): RawQuery,
    caller: Caller,
) -> Response {
    let query = query_map(raw.as_deref());
    if let Err(refusal) = global_gate(&host, &caller, "metrics.view") {
        return refusal;
    }
    read(&host, "system", &range_of(&query)).await
}

async fn server(
    State(host): State<Arc<OpsHost>>,
    AxumPath(name): AxumPath<String>,
    RawQuery(raw): RawQuery,
    caller: Caller,
) -> Response {
    let query = query_map(raw.as_deref());
    let access = match gate(&host, &caller, &name, "metrics.view").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    read(&host, &format!("server:{}", access.name), &range_of(&query)).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn an_unknown_range_is_a_day() {
        let mut query = HashMap::new();
        query.insert("range".to_string(), "constructor".to_string());
        assert_eq!(range_of(&query), "24h");
        query.insert("range".to_string(), "7d".to_string());
        assert_eq!(range_of(&query), "7d");
        assert_eq!(range_of(&HashMap::new()), "24h");
    }
}
