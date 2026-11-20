//! The daemon's end of the shell channel (ADR-016 item 4, `src/server/services/shellChannel.js`).
//!
//! When the daemon is a plain child of the shell (`GHP_SHELL_IPC=stdio`), messages travel as JSON lines: the shell writes
//! one object per line to our stdin, and we write lines that start with [`PREFIX`] to stdout (everything else on stdout is
//! ordinary log text). The shell side lives in `gp-shell-core::channel`; the daemon does not depend on that crate, so the
//! few lines of wire format are repeated here.

use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

/// Marks a stdout line as a message from the daemon.
pub const PREFIX: &str = "@@gp ";

/// What a listener is given: each message the shell sends.
pub type Listener = Arc<dyn Fn(&Value) + Send + Sync>;

/// The channel to the shell. One per daemon: `start` makes it and every part of the panel shares it.
pub struct ShellChannel {
    stdio: bool,
    listeners: Mutex<Vec<Listener>>,
    reading: Mutex<bool>,
}

impl ShellChannel {
    /// The channel the environment asks for: stdio when `GHP_SHELL_IPC=stdio`, otherwise there is no shell to talk to.
    pub fn from_env() -> ShellChannel {
        ShellChannel::with_stdio(std::env::var("GHP_SHELL_IPC").as_deref() == Ok("stdio"))
    }

    /// A channel with the transport chosen by the caller (tests use this).
    pub fn with_stdio(stdio: bool) -> ShellChannel {
        ShellChannel {
            stdio,
            listeners: Mutex::new(Vec::new()),
            reading: Mutex::new(false),
        }
    }

    /// Is there a shell to talk to? (Node: `shell.attached()`.)
    pub fn attached(&self) -> bool {
        self.stdio
    }

    /// Send one message to the shell. False when there is no shell or the line could not be written.
    pub fn send(&self, message: &Value) -> bool {
        if !self.stdio {
            return false;
        }
        let Ok(text) = serde_json::to_string(message) else {
            return false;
        };
        let mut out = io::stdout().lock();
        writeln!(out, "{PREFIX}{text}").is_ok() && out.flush().is_ok()
    }

    /// A notification for the desktop (Node's `notifier.js`).
    pub fn notify(&self, title: &str, body: &str) -> bool {
        self.send(&json!({"type": "notify", "title": title, "body": body}))
    }

    /// Listen for the shell's messages. The first listener starts reading stdin. When stdin closes the shell has gone, so
    /// listeners get a `shutdown` message (Node does the same).
    pub fn on(self: &Arc<Self>, listener: Listener) {
        if let Ok(mut list) = self.listeners.lock() {
            list.push(listener);
        }
        self.start_reading();
    }

    fn start_reading(self: &Arc<Self>) {
        if !self.stdio {
            return;
        }
        {
            let Ok(mut reading) = self.reading.lock() else {
                return;
            };
            if *reading {
                return;
            }
            *reading = true;
        }
        let channel = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("shell-channel".into())
            .spawn(move || {
                let stdin = io::stdin();
                for line in stdin.lock().lines() {
                    let Ok(line) = line else { break };
                    if let Some(message) = decode_from_shell(&line) {
                        channel.deliver(&message);
                    }
                }
                channel.deliver(&json!({"type": "shutdown", "reason": "shell channel closed"}));
            });
        if spawned.is_err() {
            if let Ok(mut reading) = self.reading.lock() {
                *reading = false;
            }
        }
    }

    fn deliver(&self, message: &Value) {
        let listeners: Vec<Listener> = match self.listeners.lock() {
            Ok(list) => list.clone(),
            Err(_) => return,
        };
        for listener in listeners {
            listener(message);
        }
    }
}

/// One line from the shell: a JSON object, or nothing (a line that is not an object is ignored, as Node does).
pub fn decode_from_shell(line: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(line) {
        Ok(value @ Value::Object(_)) => Some(value),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_line_must_be_an_object() {
        assert!(decode_from_shell("{\"type\":\"update-refused\",\"reason\":\"x\"}").is_some());
        assert!(decode_from_shell("42").is_none());
        assert!(decode_from_shell("[1,2]").is_none());
        assert!(decode_from_shell("not json").is_none());
        assert!(decode_from_shell("").is_none());
    }

    #[test]
    fn without_a_shell_nothing_is_sent_and_nothing_is_attached() {
        let channel = ShellChannel::with_stdio(false);
        assert!(!channel.attached());
        assert!(!channel.send(&json!({"type": "notify"})));
        assert!(!channel.notify("t", "b"));
    }

    #[test]
    fn a_message_is_prefixed_json_on_one_line() {
        // The wire form the shell reads: the prefix, then the object, nothing else.
        let text = serde_json::to_string(&json!({"type": "apply-update", "mode": "app"})).unwrap();
        assert_eq!(
            format!("{PREFIX}{text}"),
            "@@gp {\"type\":\"apply-update\",\"mode\":\"app\"}"
        );
    }

    #[test]
    fn listeners_all_hear_each_message() {
        let channel = Arc::new(ShellChannel::with_stdio(false));
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        for _ in 0..2 {
            let seen = seen.clone();
            channel
                .listeners
                .lock()
                .unwrap()
                .push(Arc::new(move |m: &Value| {
                    seen.lock()
                        .unwrap()
                        .push(m["type"].as_str().unwrap_or("").to_owned());
                }));
        }
        channel.deliver(&json!({"type": "update-refused", "reason": "busy"}));
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["update-refused".to_owned(), "update-refused".to_owned()]
        );
    }
}
