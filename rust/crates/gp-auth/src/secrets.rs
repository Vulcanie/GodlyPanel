//! The install's signing key and the key shared with the Node app, in `secrets.json` (ADR-007, ADR-010).
//!
//! The file is shared with Node: unknown fields are kept as they are, and a key that is already there is never replaced.

use crate::users::random_hex;
use gp_core::error::Error;
use gp_store::atomic::{read_json, read_json_strict, write_json_atomic};
use serde_json::{Map, Value};
use std::path::Path;

/// The two secrets this daemon needs.
#[derive(Clone, PartialEq, Eq)]
pub struct Secrets {
    /// Signs sign-in tokens (HS256).
    pub jwt_secret: String,
    /// Proves to the Node app that a forwarded identity came from this daemon.
    pub proxy_key: String,
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets").finish_non_exhaustive()
    }
}

fn text(record: &Map<String, Value>, key: &str) -> String {
    record
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Read `secrets.json`, making `jwtSecret` and `proxyKey` if they are missing, and write it back only if something was made.
///
/// A missing `proxyKey` is looked for on disk once more just before writing, so a Node process that made it a moment ago is not overwritten.
pub fn load_or_create(path: &Path) -> Result<Secrets, Error> {
    let mut record = match read_json_strict(path)? {
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(Error::Json(format!(
                "{} is not a JSON object",
                path.display()
            )))
        }
        None => Map::new(),
    };

    let mut changed = false;
    if text(&record, "jwtSecret").is_empty() {
        record.insert("jwtSecret".into(), Value::String(random_hex(48)));
        changed = true;
    }
    if text(&record, "proxyKey").is_empty() {
        let fresh = match read_json(path) {
            Ok(Some(Value::Object(map))) => text(&map, "proxyKey"),
            _ => String::new(),
        };
        if fresh.is_empty() {
            record.insert("proxyKey".into(), Value::String(random_hex(32)));
            changed = true;
        } else {
            record.insert("proxyKey".into(), Value::String(fresh));
        }
    }

    if changed {
        write_json_atomic(path, &Value::Object(record.clone()))?;
        restrict(path);
    }
    Ok(Secrets {
        jwt_secret: text(&record, "jwtSecret"),
        proxy_key: text(&record, "proxyKey"),
    })
}

/// Best effort: owner-only on Unix. Advisory elsewhere.
fn restrict(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn makes_both_keys_on_a_fresh_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets").join("secrets.json");
        let got = load_or_create(&path).unwrap();
        assert_eq!(got.jwt_secret.len(), 96);
        assert_eq!(got.proxy_key.len(), 64);
        let again = load_or_create(&path).unwrap();
        assert_eq!(got, again);
    }

    #[test]
    fn keeps_existing_keys_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        std::fs::write(
            &path,
            r#"{"jwtSecret":"abc","curseForgeApiKey":"k","destinationKeys":{"a":"b"}}"#,
        )
        .unwrap();
        let got = load_or_create(&path).unwrap();
        assert_eq!(got.jwt_secret, "abc");
        assert_eq!(got.proxy_key.len(), 64);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["curseForgeApiKey"], "k");
        assert_eq!(saved["destinationKeys"]["a"], "b");
        assert_eq!(saved["proxyKey"], got.proxy_key.as_str());
    }

    #[test]
    fn does_not_rewrite_a_complete_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let original = r#"{"jwtSecret":"abc","proxyKey":"def"}"#;
        std::fs::write(&path, original).unwrap();
        let got = load_or_create(&path).unwrap();
        assert_eq!(
            (got.jwt_secret.as_str(), got.proxy_key.as_str()),
            ("abc", "def")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn refuses_a_file_that_is_not_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        std::fs::write(&path, "[]").unwrap();
        assert!(load_or_create(&path).is_err());
    }

    #[test]
    fn debug_does_not_print_the_keys() {
        let s = Secrets {
            jwt_secret: "topsecret".into(),
            proxy_key: "k".into(),
        };
        assert!(!format!("{s:?}").contains("topsecret"));
    }
}
