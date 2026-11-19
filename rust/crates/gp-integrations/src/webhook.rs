//! Webhook posting and the Discord status message (Node's `discordService.js`).
//!
//! The Node side used `fetch` with a 10 s abort. A 429 is answered with `retry_after` (seconds, a float); the audit feed
//! requeues on it, and every other webhook here retries once after it (ADR-015, a fix over Node). Error text never
//! contains the URL: a webhook URL is a secret.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reqwest::Method;
use serde_json::{json, Value};

use crate::settings::SettingsSource;

const TIMEOUT: Duration = Duration::from_secs(10);
/// Node's default when a 429 carries no usable `retry_after` (audit feed: `retry_after ?? 2`).
const DEFAULT_RETRY_AFTER_SECS: f64 = 2.0;
const MIN_WAIT_MS: f64 = 1_000.0;
const MAX_WAIT_MS: f64 = 30_000.0;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why a post did not go through. Never contains the URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostError {
    /// The server answered 429; wait this long before trying again (1 000 to 30 000 ms).
    RateLimited { wait_ms: u64 },
    /// The server answered with this non-success status.
    Status(u16),
    /// The request never got an answer (refused, timed out, bad URL). The text has no URL in it.
    Unreachable(String),
}

impl std::fmt::Display for PostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PostError::RateLimited { .. } => write!(f, "the webhook answered 429"),
            PostError::Status(code) => write!(f, "the webhook answered {code}"),
            PostError::Unreachable(why) => write!(f, "the webhook could not be reached: {why}"),
        }
    }
}

impl std::error::Error for PostError {}

/// A server's answer that was not a 429: its status and its body parsed as JSON (`Null` when it is not JSON).
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

impl Reply {
    /// Node's `res.ok`: a 2xx status.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Reads a 429's `retry_after` (seconds; a number or a numeric string, as Node's `Number()` takes) into a wait in
/// milliseconds: floored at 1 000, capped at 30 000. Missing or not a number: 2 s.
fn retry_wait_ms(body: &str) -> u64 {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let secs = match &value["retry_after"] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
    .unwrap_or(DEFAULT_RETRY_AFTER_SECS);
    (secs * 1_000.0).clamp(MIN_WAIT_MS, MAX_WAIT_MS) as u64
}

/// Posts JSON to webhooks: one shared client, 10 s timeout, no proxy (Node's `fetch` does not use one either).
pub struct Poster {
    client: reqwest::Client,
}

impl Poster {
    pub fn new() -> Result<Poster, reqwest::Error> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .no_proxy()
            .build()?;
        Ok(Poster { client })
    }

    /// One attempt. A 429 is `Err(RateLimited)`; any other status is an `Ok(Reply)` for the caller to judge.
    pub async fn send_json(
        &self,
        method: Method,
        url: &str,
        body: &Value,
    ) -> Result<Reply, PostError> {
        let response = self
            .client
            .request(method, url)
            .json(body)
            .send()
            .await
            .map_err(|e| PostError::Unreachable(e.without_url().to_string()))?;
        let status = response.status().as_u16();
        let text = response
            .text()
            .await
            .map_err(|e| PostError::Unreachable(e.without_url().to_string()))?;
        if status == 429 {
            return Err(PostError::RateLimited {
                wait_ms: retry_wait_ms(&text),
            });
        }
        Ok(Reply {
            status,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
        })
    }

    /// Like `send_json`, but after a 429 waits what the server asked (at most 30 s) and tries once more.
    pub async fn send_json_retrying(
        &self,
        method: Method,
        url: &str,
        body: &Value,
    ) -> Result<Reply, PostError> {
        match self.send_json(method.clone(), url, body).await {
            Err(PostError::RateLimited { wait_ms }) => {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                self.send_json(method, url, body).await
            }
            other => other,
        }
    }

    /// POST once; anything but a 2xx is an error.
    pub async fn post_json(&self, url: &str, body: &Value) -> Result<(), PostError> {
        check(self.send_json(Method::POST, url, body).await?)
    }

    /// POST, retrying once after a 429.
    pub async fn post_json_retrying(&self, url: &str, body: &Value) -> Result<(), PostError> {
        check(self.send_json_retrying(Method::POST, url, body).await?)
    }
}

fn check(reply: Reply) -> Result<(), PostError> {
    if reply.ok() {
        Ok(())
    } else {
        Err(PostError::Status(reply.status))
    }
}

/// The one Discord status message, edited in place (`PATCH {url}/messages/{id}`), posted fresh with `?wait=true`
/// when there is none or its id is gone (404). The id is kept in a JSON file `{ "id": "..." }`.
///
/// Both channels act only when `discord.enabled` is on and the URL is set: a saved webhook alone posts nothing.
pub struct StatusMessage {
    settings: Arc<dyn SettingsSource>,
    poster: Arc<Poster>,
    id_file: PathBuf,
    last_id: Mutex<Option<String>>,
    warned_off: AtomicBool,
}

impl StatusMessage {
    /// Loads the remembered id from `id_file` (a missing or unreadable file means none).
    pub fn new(
        settings: Arc<dyn SettingsSource>,
        poster: Arc<Poster>,
        id_file: PathBuf,
    ) -> StatusMessage {
        let last_id = load_id(&id_file);
        StatusMessage {
            settings,
            poster,
            id_file,
            last_id: Mutex::new(last_id),
            warned_off: AtomicBool::new(false),
        }
    }

    /// Node's `discordEnabled()`: status posting would go somewhere.
    pub fn enabled(&self) -> bool {
        status_url(&self.settings.load()).is_some()
    }

    /// The id of the message currently being edited, if any.
    pub fn message_id(&self) -> Option<String> {
        lock(&self.last_id).clone()
    }

    /// Node's `sendDiscordAlert(message)`. `Ok(())` when status posting is off.
    pub async fn send(&self, message: &str) -> Result<(), PostError> {
        let settings = self.settings.load();
        let Some(url) = status_url(&settings) else {
            if !self.warned_off.swap(true, Ordering::Relaxed) {
                tracing::info!("[discord] Status posting is off; enable it in settings to use it.");
            }
            return Ok(());
        };
        let Some(id) = self.message_id() else {
            return self.send_fresh(&url, message).await;
        };
        let target = format!("{url}/messages/{id}");
        let reply = self
            .poster
            .send_json_retrying(Method::PATCH, &target, &json!({ "content": message }))
            .await?;
        if reply.status == 404 {
            // Deleted in Discord: forget the id and post a new message.
            *lock(&self.last_id) = None;
            return self.send_fresh(&url, message).await;
        }
        check(reply)
    }

    async fn send_fresh(&self, url: &str, message: &str) -> Result<(), PostError> {
        let reply = self
            .poster
            .send_json_retrying(
                Method::POST,
                &format!("{url}?wait=true"),
                &json!({ "content": message }),
            )
            .await?;
        if !reply.ok() {
            return Err(PostError::Status(reply.status));
        }
        let id = reply
            .body
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string);
        *lock(&self.last_id) = id.clone();
        self.save_id(id.as_deref());
        Ok(())
    }

    fn save_id(&self, id: Option<&str>) {
        if let Err(e) = std::fs::write(&self.id_file, json!({ "id": id }).to_string()) {
            tracing::warn!("[discord] Could not remember the status message: {e}");
        }
    }

    /// Node's `sendUpdateAlert(message)`: a standalone POST to the update channel, never an edit. `Ok(())` when off.
    pub async fn send_update_alert(&self, message: &str) -> Result<(), PostError> {
        let settings = self.settings.load();
        match update_url(&settings) {
            Some(url) => {
                self.poster
                    .post_json_retrying(&url, &json!({ "content": message }))
                    .await
            }
            None => Ok(()),
        }
    }
}

/// The status webhook, when Discord is enabled and it is set.
fn status_url(settings: &crate::settings::Settings) -> Option<String> {
    if !settings.discord_enabled || settings.discord_webhook_url.is_empty() {
        return None;
    }
    Some(settings.discord_webhook_url.clone())
}

/// The update-alert webhook, when Discord is enabled and it is set.
fn update_url(settings: &crate::settings::Settings) -> Option<String> {
    if !settings.discord_enabled || settings.discord_update_webhook_url.is_empty() {
        return None;
    }
    Some(settings.discord_update_webhook_url.clone())
}

fn load_id(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
pub(crate) mod testing {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::Router;

    use crate::settings::{Settings, SettingsSource};

    /// Settings a test can change between calls.
    pub(crate) struct FixedSettings(Mutex<Settings>);

    impl FixedSettings {
        pub(crate) fn new(change: impl FnOnce(&mut Settings)) -> Arc<FixedSettings> {
            let mut settings = Settings::default();
            change(&mut settings);
            Arc::new(FixedSettings(Mutex::new(settings)))
        }

        pub(crate) fn set(&self, change: impl FnOnce(&mut Settings)) {
            change(&mut lock(&self.0));
        }
    }

    impl SettingsSource for FixedSettings {
        fn load(&self) -> Settings {
            lock(&self.0).clone()
        }
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One request the fake HTTP server received.
    #[derive(Clone, Debug)]
    pub(crate) struct Seen {
        pub method: String,
        /// Path and query, e.g. `/hook/messages/1?wait=true`.
        pub target: String,
        pub body: String,
    }

    impl Seen {
        pub(crate) fn json(&self) -> serde_json::Value {
            serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
        }
    }

    pub(crate) type Requests = Arc<Mutex<Vec<Seen>>>;

    /// Starts a fake webhook server on 127.0.0.1 with a random port. `script` answers each request with a status
    /// and a body. Returns the base URL (`http://127.0.0.1:port`) and every request received.
    pub(crate) async fn fake_http<F>(script: F) -> (String, Requests)
    where
        F: Fn(&Seen) -> (u16, String) + Send + Sync + 'static,
    {
        let seen: Requests = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(script);
        let app = {
            let seen = seen.clone();
            Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
                let seen = seen.clone();
                let script = script.clone();
                async move {
                    let request = Seen {
                        method: method.to_string(),
                        target: uri
                            .path_and_query()
                            .map_or_else(String::new, |p| p.to_string()),
                        body: String::from_utf8_lossy(&body).into_owned(),
                    };
                    let (code, text) = (*script)(&request);
                    lock(&seen).push(request);
                    (
                        StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                        text,
                    )
                }
            })
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), seen)
    }

    pub(crate) fn requests(seen: &Requests) -> Vec<Seen> {
        lock(seen).clone()
    }

    /// A port nothing listens on (bound, then released).
    pub(crate) async fn closed_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::json;
    use tempfile::TempDir;

    use super::testing::{closed_port, fake_http, requests, FixedSettings};
    use super::*;

    fn poster() -> Arc<Poster> {
        Arc::new(Poster::new().unwrap())
    }

    fn id_file(dir: &TempDir) -> PathBuf {
        dir.path().join("discord-message.json")
    }

    fn discord_on(url: &str) -> Arc<FixedSettings> {
        let url = url.to_string();
        FixedSettings::new(move |s| {
            s.discord_enabled = true;
            s.discord_webhook_url = url.clone();
        })
    }

    #[test]
    fn retry_wait_is_floored_capped_and_defaults_to_two_seconds() {
        assert_eq!(retry_wait_ms(r#"{"retry_after": 2.5}"#), 2_500);
        assert_eq!(retry_wait_ms(r#"{"retry_after": 0.1}"#), 1_000);
        assert_eq!(retry_wait_ms(r#"{"retry_after": 999}"#), 30_000);
        assert_eq!(retry_wait_ms(r#"{"retry_after": "3"}"#), 3_000);
        assert_eq!(retry_wait_ms(r#"{"retry_after": null}"#), 2_000);
        assert_eq!(retry_wait_ms(r#"{"retry_after": "soon"}"#), 2_000);
        assert_eq!(retry_wait_ms(r#"{}"#), 2_000);
        assert_eq!(retry_wait_ms("not json"), 2_000);
        assert_eq!(retry_wait_ms(""), 2_000);
    }

    #[test]
    fn post_error_text_never_has_the_url() {
        let text = PostError::Unreachable("connection refused".into()).to_string();
        assert!(!text.contains("http"));
        assert_eq!(
            PostError::Status(500).to_string(),
            "the webhook answered 500"
        );
        assert_eq!(
            PostError::RateLimited { wait_ms: 1_000 }.to_string(),
            "the webhook answered 429"
        );
    }

    #[test]
    fn load_id_reads_only_a_non_empty_string_id() {
        let dir = TempDir::new().unwrap();
        let file = id_file(&dir);
        assert_eq!(load_id(&file), None, "missing file");
        std::fs::write(&file, r#"{"id": "123"}"#).unwrap();
        assert_eq!(load_id(&file).as_deref(), Some("123"));
        std::fs::write(&file, r#"{"id": ""}"#).unwrap();
        assert_eq!(
            load_id(&file),
            None,
            "empty id is none, as Node's `|| null`"
        );
        std::fs::write(&file, r#"{"id": null}"#).unwrap();
        assert_eq!(load_id(&file), None);
        std::fs::write(&file, "garbage").unwrap();
        assert_eq!(load_id(&file), None, "unreadable file is none");
    }

    #[tokio::test]
    async fn post_json_sends_the_body_as_json() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        poster()
            .post_json(&format!("{base}/hook"), &json!({ "content": "hi" }))
            .await
            .unwrap();
        let got = requests(&seen);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].method, "POST");
        assert_eq!(got[0].target, "/hook");
        assert_eq!(got[0].json(), json!({ "content": "hi" }));
    }

    #[tokio::test]
    async fn post_json_error_on_a_non_success_status() {
        let (base, _) = fake_http(|_| (500, "no".into())).await;
        let err = poster()
            .post_json(&format!("{base}/hook"), &json!({}))
            .await
            .unwrap_err();
        assert_eq!(err, PostError::Status(500));
        assert!(!err.to_string().contains(&base));
    }

    #[tokio::test]
    async fn post_json_accepts_any_2xx() {
        let (base, _) = fake_http(|_| (204, String::new())).await;
        poster()
            .post_json(&format!("{base}/hook"), &json!({}))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_429_gives_the_wait_the_server_asked_for() {
        let (base, _) = fake_http(|_| (429, r#"{"retry_after": 4}"#.into())).await;
        let err = poster()
            .post_json(&format!("{base}/hook"), &json!({}))
            .await
            .unwrap_err();
        assert_eq!(err, PostError::RateLimited { wait_ms: 4_000 });
    }

    #[tokio::test]
    async fn a_429_without_a_usable_body_waits_two_seconds() {
        let (base, _) = fake_http(|_| (429, "<html>slow down</html>".into())).await;
        let err = poster()
            .post_json(&format!("{base}/hook"), &json!({}))
            .await
            .unwrap_err();
        assert_eq!(err, PostError::RateLimited { wait_ms: 2_000 });
    }

    #[tokio::test]
    async fn an_unreachable_webhook_error_has_no_url_in_it() {
        let port = closed_port().await;
        let url = format!("http://127.0.0.1:{port}/secret-token-path");
        let err = poster().post_json(&url, &json!({})).await.unwrap_err();
        assert!(matches!(err, PostError::Unreachable(_)), "{err:?}");
        assert!(!err.to_string().contains("secret-token-path"), "{err}");
    }

    /// A script that answers 429 to the first `limited` requests and 200 after that.
    fn limited_then_ok(
        limited: usize,
    ) -> impl Fn(&testing::Seen) -> (u16, String) + Send + Sync + 'static {
        let count = std::sync::atomic::AtomicUsize::new(0);
        move |_| {
            let n = count.fetch_add(1, Ordering::SeqCst);
            if n < limited {
                (429, r#"{"retry_after": 0.1}"#.into())
            } else {
                (200, "{}".into())
            }
        }
    }

    #[tokio::test]
    async fn retrying_waits_once_after_a_429_and_then_succeeds() {
        let (base, seen) = fake_http(limited_then_ok(1)).await;
        // The first request answers 429; the retry gets 200. A 429 costs at least the one-second floor.
        let started = std::time::Instant::now();
        poster()
            .post_json_retrying(&format!("{base}/hook"), &json!({ "n": 1 }))
            .await
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(1_000));
        assert_eq!(requests(&seen).len(), 2);
    }

    #[tokio::test]
    async fn retrying_gives_up_after_the_second_429() {
        let (base, seen) = fake_http(|_| (429, r#"{"retry_after": 0.1}"#.into())).await;
        let err = poster()
            .post_json_retrying(&format!("{base}/hook"), &json!({}))
            .await
            .unwrap_err();
        assert_eq!(err, PostError::RateLimited { wait_ms: 1_000 });
        assert_eq!(requests(&seen).len(), 2, "one retry, not more");
    }

    #[tokio::test]
    async fn status_message_is_posted_fresh_with_wait_when_there_is_no_id() {
        let (base, seen) = fake_http(|_| (200, r#"{"id": "555"}"#.into())).await;
        let dir = TempDir::new().unwrap();
        let status =
            StatusMessage::new(discord_on(&format!("{base}/hook")), poster(), id_file(&dir));
        status.send("all good").await.unwrap();
        let got = requests(&seen);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].method, "POST");
        assert_eq!(got[0].target, "/hook?wait=true");
        assert_eq!(got[0].json(), json!({ "content": "all good" }));
        assert_eq!(status.message_id().as_deref(), Some("555"));
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(id_file(&dir)).unwrap()).unwrap();
        assert_eq!(saved, json!({ "id": "555" }));
    }

    #[tokio::test]
    async fn status_message_is_edited_in_place_once_it_has_an_id() {
        let (base, seen) = fake_http(|_| (200, "{}".into())).await;
        let dir = TempDir::new().unwrap();
        std::fs::write(id_file(&dir), r#"{"id": "777"}"#).unwrap();
        let status =
            StatusMessage::new(discord_on(&format!("{base}/hook")), poster(), id_file(&dir));
        assert_eq!(
            status.message_id().as_deref(),
            Some("777"),
            "the saved id is loaded at start"
        );
        status.send("updated").await.unwrap();
        let got = requests(&seen);
        assert_eq!(got.len(), 1, "edited, not re-posted");
        assert_eq!(got[0].method, "PATCH");
        assert_eq!(got[0].target, "/hook/messages/777");
        assert_eq!(got[0].json(), json!({ "content": "updated" }));
    }

    #[tokio::test]
    async fn a_404_on_edit_forgets_the_id_and_posts_a_fresh_message() {
        let (base, seen) = fake_http(|req| {
            if req.method == "PATCH" {
                (404, r#"{"message": "Unknown Message"}"#.into())
            } else {
                (200, r#"{"id": "999"}"#.into())
            }
        })
        .await;
        let dir = TempDir::new().unwrap();
        std::fs::write(id_file(&dir), r#"{"id": "gone"}"#).unwrap();
        let status =
            StatusMessage::new(discord_on(&format!("{base}/hook")), poster(), id_file(&dir));
        status.send("again").await.unwrap();
        let got = requests(&seen);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].target, "/hook/messages/gone");
        assert_eq!(got[1].method, "POST");
        assert_eq!(got[1].target, "/hook?wait=true");
        assert_eq!(status.message_id().as_deref(), Some("999"));
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(id_file(&dir)).unwrap()).unwrap();
        assert_eq!(saved, json!({ "id": "999" }));
    }

    #[tokio::test]
    async fn a_failed_fresh_post_keeps_the_saved_file_untouched() {
        let (base, _) = fake_http(|_| (500, "boom".into())).await;
        let dir = TempDir::new().unwrap();
        let status =
            StatusMessage::new(discord_on(&format!("{base}/hook")), poster(), id_file(&dir));
        let err = status.send("x").await.unwrap_err();
        assert_eq!(err, PostError::Status(500));
        assert_eq!(status.message_id(), None);
        assert!(!id_file(&dir).exists(), "nothing remembered");
    }

    #[tokio::test]
    async fn a_non_404_failure_on_edit_keeps_the_id() {
        let (base, seen) = fake_http(|_| (500, "boom".into())).await;
        let dir = TempDir::new().unwrap();
        std::fs::write(id_file(&dir), r#"{"id": "42"}"#).unwrap();
        let status =
            StatusMessage::new(discord_on(&format!("{base}/hook")), poster(), id_file(&dir));
        assert!(status.send("x").await.is_err());
        assert_eq!(status.message_id().as_deref(), Some("42"));
        assert_eq!(requests(&seen).len(), 1, "no fresh post after a 500");
    }

    #[tokio::test]
    async fn status_does_nothing_when_discord_is_off_even_with_a_url() {
        let (base, seen) = fake_http(|_| (200, "{}".into())).await;
        let dir = TempDir::new().unwrap();
        let settings = FixedSettings::new(|s| s.discord_webhook_url = format!("{base}/hook"));
        let status = StatusMessage::new(settings, poster(), id_file(&dir));
        assert!(!status.enabled());
        status.send("x").await.unwrap();
        assert!(requests(&seen).is_empty());
        assert!(!id_file(&dir).exists());
    }

    #[tokio::test]
    async fn status_does_nothing_when_discord_is_on_but_no_url_is_set() {
        let dir = TempDir::new().unwrap();
        let settings = FixedSettings::new(|s| s.discord_enabled = true);
        let status = StatusMessage::new(settings, poster(), id_file(&dir));
        assert!(!status.enabled());
        status.send("x").await.unwrap();
    }

    #[tokio::test]
    async fn status_waits_out_a_429_then_retries_the_edit() {
        let (base, seen) = fake_http(limited_then_ok(1)).await;
        let dir = TempDir::new().unwrap();
        std::fs::write(id_file(&dir), r#"{"id": "5"}"#).unwrap();
        let status =
            StatusMessage::new(discord_on(&format!("{base}/hook")), poster(), id_file(&dir));
        status.send("first").await.unwrap();
        let got = requests(&seen);
        assert_eq!(got.len(), 2);
        assert!(got
            .iter()
            .all(|r| r.method == "PATCH" && r.target == "/hook/messages/5"));
    }

    #[tokio::test]
    async fn update_alert_is_a_plain_post_and_never_an_edit() {
        let (base, seen) = fake_http(|_| (200, "{}".into())).await;
        let dir = TempDir::new().unwrap();
        let url = format!("{base}/update");
        let settings = FixedSettings::new(move |s| {
            s.discord_enabled = true;
            s.discord_webhook_url = format!("{url}/status");
            s.discord_update_webhook_url = url.clone();
        });
        // A status message id must not turn the update into an edit.
        std::fs::write(id_file(&dir), r#"{"id": "9"}"#).unwrap();
        let status = StatusMessage::new(settings, poster(), id_file(&dir));
        status.send_update_alert("Updating now").await.unwrap();
        status.send_update_alert("Done").await.unwrap();
        let got = requests(&seen);
        assert_eq!(got.len(), 2);
        assert!(got
            .iter()
            .all(|r| r.method == "POST" && r.target == "/update"));
        assert_eq!(got[1].json(), json!({ "content": "Done" }));
    }

    #[tokio::test]
    async fn update_alert_does_nothing_when_off_or_unset() {
        let (base, seen) = fake_http(|_| (200, "{}".into())).await;
        let dir = TempDir::new().unwrap();
        let update = format!("{base}/update");
        let settings = FixedSettings::new(move |s| s.discord_update_webhook_url = update.clone());
        let status = StatusMessage::new(settings.clone(), poster(), id_file(&dir));
        status.send_update_alert("x").await.unwrap();
        settings.set(|s| {
            s.discord_enabled = true;
            s.discord_update_webhook_url.clear();
        });
        status.send_update_alert("x").await.unwrap();
        assert!(requests(&seen).is_empty());
    }

    #[tokio::test]
    async fn update_alert_failure_is_reported() {
        let (base, _) = fake_http(|_| (400, "bad".into())).await;
        let dir = TempDir::new().unwrap();
        let update = format!("{base}/update");
        let settings = FixedSettings::new(move |s| {
            s.discord_enabled = true;
            s.discord_update_webhook_url = update.clone();
        });
        let status = StatusMessage::new(settings, poster(), id_file(&dir));
        assert_eq!(
            status.send_update_alert("x").await.unwrap_err(),
            PostError::Status(400)
        );
    }
}
