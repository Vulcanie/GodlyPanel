//! The player lists kept in files (Node's `playerAdmin.js`): where each game keeps them, how they are read and written, and
//! Minecraft's operators with their levels and UUIDs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gp_backup::ports::ServerView;
use gp_backup::settings::ServerBackupOptions;
use gp_backup::specs::{specs_for, Env};
use md5::{Digest, Md5};
use serde_json::{json, Map, Value};

use super::games::{self, Folder, Game, Kind};
use super::{Failure, PlayersHost};

/// Minecraft's operator levels and what each can do (Node's `MC_OP_LEVELS`).
const MC_OP_LEVELS: [(i64, &str, &str); 4] = [
    (
        1,
        "Moderator",
        "Can build inside the spawn protection area. Nothing else.",
    ),
    (
        2,
        "Gamemaster",
        "Cheats: /gamemode, /give, /tp, /effect, /gamerule, /summon, command blocks.",
    ),
    (
        3,
        "Admin",
        "Manages players: /op, /deop, /kick, /ban, /pardon, /whitelist.",
    ),
    (4, "Owner", "Everything, including /stop and /save-all."),
];

/// The level Minecraft gives an operator when nothing says otherwise.
const MC_DEFAULT_OP_LEVEL: i64 = 4;

/// A text value of a server record, or `""` (Node's `server.workingDir || server.installDir`).
fn text_field(server: &Value, key: &str) -> Option<PathBuf> {
    server
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Node's `server.workingDir || server.installDir || ""`.
pub fn working_dir(server: &Value) -> PathBuf {
    text_field(server, "workingDir")
        .or_else(|| text_field(server, "installDir"))
        .unwrap_or_default()
}

/// Node's `listFolder`: where a game keeps its lists.
pub fn folder_of(host: &PlayersHost, game: &Game, server: &Value) -> Result<PathBuf, Failure> {
    match game.folder {
        Some(Folder::Userdata) => Ok(working_dir(server).join("userdata")),
        Some(Folder::VRisingSettings) => Ok(working_dir(server).join("save-data").join("Settings")),
        Some(Folder::Working) => Ok(working_dir(server)),
        Some(Folder::Saves) | None => save_folder(host, server),
    }
}

/// The game's save folder, as the backup settings name it (Node's `backupSpecsFor(server).specs[0]`).
fn save_folder(host: &PlayersHost, server: &Value) -> Result<PathBuf, Failure> {
    let kind = server
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let view = ServerView {
        name: super::name_of(server),
        install_dir: text_field(server, "installDir"),
        working_dir: text_field(server, "workingDir"),
        start_script: text_field(server, "startScriptPath"),
        template_type: Some(kind.to_string()),
        pack_backup: None,
    };
    let env = Env::from_process(Some(host.panel.state.dirs.data_dir.clone()));
    let found = specs_for(&view, &ServerBackupOptions::default(), &env);
    found
        .specs
        .first()
        .map(|spec| spec.path.clone())
        .ok_or_else(|| {
            Failure::refused(
                409,
                "no_folder",
                "Couldn't work out where this game keeps its player lists.",
            )
        })
}

/// Node's `readFile(...)` for a list: a missing file is empty, anything else that goes wrong is an error.
pub fn read_text(file: &Path) -> Result<String, Failure> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(Failure::Broke(err.to_string())),
    }
}

/// Writes a list file: a copy of the old one as `.bak`, then the new text in one step (Node's `writeList`).
pub fn write_text(file: &Path, text: &str) -> Result<(), Failure> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Failure::Broke(e.to_string()))?;
    }
    gp_fs::atomic::write_atomic(file, text.as_bytes(), true)
        .map_err(|e| Failure::Broke(e.to_string()))
}

/// Node's `parseLines`: one id per line, comments (`//` and `#`) and blank lines left out.
pub fn parse_lines(text: &str) -> Vec<Value> {
    text.split('\n')
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with('#'))
        .map(|id| json!({ "id": id }))
        .collect()
}

/// A value that JavaScript would see as present (`undefined` is absent; `null` counts as present).
fn present<'a>(object: &'a Value, key: &str) -> Option<&'a Value> {
    object.get(key)
}

/// One entry of Minecraft's JSON list, shaped as Node's `parseMcJson` shapes it (absent fields are left out, as `JSON.stringify`
/// leaves out `undefined`).
fn mc_entry(e: &Value) -> Value {
    let mut out = Map::new();
    let name = present(e, "name");
    let uuid = present(e, "uuid");
    let id = match name {
        Some(n) if !n.is_null() => Some(n.clone()),
        _ => uuid.cloned(),
    };
    if let Some(v) = id {
        out.insert("id".into(), v);
    }
    for key in ["name", "uuid", "reason", "level", "bypassesPlayerLimit"] {
        if let Some(v) = present(e, key) {
            out.insert(key.into(), v.clone());
        }
    }
    Value::Object(out)
}

/// Node's `parseMcJson`: the entries of a Minecraft JSON list; anything that isn't one is an empty list.
pub fn parse_mc_json(text: &str) -> Vec<Value> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(items)) => {
            // A null entry makes Node's map throw, which the parser turns into an empty list.
            if items.iter().any(Value::is_null) {
                return Vec::new();
            }
            items.iter().map(mc_entry).collect()
        }
        _ => Vec::new(),
    }
}

/// Reads one list of a game as Node's `readLists` does (the entries, and for Minecraft's operators the levels).
pub fn read_lists(host: &PlayersHost, game: &Game, server: &Value) -> Result<Vec<Value>, Failure> {
    let folder = folder_of(host, game, server)?;
    let mut out = Vec::new();
    for list in game.lists {
        let Some(file_name) = list.file else {
            // Node joins a missing file name, which throws; the page shows that message.
            return Err(Failure::Broke(
                "The \"path\" argument must be of type string. Received undefined".into(),
            ));
        };
        let file = folder.join(file_name);
        let text = read_text(&file)?;
        let entries = match list.kind {
            Some(Kind::McJson) => parse_mc_json(&text),
            _ => parse_lines(&text),
        };
        let mut row = Map::new();
        row.insert("id".into(), json!(list.id));
        row.insert("label".into(), json!(list.label));
        if let Some(kind) = list.kind {
            row.insert("kind".into(), json!(games::kind_name(kind)));
        }
        row.insert("readOnly".into(), json!(list.read_only));
        row.insert("file".into(), json!(file.to_string_lossy()));
        row.insert("entries".into(), Value::Array(entries));
        if server.get("type").and_then(Value::as_str) == Some("minecraft") && list.id == "admins" {
            let levels: Vec<Value> = MC_OP_LEVELS
                .iter()
                .map(|(level, name, description)| {
                    json!({ "level": level, "name": name, "description": description })
                })
                .collect();
            row.insert("levels".into(), Value::Array(levels));
            row.insert("defaultLevel".into(), json!(default_op_level(server)));
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// Node's `defaultOpLevel`: `op-permission-level` in server.properties, when it is 1 to 4; otherwise 4.
pub fn default_op_level(server: &Value) -> i64 {
    let text =
        std::fs::read_to_string(working_dir(server).join("server.properties")).unwrap_or_default();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("op-permission-level") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        if let Some(digit) = value
            .trim_start()
            .chars()
            .next()
            .and_then(|c| c.to_digit(10))
        {
            let level = i64::from(digit);
            if (1..=4).contains(&level) {
                return level;
            }
        }
    }
    MC_DEFAULT_OP_LEVEL
}

/// Node's `levelOf`: a whole number from 1 to 4, read the way `Number()` reads it.
pub fn level_of(value: Option<&Value>) -> Result<i64, Failure> {
    let n = js_number(value);
    if n.fract() == 0.0 && (1.0..=4.0).contains(&n) {
        return Ok(n as i64);
    }
    Err(Failure::refused(
        400,
        "bad_level",
        "An operator level is 1, 2, 3 or 4.",
    ))
}

/// `Number(value)` for a JSON value: `NaN` when it isn't a number in JavaScript's sense.
pub fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Some(_) => f64::NAN,
    }
}

/// Node's `minecraftUuid`: the offline UUID of a name, or the one Mojang has for it when the server is online.
pub async fn minecraft_uuid(server: &Value, name: &str) -> Result<String, Failure> {
    let properties =
        std::fs::read_to_string(working_dir(server).join("server.properties")).unwrap_or_default();
    let offline = properties.lines().any(|line| {
        let Some(rest) = line.trim_start().strip_prefix("online-mode") else {
            return false;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            return false;
        };
        value.trim().eq_ignore_ascii_case("false")
    });
    let hex = if offline {
        let digest = Md5::digest(format!("OfflinePlayer:{name}").as_bytes());
        let mut bytes: [u8; 16] = digest.into();
        bytes[6] = (bytes[6] & 0x0f) | 0x30;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    } else {
        mojang_profile(name).await.unwrap_or_default()
    };
    let valid = hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid {
        return Err(Failure::refused(
            404,
            "no_profile",
            format!("Couldn't find a Minecraft account called {name}. Check the spelling, or start the server and add them from there."),
        ));
    }
    let lower = hex.to_ascii_lowercase();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &lower[0..8],
        &lower[8..12],
        &lower[12..16],
        &lower[16..20],
        &lower[20..32]
    ))
}

/// The account id Mojang gives a name, if it has one (8 seconds at most, as Node).
async fn mojang_profile(name: &str) -> Option<String> {
    let (builder, base) = mojang_endpoint();
    let client = builder.api_timeout(Duration::from_secs(8)).build();
    let url = format!("{base}/users/profiles/minecraft/{name}");
    let body: Value = client.get_json(&url, &[]).await.ok()?;
    body.get("id").and_then(Value::as_str).map(str::to_string)
}

/// The real endpoint. Debug builds (the test daemon) may point it at a local stub with `GP_TEST_MOJANG_URL`.
#[cfg(debug_assertions)]
fn mojang_endpoint() -> (gp_net::ClientBuilder, String) {
    if let Ok(base) = std::env::var("GP_TEST_MOJANG_URL") {
        return (
            gp_net::Client::builder()
                .allow_hosts(["127.0.0.1"])
                .allow_http_loopback(true),
            base.trim_end_matches('/').to_string(),
        );
    }
    (
        gp_net::Client::builder().allow_hosts(["api.mojang.com"]),
        "https://api.mojang.com".to_string(),
    )
}

#[cfg(not(debug_assertions))]
fn mojang_endpoint() -> (gp_net::ClientBuilder, String) {
    (
        gp_net::Client::builder().allow_hosts(["api.mojang.com"]),
        "https://api.mojang.com".to_string(),
    )
}

/// Parses ops.json: an array, or the reason it can't be changed (Node's messages).
pub fn parse_operators(text: &str) -> Result<Vec<Value>, Failure> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(items)) => Ok(items),
        Ok(_) => Err(Failure::refused(
            409,
            "bad_file",
            "ops.json isn't a list, so it was not changed.",
        )),
        Err(_) => Err(Failure::refused(
            409,
            "bad_file",
            "ops.json can't be read (it isn't valid JSON), so it was not changed.",
        )),
    }
}

/// Node's `String(e.name).toLowerCase() === target.toLowerCase()` for an operator entry.
pub fn is_named(entry: &Value, target: &str) -> bool {
    let name = match entry.get("name") {
        None | Some(Value::Null) => {
            if entry.get("name").is_none() {
                "undefined".to_string()
            } else {
                "null".to_string()
            }
        }
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    name.to_lowercase() == target.to_lowercase()
}

/// Node's `JSON.stringify(data, null, 2) + "\n"`.
pub fn pretty_json(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "[]".into());
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_uuid_matches_the_game_formula() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let offline = json!({ "workingDir": std::env::temp_dir().join("gp-players-offline-uuid") });
        std::fs::create_dir_all(working_dir(&offline)).unwrap();
        std::fs::write(
            working_dir(&offline).join("server.properties"),
            "online-mode=false\n",
        )
        .unwrap();
        let got = rt.block_on(minecraft_uuid(&offline, "Steve")).unwrap();
        assert_eq!(got.len(), 36);
        assert_eq!(got.as_bytes()[14], b'3', "version 3 UUID");
    }

    #[test]
    fn lines_skip_comments_and_blanks() {
        let got = parse_lines("// header\r\n76561198000000001\r\n\r\n# note\n76561198000000002\n");
        let ids: Vec<&str> = got.iter().filter_map(|v| v["id"].as_str()).collect();
        assert_eq!(ids, vec!["76561198000000001", "76561198000000002"]);
    }

    #[test]
    fn mc_json_keeps_only_present_fields() {
        let got = parse_mc_json(r#"[{"uuid":"u1","name":"Steve","level":4}]"#);
        assert_eq!(
            got[0],
            json!({ "id": "Steve", "name": "Steve", "uuid": "u1", "level": 4 })
        );
        assert!(parse_mc_json("not json").is_empty());
        assert!(parse_mc_json("[null]").is_empty());
    }

    #[test]
    fn levels_are_one_to_four() {
        assert_eq!(level_of(Some(&json!(3))).unwrap(), 3);
        assert_eq!(level_of(Some(&json!("2"))).unwrap(), 2);
        assert!(level_of(Some(&json!(5))).is_err());
        assert!(level_of(Some(&json!(""))).is_err());
        assert!(level_of(None).is_err());
    }

    #[test]
    fn default_level_reads_server_properties() {
        let dir = std::env::temp_dir().join("gp-players-default-level");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.properties"), "op-permission-level=2\n").unwrap();
        assert_eq!(default_op_level(&json!({ "workingDir": dir })), 2);
        assert_eq!(
            default_op_level(&json!({ "workingDir": "C:/no-such-folder-xyz" })),
            4
        );
    }

    #[test]
    fn js_number_reads_like_number() {
        assert_eq!(js_number(Some(&json!(null))), 0.0);
        assert!(js_number(None).is_nan());
        assert_eq!(js_number(Some(&json!(true))), 1.0);
    }
}
