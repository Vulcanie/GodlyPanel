//! The Discord status post (ADR-015): the daemon builds the dashboard text from its own readings and keeps the one message up to
//! date, once per round of polling as Node does (a round is when some server's `lastChecked` moved since the last post).

use std::sync::Arc;
use std::time::Duration;

use gp_integrations::dashboard::{build_server_dashboard, Dashboard, ServerLine, ServerStats};
use serde_json::Value;

use super::host::IntegrationsHost;

/// How often the daemon looks for a new round of polling.
const LOOK_EVERY: Duration = Duration::from_secs(2);

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The post's text now, or `None` when there are no servers' readings yet.
pub async fn build(host: &Arc<IntegrationsHost>) -> String {
    let ops = &host.ops;
    let settings = host.settings.load();
    let document = ops.config.document();
    let public = document["network"]["publicAddress"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let stored = ops.content.servers.all().await;
    let mut lines: Vec<(String, ServerLine)> = Vec::new();
    let mut stats: Vec<ServerStats> = Vec::new();
    for server in &stored {
        let name = text(server, "name");
        if name.is_empty() {
            continue;
        }
        let status = ops.process.poller.status(&name).unwrap_or_default();
        // Node's `joinAddressFor` and `sessionFor`.
        let join = match status.port.or_else(|| {
            server
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
        }) {
            Some(port) if !public.is_empty() => format!("{public}:{port}"),
            _ => text(server, "joinAddress"),
        };
        let label = text(server, "sessionLabel").trim().to_string();
        let session_name = {
            let stored_name = text(server, "sessionName");
            if stored_name.is_empty() {
                status.session_name.clone().unwrap_or_default()
            } else {
                stored_name
            }
        };
        let session = if !label.is_empty() {
            label
        } else if !join.is_empty() {
            join.clone()
        } else {
            session_name.clone()
        };
        if status.online {
            if let Some(resources) = ops.process.poller.resources(&name).await {
                stats.push(ServerStats {
                    name: name.clone(),
                    running: resources.running,
                    cpu_percent: resources.cpu_percent,
                    ram_mb: resources.ram_mb as f64,
                    heap: None,
                });
            }
        }
        lines.push((
            name,
            ServerLine {
                online: status.online,
                kind: if status.kind.is_empty() {
                    text(server, "type")
                } else {
                    status.kind.clone()
                },
                session,
                session_name,
                join_address: join,
                server_password: text(server, "serverPassword"),
            },
        ));
    }
    let now = chrono::Local::now().format("%-I:%M:%S %p").to_string();
    build_server_dashboard(&Dashboard {
        system: ops.runtime.dashboard_system(),
        stats: &stats,
        statuses: &lines,
        admin_role_id: &settings.admin_role_id,
        now: &now,
    })
}

/// Posts the dashboard whenever a new round of polling has finished. Nothing is built while Discord is off.
pub fn spawn(host: &Arc<IntegrationsHost>) {
    let host = host.clone();
    tokio::spawn(async move {
        let mut last = 0u64;
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let newest = host
                .ops
                .process
                .poller
                .all()
                .values()
                .map(|s| s.last_checked)
                .max()
                .unwrap_or(0);
            if newest <= last {
                continue;
            }
            last = newest;
            if !host.status.enabled() {
                continue;
            }
            let message = build(&host).await;
            if let Err(error) = host.status.send(&message).await {
                tracing::warn!("the Discord status post failed: {error}");
            }
        }
    });
}
