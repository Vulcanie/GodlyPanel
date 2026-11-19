//! What the Discord commands do to the panel (ADR-015): the bot's `CommandPorts` over the process engine, the status board, the
//! backup service and the activity log. Each action answers once it is accepted; the rest runs in the background under the
//! server's lock, as Node's `runDetached` does.

use std::sync::Arc;
use std::time::Duration;

use gp_backup::create::CreateRequest;
use gp_backup::ports::ServerGate;
use gp_backup::replication::ReplicationEvents;
use gp_backup::types::Kind;
use gp_integrations::bot::{Action, BoxFuture, CommandPorts, ServerInfo, Status};
use gp_process::lifecycle::{self, Waits};
use serde_json::{json, Value};

use crate::ops_routes::OpsHost;

/// How long a stop that Discord asked for may take to finish before the lock is let go.
const IDLE_WAIT: Duration = Duration::from_secs(30);

pub struct DaemonPorts {
    pub ops: Arc<OpsHost>,
}

impl DaemonPorts {
    pub fn new(ops: Arc<OpsHost>) -> DaemonPorts {
        DaemonPorts { ops }
    }

    /// `network.publicAddress`, the address people join on (Node's `joinAddressFor`).
    fn public_address(&self) -> String {
        self.ops.config.document()["network"]["publicAddress"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    async fn start(&self, name: &str) -> Result<(), String> {
        let process = self.ops.process.clone();
        let engine = process.engine.clone();
        let entry = engine
            .servers
            .get(name)
            .ok_or_else(|| "Server not found".to_string())?;
        // Starting again while a start is still being waited on cancels that wait first, as Stop does.
        if engine.ops.current(name).as_deref() == Some("starting") {
            engine.ops.cancel(name);
            engine.ops.wait_until_idle(name, IDLE_WAIT).await;
        }
        let guard = engine
            .ops
            .try_acquire(name, "starting")
            .map_err(|busy| busy.to_string())?;
        if self.ops.gate.is_running(name).await {
            return Err(format!("{name} is already running."));
        }
        process.supervisor.reset_recovery(name);
        engine.start(&entry).await.map_err(|e| e.message)?;
        let name = name.to_string();
        tokio::spawn(async move {
            let _lock = guard;
            let cancelled = {
                let engine = engine.clone();
                let name = name.clone();
                move || engine.ops.is_cancelled(&name)
            };
            lifecycle::wait_until_online(
                &engine,
                &process.poller,
                &entry,
                &Waits::default(),
                &cancelled,
            )
            .await;
        });
        Ok(())
    }

    async fn stop(&self, name: &str) -> Result<(), String> {
        let process = self.ops.process.clone();
        let engine = process.engine.clone();
        let entry = engine
            .servers
            .get(name)
            .ok_or_else(|| "Server not found".to_string())?;
        // Stop is the one action allowed while a server is still starting: the wait is cancelled, then the stop goes ahead.
        if engine.ops.current(name).as_deref() == Some("starting") {
            engine.ops.cancel(name);
            engine.ops.wait_until_idle(name, IDLE_WAIT).await;
        }
        let guard = engine
            .ops
            .try_acquire(name, "stopping")
            .map_err(|busy| busy.to_string())?;
        engine.stop(&entry).await.map_err(|e| e.message)?;
        tokio::spawn(async move {
            let _lock = guard;
            let waits = Waits::default();
            let _ = lifecycle::wait_until_stopped(&engine, &entry, waits.stop_timeout, waits.every)
                .await;
        });
        Ok(())
    }

    async fn restart(&self, name: &str) -> Result<(), String> {
        let process = self.ops.process.clone();
        let engine = process.engine.clone();
        let entry = engine
            .servers
            .get(name)
            .ok_or_else(|| "Server not found".to_string())?;
        let guard = engine
            .ops
            .try_acquire(name, "restarting")
            .map_err(|busy| busy.to_string())?;
        if !self.ops.gate.is_running(name).await {
            return Err(format!(
                "{name} isn't running, so there is nothing to restart. Use Start."
            ));
        }
        process.supervisor.reset_recovery(name);
        tokio::spawn(async move {
            let _lock = guard;
            let waits = Waits::default();
            if let Err(e) = lifecycle::stop_and_wait(&engine, &process.poller, &entry, &waits).await
            {
                tracing::warn!(server = %entry.name, "restart from Discord: {}", e.message);
                return;
            }
            let cancelled = {
                let engine = engine.clone();
                let name = entry.name.clone();
                move || engine.ops.is_cancelled(&name)
            };
            if let Err(e) =
                lifecycle::start_and_wait(&engine, &process.poller, &entry, &waits, &cancelled)
                    .await
            {
                tracing::warn!(server = %entry.name, "restart from Discord: {}", e.message);
            }
        });
        Ok(())
    }
}

impl CommandPorts for DaemonPorts {
    fn servers(&self) -> Vec<ServerInfo> {
        self.ops
            .process
            .engine
            .servers
            .all()
            .iter()
            .map(|e| ServerInfo {
                name: e.name.clone(),
            })
            .collect()
    }

    fn status(&self, name: &str) -> Option<Status> {
        let status = self.ops.process.poller.status(name)?;
        let public = self.public_address();
        let join_address = match status.port {
            Some(port) if !public.is_empty() => Some(format!("{public}:{port}")),
            _ => None,
        };
        Some(Status {
            online: status.online,
            player_count: Some(i64::from(status.player_count)),
            maxplayers: status.max_players.map(i64::from),
            join_address,
            player_list: status.player_list.iter().map(|p| json!(p)).collect(),
        })
    }

    fn current_operation(&self, name: &str) -> Option<String> {
        self.ops
            .process
            .engine
            .ops
            .current(name)
            .or_else(|| self.ops.locks.current(name))
    }

    fn control<'a>(&'a self, name: &'a str, action: Action) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            match action {
                Action::Start => self.start(name).await,
                Action::Stop => self.stop(name).await,
                Action::Restart => self.restart(name).await,
            }
        })
    }

    fn backup<'a>(&'a self, name: &'a str, reason: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let host = self.ops.clone();
            let guard = host
                .locks
                .try_acquire(name, "backing up")
                .map_err(|busy| busy.to_string())?;
            let (name, reason) = (name.to_string(), reason.to_string());
            tokio::spawn(async move {
                let _lock = guard;
                let request = CreateRequest {
                    kind: Kind::Manual,
                    reason: Some(reason),
                    mode: None,
                    skip_if_unchanged: false,
                    on_ready: None,
                };
                if let Err(err) = host.create_backup(&name, request).await {
                    tracing::warn!(server = %name, "backup from Discord: {}", err.message);
                }
            });
            Ok(())
        })
    }

    fn say<'a>(&'a self, name: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let engine = self.ops.process.engine.clone();
            let Some(entry) = engine.servers.get(name) else {
                return Err("Server not found".into());
            };
            let sent = lifecycle::broadcast(&engine, &entry, text).await;
            if sent.sent {
                Ok(())
            } else {
                Err(sent.reason.unwrap_or_default())
            }
        })
    }

    fn audit(&self, server: &str, who: &str, command: &str) {
        let data: Value = json!({ "user": who, "command": command });
        self.ops.events.activity(
            "discord.command",
            "info",
            Some(server),
            &format!("{who} used /{command} on {server} from Discord."),
            data,
        );
    }
}
