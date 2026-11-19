//! What the integrations read from `config.json` and `secrets.json`, per call (so a change in Settings applies at once, as in Node).

use std::path::PathBuf;

use serde_json::Value;

/// Node's default events (`configSchema.js` `notifications.events`).
pub const DEFAULT_EVENTS: &[&str] = &[
    "server.crashed",
    "server.gave_up",
    "server.unresponsive",
    "server.restart_failed",
    "server.start_failed",
    "backup.failed",
    "backup.restore_failed",
    "backup.restart_failed",
    "schedule.failed",
    "disk.low",
    "panel.update_available",
    "panel.update_failed",
    "update.failed",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Email {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub secure: bool,
    pub from: String,
    pub to: String,
    pub user: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// `discord.enabled`: status and update posting.
    pub discord_enabled: bool,
    pub admin_role_id: String,
    pub bot_enabled: bool,
    pub bot_application_id: String,
    pub bot_guild_id: String,
    pub events: Vec<String>,
    pub disk_low_gb: f64,
    pub destination_stale_hours: f64,
    pub email: Email,
    // Secrets. Never logged.
    pub discord_webhook_url: String,
    pub discord_update_webhook_url: String,
    pub alert_webhook_url: String,
    pub audit_webhook_url: String,
    pub smtp_password: String,
    pub discord_bot_token: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            discord_enabled: false,
            admin_role_id: String::new(),
            bot_enabled: false,
            bot_application_id: String::new(),
            bot_guild_id: String::new(),
            events: DEFAULT_EVENTS.iter().map(|s| (*s).to_string()).collect(),
            disk_low_gb: 10.0,
            destination_stale_hours: 24.0,
            email: Email {
                enabled: false,
                host: String::new(),
                port: 587,
                secure: false,
                from: String::new(),
                to: String::new(),
                user: String::new(),
            },
            discord_webhook_url: String::new(),
            discord_update_webhook_url: String::new(),
            alert_webhook_url: String::new(),
            audit_webhook_url: String::new(),
            smtp_password: String::new(),
            discord_bot_token: String::new(),
        }
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

impl Settings {
    /// Reads both files; a missing or unreadable file gives the defaults, a missing key keeps its default (Node merges over defaults).
    pub fn from_values(config: &Value, secrets: &Value) -> Settings {
        let mut s = Settings::default();
        let discord = &config["discord"];
        s.discord_enabled = discord["enabled"].as_bool().unwrap_or(s.discord_enabled);
        s.bot_enabled = discord["botEnabled"].as_bool().unwrap_or(s.bot_enabled);
        s.admin_role_id = text(discord, "adminRoleId").unwrap_or_default();
        s.bot_application_id = text(discord, "botApplicationId")
            .unwrap_or_default()
            .trim()
            .to_string();
        s.bot_guild_id = text(discord, "botGuildId")
            .unwrap_or_default()
            .trim()
            .to_string();
        let n = &config["notifications"];
        if let Some(list) = n["events"].as_array() {
            s.events = list
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }
        s.disk_low_gb = n["diskLowGB"].as_f64().unwrap_or(s.disk_low_gb);
        s.destination_stale_hours = n["destinationStaleHours"]
            .as_f64()
            .unwrap_or(s.destination_stale_hours);
        let e = &n["email"];
        s.email.enabled = e["enabled"].as_bool().unwrap_or(false);
        s.email.host = text(e, "host").unwrap_or_default();
        s.email.port = e["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(587);
        s.email.secure = e["secure"].as_bool().unwrap_or(false);
        s.email.from = text(e, "from").unwrap_or_default();
        s.email.to = text(e, "to").unwrap_or_default();
        s.email.user = text(e, "user").unwrap_or_default();
        s.discord_webhook_url = text(secrets, "discordWebhookUrl").unwrap_or_default();
        s.discord_update_webhook_url = text(secrets, "discordUpdateWebhookUrl").unwrap_or_default();
        s.alert_webhook_url = text(secrets, "alertWebhookUrl").unwrap_or_default();
        s.audit_webhook_url = text(secrets, "auditWebhookUrl").unwrap_or_default();
        s.smtp_password = text(secrets, "smtpPassword").unwrap_or_default();
        s.discord_bot_token = text(secrets, "discordBotToken").unwrap_or_default();
        s
    }
}

/// Where settings come from. Read on every use.
pub trait SettingsSource: Send + Sync {
    fn load(&self) -> Settings;
}

/// The two files on disk.
pub struct FileSettings {
    pub config: PathBuf,
    pub secrets: PathBuf,
}

impl SettingsSource for FileSettings {
    fn load(&self) -> Settings {
        let read = |path: &PathBuf| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .unwrap_or(Value::Null)
        };
        Settings::from_values(&read(&self.config), &read(&self.secrets))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn missing_files_give_node_defaults() {
        let s = Settings::from_values(&Value::Null, &Value::Null);
        assert_eq!(s, Settings::default());
        assert_eq!(s.events.len(), 13);
        assert_eq!(s.email.port, 587);
    }

    #[test]
    fn values_override_and_secrets_are_read() {
        let config = json!({ "discord": { "enabled": true, "botGuildId": " 22 ", "adminRoleId": "7" },
            "notifications": { "events": ["disk.low"], "email": { "enabled": true, "host": "h", "port": 25 } } });
        let secrets = json!({ "alertWebhookUrl": "http://x", "discordBotToken": "t" });
        let s = Settings::from_values(&config, &secrets);
        assert!(s.discord_enabled);
        assert_eq!(s.events, vec!["disk.low".to_string()]);
        assert_eq!(s.email.port, 25);
        assert_eq!(s.alert_webhook_url, "http://x");
        assert_eq!(s.discord_bot_token, "t");
        assert_eq!(s.admin_role_id, "7");
        assert_eq!(s.bot_guild_id, "22", "Node trims the ids");
    }
}
