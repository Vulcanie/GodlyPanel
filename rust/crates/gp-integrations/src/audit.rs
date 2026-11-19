//! The audit feed (Node's `auditFeed.js`): administrator and moderator actions, posted to a webhook as they happen.
//!
//! Events that arrive close together go out as one message: at most 20 lines and 1 900 characters, with the rest counted.
//! Discord allows only a few posts a minute to a webhook, so a 429 puts the batch back (up to 200 queued events, the oldest
//! kept) and retries after the wait the server asked for. A failed post is logged and dropped; the activity log still has
//! the events. Nothing here panics.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reqwest::Method;
use serde_json::json;

use crate::notify::Event;
use crate::settings::SettingsSource;
use crate::webhook::{PostError, Poster};

/// Node's `FLUSH_MS`: how long events are gathered before a post.
pub const FLUSH_MS: u64 = 4_000;
pub const MAX_QUEUED: usize = 200;
pub const MAX_LINES: usize = 20;
/// Discord refuses a message over 2 000 characters.
pub const MAX_CHARS: usize = 1_900;

const ICON_INFO: &str = "\u{2022}";
const ICON_WARN: &str = "\u{26A0}\u{FE0F}";
const ICON_ERROR: &str = "\u{26D4}";

/// The event types the feed carries: `auth.*`, `admin.*`, and exactly `community.staff-signin`.
pub fn is_feed_event(event_type: &str) -> bool {
    event_type.starts_with("auth.")
        || event_type.starts_with("admin.")
        || event_type == "community.staff-signin"
}

/// Node's `plain()`: a zero-width space after every `@`, so a typed name cannot ping anybody.
///
/// Node also meant to escape Markdown (`` ` * _ ~ | > ``), but its replacement string is `"$&"`, which puts the matched
/// character back unchanged. So Markdown is not escaped there either, and it is not escaped here.
pub fn plain(text: &str) -> String {
    text.replace('@', "@\u{200B}")
}

/// One line: a level icon, the time as a Discord timestamp (`<t:unix:T>`), and the message.
pub fn line(event: &Event) -> String {
    let icon = match event.level.as_str() {
        "warn" => ICON_WARN,
        "error" => ICON_ERROR,
        _ => ICON_INFO,
    };
    let when = match chrono::DateTime::parse_from_rfc3339(&event.t) {
        Ok(time) => time.timestamp().to_string(),
        // Node's Date.parse of a bad time is NaN, and it prints that.
        Err(_) => "NaN".to_string(),
    };
    format!("{icon} <t:{when}:T> {}", plain(&event.message))
}

/// The message for a batch: up to 20 lines cut to 1 900 UTF-16 units (as JavaScript counts), then a note on how many more.
pub fn build_content(batch: &[Event]) -> String {
    let shown: Vec<String> = batch.iter().take(MAX_LINES).map(line).collect();
    let mut content = shown.join("\n");
    if content.encode_utf16().count() > MAX_CHARS {
        content = format!("{}\u{2026}", truncate_utf16(&content, MAX_CHARS));
    }
    if batch.len() > MAX_LINES {
        content.push_str(&format!(
            "\n\u{2026}and {} more (see the Activity export).",
            batch.len() - MAX_LINES
        ));
    }
    content
}

/// The longest prefix of `s` that is at most `max` UTF-16 units, cut on a character boundary.
fn truncate_utf16(s: &str, max: usize) -> &str {
    let mut units = 0;
    for (index, c) in s.char_indices() {
        let next = units + c.len_utf16();
        if next > max {
            return &s[..index];
        }
        units = next;
    }
    s
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Inner {
    settings: Arc<dyn SettingsSource>,
    poster: Arc<Poster>,
    flush_every: Duration,
    queue: Mutex<VecDeque<Event>>,
    /// The scheduled flush (Node's `timer`): its generation and a handle to cancel it.
    timer: Mutex<Option<(u64, tokio::task::AbortHandle)>>,
    generation: AtomicU64,
}

/// The audit feed. Cheap to clone: clones share one queue.
#[derive(Clone)]
pub struct AuditFeed {
    inner: Arc<Inner>,
}

impl AuditFeed {
    /// A feed that flushes `flush_every` after the first event it queues (Node: `FLUSH_MS`, 4 s).
    pub fn new(
        settings: Arc<dyn SettingsSource>,
        poster: Arc<Poster>,
        flush_every: Duration,
    ) -> AuditFeed {
        AuditFeed {
            inner: Arc::new(Inner {
                settings,
                poster,
                flush_every,
                queue: Mutex::new(VecDeque::new()),
                timer: Mutex::new(None),
                generation: AtomicU64::new(0),
            }),
        }
    }

    /// Node's activity listener: queues the event when it is a feed event and an audit webhook is set, and schedules a
    /// flush. Starts a task on the current Tokio runtime; with no runtime it queues without scheduling.
    pub fn accept(&self, event: &Event) {
        if !is_feed_event(&event.event_type)
            || self.inner.settings.load().audit_webhook_url.is_empty()
        {
            return;
        }
        {
            let mut queue = lock(&self.inner.queue);
            queue.push_back(event.clone());
            while queue.len() > MAX_QUEUED {
                queue.pop_front();
            }
        }
        arm(&self.inner, self.inner.flush_every, false);
    }

    /// Node's `flushAuditFeed()`: posts what is waiting. Returns how many events went out. Never fails.
    pub async fn flush(&self) -> usize {
        flush_inner(Arc::clone(&self.inner)).await
    }

    /// How many events are waiting.
    pub fn queued(&self) -> usize {
        lock(&self.inner.queue).len()
    }

    /// Node's stop: forgets what is waiting and cancels the scheduled flush.
    pub fn stop(&self) {
        lock(&self.inner.queue).clear();
        cancel(&self.inner);
    }
}

/// Cancels the scheduled flush, if any (Node's `clearTimeout`).
fn cancel(inner: &Inner) {
    if let Some((_, handle)) = lock(&inner.timer).take() {
        handle.abort();
    }
}

/// Schedules a flush after `after`. Unless `replace` is set, does nothing when one is already scheduled; with `replace`
/// (a 429's wait) the scheduled one is cancelled and this one takes its place.
fn arm(inner: &Arc<Inner>, after: Duration, replace: bool) {
    let mut timer = lock(&inner.timer);
    if timer.is_some() && !replace {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let generation = inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some((_, old)) = timer.take() {
        old.abort();
    }
    let owner = Arc::clone(inner);
    let task = runtime.spawn(async move {
        tokio::time::sleep(after).await;
        let is_current = {
            let mut timer = lock(&owner.timer);
            if timer.as_ref().is_some_and(|(g, _)| *g == generation) {
                timer.take();
                true
            } else {
                false
            }
        };
        if is_current {
            flush_inner(owner).await;
        }
    });
    *timer = Some((generation, task.abort_handle()));
}

async fn flush_inner(inner: Arc<Inner>) -> usize {
    // A flush now makes any scheduled one unnecessary (Node clears its timer here).
    cancel(&inner);
    let url = inner.settings.load().audit_webhook_url;
    let batch: Vec<Event> = lock(&inner.queue).drain(..).collect();
    if url.is_empty() || batch.is_empty() {
        return 0;
    }
    let content = build_content(&batch);
    let body = json!({
        "username": "GodlyPanel audit",
        "content": content,
        "allowed_mentions": { "parse": [] },
        "text": content,
    });
    match inner.poster.send_json(Method::POST, &url, &body).await {
        Ok(reply) if reply.ok() => batch.len(),
        Ok(reply) => {
            tracing::warn!(
                "[audit] Couldn't post to the audit webhook: {}",
                PostError::Status(reply.status)
            );
            0
        }
        Err(PostError::RateLimited { wait_ms }) => {
            // Put the batch back in front of what came meanwhile, keeping the oldest MAX_QUEUED.
            {
                let mut queue = lock(&inner.queue);
                let mut merged: VecDeque<Event> = batch.into();
                merged.extend(queue.drain(..));
                merged.truncate(MAX_QUEUED);
                *queue = merged;
            }
            arm(&inner, Duration::from_millis(wait_ms), true);
            0
        }
        Err(e) => {
            tracing::warn!("[audit] Couldn't post to the audit webhook: {e}");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::time::Instant;

    use serde_json::{json, Value};

    use super::*;
    use crate::webhook::testing::{fake_http, requests, FixedSettings};

    /// A long flush interval, so only the explicit `flush()` calls post.
    const LONG: Duration = Duration::from_secs(60);

    fn event(event_type: &str, level: &str, message: &str) -> Event {
        Event {
            t: "2026-11-19T10:00:00.000Z".into(),
            event_type: event_type.into(),
            server: None,
            level: level.into(),
            message: message.into(),
            data: None,
        }
    }

    fn feed_with_url(url: &str, flush_every: Duration) -> AuditFeed {
        let url = url.to_string();
        let settings = FixedSettings::new(move |s| s.audit_webhook_url = url.clone());
        AuditFeed::new(settings, Arc::new(Poster::new().unwrap()), flush_every)
    }

    /// Polls until `check` is true or about three seconds pass.
    async fn wait_for(check: impl Fn() -> bool) -> bool {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(3) {
            if check() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        check()
    }

    #[test]
    fn the_feed_takes_auth_admin_and_the_staff_sign_in_only() {
        assert!(is_feed_event("auth.failed"));
        assert!(is_feed_event("auth.signed_in"));
        assert!(is_feed_event("admin.action"));
        assert!(is_feed_event("community.staff-signin"));
        assert!(
            !is_feed_event("community.staff-on"),
            "only the sign-in, not the switch"
        );
        assert!(
            !is_feed_event("community.staff-signin2"),
            "anchored at the end"
        );
        assert!(!is_feed_event("authx"));
        assert!(!is_feed_event("admin"), "needs the dot");
        assert!(!is_feed_event("server.crashed"));
    }

    #[test]
    fn plain_puts_a_zero_width_space_after_each_at_sign_only() {
        assert_eq!(plain("@everyone"), "@\u{200B}everyone");
        assert_eq!(plain("a@b@c"), "a@\u{200B}b@\u{200B}c");
        // Node's Markdown escape is a no-op, so these are kept as they are.
        assert_eq!(plain("*bold* _x_ `code`"), "*bold* _x_ `code`");
    }

    #[test]
    fn a_line_has_an_icon_a_discord_time_and_the_message() {
        assert_eq!(
            line(&event("auth.failed", "warn", "\"admin\" failed to sign in")),
            "\u{26A0}\u{FE0F} <t:1795082400:T> \"admin\" failed to sign in"
        );
        assert_eq!(
            line(&event("admin.action", "error", "x")),
            "\u{26D4} <t:1795082400:T> x"
        );
        assert_eq!(
            line(&event("admin.action", "info", "x")),
            "\u{2022} <t:1795082400:T> x"
        );
        assert_eq!(
            line(&event("admin.action", "debug", "x")),
            "\u{2022} <t:1795082400:T> x",
            "unknown level is info"
        );
    }

    #[test]
    fn a_bad_time_prints_nan_as_node_does() {
        let mut bad = event("auth.failed", "info", "m");
        bad.t = "not a time".into();
        assert_eq!(line(&bad), "\u{2022} <t:NaN:T> m");
    }

    #[test]
    fn a_message_with_at_signs_cannot_ping() {
        let text = line(&event("auth.failed", "info", "@here and @everyone"));
        assert!(!text.contains("@here "), "{text}");
        assert!(text.contains("@\u{200B}everyone"));
    }

    #[test]
    fn more_than_twenty_lines_are_counted_not_shown() {
        let batch: Vec<Event> = (0..25)
            .map(|i| event("admin.action", "info", &format!("m{i}")))
            .collect();
        let content = build_content(&batch);
        assert_eq!(content.lines().count(), 21, "20 lines and the note");
        assert!(
            content.ends_with("\n\u{2026}and 5 more (see the Activity export)."),
            "{content}"
        );
    }

    #[test]
    fn a_long_batch_is_cut_to_1900_units_then_marked() {
        let long = "x".repeat(400);
        let batch: Vec<Event> = (0..5)
            .map(|_| event("admin.action", "info", &long))
            .collect();
        let content = build_content(&batch);
        assert_eq!(
            content.encode_utf16().count(),
            MAX_CHARS + 1,
            "1900 units and the ellipsis"
        );
        assert!(content.ends_with('\u{2026}'));
        assert!(!content.contains("more"), "five events fit the line count");
    }

    #[test]
    fn the_cut_never_splits_a_character() {
        // Each of these is two UTF-16 units; 1 900 of them is exactly the limit, plus one more to force the cut.
        let batch = vec![event("admin.action", "info", &"\u{1F600}".repeat(1_000))];
        let content = build_content(&batch);
        assert!(content.encode_utf16().count() <= MAX_CHARS + 1);
        assert!(content.is_char_boundary(content.len()));
    }

    #[tokio::test]
    async fn events_go_out_as_one_message_after_the_flush_interval() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), Duration::from_millis(50));
        feed.accept(&event("auth.signed_in", "info", "admin (admin) signed in"));
        feed.accept(&event(
            "admin.action",
            "warn",
            "admin (admin): made mod-mia guest",
        ));
        feed.accept(&event(
            "community.staff-signin",
            "info",
            "mod signed in from outside",
        ));
        assert!(wait_for(|| !requests(&seen).is_empty()).await);
        let got = requests(&seen);
        assert_eq!(got.len(), 1, "one message for the three");
        let body = got[0].json();
        assert_eq!(got[0].method, "POST");
        assert_eq!(got[0].target, "/audit");
        assert_eq!(body["username"], "GodlyPanel audit");
        assert_eq!(body["allowed_mentions"], json!({ "parse": [] }));
        assert_eq!(body["text"], body["content"]);
        let content = body["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), 3);
        assert!(content.contains("admin (admin) signed in"));
        assert!(
            content.contains("\u{26A0}\u{FE0F} <t:1795082400:T> admin (admin): made mod-mia guest")
        );
        assert_eq!(feed.queued(), 0);
    }

    #[tokio::test]
    async fn events_outside_the_feed_are_not_queued() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), LONG);
        feed.accept(&event("disk.low", "warn", "low"));
        feed.accept(&event("community.staff-on", "info", "on"));
        assert_eq!(feed.queued(), 0);
        assert_eq!(feed.flush().await, 0);
        assert!(requests(&seen).is_empty());
    }

    #[tokio::test]
    async fn with_no_audit_webhook_nothing_is_queued() {
        let feed = AuditFeed::new(
            FixedSettings::new(|_| {}),
            Arc::new(Poster::new().unwrap()),
            LONG,
        );
        feed.accept(&event("auth.failed", "warn", "x"));
        assert_eq!(feed.queued(), 0);
    }

    #[tokio::test]
    async fn flush_returns_how_many_went_out_and_empties_the_queue() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), LONG);
        for i in 0..3 {
            feed.accept(&event("admin.action", "info", &format!("m{i}")));
        }
        assert_eq!(feed.flush().await, 3);
        assert_eq!(feed.queued(), 0);
        assert_eq!(feed.flush().await, 0, "nothing left");
        assert_eq!(requests(&seen).len(), 1);
    }

    #[tokio::test]
    async fn the_queue_keeps_only_the_newest_200() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), LONG);
        for i in 0..205 {
            feed.accept(&event("admin.action", "info", &format!("m{i}")));
        }
        assert_eq!(feed.queued(), MAX_QUEUED);
        assert_eq!(feed.flush().await, MAX_QUEUED);
        let content = requests(&seen)[0].json()["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            content.lines().next().unwrap().ends_with(" m5"),
            "the oldest five were dropped: {content}"
        );
        assert!(content.ends_with("\u{2026}and 180 more (see the Activity export)."));
    }

    #[tokio::test]
    async fn a_429_puts_the_batch_back_and_sends_it_after_the_wait() {
        let count = std::sync::atomic::AtomicUsize::new(0);
        let (base, seen) = fake_http(move |_| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                (429, r#"{"retry_after": 1}"#.into())
            } else {
                (200, "ok".into())
            }
        })
        .await;
        let feed = feed_with_url(&format!("{base}/audit"), LONG);
        feed.accept(&event("auth.failed", "warn", "first try"));
        assert_eq!(feed.flush().await, 0, "the 429 sends nothing");
        assert_eq!(feed.queued(), 1, "the batch is back in the queue");
        let started = Instant::now();
        assert!(
            wait_for(|| requests(&seen).len() == 2).await,
            "retried by itself"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "after the wait the server asked for"
        );
        let got = requests(&seen);
        assert_eq!(
            got[0].json()["content"],
            got[1].json()["content"],
            "the same message"
        );
        assert!(wait_for(|| feed.queued() == 0).await);
    }

    #[tokio::test]
    async fn a_failed_post_is_dropped_and_not_requeued() {
        let (base, seen) = fake_http(|_| (500, "boom".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), LONG);
        feed.accept(&event("admin.action", "info", "lost"));
        assert_eq!(feed.flush().await, 0);
        assert_eq!(feed.queued(), 0);
        assert_eq!(requests(&seen).len(), 1);
    }

    #[tokio::test]
    async fn stop_forgets_what_is_waiting() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), LONG);
        feed.accept(&event("admin.action", "info", "x"));
        feed.stop();
        assert_eq!(feed.queued(), 0);
        assert_eq!(feed.flush().await, 0);
        assert!(requests(&seen).is_empty());
    }

    #[tokio::test]
    async fn a_scheduled_flush_that_finds_nothing_posts_nothing() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), Duration::from_millis(50));
        feed.accept(&event("admin.action", "info", "x"));
        feed.stop();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(requests(&seen).is_empty());
    }

    #[tokio::test]
    async fn the_feed_sends_nothing_about_viewers_or_settings_it_does_not_carry() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), Duration::from_millis(50));
        feed.accept(&event("users.joined", "info", "joined"));
        feed.accept(&event("files.saved", "info", "saved"));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(requests(&seen).is_empty());
    }

    #[tokio::test]
    async fn a_batch_with_a_name_that_pings_is_sent_with_no_mentions_allowed() {
        let (base, seen) = fake_http(|_| (200, "ok".into())).await;
        let feed = feed_with_url(&format!("{base}/audit"), LONG);
        feed.accept(&event("auth.failed", "warn", "\"@everyone\" failed"));
        feed.flush().await;
        let body: Value = requests(&seen)[0].json();
        assert_eq!(body["allowed_mentions"]["parse"], json!([]));
        assert!(!body["content"].as_str().unwrap().contains("@everyone"));
    }
}
