//! One server entry as stored in `<data>/servers.json`, reduced to the fields that process control needs.
//!
//! Only the fields Node's process code reads are typed here. Every other key in the entry (ids, session
//! names, config paths, ...) is ignored, and it stays in the file because only the Node side writes it
//! during the handover. Port numbers are read tolerantly: the Node app has stored them as numbers and as
//! text at different times, and an empty value means "not set".

use std::path::PathBuf;

use gp_games::Launch;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// A server as the process engine sees it. Field names follow the JSON keys (`type` is `kind` here).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ServerEntry {
    #[serde(deserialize_with = "string_or_empty")]
    pub name: String,
    /// The game kind (`minecraft`, `valheim`, `subsistence`, ...).
    #[serde(rename = "type", deserialize_with = "string_or_empty")]
    pub kind: String,
    pub host: Option<String>,
    #[serde(deserialize_with = "lenient_port")]
    pub port: Option<u16>,
    #[serde(deserialize_with = "lenient_port")]
    pub query_port: Option<u16>,
    /// The Gamedig protocol name, when it differs from `kind`.
    pub query_protocol: Option<String>,
    /// How the poller finds the server: `rcon`, `gamedig` or `process`.
    pub method: Option<String>,
    #[serde(deserialize_with = "lenient_port")]
    pub rcon_port: Option<u16>,
    pub rcon_password: Option<String>,
    #[serde(deserialize_with = "lenient_port")]
    pub telnet_port: Option<u16>,
    pub telnet_save_command: Option<String>,
    /// The program's image name, used to find its running process (for example `Server.exe`).
    pub process_name: Option<String>,
    pub install_dir: Option<String>,
    pub working_dir: Option<String>,
    pub start_script_path: Option<String>,
    pub skip_working_dir: Option<bool>,
    /// The window mode the user asked for: `minimized`, `hidden` or `windowless`.
    pub window_mode: Option<String>,
    /// How to start the program directly. A launch that does not parse is treated as absent instead of
    /// hiding the whole server from the list.
    #[serde(deserialize_with = "lenient_launch")]
    pub launch: Option<Launch>,
}

impl ServerEntry {
    /// The folders the server's own program may run from: `installDir` and `workingDir` when they are set,
    /// in that order (the Node `serverRoots`). They are returned as written; comparing them case-blind or
    /// by resolved path is left to the caller.
    pub fn roots(&self) -> Vec<PathBuf> {
        [self.install_dir.as_deref(), self.working_dir.as_deref()]
            .into_iter()
            .flatten()
            .filter(|folder| !folder.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    /// Whether the start script should run without a `-WorkingDir`. Node defaults this to true for
    /// `subsistence`, whose launcher refuses a forced working directory.
    pub fn skips_working_dir(&self) -> bool {
        self.skip_working_dir.unwrap_or(self.kind == "subsistence")
    }
}

/// Reads a text field, treating `null` as an empty string.
fn string_or_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// A port from a JSON number or a numeric string. `null`, an empty string, zero, a fraction and anything
/// outside 1 to 65535 all read as `None` (Node checks these as falsy or not integers).
fn lenient_port<'de, D>(deserializer: D) -> Result<Option<u16>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.as_ref().and_then(port_from))
}

fn port_from(value: &Value) -> Option<u16> {
    let number = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if number.fract() != 0.0 || number < 1.0 || number > f64::from(u16::MAX) {
        return None;
    }
    // The range and whole-number checks above make this cast exact.
    Some(number as u16)
}

/// A launch definition that does not match the expected shape reads as `None`.
fn lenient_launch<'de, D>(deserializer: D) -> Result<Option<Launch>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value::<Launch>(value).ok()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// An entry shaped the way `serverStore.js` writes it, with keys this module does not know about.
    const NODE_ENTRY: &str = r#"{
        "id": "3f2c",
        "createdAt": "2026-01-02T03:04:05.000Z",
        "source": "created",
        "name": "Valheim One",
        "type": "valheim",
        "host": "203.0.113.5",
        "port": 2456,
        "queryPort": "2457",
        "queryProtocol": "valheim",
        "method": "gamedig",
        "rconPort": 0,
        "rconPassword": "secret",
        "telnetPort": null,
        "telnetSaveCommand": "saveworld 1",
        "processName": "valheim_server.exe",
        "installDir": "D:\\Games\\Valheim",
        "workingDir": "",
        "startScriptPath": "D:\\Games\\Valheim\\start.bat",
        "skipWorkingDir": true,
        "windowMode": "hidden",
        "configPaths": ["a.cfg", "b.cfg"],
        "sessionName": "Friends",
        "futureKey": {"anything": [1, 2, 3]},
        "launch": {
            "exe": "D:\\Games\\Valheim\\valheim_server.exe",
            "args": "-name x",
            "argv": ["-name", "x"],
            "cwd": "D:\\Games\\Valheim",
            "env": {"SteamAppId": "892970"},
            "files": [{"path": "D:\\Games\\Valheim\\steam_appid.txt", "text": "892970"}],
            "priority": "high",
            "fromPack": true,
            "somethingNew": 1
        }
    }"#;

    #[test]
    fn reads_the_node_shape_and_ignores_unknown_keys() {
        let entry: ServerEntry = serde_json::from_str(NODE_ENTRY).expect("parses");
        assert_eq!(entry.name, "Valheim One");
        assert_eq!(entry.kind, "valheim");
        assert_eq!(entry.host.as_deref(), Some("203.0.113.5"));
        assert_eq!(entry.port, Some(2456));
        assert_eq!(entry.query_port, Some(2457));
        assert_eq!(entry.query_protocol.as_deref(), Some("valheim"));
        assert_eq!(entry.method.as_deref(), Some("gamedig"));
        assert_eq!(entry.rcon_port, None, "zero is treated as not set");
        assert_eq!(entry.rcon_password.as_deref(), Some("secret"));
        assert_eq!(entry.telnet_port, None);
        assert_eq!(entry.telnet_save_command.as_deref(), Some("saveworld 1"));
        assert_eq!(entry.process_name.as_deref(), Some("valheim_server.exe"));
        assert_eq!(entry.window_mode.as_deref(), Some("hidden"));
        assert!(entry.skips_working_dir());

        let launch = entry.launch.expect("launch parsed");
        assert_eq!(launch.exe, "D:\\Games\\Valheim\\valheim_server.exe");
        assert_eq!(launch.argv, vec!["-name", "x"]);
        assert_eq!(
            launch.env.get("SteamAppId").map(String::as_str),
            Some("892970")
        );
        assert_eq!(launch.files.len(), 1);
        assert!(launch.from_pack);
    }

    #[test]
    fn roots_are_the_set_folders_in_order() {
        let both: ServerEntry =
            serde_json::from_str(r#"{"installDir": "C:\\a", "workingDir": "C:\\b"}"#).unwrap();
        assert_eq!(
            both.roots(),
            vec![PathBuf::from("C:\\a"), PathBuf::from("C:\\b")]
        );

        let only_working: ServerEntry =
            serde_json::from_str(r#"{"installDir": "", "workingDir": "C:\\b"}"#).unwrap();
        assert_eq!(only_working.roots(), vec![PathBuf::from("C:\\b")]);

        let none: ServerEntry = serde_json::from_str("{}").unwrap();
        assert!(none.roots().is_empty());
    }

    #[test]
    fn numbers_may_be_numbers_or_numeric_strings() {
        let entry: ServerEntry = serde_json::from_str(
            r#"{"port": 27015.0, "queryPort": " 27016 ", "rconPort": "", "telnetPort": 70000, "name": null}"#,
        )
        .unwrap();
        assert_eq!(entry.port, Some(27015));
        assert_eq!(entry.query_port, Some(27016));
        assert_eq!(entry.rcon_port, None, "empty string is not set");
        assert_eq!(entry.telnet_port, None, "out of range is not set");
        assert_eq!(entry.name, "", "null name reads as empty");
    }

    #[test]
    fn a_broken_launch_does_not_drop_the_server() {
        let entry: ServerEntry =
            serde_json::from_str(r#"{"name": "Kept", "type": "minecraft", "launch": {"exe": 42}}"#)
                .unwrap();
        assert_eq!(entry.name, "Kept");
        assert!(entry.launch.is_none());
    }

    #[test]
    fn subsistence_skips_the_working_dir_unless_told_otherwise() {
        let by_kind: ServerEntry = serde_json::from_str(r#"{"type": "subsistence"}"#).unwrap();
        assert!(by_kind.skips_working_dir());
        let told_no: ServerEntry =
            serde_json::from_str(r#"{"type": "subsistence", "skipWorkingDir": false}"#).unwrap();
        assert!(!told_no.skips_working_dir());
        let other: ServerEntry = serde_json::from_str(r#"{"type": "minecraft"}"#).unwrap();
        assert!(!other.skips_working_dir());
    }
}
