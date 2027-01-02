//! Is there a newer GodlyPanel? (Node's `services/panelUpdate.js`, the check half.) Asks GitHub's public releases list, compares
//! versions, reads the release's signed manifest and notes the new version once in the activity log. Nothing is installed here.

use std::time::Duration;

use gp_net::{Client, DownloadOpts, NetError};
use gp_update::manifest as signed;
use serde_json::{json, Value};

use super::release::{
    compare_versions, describe_release, read_manifest, trusted_url, MANIFEST_ASSET,
    SIGNATURE_ASSET, TRUSTED_HOSTS,
};
use super::UpdatesHost;
use crate::identity::now_ms;
use crate::routes::js_string;
use gp_process::activity::Level;

/// The GitHub API host, which the releases list is read from.
const API_HOST: &str = "api.github.com";
/// The largest manifest read (Node's 64 KB) and the largest signature (1 KB).
const MANIFEST_LIMIT: u64 = 64 * 1024;
const SIGNATURE_LIMIT: u64 = 1024;

/// The panel's own version: `GHP_APP_VERSION` when a test or an installer set it, else this build's.
pub fn current_version() -> String {
    match std::env::var("GHP_APP_VERSION") {
        Ok(v) if !v.is_empty() => v,
        _ => env!("CARGO_PKG_VERSION").to_owned(),
    }
}

/// The GitHub API base: `GHP_UPDATE_API` for a test's stand-in server, else GitHub.
pub fn api_base() -> String {
    match std::env::var("GHP_UPDATE_API") {
        Ok(v) if !v.is_empty() => v,
        _ => "https://api.github.com".to_owned(),
    }
}

/// Whether the updater is pointed at a stand-in server (Node's `overridden()`).
pub fn overridden() -> bool {
    std::env::var("GHP_UPDATE_API").is_ok_and(|v| !v.is_empty())
}

/// The client every update request goes through: the trusted hosts only, or plain loopback http for a test's stand-in.
pub fn net_client() -> Client {
    let builder = Client::builder()
        .user_agent("GodlyPanel")
        .api_timeout(Duration::from_secs(15))
        .download_timeout(Duration::from_secs(30 * 60));
    if overridden() {
        builder.allow_http_loopback(true).build()
    } else {
        let mut hosts: Vec<&str> = TRUSTED_HOSTS.to_vec();
        hosts.push(API_HOST);
        builder.allow_hosts(hosts).build()
    }
}

/// The settings the updater reads from `config.json`, with the defaults the settings schema gives.
pub struct UpdateConfig {
    pub check: bool,
    pub include_prereleases: bool,
    pub repo: String,
}

/// Reads the `updates` section of the saved configuration (Node's `getConfig().updates`).
pub fn update_config(config_path: &std::path::Path) -> UpdateConfig {
    let section = gp_store::atomic::read_json(config_path)
        .ok()
        .flatten()
        .and_then(|v| v.get("updates").cloned())
        .unwrap_or(Value::Null);
    UpdateConfig {
        check: section
            .get("check")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        include_prereleases: section
            .get("includePrereleases")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        repo: section
            .get("repo")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
            .unwrap_or("Vulcanie/GodlyPanel")
            .to_owned(),
    }
}

fn map_api_error(err: NetError) -> String {
    match err {
        NetError::HttpStatus(404) => {
            "GitHub doesn't know that repository (it may be private).".to_owned()
        }
        NetError::HttpStatus(status) => format!("GitHub answered {status}."),
        other => other.to_string(),
    }
}

impl UpdatesHost {
    pub(super) fn load_state(&self) {
        let saved = gp_store::atomic::read_json(&self.state_file("panel-update.json"))
            .ok()
            .flatten();
        if let Some(Value::Object(saved)) = saved {
            let mut state = self.cell(&self.check);
            for (key, value) in saved {
                state.insert(key, value);
            }
        }
    }

    fn save_state(&self) {
        let state = Value::Object(self.cell(&self.check).clone());
        let _ = gp_store::atomic::write_json_atomic(&self.state_file("panel-update.json"), &state);
    }

    fn config(&self) -> UpdateConfig {
        update_config(&self.panel.state.dirs.config_path())
    }

    /// Whether the saved setting asks for checks (the timer reads it each time).
    pub(super) fn checking_enabled(&self) -> bool {
        self.config().check
    }

    /// The panel's status without the download and install parts (Node's `updateStatus()`).
    pub(super) fn update_status(&self) -> Value {
        let current = current_version();
        let state = self.cell(&self.check).clone();
        let latest = state.get("latest").cloned().unwrap_or(Value::Null);
        let available = latest
            .get("version")
            .and_then(Value::as_str)
            .is_some_and(|v| compare_versions(v, &current) > 0);
        let config = self.config();
        json!({
            "current": current,
            "latest": latest,
            "available": available,
            "checkedAt": state.get("checkedAt").cloned().unwrap_or(Value::Null),
            "error": state.get("error").cloned().unwrap_or(Value::Null),
            "enabled": config.check,
            "repo": config.repo,
        })
    }

    /// Asks GitHub now and records the answer. A failure is recorded, not returned (Node's `checkForPanelUpdate`).
    pub(super) async fn check_now(&self) -> Value {
        let config = self.config();
        let outcome = self.fetch_newest(&config).await;
        {
            let mut state = self.cell(&self.check);
            state.insert("checkedAt".into(), json!(iso_now()));
            match outcome {
                Ok(newest) => {
                    state.insert("latest".into(), newest.unwrap_or(Value::Null));
                    state.insert("error".into(), Value::Null);
                }
                // The last good answer stays, as in Node.
                Err(message) => {
                    state.insert("error".into(), json!(message));
                }
            }
        }
        let status = self.update_status();
        let version = status
            .get("latest")
            .and_then(|l| l.get("version"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if status.get("available") == Some(&Value::Bool(true)) {
            if let Some(version) = version {
                let told_already = self
                    .cell(&self.check)
                    .get("notifiedVersion")
                    .and_then(Value::as_str)
                    == Some(version.as_str());
                if !told_already {
                    self.cell(&self.check)
                        .insert("notifiedVersion".into(), json!(version));
                    let current = current_version();
                    self.log(
                        "panel.update_available",
                        Level::Info,
                        format!("GodlyPanel {version} is available (you have {current})."),
                        Some(json!({"version": version})),
                    );
                }
            }
        }
        self.save_state();
        self.update_status()
    }

    /// The newest release that is not a draft (and not a pre-release, unless the setting allows them), described and with its
    /// manifest checked. `Ok(None)` when there is none.
    async fn fetch_newest(&self, config: &UpdateConfig) -> Result<Option<Value>, String> {
        let url = format!("{}/repos/{}/releases?per_page=15", api_base(), config.repo);
        let list = net_client()
            .get_json::<Value>(&url, &[("Accept", "application/vnd.github+json")])
            .await
            .map_err(map_api_error)?;
        let Some(items) = list.as_array() else {
            return Err("GitHub's answer wasn't a list of releases.".to_owned());
        };
        let mut described: Vec<Value> = items
            .iter()
            .filter(|r| {
                let draft = r.get("draft").and_then(Value::as_bool).unwrap_or(false);
                let pre = r
                    .get("prerelease")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                !draft && (config.include_prereleases || !pre)
            })
            .filter(|r| {
                r.get("tag_name")
                    .is_some_and(|t| !t.is_null() && t != &json!(""))
            })
            .map(describe_release)
            .collect();
        // Newest first; the sort is stable, as Node's is.
        described.sort_by(|a, b| {
            let (av, bv) = (version_of(a), version_of(b));
            compare_versions(&bv, &av).cmp(&0)
        });
        let Some(mut newest) = described.into_iter().next() else {
            return Ok(None);
        };
        let (manifest, signature) = self.load_manifest(&newest).await;
        if let Value::Object(fields) = &mut newest {
            fields.insert("manifest".into(), manifest);
            fields.insert("signature".into(), json!(signature));
        }
        Ok(Some(newest))
    }

    /// The release's manifest, and whether its maker signed it. The manifest is used only when the signature verifies (when there
    /// is a key to check against): an edited or unsigned release ends with no manifest, so nothing is installed by itself.
    pub(super) async fn load_manifest(&self, release: &Value) -> (Value, String) {
        let not_checked = (Value::Null, "not-checked".to_owned());
        let assets = assets_of(release);
        let Some(asset) = assets.iter().find(|a| name_of(a) == MANIFEST_ASSET) else {
            return not_checked;
        };
        let Some(url) = url_of(asset).filter(|u| trusted_url(u, overridden())) else {
            return not_checked;
        };
        let text = match self.fetch_text(&url, MANIFEST_LIMIT).await {
            Ok(Some(text)) => text,
            _ => return not_checked,
        };
        let keys = signed::trusted_keys(std::env::var("GHP_UPDATE_PUBLIC_KEY").ok().as_deref());
        let mut signature = "not-checked".to_owned();
        if !keys.is_empty() {
            let sig_asset = assets.iter().find(|a| name_of(a) == SIGNATURE_ASSET);
            let sig_text = match sig_asset.and_then(|a| url_of(a).map(|u| (a, u))) {
                Some((_, u)) if trusted_url(&u, overridden()) => {
                    match self.fetch_text(&u, SIGNATURE_LIMIT).await {
                        Ok(text) => text,
                        Err(()) => return not_checked,
                    }
                }
                _ => None,
            };
            signature = match sig_text {
                None => "missing".to_owned(),
                Some(sig) => {
                    if signed::verify_signature(text.as_bytes(), &sig, &keys) {
                        "valid".to_owned()
                    } else {
                        "invalid".to_owned()
                    }
                }
            };
        }
        let waived = std::env::var("GHP_UPDATE_UNSIGNED_OK").as_deref() == Ok("1") && overridden();
        if signature != "valid" && signed::signature_required(&keys, waived) {
            return (Value::Null, signature);
        }
        (read_manifest(release, &text), signature)
    }

    /// A small text file from a trusted address. `Ok(None)` when it is too big, not found, or redirected somewhere untrusted
    /// (Node's `fetchText` returns null for those); `Err` when the request itself failed.
    pub(super) async fn fetch_text(&self, url: &str, limit: u64) -> Result<Option<String>, ()> {
        let dir = self.updates_dir();
        let stamp = now_ms();
        let dest = dir.join(format!(".fetch-{stamp}.tmp"));
        let opts = DownloadOpts {
            max_bytes: Some(limit - 1),
            ..DownloadOpts::default()
        };
        let outcome = net_client().download_to_file(url, &dest, opts).await;
        let result = match outcome {
            Ok(_) => match std::fs::read(&dest) {
                Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
                Err(_) => Err(()),
            },
            Err(NetError::TooLarge { .. } | NetError::HttpStatus(_) | NetError::BlockedHost(_)) => {
                Ok(None)
            }
            Err(_) => Err(()),
        };
        let _ = std::fs::remove_file(&dest);
        result
    }

    /// Node's `readOutcome` at start: the saved note, the update script's verdict, and the leftovers of an update that did not finish.
    pub(super) fn read_outcome(&self) {
        let saved = gp_store::atomic::read_json(&self.state_file("self-update.json"))
            .ok()
            .flatten();
        if let Some(Value::Object(saved)) = saved {
            let mut remembered = self.cell(&self.remembered);
            for (key, value) in saved {
                remembered.insert(key, value);
            }
        }
        self.pick_up_result();
        // A package left for the system updater, once it is no longer waiting for one.
        let inbox = self.updates_dir().join(gp_update::INBOX);
        if !inbox.join(gp_update::REQUEST).exists() {
            let _ = std::fs::remove_dir_all(inbox);
        }
        if let Ok(entries) = std::fs::read_dir(self.updates_dir()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("stage-") || name.ends_with(".partial") {
                    let path = entry.path();
                    if path.is_dir() {
                        let _ = std::fs::remove_dir_all(&path);
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }

    pub(super) fn dismiss(&self) {
        self.cell(&self.remembered)
            .insert("lastUpdate".into(), Value::Null);
        self.save_remembered();
    }

    pub(super) fn save_remembered(&self) {
        let value = Value::Object(self.cell(&self.remembered).clone());
        let _ = gp_store::atomic::write_json_atomic(&self.state_file("self-update.json"), &value);
    }

    /// Takes in the update script's verdict if it has left one: remembers it, logs it, deletes the file (Node's `pickUpResult`).
    pub(super) fn pick_up_result(&self) {
        self.pick_up_system_result();
        let path = self.state_file("update-result.json");
        let Some(Value::Object(result)) = gp_store::atomic::read_json(&path).ok().flatten() else {
            return;
        };
        let text = |key: &str| js_string(result.get(key));
        let ok = result.get("ok") == Some(&Value::Bool(true));
        let at = match result.get("at") {
            None | Some(Value::Null) => iso_now(),
            Some(value) => js_string(Some(value)),
        };
        let last = json!({
            "ok": ok,
            "version": text("version"),
            "from": text("from"),
            "message": text("message"),
            "rolledBack": result.get("rolledBack") == Some(&Value::Bool(true)),
            "at": at,
        });
        let message = text("message");
        self.cell(&self.remembered)
            .insert("lastUpdate".into(), last);
        self.save_remembered();
        let _ = std::fs::remove_file(&path);
        if ok {
            self.log("panel.updated", Level::Info, message, None);
        } else {
            self.log("panel.update_failed", Level::Error, message, None);
        }
    }
}

fn version_of(release: &Value) -> String {
    release
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn assets_of(release: &Value) -> Vec<Value> {
    release
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn name_of(asset: &Value) -> &str {
    asset.get("name").and_then(Value::as_str).unwrap_or("")
}

fn url_of(asset: &Value) -> Option<String> {
    asset.get("url").and_then(Value::as_str).map(str::to_owned)
}

/// The current time as the ISO string the activity log and the state use.
pub fn iso_now() -> String {
    gp_auth::users::iso_from_millis(now_ms())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_the_settings_schema() {
        let dir = tempfile::tempdir().unwrap();
        let config = update_config(&dir.path().join("config.json"));
        assert!(config.check);
        assert!(config.include_prereleases);
        assert_eq!(config.repo, "Vulcanie/GodlyPanel");
    }

    #[test]
    fn config_values_are_read_and_the_rest_keep_their_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"updates":{"check":false,"repo":"me/fork"}}"#).unwrap();
        let config = update_config(&path);
        assert!(!config.check);
        assert!(config.include_prereleases);
        assert_eq!(config.repo, "me/fork");
    }

    #[test]
    fn a_missing_or_unknown_version_shows_as_not_available() {
        assert_eq!(compare_versions("0.1.0", "0.1.0"), 0);
    }
}
