//! What the integrations share: settings read per call, the HTTP poster, the notifier and the audit feed, and the activity events
//! they listen to.

use std::sync::Arc;
use std::time::Duration;

use gp_integrations::audit::{AuditFeed, FLUSH_MS};
use gp_integrations::bot::{Bot, BotConfig, BotState};
use gp_integrations::notify::{Event, Notifier, SystemClock};
use gp_integrations::settings::{FileSettings, SettingsSource};
use gp_integrations::webhook::{Poster, StatusMessage};
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;

use super::ports::DaemonPorts;
use crate::ops_routes::OpsHost;

pub struct IntegrationsHost {
    pub ops: Arc<OpsHost>,
    pub settings: Arc<dyn SettingsSource>,
    pub poster: Arc<Poster>,
    pub notifier: Arc<Notifier>,
    pub audit: AuditFeed,
    pub status: Arc<StatusMessage>,
    pub bot: Bot,
}

/// Discord's addresses, or the test servers named by `GHP_DISCORD_API` and `GHP_DISCORD_GATEWAY` (as in Node).
fn bot_config() -> BotConfig {
    let mut config = BotConfig::default();
    if let Ok(api) = std::env::var("GHP_DISCORD_API") {
        if !api.trim().is_empty() {
            config.api = api;
        }
    }
    if let Ok(gateway) = std::env::var("GHP_DISCORD_GATEWAY") {
        if !gateway.trim().is_empty() {
            config.gateway = gateway;
        }
    }
    config
}

impl IntegrationsHost {
    /// Builds the host over the ops host. The settings are the two files Node writes, read on every use.
    pub fn open(ops: Arc<OpsHost>) -> Result<Arc<IntegrationsHost>, String> {
        let dirs = ops.content.dirs.clone();
        let settings: Arc<dyn SettingsSource> = Arc::new(FileSettings {
            config: dirs.config_path(),
            secrets: dirs.secrets_path(),
        });
        let poster =
            Arc::new(Poster::new().map_err(|e| format!("cannot build the HTTP client: {e}"))?);
        let notifier = Arc::new(Notifier::new(
            settings.clone(),
            poster.clone(),
            Arc::new(SystemClock),
        ));
        let audit = AuditFeed::new(
            settings.clone(),
            poster.clone(),
            Duration::from_millis(FLUSH_MS),
        );
        let status = Arc::new(StatusMessage::new(
            settings.clone(),
            poster.clone(),
            dirs.data_dir.join("state").join("discord-message-id.json"),
        ));
        let bot = Bot::new(
            bot_config(),
            settings.clone(),
            Arc::new(DaemonPorts::new(ops.clone())),
        )?;
        Ok(Arc::new(IntegrationsHost {
            ops,
            settings,
            poster,
            notifier,
            audit,
            status,
            bot,
        }))
    }

    /// Settings or secrets changed: start, stop or restart the bot to match.
    pub fn apply(&self) {
        self.bot.apply(&self.settings.load());
    }

    /// What the settings screen shows about the bot.
    pub fn bot_state(&self) -> BotState {
        self.bot.state()
    }

    /// Routes one activity event (the daemon's own, or one Node forwarded) to the alert channels and the audit feed. Never waits
    /// for the post.
    pub fn route(self: &Arc<Self>, event: &Value) {
        let Some(event) = Event::from_value(event) else {
            return;
        };
        self.audit.accept(&event);
        let me = self.clone();
        tokio::spawn(async move {
            me.notifier.handle_event(&event).await;
        });
    }

    /// Starts listening to the events the daemon writes.
    pub fn spawn_background(self: &Arc<Self>) {
        // The update webhook gets the auto-update rollout's messages.
        let me = self.clone();
        let _ = self
            .ops
            .content
            .alerts
            .set(Arc::new(move |message: String| {
                let me = me.clone();
                tokio::spawn(async move {
                    if let Err(error) = me.status.send_update_alert(&message).await {
                        tracing::warn!("the update alert was not sent: {error}");
                    }
                });
            }));
        super::status_post::spawn(self);
        self.apply();
        let me = self.clone();
        let mut events = self.ops.process.feed.subscribe();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(event) => me.route(&event),
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!(missed, "the integrations fell behind the activity feed");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }
}
