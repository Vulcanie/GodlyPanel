//! `config.json` and `secrets.json` as the settings routes write them (Node's `configStore.js` and `secretsStore.js`). One writer at a
//! time, as Node's write queue; every write is atomic and keeps the keys this build does not know.

use std::path::Path;
use std::sync::Mutex;

use gp_core::paths::DataDirs;
use serde_json::{Map, Value};

use super::schema::{changed_paths, coerce, restart_required};

/// Serialises every settings write (Node's `createWriteQueue`).
static WRITES: Mutex<()> = Mutex::new(());

/// The secret keys Node keeps, in Node's order. `destinationKeys` is an object and is not listed to the settings screen.
const SECRET_FIELDS: [&str; 13] = [
    "jwtSecret",
    "adminPasswordHash",
    "guestPasswordHash",
    "discordWebhookUrl",
    "discordUpdateWebhookUrl",
    "curseForgeApiKey",
    "fixedRconPassword",
    "alertWebhookUrl",
    "auditWebhookUrl",
    "smtpPassword",
    "discordBotToken",
    "cloudflareTunnelToken",
    "destinationKeys",
];

/// The secret fields a settings request may set (Node's `allowed` list in `PUT /secrets`).
pub const SETTABLE_SECRETS: [&str; 8] = [
    "discordWebhookUrl",
    "discordUpdateWebhookUrl",
    "curseForgeApiKey",
    "fixedRconPassword",
    "alertWebhookUrl",
    "auditWebhookUrl",
    "smtpPassword",
    "discordBotToken",
];

/// The stored `config.json` as a document, or `None` when it is missing or not valid JSON.
fn stored_config(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

/// The config as the panel holds it: the stored document coerced into range (Node's `current`).
pub fn current(dirs: &DataDirs) -> Value {
    coerce(stored_config(&dirs.config_path()).as_ref()).0
}

/// What a successful patch reports back.
pub struct Patched {
    pub config: Value,
    pub issues: Vec<String>,
    pub restart_required: Vec<&'static str>,
}

/// Applies a partial config (Node's `patchConfig`): a section given as an object is merged shallowly into the current one,
/// anything else replaces the key. The result is coerced, written and reported with what needs a restart.
pub fn patch(dirs: &DataDirs, partial: &Map<String, Value>) -> Result<Patched, String> {
    let _turn = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let before = current(dirs);
    let mut merged = before.clone();
    for (key, value) in partial {
        if key == "__proto__" {
            continue;
        }
        let section = value.is_object() && merged.get(key).is_some_and(Value::is_object);
        if section {
            if let (Some(target), Some(source)) = (
                merged.get_mut(key).and_then(Value::as_object_mut),
                value.as_object(),
            ) {
                for (k, v) in source {
                    target.insert(k.clone(), v.clone());
                }
            }
        } else if let Some(map) = merged.as_object_mut() {
            map.insert(key.clone(), value.clone());
        }
    }
    let (config, issues) = coerce(Some(&merged));
    let changed = changed_paths(&before, &config);
    gp_store::atomic::write_json_atomic(&dirs.config_path(), &config).map_err(|e| e.to_string())?;
    let resolved = super::schema::resolved(&config, &dirs.data_dir);
    Ok(Patched {
        config: resolved,
        issues,
        restart_required: restart_required(&changed),
    })
}

/// The stored secrets merged over Node's empty set (Node's `{ ...EMPTY, ...stored }`).
fn secrets_map(dirs: &DataDirs) -> Map<String, Value> {
    let mut out = empty_secrets();
    if let Ok(Some(Value::Object(stored))) = gp_store::atomic::read_json(&dirs.secrets_path()) {
        for (key, value) in stored {
            out.insert(key, value);
        }
    }
    out
}

fn empty_secrets() -> Map<String, Value> {
    let mut out = Map::new();
    for key in SECRET_FIELDS {
        let value = if key == "destinationKeys" {
            Value::Object(Map::new())
        } else {
            Value::String(String::new())
        };
        out.insert(key.to_string(), value);
    }
    out
}

/// Sets the given secrets and writes the file (Node's `patchSecrets`). Returns nothing: the answer is `describe`.
pub fn patch_secrets(dirs: &DataDirs, patch: &Map<String, Value>) -> Result<(), String> {
    let _turn = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = secrets_map(dirs);
    for (key, value) in patch {
        current.insert(key.clone(), value.clone());
    }
    let path = dirs.secrets_path();
    gp_store::atomic::write_json_atomic(&path, &Value::Object(current))
        .map_err(|e| e.to_string())?;
    // The rewrite may have made a new file with the default mode; the keys in it are for this account only.
    gp_auth::secrets::restrict(&path);
    Ok(())
}

/// Which secrets are set, without their values (Node's `describeSecrets`).
pub fn describe_secrets(dirs: &DataDirs) -> Value {
    let current = secrets_map(dirs);
    let mut out = Map::new();
    for key in SECRET_FIELDS {
        if key == "destinationKeys" {
            continue;
        }
        let set = crate::routes::truthy(current.get(key));
        out.insert(key.to_string(), Value::Bool(set));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    fn dirs_in(root: &Path) -> DataDirs {
        DataDirs::new(root.join("data"), root.join("secrets"), None)
    }

    #[test]
    fn a_missing_config_reads_as_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = dirs_in(dir.path());
        assert_eq!(current(&dirs), coerce(None).0);
    }

    #[test]
    fn patch_merges_sections_writes_and_reports_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = dirs_in(dir.path());
        let mut partial = Map::new();
        partial.insert("http".into(), json!({ "port": 9001 }));
        partial.insert("discord".into(), json!({ "botEnabled": true }));
        partial.insert("futureKey".into(), json!("kept"));
        let patched = patch(&dirs, &partial).unwrap();
        assert_eq!(patched.restart_required, vec!["http.port"]);
        assert_eq!(patched.config["http"]["port"], json!(9001));
        assert_eq!(patched.config["http"]["bindAll"], json!(true));
        assert_eq!(patched.config["discord"]["botEnabled"], json!(true));
        let on_disk = stored_config(&dirs.config_path()).unwrap();
        assert_eq!(on_disk["futureKey"], json!("kept"));
        assert_eq!(on_disk["schemaVersion"], json!(1));
        // Writing again with nothing changed reports no restart.
        let again = patch(&dirs, &Map::new()).unwrap();
        assert!(again.restart_required.is_empty());
    }

    #[test]
    fn secrets_never_show_values_and_keep_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = dirs_in(dir.path());
        std::fs::create_dir_all(dir.path().join("secrets")).unwrap();
        std::fs::write(dirs.secrets_path(), r#"{"jwtSecret":"abc","proxyKey":"k"}"#).unwrap();
        let mut patch_body = Map::new();
        patch_body.insert("discordBotToken".into(), json!("bot-token"));
        patch_secrets(&dirs, &patch_body).unwrap();
        let described = describe_secrets(&dirs);
        assert_eq!(described["jwtSecret"], json!(true));
        assert_eq!(described["discordBotToken"], json!(true));
        assert_eq!(described["smtpPassword"], json!(false));
        assert!(described.get("destinationKeys").is_none());
        assert!(!described.to_string().contains("bot-token"));
        let stored = gp_store::atomic::read_json(&dirs.secrets_path())
            .unwrap()
            .unwrap();
        assert_eq!(stored["proxyKey"], json!("k"));
        assert_eq!(stored["discordBotToken"], json!("bot-token"));
    }
}
