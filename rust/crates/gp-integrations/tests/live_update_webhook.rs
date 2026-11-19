//! A manual check against the real Discord update webhook (ADR-015). Ignored: it sends one clearly marked message.
//! Run: `GP_LIVE_SECRETS=<path to secrets.json> cargo test -p gp-integrations --test live_update_webhook -- --ignored`.
//! The URL is read from the file and never printed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use gp_integrations::settings::{Settings, SettingsSource};
use gp_integrations::webhook::{Poster, StatusMessage};
use serde_json::Value;

struct Live(Value);

impl SettingsSource for Live {
    fn load(&self) -> Settings {
        let mut settings = Settings::from_values(&Value::Null, &self.0);
        settings.discord_enabled = true;
        settings
    }
}

#[tokio::test]
#[ignore = "sends one real message to the update webhook"]
async fn the_update_webhook_takes_a_marked_message() {
    let path = std::env::var("GP_LIVE_SECRETS").expect("set GP_LIVE_SECRETS");
    let secrets: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let status = StatusMessage::new(
        Arc::new(Live(secrets)),
        Arc::new(Poster::new().unwrap()),
        dir.path().join("id.json"),
    );
    let result = status
        .send_update_alert("[S7 test] GodlyPanel Rust integrations check. Safe to ignore.")
        .await;
    assert!(result.is_ok(), "the post failed: {result:?}");
}
