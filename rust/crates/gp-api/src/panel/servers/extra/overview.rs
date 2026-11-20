//! `GET /api/server/:serverName/overview`: a server as a moderator may see it (Node's `routes/operations.js`).

use std::sync::Arc;

use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use gp_process::options::OptionsStore;
use serde_json::{json, Map, Value};

use super::access::operator_and_server;
use crate::panel::PanelHost;
use crate::routes::{json_response, truthy, Caller};

/// `GET /api/server/:serverName/overview`. The record's own fields, plus the two crash-handling flags of its options.
pub async fn show(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match operator_and_server(&host, &caller, &name, "server.control").await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let options = OptionsStore::new(
        host.state
            .dirs
            .data_dir
            .join("state")
            .join("server-options.json"),
    )
    .get(&name);
    let mut out = Map::new();
    out.insert(
        "name".into(),
        server.get("name").cloned().unwrap_or(Value::Null),
    );
    // Node's JSON drops an undefined `type`, so it is only written when the record has one.
    if let Some(kind) = server.get("type") {
        out.insert("type".into(), kind.clone());
    }
    out.insert(
        "hasRcon".into(),
        json!(truthy(server.get("rconPort")) && truthy(server.get("rconPassword"))),
    );
    out.insert("hasUpdate".into(), json!(truthy(server.get("updateAppId"))));
    out.insert("autoRestart".into(), json!(options.auto_restart));
    out.insert("autoStart".into(), json!(options.auto_start));
    json_response(200, &Value::Object(out))
}
