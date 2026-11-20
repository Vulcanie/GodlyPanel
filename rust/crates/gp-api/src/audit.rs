//! The activity log: one JSON line per event in `state/activity.jsonl`, in the same shape the Node app writes.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use gp_auth::users::iso_from_millis;
use serde_json::{json, Map, Value};

/// The file grows to this size, then moves to `.1` and starts again.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Appends events. Safe to share; writes are serialised.
pub struct AuditLog {
    path: PathBuf,
    lock: Mutex<()>,
    /// Told of every recorded event (the integrations: alert channels and the audit webhook).
    sink: OnceLock<Sink>,
}

impl std::fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLog")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Receives each event as the JSON object that went into the log.
pub type Sink = Arc<dyn Fn(&Value) + Send + Sync>;

/// Control characters become a space, the result is trimmed and cut to `max` characters.
pub fn one_line(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_control = false;
    for c in text.chars() {
        if matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}') {
            if !in_control {
                out.push(' ');
            }
            in_control = true;
        } else {
            out.push(c);
            in_control = false;
        }
    }
    out.trim().chars().take(max).collect()
}

impl AuditLog {
    /// Logs to `<data_dir>/state/activity.jsonl`.
    pub fn new(data_dir: &Path) -> AuditLog {
        AuditLog {
            path: data_dir.join("state").join("activity.jsonl"),
            lock: Mutex::new(()),
            sink: OnceLock::new(),
        }
    }

    /// Sends every event recorded from now on to `sink` too. Set once; later calls are ignored.
    pub fn set_sink(&self, sink: Sink) {
        let _ = self.sink.set(sink);
    }

    /// Records one event. Failure is logged, never raised: an audit problem must not break the request.
    pub fn record(
        &self,
        now_ms: i64,
        kind: &str,
        level: &str,
        message: &str,
        data: Option<Map<String, Value>>,
    ) {
        let mut entry = json!({
            "t": iso_from_millis(now_ms),
            "type": kind,
            "server": Value::Null,
            "level": level,
            "message": message,
        });
        if let (Some(data), Some(obj)) = (data, entry.as_object_mut()) {
            obj.insert("data".into(), Value::Object(data));
        }
        if let Err(err) = self.append(&entry) {
            tracing::warn!(error = %err, "could not write the activity log");
        }
        if let Some(sink) = self.sink.get() {
            sink(&entry);
        }
    }

    fn append(&self, entry: &Value) -> std::io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > MAX_BYTES) {
            let mut rotated = self.path.clone().into_os_string();
            rotated.push(".1");
            let _ = std::fs::rename(&self.path, PathBuf::from(rotated));
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let mut line = entry.to_string();
        line.push('\n');
        file.write_all(line.as_bytes())
    }
}

/// `{user, ...}` data objects are built from pairs of strings.
pub fn data(pairs: &[(&str, &str)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), Value::from(*v)))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn one_line_matches_the_node_helper() {
        assert_eq!(one_line("  a\r\nb\t\tc  ", 60), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc");
    }

    #[test]
    fn events_are_appended_as_json_lines_and_the_log_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path());
        log.record(
            1_700_000_000_000,
            "auth.failed",
            "warn",
            "x",
            Some(data(&[("user", "bob")])),
        );
        log.record(1_700_000_000_001, "auth.signed_in", "info", "y", None);
        let text = std::fs::read_to_string(dir.path().join("state/activity.jsonl")).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["type"], "auth.failed");
        assert_eq!(lines[0]["t"], "2023-11-14T22:13:20.000Z");
        assert_eq!(lines[0]["data"]["user"], "bob");
        assert!(lines[1].get("data").is_none());
        assert!(lines[1]["server"].is_null());

        let big = "z".repeat(usize::try_from(MAX_BYTES).unwrap() + 10);
        std::fs::write(dir.path().join("state/activity.jsonl"), big).unwrap();
        log.record(1, "t", "info", "after", None);
        assert!(dir.path().join("state/activity.jsonl.1").exists());
        let fresh = std::fs::read_to_string(dir.path().join("state/activity.jsonl")).unwrap();
        assert_eq!(fresh.lines().count(), 1);
    }
}
