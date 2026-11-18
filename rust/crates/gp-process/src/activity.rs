//! The activity log: what the panel did and what happened to servers (crashes, restarts, backups, updates). This is
//! the appending half of `services/activityLog.js` (`logActivity`). The reading half, which feeds the Activity
//! view, is not here.
//!
//! One JSON object per line is appended to `<data>/state/activity.jsonl`, in the key order `t`, `type`, `server`,
//! `level`, `message`, `data`. When the file is over 2 MiB before an append, it is moved to `<name>.1` first, so the
//! log cannot grow without bound. A write that fails is logged with `tracing` and not returned: an activity record
//! must never break the operation it describes. The listener is called after every attempt, written or not.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use tracing::warn;

use crate::logs::iso_utc_ms;
use crate::store::lock;

/// The file is moved aside once it is larger than this, before the next append.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// How serious an event is. Written as `info`, `warn` or `error`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Info,
    Warn,
    Error,
}

/// One event to record. The timestamp is added when it is written.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityEvent {
    /// A dotted name such as `server.crashed` or `backup.completed`. Written as `type`.
    pub kind: String,
    /// The server the event is about, if any. Written as `null` when none.
    pub server: Option<String>,
    pub level: Level,
    pub message: String,
    /// Extra detail. Omitted from the line when `None` or JSON `null`, as the Node side omits a falsy `data`.
    pub data: Option<Value>,
}

/// Called with every event passed to [`Activity::log`], after it is written or has failed to be written.
pub type Listener = Arc<dyn Fn(&ActivityEvent) + Send + Sync>;

/// The line as it is written. The field order here is the key order in the file.
#[derive(Serialize)]
struct Line<'a> {
    t: String,
    #[serde(rename = "type")]
    kind: &'a str,
    server: Option<&'a str>,
    level: Level,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<&'a Value>,
}

/// The activity log file, with an optional listener for each event.
pub struct Activity {
    path: PathBuf,
    listener: Option<Listener>,
    /// Serialises appends and rotations, so two events never interleave on one line.
    write_lock: Mutex<()>,
}

impl Activity {
    /// A log backed by the file at `path`. The folder and file are created on the first event.
    pub fn new(path: PathBuf, listener: Option<Listener>) -> Self {
        Self {
            path,
            listener,
            write_lock: Mutex::new(()),
        }
    }

    /// Records `event` and tells the listener about it. Never fails: a write error is logged.
    pub fn log(&self, event: ActivityEvent) {
        {
            let _guard = lock(&self.write_lock);
            if let Err(err) = self.append(&event) {
                warn!(
                    path = %self.path.display(),
                    error = %err,
                    "could not record an activity event"
                );
            }
        }
        if let Some(listener) = &self.listener {
            listener(&event);
        }
    }

    fn append(&self, event: &ActivityEvent) -> io::Result<()> {
        let line = serde_json::to_string(&Line {
            t: iso_utc_ms(crate::now_ms()),
            kind: &event.kind,
            server: event.server.as_deref(),
            level: event.level,
            message: &event.message,
            data: event.data.as_ref().filter(|value| !value.is_null()),
        })
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.rotate_if_large();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(format!("{line}\n").as_bytes())
    }

    /// Moves the file to `<name>.1` when it is over the limit, replacing an earlier `.1`. A failed move is ignored
    /// and the append goes on to the same file, as the Node side does.
    fn rotate_if_large(&self) {
        let Ok(meta) = fs::metadata(&self.path) else {
            return;
        };
        if meta.len() <= MAX_BYTES {
            return;
        }
        let _ = fs::rename(&self.path, with_suffix(&self.path, ".1"));
    }
}

/// `path` with `suffix` added to the file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn event(kind: &str) -> ActivityEvent {
        ActivityEvent {
            kind: kind.to_string(),
            server: None,
            level: Level::Info,
            message: "something happened".to_string(),
            data: None,
        }
    }

    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn writes_one_line_per_event_in_node_key_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("activity.jsonl");
        let activity = Activity::new(path.clone(), None);
        activity.log(ActivityEvent {
            kind: "server.crashed".into(),
            server: Some("alpha".into()),
            level: Level::Warn,
            message: "Alpha stopped".into(),
            data: Some(json!({"exitCode": 1})),
        });
        activity.log(event("backup.completed"));

        let written = lines(&path);
        assert_eq!(written.len(), 2);
        let first = &written[0];
        let order: Vec<usize> = [
            "\"t\":",
            "\"type\":",
            "\"server\":",
            "\"level\":",
            "\"message\":",
            "\"data\":",
        ]
        .iter()
        .map(|key| first.find(key).expect("key present"))
        .collect();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{first}");

        let parsed: Value = serde_json::from_str(first).unwrap();
        assert_eq!(parsed["type"], "server.crashed");
        assert_eq!(parsed["server"], "alpha");
        assert_eq!(parsed["level"], "warn");
        assert_eq!(parsed["message"], "Alpha stopped");
        assert_eq!(parsed["data"]["exitCode"], 1);
    }

    #[test]
    fn the_timestamp_is_iso_utc_with_millis() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.jsonl");
        Activity::new(path.clone(), None).log(event("x"));
        let parsed: Value = serde_json::from_str(&lines(&path)[0]).unwrap();
        let t = parsed["t"].as_str().unwrap();
        assert_eq!(t.len(), 24, "{t}");
        let bytes = t.as_bytes();
        assert_eq!(bytes[4], b'-');
        assert_eq!(bytes[10], b'T');
        assert_eq!(bytes[19], b'.');
        assert_eq!(bytes[23], b'Z');
        assert!(t.starts_with("20"), "{t}");
    }

    #[test]
    fn server_is_null_and_data_is_omitted_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.jsonl");
        let activity = Activity::new(path.clone(), None);
        activity.log(event("panel.started"));
        activity.log(ActivityEvent {
            data: Some(Value::Null),
            ..event("panel.stopped")
        });
        for line in lines(&path) {
            let parsed: Value = serde_json::from_str(&line).unwrap();
            assert!(parsed["server"].is_null());
            assert_eq!(parsed["level"], "info", "info is the default level");
            assert!(parsed.get("data").is_none(), "{line}");
        }
    }

    #[test]
    fn rotates_a_large_file_before_appending() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.jsonl");
        let big = vec![b'x'; (MAX_BYTES + 1) as usize];
        fs::write(&path, &big).unwrap();

        Activity::new(path.clone(), None).log(event("after.rotation"));

        let rotated = dir.path().join("activity.jsonl.1");
        assert_eq!(fs::metadata(&rotated).unwrap().len(), MAX_BYTES + 1);
        let current = lines(&path);
        assert_eq!(current.len(), 1);
        assert!(current[0].contains("after.rotation"));
    }

    #[test]
    fn a_file_at_the_limit_is_not_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.jsonl");
        fs::write(&path, vec![b'\n'; MAX_BYTES as usize]).unwrap();
        Activity::new(path.clone(), None).log(event("same.file"));
        assert!(!dir.path().join("activity.jsonl.1").exists());
        assert!(fs::read_to_string(&path).unwrap().contains("same.file"));
    }

    #[test]
    fn a_failed_write_is_not_returned_and_the_listener_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the folder should be: the write cannot create its folder.
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, "not a folder").unwrap();
        let path = blocker.join("activity.jsonl");

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        let listener: Listener = Arc::new(move |event: &ActivityEvent| {
            sink.lock().unwrap().push(event.kind.clone());
        });
        let activity = Activity::new(path, Some(listener));
        activity.log(event("lost.event"));
        assert_eq!(seen.lock().unwrap().as_slice(), ["lost.event"]);
    }

    #[test]
    fn the_listener_sees_each_event_once_after_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.jsonl");
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let listener: Listener = Arc::new(move |event: &ActivityEvent| {
            assert_eq!(event.level, Level::Error);
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let activity = Activity::new(path.clone(), Some(listener));
        activity.log(ActivityEvent {
            level: Level::Error,
            ..event("server.failed")
        });
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(lines(&path).len(), 1);
    }

    #[test]
    fn concurrent_events_each_get_their_own_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.jsonl");
        let activity = Activity::new(path.clone(), None);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let activity = &activity;
                scope.spawn(move || {
                    for j in 0..10 {
                        activity.log(ActivityEvent {
                            message: format!("event {i}-{j}"),
                            ..event("bulk")
                        });
                    }
                });
            }
        });
        let written = lines(&path);
        assert_eq!(written.len(), 80);
        for line in written {
            serde_json::from_str::<Value>(&line).expect("each line is whole JSON");
        }
    }
}
