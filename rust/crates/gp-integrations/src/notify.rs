//! Notification routing (Node's `notifier.js`): which events are sent, the 10 minute throttle, the alert webhook payload,
//! the email channel, and the test send. The desktop channel stays in Node until S8, so `send_test` reports it as skipped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};

use crate::email;
use crate::settings::{Settings, SettingsSource};
use crate::webhook::Poster;

/// Node's `EVENT_LABELS`: the event ids the panel records, with the text shown for each.
pub const EVENT_LABELS: &[(&str, &str)] = &[
    ("server.crashed", "A server went down unexpectedly"),
    (
        "server.restarted.auto",
        "A server was restarted automatically",
    ),
    ("server.gave_up", "The panel gave up restarting a server"),
    (
        "server.unresponsive",
        "A server is running but not answering",
    ),
    ("server.restart_failed", "An automatic restart failed"),
    ("server.start_failed", "A server couldn't be started"),
    ("server.restarted.scheduled", "A scheduled restart happened"),
    ("backup.completed", "A backup finished"),
    ("backup.failed", "A backup failed"),
    ("backup.restore_failed", "A restore failed"),
    (
        "backup.restart_failed",
        "A server wouldn't start after a restore",
    ),
    ("schedule.failed", "A scheduled task failed"),
    ("schedule.skipped", "A scheduled task was skipped"),
    ("disk.low", "A drive is running low on space"),
    (
        "panel.update_available",
        "A new version of GodlyPanel is available",
    ),
    ("panel.update_failed", "An update of GodlyPanel didn't work"),
    (
        "update.failed",
        "A server didn't come back after a game update",
    ),
];

/// Sent whenever `destination_stale_hours` is above 0, not picked from the list of events: they came after people had saved
/// their list, and a saved list would never have them.
const BACKUP_DESTINATION_EVENTS: &[&str] =
    &["backup.destination_stale", "backup.destination_recovered"];

/// Node's `THROTTLE_MS`: one message per type, server and destination every ten minutes.
pub const THROTTLE_MS: u64 = 10 * 60_000;

/// The label for an event id, if the panel has one.
pub fn event_label(event_type: &str) -> Option<&'static str> {
    EVENT_LABELS
        .iter()
        .find(|(id, _)| *id == event_type)
        .map(|(_, label)| *label)
}

/// Whether an event of this type is sent under these settings.
pub fn wants(settings: &Settings, event_type: &str) -> bool {
    settings.events.iter().any(|e| e == event_type)
        || (BACKUP_DESTINATION_EVENTS.contains(&event_type)
            && settings.destination_stale_hours > 0.0)
}

/// One line of the activity log, as the notifier sees it. `t` is the ISO time the log wrote; `data` is omitted when absent.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub t: String,
    pub event_type: String,
    pub server: Option<String>,
    pub level: String,
    pub message: String,
    pub data: Option<Value>,
}

impl Event {
    /// Reads an activity-log JSON object (`type` is the event type). `None` when it has no string `type`.
    pub fn from_value(value: &Value) -> Option<Event> {
        let event_type = value.get("type")?.as_str()?.to_string();
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Event {
            t: text("t").unwrap_or_default(),
            event_type,
            server: text("server"),
            level: text("level").unwrap_or_else(|| "info".to_string()),
            message: text("message").unwrap_or_default(),
            data: value.get("data").filter(|d| !d.is_null()).cloned(),
        })
    }

    /// The activity-log JSON object for this event (`t`, `type`, `server`, `level`, `message`, and `data` when present).
    pub fn to_value(&self) -> Value {
        let mut value = json!({
            "t": self.t,
            "type": self.event_type,
            "server": self.server,
            "level": self.level,
            "message": self.message,
        });
        if let Some(data) = &self.data {
            value["data"] = data.clone();
        }
        value
    }
}

/// The time in milliseconds since the Unix epoch. A fake clock stands in for it in tests.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// The real clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0)
    }
}

/// `Date.prototype.toISOString` for a millisecond time: `2023-11-14T22:13:20.123Z`.
pub fn iso_time(ms: u64) -> String {
    i64::try_from(ms)
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// What one channel did: sent, not set up, or failed with a message (which never has a URL in it).
#[derive(Clone, Debug, PartialEq)]
pub enum Channel {
    Sent,
    Skipped,
    Failed(String),
}

impl Channel {
    /// Node's shape: `{ "ok": true }`, `{ "skipped": true }` or `{ "ok": false, "error": "..." }`.
    pub fn to_value(&self) -> Value {
        match self {
            Channel::Sent => json!({ "ok": true }),
            Channel::Skipped => json!({ "skipped": true }),
            Channel::Failed(error) => json!({ "ok": false, "error": error }),
        }
    }
}

struct Delivery {
    webhook: Channel,
    email: Channel,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The throttle key: type, server and destination (two destinations behind at once are two warnings).
fn throttle_key(event: &Event) -> String {
    let destination = match event.data.as_ref().and_then(|d| d.get("destination")) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    format!(
        "{}|{}|{}",
        event.event_type,
        event.server.as_deref().unwrap_or(""),
        destination
    )
}

/// Sends notifications for activity events, and tests them.
pub struct Notifier {
    settings: Arc<dyn SettingsSource>,
    poster: Arc<Poster>,
    clock: Arc<dyn Clock>,
    recent: Mutex<HashMap<String, u64>>,
}

impl Notifier {
    pub fn new(
        settings: Arc<dyn SettingsSource>,
        poster: Arc<Poster>,
        clock: Arc<dyn Clock>,
    ) -> Notifier {
        Notifier {
            settings,
            poster,
            clock,
            recent: Mutex::new(HashMap::new()),
        }
    }

    /// Node's `handleEvent`: sends an event that is wanted and not throttled, to the webhook and by email, at the same
    /// time. Returns whether it was sent (`false` when it was not wanted or was throttled). Failures are logged, not returned.
    pub async fn handle_event(&self, event: &Event) -> bool {
        let settings = self.settings.load();
        if !wants(&settings, &event.event_type) {
            return false;
        }
        let key = throttle_key(event);
        let now = self.clock.now_ms();
        {
            let mut recent = lock(&self.recent);
            if let Some(last) = recent.get(&key) {
                if now.saturating_sub(*last) < THROTTLE_MS {
                    return false;
                }
            }
            recent.insert(key, now);
        }
        let title = match event.server.as_deref().filter(|s| !s.is_empty()) {
            Some(server) => format!("GodlyPanel: {server}"),
            None => "GodlyPanel".to_string(),
        };
        self.deliver(&settings, &title, &event.message, Some(event))
            .await;
        true
    }

    /// Node's `sendTest()`: a test through every channel that is set up. The desktop channel is always `skipped` here.
    pub async fn send_test(&self) -> Value {
        let settings = self.settings.load();
        let delivery = self
            .deliver(
                &settings,
                "GodlyPanel test",
                "If you can read this, notifications from GodlyPanel are working.",
                None,
            )
            .await;
        json!({
            "desktop": Channel::Skipped.to_value(),
            "webhook": delivery.webhook.to_value(),
            "email": delivery.email.to_value(),
        })
    }

    async fn deliver(
        &self,
        settings: &Settings,
        title: &str,
        body: &str,
        event: Option<&Event>,
    ) -> Delivery {
        let (webhook, email) = tokio::join!(
            self.to_webhook(settings, title, body, event),
            to_email(settings, title, body),
        );
        for (name, channel) in [("webhook", &webhook), ("email", &email)] {
            if let Channel::Failed(error) = channel {
                tracing::warn!("[notify] {name} failed: {error}");
            }
        }
        Delivery { webhook, email }
    }

    async fn to_webhook(
        &self,
        settings: &Settings,
        title: &str,
        body: &str,
        event: Option<&Event>,
    ) -> Channel {
        let url = &settings.alert_webhook_url;
        if url.is_empty() {
            return Channel::Skipped;
        }
        // One payload that Discord (`content`), Slack and compatible tools (`text`), and anything that wants the raw facts can read.
        let payload = json!({
            "content": format!("**{title}**\n{body}"),
            "text": format!("{title}: {body}"),
            "event": event.map_or("test", |e| e.event_type.as_str()),
            "server": event.and_then(|e| e.server.clone()),
            "level": event.map_or("info", |e| e.level.as_str()),
            "time": event.map_or_else(|| iso_time(self.clock.now_ms()), |e| e.t.clone()),
        });
        match self.poster.post_json_retrying(url, &payload).await {
            Ok(()) => Channel::Sent,
            Err(e) => Channel::Failed(e.to_string()),
        }
    }
}

async fn to_email(settings: &Settings, title: &str, body: &str) -> Channel {
    let email = &settings.email;
    if !email.enabled || email.host.is_empty() || email.to.is_empty() {
        return Channel::Skipped;
    }
    match email::send_mail(settings, title, body).await {
        Ok(()) => Channel::Sent,
        Err(error) => Channel::Failed(error),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::email::testing::{captured, fake_smtp, Script};
    use crate::settings::Email;
    use crate::webhook::testing::{fake_http, requests, FixedSettings};

    const T0: u64 = 1_700_000_000_000;

    struct FakeClock(AtomicU64);

    impl FakeClock {
        fn at(ms: u64) -> Arc<FakeClock> {
            Arc::new(FakeClock(AtomicU64::new(ms)))
        }

        fn advance(&self, ms: u64) {
            self.0.fetch_add(ms, Ordering::SeqCst);
        }
    }

    impl Clock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn event(event_type: &str, server: Option<&str>) -> Event {
        Event {
            t: "2026-11-19T10:00:00.000Z".into(),
            event_type: event_type.into(),
            server: server.map(str::to_string),
            level: "warn".into(),
            message: "went down".into(),
            data: None,
        }
    }

    fn notifier(settings: Arc<FixedSettings>, clock: Arc<FakeClock>) -> Notifier {
        Notifier::new(settings, Arc::new(Poster::new().unwrap()), clock)
    }

    #[test]
    fn there_are_seventeen_labelled_events_as_in_node() {
        assert_eq!(EVENT_LABELS.len(), 17);
        assert_eq!(EVENT_LABELS[0].0, "server.crashed");
        assert_eq!(EVENT_LABELS[16].0, "update.failed");
        assert_eq!(
            event_label("update.failed"),
            Some("A server didn't come back after a game update")
        );
        assert_eq!(
            event_label("server.restarted.auto"),
            Some("A server was restarted automatically")
        );
        assert_eq!(event_label("auth.failed"), None);
    }

    #[test]
    fn events_are_wanted_when_listed_or_when_the_destination_rule_applies() {
        let mut s = Settings::default();
        assert!(wants(&s, "server.crashed"));
        assert!(
            !wants(&s, "server.restarted.auto"),
            "not in the default list"
        );
        assert!(wants(&s, "backup.destination_stale"), "24 hours by default");
        assert!(wants(&s, "backup.destination_recovered"));
        s.destination_stale_hours = 0.0;
        assert!(
            !wants(&s, "backup.destination_stale"),
            "switched off with 0"
        );
        s.events = vec!["disk.low".into()];
        assert!(!wants(&s, "server.crashed"));
        assert!(wants(&s, "disk.low"));
    }

    #[test]
    fn an_event_round_trips_through_the_activity_json() {
        let json = json!({
            "t": "2026-11-19T10:00:00.000Z", "type": "backup.failed", "server": "Fake",
            "level": "error", "message": "Backup failed", "data": { "destination": "Shelf" }
        });
        let parsed = Event::from_value(&json).unwrap();
        assert_eq!(parsed.event_type, "backup.failed");
        assert_eq!(parsed.server.as_deref(), Some("Fake"));
        assert_eq!(parsed.data, Some(json!({ "destination": "Shelf" })));
        assert_eq!(parsed.to_value(), json);
    }

    #[test]
    fn an_event_without_a_type_is_not_an_event_and_data_is_left_out_when_absent() {
        assert_eq!(Event::from_value(&json!({ "message": "no type" })), None);
        assert_eq!(Event::from_value(&json!("string")), None);
        let parsed = Event::from_value(&json!({ "t": "t", "type": "disk.low", "server": null, "level": "warn", "message": "m" })).unwrap();
        assert_eq!(parsed.server, None);
        assert_eq!(parsed.data, None);
        assert!(parsed.to_value().get("data").is_none());
    }

    #[test]
    fn iso_time_is_javascript_to_iso_string() {
        assert_eq!(iso_time(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn the_throttle_key_is_type_server_and_destination() {
        assert_eq!(
            throttle_key(&event("disk.low", Some("Fake"))),
            "disk.low|Fake|"
        );
        assert_eq!(throttle_key(&event("disk.low", None)), "disk.low||");
        let mut with_destination = event("backup.destination_stale", None);
        with_destination.data = Some(json!({ "destination": "Shelf" }));
        assert_eq!(
            throttle_key(&with_destination),
            "backup.destination_stale||Shelf"
        );
    }

    #[tokio::test]
    async fn an_event_is_posted_with_the_alert_payload() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let n = notifier(settings, FakeClock::at(T0));
        assert!(n.handle_event(&event("server.crashed", Some("Fake"))).await);
        let got = requests(&seen);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].method, "POST");
        assert_eq!(got[0].target, "/alert");
        assert_eq!(
            got[0].json(),
            json!({
                "content": "**GodlyPanel: Fake**\nwent down",
                "text": "GodlyPanel: Fake: went down",
                "event": "server.crashed",
                "server": "Fake",
                "level": "warn",
                "time": "2026-11-19T10:00:00.000Z"
            })
        );
    }

    #[tokio::test]
    async fn an_event_with_no_server_has_the_plain_title() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let n = notifier(settings, FakeClock::at(T0));
        n.handle_event(&event("disk.low", None)).await;
        let body = requests(&seen)[0].json();
        assert_eq!(body["content"], "**GodlyPanel**\nwent down");
        assert_eq!(body["server"], Value::Null);
    }

    #[tokio::test]
    async fn an_event_that_is_not_wanted_is_not_sent_and_does_not_start_a_throttle() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let clock = FakeClock::at(T0);
        let n = notifier(settings.clone(), clock.clone());
        assert!(
            !n.handle_event(&event("server.restarted.auto", Some("Fake")))
                .await
        );
        settings.set(|s| s.events.push("server.restarted.auto".into()));
        assert!(
            n.handle_event(&event("server.restarted.auto", Some("Fake")))
                .await,
            "not throttled by the earlier, unwanted one"
        );
        assert_eq!(requests(&seen).len(), 1);
    }

    #[tokio::test]
    async fn the_same_type_server_and_destination_are_throttled_for_ten_minutes() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let clock = FakeClock::at(T0);
        let n = notifier(settings, clock.clone());
        assert!(n.handle_event(&event("server.crashed", Some("Fake"))).await);
        clock.advance(THROTTLE_MS - 1);
        assert!(
            !n.handle_event(&event("server.crashed", Some("Fake"))).await,
            "one millisecond short of ten minutes"
        );
        clock.advance(1);
        assert!(
            n.handle_event(&event("server.crashed", Some("Fake"))).await,
            "exactly ten minutes later it goes again"
        );
        assert_eq!(requests(&seen).len(), 2);
    }

    #[tokio::test]
    async fn the_throttle_is_per_server() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let n = notifier(settings, FakeClock::at(T0));
        assert!(n.handle_event(&event("server.crashed", Some("One"))).await);
        assert!(n.handle_event(&event("server.crashed", Some("Two"))).await);
        assert!(!n.handle_event(&event("server.crashed", Some("One"))).await);
        assert_eq!(requests(&seen).len(), 2);
    }

    #[tokio::test]
    async fn the_throttle_is_per_destination() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let n = notifier(settings, FakeClock::at(T0));
        let mut shelf = event("backup.destination_stale", None);
        shelf.data = Some(json!({ "destination": "Shelf" }));
        let mut cellar = event("backup.destination_stale", None);
        cellar.data = Some(json!({ "destination": "Cellar" }));
        assert!(n.handle_event(&shelf).await);
        assert!(
            n.handle_event(&cellar).await,
            "a second destination behind at once is a second warning"
        );
        assert!(!n.handle_event(&shelf).await);
        assert_eq!(requests(&seen).len(), 2);
    }

    #[tokio::test]
    async fn a_destination_warning_is_sent_when_it_is_not_in_the_list() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let n = notifier(settings.clone(), FakeClock::at(T0));
        assert!(
            n.handle_event(&event("backup.destination_recovered", None))
                .await
        );
        settings.set(|s| s.destination_stale_hours = 0.0);
        assert!(
            !n.handle_event(&event("backup.destination_stale", None))
                .await
        );
        assert_eq!(requests(&seen).len(), 1);
    }

    #[tokio::test]
    async fn with_no_webhook_set_nothing_is_posted_and_the_event_still_counts_as_routed() {
        let settings = FixedSettings::new(|_| {});
        let n = notifier(settings, FakeClock::at(T0));
        assert!(n.handle_event(&event("server.crashed", None)).await);
    }

    #[tokio::test]
    async fn a_failing_webhook_is_logged_and_the_email_still_goes() {
        let (base, _) = fake_http(|_| (500, "boom".into())).await;
        let (port, mail) = fake_smtp(Script::default()).await;
        let settings = FixedSettings::new(move |s| {
            s.alert_webhook_url = format!("{base}/alert");
            s.email = Email {
                enabled: true,
                host: "127.0.0.1".into(),
                port,
                secure: false,
                from: "panel@example.test".into(),
                to: "admin@example.test".into(),
                user: String::new(),
            };
        });
        let n = notifier(settings, FakeClock::at(T0));
        assert!(n.handle_event(&event("server.crashed", Some("Fake"))).await);
        let got = captured(&mail);
        assert!(
            got.data.contains("Subject: GodlyPanel: Fake"),
            "{}",
            got.data
        );
        assert!(got.data.contains("went down"), "{}", got.data);
    }

    #[tokio::test]
    async fn a_429_on_the_alert_webhook_is_retried_once() {
        let count = AtomicU64::new(0);
        let (base, seen) = fake_http(move |_| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                (429, r#"{"retry_after": 0.1}"#.into())
            } else {
                (200, "ok".into())
            }
        })
        .await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let n = notifier(settings, FakeClock::at(T0));
        n.handle_event(&event("server.crashed", Some("Fake"))).await;
        assert_eq!(requests(&seen).len(), 2);
    }

    #[tokio::test]
    async fn send_test_reports_each_channel_in_nodes_shape() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let settings = FixedSettings::new(move |s| s.alert_webhook_url = format!("{base}/alert"));
        let n = notifier(settings, FakeClock::at(T0));
        let result = n.send_test().await;
        assert_eq!(result["desktop"], json!({ "skipped": true }));
        assert_eq!(result["webhook"], json!({ "ok": true }));
        assert_eq!(
            result["email"],
            json!({ "skipped": true }),
            "email is not set up"
        );
        let got = requests(&seen);
        assert_eq!(got.len(), 1);
        let body = got[0].json();
        assert!(body["content"]
            .as_str()
            .unwrap()
            .contains("notifications from GodlyPanel are working"));
        assert_eq!(
            body["text"],
            "GodlyPanel test: If you can read this, notifications from GodlyPanel are working."
        );
        assert_eq!(body["event"], "test");
        assert_eq!(body["server"], Value::Null);
        assert_eq!(body["level"], "info");
        assert_eq!(
            body["time"], "2023-11-14T22:13:20.000Z",
            "the fake clock's time"
        );
    }

    #[tokio::test]
    async fn send_test_reports_a_failing_channel_and_the_others_still_work() {
        let (base, _) = fake_http(|_| (500, "boom".into())).await;
        let (port, mail) = fake_smtp(Script::default()).await;
        let settings = FixedSettings::new(move |s| {
            s.alert_webhook_url = format!("{base}/alert");
            s.email.enabled = true;
            s.email.host = "127.0.0.1".into();
            s.email.port = port;
            s.email.to = "admin@example.test".into();
        });
        let n = notifier(settings, FakeClock::at(T0));
        let result = n.send_test().await;
        assert_eq!(
            result["webhook"],
            json!({ "ok": false, "error": "the webhook answered 500" })
        );
        assert_eq!(result["email"], json!({ "ok": true }));
        assert!(captured(&mail).data.contains("Subject: GodlyPanel test"));
    }

    #[tokio::test]
    async fn send_test_reports_a_refused_connection_for_email() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let settings = FixedSettings::new(move |s| {
            s.email.enabled = true;
            s.email.host = "127.0.0.1".into();
            s.email.port = port;
            s.email.to = "admin@example.test".into();
        });
        let n = notifier(settings, FakeClock::at(T0));
        let result = n.send_test().await;
        assert_eq!(result["email"]["ok"], false);
        assert!(result["email"]["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty()));
    }

    #[tokio::test]
    async fn email_needs_enabled_a_host_and_a_recipient_or_it_is_skipped() {
        let settings = FixedSettings::new(|s| {
            s.email.enabled = true;
            s.email.host = "127.0.0.1".into();
        });
        let n = notifier(settings.clone(), FakeClock::at(T0));
        assert_eq!(
            n.send_test().await["email"],
            json!({ "skipped": true }),
            "no recipient"
        );
        settings.set(|s| {
            s.email.host.clear();
            s.email.to = "admin@example.test".into();
        });
        assert_eq!(
            n.send_test().await["email"],
            json!({ "skipped": true }),
            "no host"
        );
        settings.set(|s| {
            s.email.host = "127.0.0.1".into();
            s.email.enabled = false;
        });
        assert_eq!(
            n.send_test().await["email"],
            json!({ "skipped": true }),
            "switched off"
        );
    }
}
