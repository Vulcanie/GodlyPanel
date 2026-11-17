//! The panel's `config.json`, read tolerantly. Only the fields the Rust side
//! honours are modelled; everything else in the file is ignored here.
//! Defaults come from `DEFAULTS` in `src/server/config/configSchema.js`.

use crate::error::Error;
use serde::Deserialize;
use std::path::Path;

/// The subset of `config.json` the Rust daemon reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub http: Http,
    pub network: Network,
}

/// `http` section.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Http {
    pub port: u16,
    pub bind_all: bool,
}

/// `network` section.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Network {
    pub allow_cgnat: bool,
    pub allow_link_local: bool,
    pub extra_allowed_cidrs: Vec<String>,
    pub extra_allowed_ips: Vec<String>,
    pub extra_allowed_hosts: Vec<String>,
}

impl Default for Http {
    fn default() -> Self {
        Http {
            port: 8765,
            bind_all: true,
        }
    }
}

impl Default for Network {
    fn default() -> Self {
        Network {
            allow_cgnat: true,
            allow_link_local: true,
            extra_allowed_cidrs: Vec::new(),
            extra_allowed_ips: Vec::new(),
            extra_allowed_hosts: Vec::new(),
        }
    }
}

impl Config {
    /// Load the config from `path`. A missing file gives the defaults; a file
    /// that exists but is not valid JSON is an error.
    pub fn load(path: &Path) -> Result<Config, Error> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(err) => return Err(Error::io(err, path)),
        };
        serde_json::from_str(&text).map_err(|err| Error::Json(format!("{}: {err}", path.display())))
    }

    /// The port to listen on. `GHP_PORT` wins when it is a non-zero number;
    /// anything else (unset, blank, zero, not a number) falls back to `http.port`.
    /// The environment is passed in by the caller, so this stays pure.
    pub fn effective_port(&self, env_port: Option<&str>) -> u16 {
        env_port
            .and_then(|raw| raw.trim().parse::<u16>().ok())
            .filter(|port| *port != 0)
            .unwrap_or(self.http.port)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn defaults_match_the_node_app() {
        let config = Config::default();
        assert_eq!(config.http.port, 8765);
        assert!(config.http.bind_all);
        assert!(config.network.allow_cgnat);
        assert!(config.network.allow_link_local);
        assert!(config.network.extra_allowed_cidrs.is_empty());
        assert!(config.network.extra_allowed_ips.is_empty());
        assert!(config.network.extra_allowed_hosts.is_empty());
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(&dir.path().join("config.json")).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn invalid_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert!(matches!(Config::load(&path), Err(Error::Json(_))));
    }

    #[test]
    fn overrides_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "schemaVersion": 1,
                "http": { "port": 9000, "bindAll": false, "extra": true },
                "network": { "allowCgnat": false, "extraAllowedIps": ["10.0.0.1"] },
                "somethingElse": { "a": 1 }
            }"#,
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(config.http.port, 9000);
        assert!(!config.http.bind_all);
        assert!(!config.network.allow_cgnat);
        assert!(
            config.network.allow_link_local,
            "unset fields keep defaults"
        );
        assert_eq!(
            config.network.extra_allowed_ips,
            vec!["10.0.0.1".to_string()]
        );
        assert!(config.network.extra_allowed_cidrs.is_empty());
    }

    #[test]
    fn effective_port_precedence() {
        let config = Config::default();
        assert_eq!(config.effective_port(None), 8765);
        assert_eq!(config.effective_port(Some("")), 8765);
        assert_eq!(config.effective_port(Some("   ")), 8765);
        assert_eq!(config.effective_port(Some("abc")), 8765);
        assert_eq!(config.effective_port(Some("0")), 8765);
        assert_eq!(config.effective_port(Some("70000")), 8765);
        assert_eq!(config.effective_port(Some("9100")), 9100);
        assert_eq!(config.effective_port(Some(" 9100 ")), 9100);
    }

    #[test]
    fn effective_port_uses_config_when_env_absent() {
        let mut config = Config::default();
        config.http.port = 7000;
        assert_eq!(config.effective_port(None), 7000);
    }
}
