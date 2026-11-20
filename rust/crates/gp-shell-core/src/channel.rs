//! The shell channel (ADR-016 item 4, `src/server/services/shellChannel.js`).
//!
//! A plain child (the Tauri shell, `godlystack`) has no IPC pipe, so the messages travel as JSON
//! lines: shell to Node on stdin (plain JSON, one object per line), Node to shell on stdout as lines
//! that start with [`PREFIX`]. Every other stdout line is ordinary log text.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Marks a stdout line as a message from Node.
pub const PREFIX: &str = "@@gp ";

/// One line from the child's stdout, classified.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// A message from Node (the JSON object after the prefix).
    Message(Value),
    /// Ordinary log text, without its line ending.
    Log(String),
}

/// Classify one stdout line. A prefixed line whose JSON is not an object is log text.
pub fn decode_line(line: &str) -> Line {
    let text = line.trim_end_matches(['\r', '\n']);
    if let Some(json) = text.strip_prefix(PREFIX) {
        if let Ok(value @ Value::Object(_)) = serde_json::from_str::<Value>(json) {
            return Line::Message(value);
        }
    }
    Line::Log(text.to_string())
}

/// One JSON value as a line for stdin: the JSON and a newline, nothing else.
pub fn encode(value: &Value) -> String {
    let mut line = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    line.push('\n');
    line
}

/// The messages Node sends to the shell. Field names are the ones Node uses (camelCase on the wire).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum FromNode {
    /// The API is listening (`src/server/index.js`).
    Ready {
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        host: Option<String>,
        #[serde(default)]
        share_urls: Vec<String>,
    },
    /// The HTTP server could not bind (`src/server/index.js`).
    BindError {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        port: Option<u16>,
    },
    /// The start-with-sign-in setting (`src/server/index.js`).
    StartupSettings {
        #[serde(default)]
        open_at_login: bool,
        #[serde(default)]
        start_hidden: bool,
    },
    /// A notification to show (`src/server/services/notifier.js`).
    Notify {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        body: Option<String>,
    },
    /// An update that is downloaded and checked, ready to apply (`src/server/services/selfUpdate.js`).
    ApplyUpdate {
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        stage_dir: Option<String>,
        #[serde(default)]
        version: Option<String>,
        #[serde(default)]
        files: Vec<String>,
    },
    /// The answer to `query-active-jobs`.
    ActiveJobs {
        #[serde(default)]
        jobs: Vec<Value>,
    },
}

impl FromNode {
    /// Parse one message object. An unknown `type` or a wrong field type is an error.
    pub fn parse(value: &Value) -> Result<FromNode, String> {
        serde_json::from_value::<FromNode>(value.clone()).map_err(|e| e.to_string())
    }
}

/// The messages the shell sends to Node on stdin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ToNode {
    /// Shut down cleanly (`src/server/index.js`). Closing stdin also means this.
    Shutdown,
    /// Ask for the jobs that are running; Node answers with `active-jobs`.
    QueryActiveJobs,
    /// The shell refused an `apply-update` request.
    UpdateRefused { reason: String },
}

impl ToNode {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// The line to write to the child's stdin, newline included.
    pub fn to_line(&self) -> String {
        encode(&self.to_value())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encode_adds_only_the_newline() {
        let line = encode(&json!({"type": "shutdown"}));
        assert_eq!(line, "{\"type\":\"shutdown\"}\n");
        assert_eq!(line.matches('\n').count(), 1);
    }

    #[test]
    fn prefixed_object_is_a_message() {
        let line = format!("{PREFIX}{{\"type\":\"notify\",\"title\":\"t\",\"body\":\"b\"}}");
        match decode_line(&line) {
            Line::Message(v) => assert_eq!(v["type"], "notify"),
            other => panic!("expected a message, got {other:?}"),
        }
    }

    #[test]
    fn plain_text_and_bad_json_are_log_lines() {
        assert_eq!(
            decode_line("API listening"),
            Line::Log("API listening".into())
        );
        assert_eq!(
            decode_line("@@gp {not json"),
            Line::Log("@@gp {not json".into())
        );
        assert_eq!(decode_line("@@gp 42"), Line::Log("@@gp 42".into()));
        assert_eq!(
            decode_line("no prefix {\"type\":\"ready\"}"),
            Line::Log("no prefix {\"type\":\"ready\"}".into())
        );
    }

    #[test]
    fn crlf_line_endings_are_removed() {
        assert_eq!(decode_line("hello\r\n"), Line::Log("hello".into()));
        let line = format!("{PREFIX}{{\"type\":\"shutdown\"}}\r\n");
        assert!(matches!(decode_line(&line), Line::Message(_)));
    }

    #[test]
    fn ready_matches_index_js_fields() {
        let v = json!({"type": "ready", "port": 8765, "host": "127.0.0.1", "shareUrls": ["http://10.0.0.2:8765"]});
        assert_eq!(
            FromNode::parse(&v).unwrap(),
            FromNode::Ready {
                port: Some(8765),
                host: Some("127.0.0.1".into()),
                share_urls: vec!["http://10.0.0.2:8765".into()],
            }
        );
    }

    #[test]
    fn bind_error_and_startup_settings_match_node() {
        let v = json!({"type": "bind-error", "code": "EADDRINUSE", "port": 8765});
        assert_eq!(
            FromNode::parse(&v).unwrap(),
            FromNode::BindError {
                code: Some("EADDRINUSE".into()),
                port: Some(8765)
            }
        );
        let v = json!({"type": "startup-settings", "openAtLogin": true, "startHidden": false});
        assert_eq!(
            FromNode::parse(&v).unwrap(),
            FromNode::StartupSettings {
                open_at_login: true,
                start_hidden: false
            }
        );
    }

    #[test]
    fn notify_matches_notifier_js() {
        let v = json!({"type": "notify", "title": "GodlyPanel: mc", "body": "It crashed"});
        assert_eq!(
            FromNode::parse(&v).unwrap(),
            FromNode::Notify {
                title: Some("GodlyPanel: mc".into()),
                body: Some("It crashed".into())
            }
        );
    }

    #[test]
    fn apply_update_matches_self_update_js() {
        let v = json!({
            "type": "apply-update",
            "mode": "app",
            "stageDir": "/data/updates/stage-1",
            "version": "1.2.3",
            "files": ["/data/updates/g.zip"]
        });
        assert_eq!(
            FromNode::parse(&v).unwrap(),
            FromNode::ApplyUpdate {
                mode: Some("app".into()),
                stage_dir: Some("/data/updates/stage-1".into()),
                version: Some("1.2.3".into()),
                files: vec!["/data/updates/g.zip".into()],
            }
        );
    }

    #[test]
    fn active_jobs_keeps_job_objects() {
        let v = json!({"type": "active-jobs", "jobs": [{"id": "install-1", "label": "Install"}]});
        match FromNode::parse(&v).unwrap() {
            FromNode::ActiveJobs { jobs } => assert_eq!(jobs[0]["id"], "install-1"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn unknown_or_mistyped_messages_are_errors() {
        assert!(FromNode::parse(&json!({"type": "mystery"})).is_err());
        assert!(FromNode::parse(&json!({"type": "ready", "port": "soon"})).is_err());
        assert!(FromNode::parse(&json!({"no": "type"})).is_err());
    }

    #[test]
    fn to_node_lines_match_what_node_reads() {
        assert_eq!(ToNode::Shutdown.to_line(), "{\"type\":\"shutdown\"}\n");
        assert_eq!(
            ToNode::QueryActiveJobs.to_line(),
            "{\"type\":\"query-active-jobs\"}\n"
        );
        assert_eq!(
            ToNode::UpdateRefused {
                reason: "busy".into()
            }
            .to_value(),
            json!({"type": "update-refused", "reason": "busy"})
        );
    }
}
