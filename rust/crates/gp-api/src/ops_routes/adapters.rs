//! The real collaborators of the backup service: the engine's gate and RCON, the activity log and the live feed, the disk, the
//! server list, the pack blocks. Each one is a thin call into the process engine or the content store.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use gp_backup::destinations::{DestinationStore, FileSecretStore};
use gp_backup::layout::server_dir_name;
use gp_backup::ports::{
    BoxFuture, Disk, EventSink, FromProperty, PackBackup, PackBlock, RconSaver, SavePlan,
    ServerGate, ServerView, SleepSettle,
};
use gp_backup::replication::{ReplicationEvents, ServerDirs, ServerSlot};
use gp_core::paths::DataDirs;
use gp_games::{load_all_packs, Pack};
use gp_install::update::{EngineControl, ServerControl};
use gp_process::activity::{Activity, ActivityEvent, Level, Listener};
use gp_process::control::Engine;
use gp_process::poll::Poller;
use serde_json::{json, Value};

use crate::content::ContentHost;
use crate::host::{Feed, ProcessHost};
use crate::hub::Audience;

use super::config::PanelConfig;
use super::logs::{pack_logs, PackLog};

/// How long a started server has to answer before the backup gives up waiting (Node's `START_TIMEOUT_MS`).
const START_TIMEOUT: Duration = Duration::from_secs(300);
/// How often a start is polled while the backup waits for it.
const START_EVERY: Duration = Duration::from_secs(2);

/// Start, stop and "is it running" through the process engine.
pub struct EngineGate {
    control: EngineControl,
    engine: Arc<Engine>,
    poller: Arc<Poller>,
}

impl EngineGate {
    pub fn new(engine: Arc<Engine>, poller: Arc<Poller>) -> Self {
        Self {
            control: EngineControl::new(engine.clone()),
            engine,
            poller,
        }
    }
}

impl ServerGate for EngineGate {
    fn is_running<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool> {
        self.control.is_running(name)
    }

    fn is_fully_stopped<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let Some(entry) = self.engine.servers.get(name) else {
                return true;
            };
            !self.engine.find_processes(&entry).await.owned_running()
        })
    }

    fn stop_and_wait<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.control.stop(name)
    }

    fn start_and_wait<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            self.control.start(name).await?;
            let deadline = std::time::Instant::now() + START_TIMEOUT;
            while std::time::Instant::now() < deadline {
                if self
                    .poller
                    .poll_now(name)
                    .await
                    .is_some_and(|status| status.online)
                {
                    return Ok(true);
                }
                tokio::time::sleep(START_EVERY).await;
            }
            Ok(false)
        })
    }
}

/// Save commands and RCON through the engine. The save commands come from the game's profile.
pub struct EngineRcon {
    engine: Arc<Engine>,
}

impl EngineRcon {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }
}

impl RconSaver for EngineRcon {
    fn save_plan<'a>(&'a self, name: &'a str) -> BoxFuture<'a, SavePlan> {
        Box::pin(async move {
            let Some(entry) = self.engine.servers.get(name) else {
                return SavePlan::default();
            };
            let profile = self.engine.profiles.for_type(&entry.kind);
            SavePlan {
                save_command: profile.save.clone(),
                pause: profile.save_pause.clone(),
                rcon: entry.rcon_port.is_some()
                    && entry
                        .rcon_password
                        .as_deref()
                        .is_some_and(|p| !p.is_empty()),
            }
        })
    }

    fn send<'a>(&'a self, name: &'a str, command: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let entry = self
                .engine
                .servers
                .get(name)
                .ok_or_else(|| format!("{name} is not in servers.json"))?;
            self.engine
                .send_rcon_command(&entry, command)
                .await
                .map(|_| ())
                .map_err(|e| e.message)
        })
    }
}

/// The activity log (written to `state/activity.jsonl`, and handed to Node's listeners through the feed and the streams) and
/// the live progress of a backup or restore.
pub struct Events {
    activity: Activity,
    feed: Arc<Feed>,
}

impl Events {
    pub fn new(activity: Activity, feed: Arc<Feed>) -> Self {
        Self { activity, feed }
    }

    fn log(
        &self,
        kind: &str,
        level: Level,
        server: Option<&str>,
        message: &str,
        data: Option<Value>,
    ) {
        self.activity.log(ActivityEvent {
            kind: kind.to_string(),
            server: server.map(str::to_string),
            level,
            message: message.to_string(),
            data: data.filter(|v| !v.is_null()),
        });
    }
}

fn level_of(text: &str) -> Level {
    match text {
        "warn" => Level::Warn,
        "error" => Level::Error,
        _ => Level::Info,
    }
}

impl EventSink for Events {
    fn event(&self, kind: &str, level: &str, server: &str, message: &str, data: Option<Value>) {
        self.log(kind, level_of(level), Some(server), message, data);
    }

    fn progress(&self, server: &str, phase: &str, detail: Option<&str>) {
        // Node relays this to the browsers that may see the server's backups (index.js, relayBackupProgress).
        self.feed.push(json!({
            "type": "backup_progress",
            "serverName": server,
            "phase": phase,
            "detail": detail,
        }));
    }
}

impl ReplicationEvents for Events {
    fn activity(&self, kind: &str, level: &str, server: Option<&str>, message: &str, data: Value) {
        self.log(kind, level_of(level), server, message, Some(data));
    }
}

/// The activity listener: every entry the ops side writes also reaches the streams and Node's listeners, as the process
/// engine's own entries do (host.rs).
pub fn activity_listener(process: Arc<ProcessHost>) -> Listener {
    Arc::new(move |e: &ActivityEvent| {
        let mut event = json!({
            "t": gp_auth::users::iso_from_millis(crate::identity::now_ms()),
            "type": e.kind,
            "server": e.server,
            "level": e.level,
            "message": e.message,
        });
        if let (Some(data), Some(obj)) = (&e.data, event.as_object_mut()) {
            obj.insert("data".into(), data.clone());
        }
        process.feed.push(event.clone());
        process.hub.broadcast(
            &json!({ "type": "activity", "event": event }),
            &Audience::Permission {
                permission: "activity.view".into(),
                server: e.server.clone(),
            },
            &process.state.roles(),
        );
    })
}

/// Free space on a folder's drive. The folder is made first, as Node's `freeBytes` does.
pub struct SystemDisk;

impl Disk for SystemDisk {
    fn free_bytes(&self, dir: &Path) -> Result<u64, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        gp_backup::destinations::free_bytes(dir)
            .ok_or_else(|| format!("no drive matches {}", dir.display()))
    }
}

/// The servers the replication code walks, kept as a list of names that the content store's changes refresh. The backup
/// folders are worked out from the panel's current backup root when they are asked for.
pub struct ServerIndex {
    names: RwLock<Vec<String>>,
    config: Arc<PanelConfig>,
}

impl ServerIndex {
    pub fn new(config: Arc<PanelConfig>) -> Self {
        Self {
            names: RwLock::new(Vec::new()),
            config,
        }
    }

    /// Reads the names from the content store.
    pub async fn refresh(&self, content: &ContentHost) {
        let names: Vec<String> = content
            .servers
            .all()
            .await
            .iter()
            .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        if let Ok(mut slot) = self.names.write() {
            *slot = names;
        }
    }
}

impl ServerDirs for ServerIndex {
    fn servers(&self) -> Vec<ServerSlot> {
        let root = self.config.root();
        let names = self.names.read().map(|n| n.clone()).unwrap_or_default();
        names
            .into_iter()
            .map(|name| {
                let backup_dir = root.join(server_dir_name(&name));
                ServerSlot { name, backup_dir }
            })
            .collect()
    }
}

/// The pack blocks of every game pack, by game id. Read once at start; a pack that does not load is logged and left out.
#[derive(Default)]
pub struct PackIndex {
    by_id: HashMap<String, PackBackup>,
    logs: HashMap<String, Vec<PackLog>>,
}

impl PackIndex {
    pub fn load(games_dir: &Path) -> PackIndex {
        match load_all_packs(games_dir) {
            Ok(packs) => PackIndex {
                by_id: packs.iter().map(pack_backup).collect(),
                logs: packs
                    .iter()
                    .map(|p| (p.id.clone(), pack_logs(&p.value)))
                    .collect(),
            },
            Err(err) => {
                tracing::warn!("the game packs did not load for backups: {err}");
                PackIndex::default()
            }
        }
    }

    pub fn get(&self, game_id: &str) -> Option<PackBackup> {
        self.by_id.get(game_id).cloned()
    }

    /// The log folders and files of a game (`[[log]]` blocks), with the install's layout folder applied.
    pub fn logs(&self, game_id: &str) -> Vec<PackLog> {
        self.logs.get(game_id).cloned().unwrap_or_default()
    }
}

fn pack_backup(pack: &Pack) -> (String, PackBackup) {
    let value = &pack.value;
    let layout_root = value
        .pointer("/install/layout_root")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let blocks = value
        .get("backup")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(block_of).collect())
        .unwrap_or_default();
    (
        pack.id.clone(),
        PackBackup {
            layout_root,
            blocks,
        },
    )
}

fn block_of(block: &Value) -> PackBlock {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let from_property = block.get("from_property").map(|fp| FromProperty {
        file: text(fp.get("file")).unwrap_or_default(),
        key: text(fp.get("key")).unwrap_or_default(),
        default: text(fp.get("default")).unwrap_or_default(),
        suffix: text(fp.get("suffix")),
    });
    PackBlock {
        path: text(block.get("path")),
        from_property,
        label: text(block.get("label")).unwrap_or_default(),
        exclude: block
            .get("exclude")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// A server as the backup code sees it, from its `servers.json` entry and its game pack.
pub async fn server_view(
    content: &ContentHost,
    packs: &PackIndex,
    name: &str,
) -> Option<ServerView> {
    let entry = content.servers.get(name).await?;
    let path = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let kind = entry
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Some(ServerView {
        name: name.to_string(),
        install_dir: path("installDir"),
        working_dir: path("workingDir"),
        start_script: path("startScriptPath"),
        template_type: template_id(&kind, &entry).map(str::to_string),
        pack_backup: packs.get(&kind),
    })
}

/// The saved destinations, over `state/backup-destinations.json`; the S3 secrets go to the secrets file.
pub fn destinations(dirs: &DataDirs, config: Arc<PanelConfig>) -> DestinationStore {
    DestinationStore::open(
        dirs.data_dir.join("state").join("backup-destinations.json"),
        Arc::new(FileSecretStore::new(dirs.secrets_path())),
        config,
    )
}

/// The settle pause after a save command: 5 seconds, as Node.
pub fn settle() -> SleepSettle {
    SleepSettle(Duration::from_secs(5))
}

/// Node's `templateOfServer(server).id`: the game template a `servers.json` entry belongs to. Most templates are named
/// after the entry's `type`; these four are not (ARK picks ASA or ASE by app id, any other app id falling to ASA).
fn template_id<'a>(kind: &'a str, entry: &Value) -> Option<&'a str> {
    let app = match entry.get("updateAppId") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    match kind {
        "" => None,
        "ark" if app == "376030" => Some("ark-ase"),
        "ark" => Some("ark-asa"),
        "rune" => Some("dragonwilds"),
        "Palword" => Some("palworld"),
        "minecraft" => Some("minecraft-modpack"),
        other => Some(other),
    }
}
