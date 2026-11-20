//! The child processes of the stack (ADR-016 item 2, ADR-017), as specs for the supervisor: `godlyd` alone on the public port,
//! with every owner flag on.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::supervisor::Spec;

/// The panel port when the config says nothing (`http.port`).
pub const DEFAULT_PORT: u16 = 8765;
/// Where the Node API listened behind `godlyd` before 1.0. Still kept free, so a panel on it does not move under a running install.
pub const UPSTREAM_PORT: u16 = 8766;
/// godlyd's internal API (`GP_INTERNAL_PORT`, default 8767): not free for the public port.
pub const INTERNAL_PORT: u16 = 8767;

pub const GODLYD_LABEL: &str = "godlyd";
pub const GODLYD_LOG: &str = "godlyd.log";

/// What the child specs are built from. The shell fills it in from [`crate::paths`] and the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackConfig {
    pub data_dir: PathBuf,
    pub resource_root: PathBuf,
    pub secrets_dir: Option<PathBuf>,
    /// The public port (`http.port`, or the one from the config file).
    pub port: u16,
    pub app_version: String,
    /// `GHP_SELF_UPDATE`: only a shell that can apply an update turns it on.
    pub self_update: bool,
    pub app_dir: PathBuf,
    pub app_exe: PathBuf,
    /// The godlyd binary.
    pub godlyd: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackError {
    /// The public port is one the rust stack needs for itself.
    PortReserved { port: u16 },
}

impl fmt::Display for StackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StackError::PortReserved { port } => write!(
                f,
                "port {port} is used inside the rust stack (the API takes {UPSTREAM_PORT}, godlyd's internal API {INTERNAL_PORT}); choose another port"
            ),
        }
    }
}

impl std::error::Error for StackError {}

/// The port in `config.json` (`http.port`) when it is a whole number from 1024 to 65535, else 8765.
/// Same rule as `electron/main/index.cjs`.
pub fn read_configured_port(dir: &Path) -> u16 {
    let parsed: Option<Value> = fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let port = parsed.and_then(|config| {
        let value = &config["http"]["port"];
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|s| s.parse::<u64>().ok()))
    });
    match port {
        Some(p) if (1024..=65535).contains(&p) => u16::try_from(p).unwrap_or(DEFAULT_PORT),
        _ => DEFAULT_PORT,
    }
}

/// The child specs, in start order: `godlyd` alone.
pub fn build_specs(cfg: &StackConfig) -> Result<Vec<Spec>, StackError> {
    if cfg.port == UPSTREAM_PORT || cfg.port == INTERNAL_PORT {
        return Err(StackError::PortReserved { port: cfg.port });
    }
    Ok(vec![godlyd_spec(cfg)])
}

fn kv(key: &str, value: impl Into<String>) -> (String, String) {
    (key.to_string(), value.into())
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The owner flags the rust stack turns on: every area, the panel included (ADR-017).
fn owner_vars() -> Vec<(String, String)> {
    [
        "GP_PROCESS_OWNER",
        "GP_CONTENT_OWNER",
        "GP_OPS_OWNER",
        "GP_INTEGRATIONS_OWNER",
        "GP_PANEL_OWNER",
    ]
    .into_iter()
    .map(|name| kv(name, "rust"))
    .collect()
}

fn godlyd_spec(cfg: &StackConfig) -> Spec {
    let mut env = vec![
        kv("GHP_DATA_DIR", path_text(&cfg.data_dir)),
        kv("GHP_RESOURCE_ROOT", path_text(&cfg.resource_root)),
        kv("GHP_PORT", cfg.port.to_string()),
        kv("GHP_APP_VERSION", cfg.app_version.clone()),
        kv("GHP_SELF_UPDATE", if cfg.self_update { "1" } else { "" }),
        kv("GHP_APP_DIR", path_text(&cfg.app_dir)),
        kv("GHP_APP_EXE", path_text(&cfg.app_exe)),
        kv("GHP_SHELL_IPC", "stdio"),
        kv("GP_TARGET", "rust"),
    ];
    if let Some(secrets) = &cfg.secrets_dir {
        env.push(kv("GHP_SECRETS_DIR", path_text(secrets)));
    }
    env.extend(owner_vars());
    Spec {
        label: GODLYD_LABEL.to_string(),
        program: cfg.godlyd.clone(),
        args: Vec::new(),
        env,
        cwd: Some(cfg.app_dir.clone()),
        log_name: GODLYD_LOG.to_string(),
        // godlyd has no ready message yet: it counts as ready once it is running.
        announces_ready: false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn cfg(root: &Path, port: u16) -> StackConfig {
        StackConfig {
            data_dir: root.join("data"),
            resource_root: root.join("resources"),
            secrets_dir: Some(root.join(".godlypanel-secrets")),
            port,
            app_version: "9.9.9".into(),
            self_update: true,
            app_dir: root.join("app"),
            app_exe: root.join("app").join("GodlyPanel.exe"),
            godlyd: PathBuf::from("/bin/godlyd"),
        }
    }

    fn get<'a>(spec: &'a Spec, key: &str) -> Option<&'a str> {
        spec.env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn configured_port_rules_match_index_cjs() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(read_configured_port(root.path()), 8765);
        fs::write(root.path().join("config.json"), r#"{"http":{"port":9100}}"#).unwrap();
        assert_eq!(read_configured_port(root.path()), 9100);
        fs::write(
            root.path().join("config.json"),
            r#"{"http":{"port":"9200"}}"#,
        )
        .unwrap();
        assert_eq!(read_configured_port(root.path()), 9200);
        for bad in [
            r#"{"http":{"port":80}}"#,
            r#"{"http":{"port":70000}}"#,
            r#"{"http":{"port":true}}"#,
            r#"{"http":{}}"#,
            r#"{"http":{"port":8765.5}}"#,
            "not json",
        ] {
            fs::write(root.path().join("config.json"), bad).unwrap();
            assert_eq!(read_configured_port(root.path()), 8765, "{bad}");
        }
    }

    #[test]
    fn rust_stack_is_godlyd_alone_on_the_public_port_with_every_owner() {
        let root = tempfile::tempdir().unwrap();
        let c = cfg(root.path(), 9100);
        let specs = build_specs(&c).unwrap();
        assert_eq!(specs.len(), 1);

        let godlyd = &specs[0];
        assert_eq!(godlyd.label, "godlyd");
        assert_eq!(godlyd.program, PathBuf::from("/bin/godlyd"));
        assert!(godlyd.args.is_empty());
        assert_eq!(godlyd.log_name, "godlyd.log");
        assert!(!godlyd.announces_ready);
        assert_eq!(get(godlyd, "GHP_PORT"), Some("9100"));
        assert_eq!(get(godlyd, "GP_UPSTREAM"), None, "no Node behind it");
        assert_eq!(
            get(godlyd, "GHP_DATA_DIR"),
            Some(path_text(&c.data_dir).as_str())
        );
        assert_eq!(get(godlyd, "GHP_APP_VERSION"), Some("9.9.9"));
        assert_eq!(get(godlyd, "GHP_SELF_UPDATE"), Some("1"));
        assert_eq!(get(godlyd, "GHP_SHELL_IPC"), Some("stdio"));
        assert_eq!(
            get(godlyd, "GHP_APP_EXE"),
            Some(path_text(&c.app_exe).as_str())
        );
        for flag in [
            "GP_PROCESS_OWNER",
            "GP_CONTENT_OWNER",
            "GP_OPS_OWNER",
            "GP_INTEGRATIONS_OWNER",
            "GP_PANEL_OWNER",
        ] {
            assert_eq!(get(godlyd, flag), Some("rust"), "{flag} on godlyd");
        }
    }

    #[test]
    fn rust_stack_refuses_ports_it_needs_itself() {
        let root = tempfile::tempdir().unwrap();
        for port in [8766, 8767] {
            assert_eq!(
                build_specs(&cfg(root.path(), port)),
                Err(StackError::PortReserved { port })
            );
        }
    }
}
