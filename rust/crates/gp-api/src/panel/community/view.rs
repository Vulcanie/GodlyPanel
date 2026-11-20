//! The community view's choices, kept in `state/community-view.json` (Node's `communityView.js`). The file keeps every key it has,
//! including the ones this build does not know, and every write is atomic.

use std::path::Path;

use serde_json::{Map, Value};

/// The port the small listener uses when the owner has not chosen one.
pub const DEFAULT_PORT: u64 = 8766;

/// The choices as they are on disk, with the defaults Node gives a missing file.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    doc: Map<String, Value>,
}

impl View {
    /// The file's object merged over the defaults (a missing or damaged file reads as the defaults).
    pub fn load(path: &Path) -> View {
        let mut doc = defaults();
        if let Ok(Some(Value::Object(saved))) = gp_store::atomic::read_json(path) {
            for (key, value) in saved {
                doc.insert(key, value);
            }
        }
        View { doc }
    }

    /// Writes the whole object, atomically.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        gp_store::atomic::write_json_atomic(path, &Value::Object(self.doc.clone()))
            .map_err(|e| e.to_string())
    }

    pub fn enabled(&self) -> bool {
        self.doc.get("enabled").and_then(Value::as_bool) == Some(true)
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.doc.insert("enabled".into(), Value::Bool(on));
    }

    pub fn mode(&self) -> String {
        text(self.doc.get("mode"))
    }

    pub fn hostname(&self) -> String {
        text(self.doc.get("hostname"))
    }

    pub fn port(&self) -> u64 {
        self.doc
            .get("port")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_PORT)
    }

    /// `{tunnel, credentialsFile}` for an existing tunnel, or `None`.
    pub fn existing(&self) -> Option<(String, String)> {
        let obj = self.doc.get("existing")?.as_object()?;
        let tunnel = obj.get("tunnel")?.as_str()?.to_string();
        let file = obj.get("credentialsFile")?.as_str()?.to_string();
        Some((tunnel, file))
    }

    /// The `existing` value as the status shows it (`null` when none).
    pub fn existing_value(&self) -> Value {
        self.doc.get("existing").cloned().unwrap_or(Value::Null)
    }

    pub fn staff_sign_in(&self) -> bool {
        self.doc.get("staffSignIn").and_then(Value::as_bool) == Some(true)
    }

    /// Sets a key the patch changed.
    pub fn set(&mut self, key: &str, value: Value) {
        self.doc.insert(key.to_string(), value);
    }

    /// The host name the listener accepts, as Node's `hostRule`: a suffix for a temporary link, else the chosen name.
    pub fn host_allowed(&self, host_header: &str) -> bool {
        let host = host_header.to_ascii_lowercase();
        let host = match host.rfind(':') {
            Some(i) if host[i + 1..].bytes().all(|b| b.is_ascii_digit()) && i + 1 < host.len() => {
                host[..i].to_string()
            }
            _ => host,
        };
        if host.is_empty() {
            return false;
        }
        if self.mode() == "quick" {
            let suffix = ".trycloudflare.com";
            return host.ends_with(suffix) && host.len() > suffix.len();
        }
        let exact = self.hostname();
        !exact.is_empty() && host == exact.to_ascii_lowercase()
    }
}

fn defaults() -> Map<String, Value> {
    let mut doc = Map::new();
    doc.insert("enabled".into(), Value::Bool(false));
    doc.insert("mode".into(), Value::String("quick".into()));
    doc.insert("hostname".into(), Value::String(String::new()));
    doc.insert("port".into(), Value::from(DEFAULT_PORT));
    doc.insert("existing".into(), Value::Null);
    doc.insert("staffSignIn".into(), Value::Bool(false));
    doc
}

fn text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_string()
}

/// A valid public name: at least four characters, labels of letters, digits and dashes, a letter-only top level of two or more.
pub fn valid_hostname(name: &str) -> bool {
    if name.len() < 4 || name.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = name.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let (tld, rest) = match labels.split_last() {
        Some(parts) => parts,
        None => return false,
    };
    if tld.len() < 2 || tld.len() > 63 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    rest.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// A tunnel token's shape: 40 or more letters, digits or `+/=_-`, with no spaces.
pub fn looks_like_token(token: &str) -> bool {
    token.len() >= 40
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
}

/// Node's `communityConfigText`: the settings file for running an existing named tunnel at the listener.
pub fn community_config_text(
    tunnel: &str,
    credentials_file: &str,
    hostname: &str,
    port: u64,
) -> Result<String, String> {
    if !valid_hostname(hostname) {
        return Err(
            "That isn't a valid web address (use a name such as panel.example.com).".into(),
        );
    }
    if !(1..=65535).contains(&port) {
        return Err("The community listener's port isn't valid.".into());
    }
    if tunnel.contains(['\r', '\n', '"']) || credentials_file.contains(['\r', '\n', '"']) {
        return Err("The tunnel settings contain characters that aren't allowed.".into());
    }
    Ok([
        format!("tunnel: {tunnel}"),
        format!(
            "credentials-file: \"{}\"",
            credentials_file.replace('\\', "/")
        ),
        String::new(),
        "ingress:".to_string(),
        format!("  - hostname: {hostname}"),
        format!("    service: http://127.0.0.1:{port}"),
        "  - service: http_status:404".to_string(),
        String::new(),
    ]
    .join("\n"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn public_names_follow_the_node_pattern() {
        assert!(valid_hostname("panel.example.com"));
        assert!(valid_hostname("a-b.example.co"));
        assert!(!valid_hostname("not a name"));
        assert!(!valid_hostname("-bad.example.com"));
        assert!(!valid_hostname("example.c0m"));
        assert!(!valid_hostname("localhost"));
        assert!(!valid_hostname("ab.c"));
    }

    #[test]
    fn tokens_need_forty_plain_characters() {
        assert!(looks_like_token(&"A".repeat(40)));
        assert!(!looks_like_token(&"A".repeat(39)));
        assert!(!looks_like_token(&format!("{} x", "A".repeat(50))));
    }

    #[test]
    fn the_config_file_points_the_tunnel_at_the_listener_only() {
        let text = community_config_text("abc", "C:\\creds\\abc.json", "panel.example.com", 8766)
            .expect("valid");
        assert!(text.contains("tunnel: abc\n"));
        assert!(text.contains("credentials-file: \"C:/creds/abc.json\""));
        assert!(text.contains("service: http://127.0.0.1:8766"));
        assert!(community_config_text("abc", "x", "bad name", 8766).is_err());
        assert!(community_config_text("abc", "x", "panel.example.com", 0).is_err());
    }

    #[test]
    fn the_listener_answers_only_its_public_name() {
        let mut view = View { doc: defaults() };
        assert!(view.host_allowed("anything-here.trycloudflare.com:443"));
        assert!(!view.host_allowed("trycloudflare.com"));
        assert!(!view.host_allowed("evil.example.com"));
        view.set("mode", Value::String("token".into()));
        view.set("hostname", Value::String("Panel.example.com".into()));
        assert!(view.host_allowed("panel.example.com"));
        assert!(!view.host_allowed("evil.example.com"));
    }
}
