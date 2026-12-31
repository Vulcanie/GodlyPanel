//! Servers that share one install (the ARK: Survival Ascended maps) share the folder the game reads its settings from (Node's
//! `services/perServerConfig.js` and `data/configSync.js`). A server with `configSync: { dir, live }` keeps its own copy of
//! those files in `dir`; just before it starts, the copy is put where the game looks (`live`), and the shared folder is held
//! for a settle time after the launch so the next server's settings don't replace them before the game read them.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio::sync::OwnedMutexGuard;

use super::{name_of, str_field};
use crate::panel::PanelHost;

/// The app id of ARK: Survival Ascended.
pub(crate) const ASA_APP_ID: &str = "2430930";
const ASA_SETTINGS: &str = "ShooterGame\\Saved\\Config\\WindowsServer";
const ASA_FILES: [&str; 2] = ["GameUserSettings.ini", "Game.ini"];
/// The folder under the install where each map keeps its own copy.
pub(crate) const CONFIG_FOLDER: &str = "GodlyPanelConfigs";

/// How long the shared folder stays held after a launch, in milliseconds.
static SETTLE_MS: AtomicU64 = AtomicU64::new(15_000);

/// One lock per shared folder, so two servers starting together don't put their settings in each other's way.
static CHAINS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();

/// A server's `configSync`: its own folder and the shared paths the game reads, per file name.
struct ConfigSync {
    dir: PathBuf,
    live: Vec<(String, PathBuf)>,
}

impl ConfigSync {
    fn of(server: &Value) -> Option<ConfigSync> {
        let sync = server.get("configSync").and_then(Value::as_object)?;
        let dir = sync
            .get("dir")
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())?;
        let live = sync
            .get("live")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(name, path)| {
                        path.as_str()
                            .filter(|p| !p.is_empty())
                            .map(|p| (name.clone(), PathBuf::from(p)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(ConfigSync {
            dir: PathBuf::from(dir),
            live,
        })
    }

    /// The shared folder this server's settings go to: the folder of its first live file (Node's key).
    fn chain_key(&self) -> String {
        let shared = self
            .live
            .first()
            .map_or_else(|| self.dir.clone(), |(_, path)| path.clone());
        dirname(&shared.to_string_lossy()).to_lowercase()
    }
}

/// The folder part of a path, as Node's `path.dirname` gives it for both separators.
fn dirname(path: &str) -> String {
    match path.rfind(['\\', '/']) {
        None => ".".to_string(),
        Some(0) => path[..1].to_string(),
        Some(i) => path[..i].to_string(),
    }
}

/// Holds a server's shared folder from its settings being put in place until the settle time after its launch. Dropping it
/// (or [`ConfigHold::release`]) does that; with no runtime to wait on, it lets go at once.
pub(crate) struct ConfigHold {
    guard: Option<OwnedMutexGuard<()>>,
}

impl ConfigHold {
    fn none() -> ConfigHold {
        ConfigHold { guard: None }
    }

    /// Lets the shared folder go once the settle time has passed.
    #[allow(dead_code)]
    pub(crate) fn release(self) {}
}

impl Drop for ConfigHold {
    fn drop(&mut self) {
        let Some(guard) = self.guard.take() else {
            return;
        };
        let settle = Duration::from_millis(SETTLE_MS.load(Ordering::Relaxed));
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if !settle.is_zero() => {
                handle.spawn(async move {
                    tokio::time::sleep(settle).await;
                    drop(guard);
                });
            }
            _ => drop(guard),
        }
    }
}

async fn exists(path: &Path) -> bool {
    tokio::fs::metadata(path).await.is_ok()
}

async fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::copy(from, to).await.map(|_| ())
}

/// Takes in any file the game made in the shared folder that this server has no copy of yet. Never replaces a copy the
/// server already has (Node's `adoptMissingConfig`).
pub(crate) async fn adopt_missing_config(server: &Value) {
    let Some(sync) = ConfigSync::of(server) else {
        return;
    };
    for (name, live) in &sync.live {
        let own = sync.dir.join(name);
        if !exists(&own).await && exists(live).await {
            let _ = copy_file(live, &own).await;
        }
    }
}

/// Puts the server's own settings where the game reads them, before it is launched (Node's `applyServerConfig`). The
/// returned hold keeps the shared folder until the settle time after the launch. A server with no copy of its own yet
/// starts with whatever is in the shared folder, and that is kept as its copy.
#[allow(dead_code)]
pub(crate) async fn apply_server_config(server: &Value) -> io::Result<ConfigHold> {
    let Some(sync) = ConfigSync::of(server) else {
        return Ok(ConfigHold::none());
    };
    let lock = {
        let mut chains = CHAINS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        chains
            .entry(sync.chain_key())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let hold = ConfigHold {
        guard: Some(lock.lock_owned().await),
    };
    adopt_missing_config(server).await;
    for (name, live) in &sync.live {
        let own = sync.dir.join(name);
        if exists(&own).await {
            copy_file(&own, live).await?;
        }
    }
    Ok(hold)
}

/// The first letters of a start script's name when it is `Start_<slug>.bat` or `.sh` (case-insensitive), else `None`.
fn slug_from_script(file: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?i)^Start_(.+)\.(?:bat|sh)$").ok()?;
    re.captures(file)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

/// Node's name-to-folder rule: runs of characters other than letters, digits, `.`, `_` and `-` become one `-`, with no
/// dashes at either end.
fn sanitise(text: &str) -> String {
    let mut out = String::new();
    let mut in_run = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// The slug of a server's folder: its start script's `Start_<slug>` name, or else its own name.
fn slug_of(server: &Value) -> Option<String> {
    let script = str_field(server, "startScriptPath").unwrap_or("");
    let file = script.rsplit(['/', '\\']).next().unwrap_or("");
    let source = slug_from_script(file).unwrap_or_else(|| name_of(server));
    let slug = sanitise(&source);
    (!slug.is_empty()).then_some(slug)
}

/// The settings entry for one ASA map (Node's `asaConfigSync`): its own folder under the install, the shared files the game
/// reads, and the config paths into its folder. Returned as the patch to store on the server.
pub(crate) fn asa_config_sync(install_dir: &str, slug: &str) -> Value {
    let root = install_dir.trim_end_matches(['\\', '/']);
    // The install folder's own separator: a Linux host's paths start at `/`.
    let sep = if root.starts_with('/') { "/" } else { "\\" };
    let settings = ASA_SETTINGS.replace('\\', sep);
    let dir = format!("{root}{sep}{CONFIG_FOLDER}{sep}{slug}");
    let mut live = Map::new();
    let mut config_paths = Map::new();
    for name in ASA_FILES {
        live.insert(
            name.to_string(),
            json!(format!("{root}{sep}{settings}{sep}{name}")),
        );
        config_paths.insert(name.to_string(), json!(format!("{dir}{sep}{name}")));
    }
    json!({
        "configSync": { "dir": dir, "live": live },
        "configPaths": config_paths,
    })
}

/// Gives every ASA server saved before this change its own settings folder (Node's `migrateSharedConfigs`): its copy starts
/// as what the shared folder holds now, and its config paths point at that copy. A server already moved over is skipped.
#[allow(dead_code)]
pub(crate) async fn migrate_shared_configs(host: &PanelHost) {
    for server in host.content.servers.all().await {
        if server.get("configSync").is_some_and(Value::is_object)
            || server.get("updateAppId").and_then(Value::as_str) != Some(ASA_APP_ID)
        {
            continue;
        }
        let Some(install) = str_field(&server, "installDir") else {
            continue;
        };
        let Some(slug) = slug_of(&server) else {
            continue;
        };
        let wanted = asa_config_sync(install, &slug);
        let live: Map<String, Value> = wanted
            .pointer("/configSync/live")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let old = server
            .get("configPaths")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        // Only a server whose settings really are the shared files; one pointed somewhere else by hand is left as it is.
        let shared = !old.is_empty()
            && old.iter().all(|(name, file)| {
                match (live.get(name).and_then(Value::as_str), file.as_str()) {
                    (Some(shared), Some(file)) => file.to_lowercase() == shared.to_lowercase(),
                    _ => false,
                }
            });
        if !shared {
            continue;
        }
        let name = name_of(&server);
        let mut fresh = server.clone();
        if let (Some(fields), Some(patch)) = (fresh.as_object_mut(), wanted.as_object()) {
            for (key, value) in patch {
                fields.insert(key.clone(), value.clone());
            }
        }
        adopt_missing_config(&fresh).await;
        match host.content.servers.update(&name, wanted.clone()).await {
            Ok(_) => {
                let dir = wanted
                    .pointer("/configSync/dir")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                tracing::info!("[config] \"{name}\" now keeps its own settings in {dir}");
            }
            Err(err) => tracing::warn!("[config] couldn't give \"{name}\" its own settings: {err}"),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn dirname_takes_either_separator() {
        assert_eq!(dirname("C:\\a\\b\\file.ini"), "C:\\a\\b");
        assert_eq!(dirname("/x/y.ini"), "/x");
        assert_eq!(dirname("plain"), ".");
    }

    #[test]
    fn slug_comes_from_the_start_script() {
        assert_eq!(
            slug_from_script("Start_Ragnarok.bat").as_deref(),
            Some("Ragnarok")
        );
        assert_eq!(
            slug_from_script("start_TheIsland.BAT").as_deref(),
            Some("TheIsland")
        );
        assert_eq!(slug_from_script("Run.bat"), None);
    }

    #[test]
    fn sanitise_collapses_runs_and_trims() {
        assert_eq!(sanitise("The Island!!"), "The-Island");
        assert_eq!(sanitise("--a  b--"), "a-b");
        assert_eq!(sanitise("!!!"), "");
    }

    #[test]
    fn asa_paths_on_a_linux_host_use_forward_slashes() {
        let value = asa_config_sync("/srv/ark/", "Ragnarok");
        assert_eq!(
            value.pointer("/configSync/dir").and_then(Value::as_str),
            Some("/srv/ark/GodlyPanelConfigs/Ragnarok")
        );
        assert!(!value.to_string().contains('\\'), "{value}");
    }

    #[test]
    fn asa_paths_point_into_the_map_folder() {
        let value = asa_config_sync("D:\\Ark\\", "Ragnarok");
        assert_eq!(
            value.pointer("/configSync/dir").and_then(Value::as_str),
            Some("D:\\Ark\\GodlyPanelConfigs\\Ragnarok")
        );
        assert_eq!(
            value
                .pointer("/configSync/live/Game.ini")
                .and_then(Value::as_str),
            Some("D:\\Ark\\ShooterGame\\Saved\\Config\\WindowsServer\\Game.ini")
        );
        assert_eq!(
            value
                .pointer("/configPaths/GameUserSettings.ini")
                .and_then(Value::as_str),
            Some("D:\\Ark\\GodlyPanelConfigs\\Ragnarok\\GameUserSettings.ini")
        );
    }
}
