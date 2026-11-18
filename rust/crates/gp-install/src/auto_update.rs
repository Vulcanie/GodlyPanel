//! Automatic updates (Node's `services/autoUpdateService.js` and `autoUpdateSettings.js`).
//!
//! [`AutoUpdater::tick`] is the whole rule set and takes the time as an argument, so it can be tested without a clock.
//! [`AutoUpdater::run`] is the thin loop that calls it on an interval.
//!
//! The rollout follows Node: a build change on a branch opens a countdown for the servers opted in on that branch, with
//! warnings at 15, 10 and 5 minutes, and the update starts at 15 minutes. Node has no other update window.
//!
//! Differences from Node (ADR-013):
//! - The update takes the same server lock as a manual update (through [`UpdateService::update`]), so the two never
//!   overlap. A server that is busy is retried at the next tick.
//! - A rollout that fails is not marked as seen, so the next build check announces the change again and the countdown
//!   starts over. Node marks it seen either way, so a failed rollout is never retried.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::build_tracker::{self, AppInfoSource, BoxFuture, BuildError, TrackedServer};
use crate::steamcmd::{self, CancelToken};
use crate::update::{
    app_id_of, app_id_text, branch_of, install_dir_of, name_of, text_of, update_group, value_for,
    UpdateOptions, UpdateService,
};

/// The countdown from the first warning to the update (Node's 15 minutes).
pub const COUNTDOWN: Duration = Duration::from_secs(15 * 60);
/// The warnings, as (offset from the start, minutes remaining), the same as Node's `COUNTDOWN_STEPS`.
const NOTICES: [(Duration, u32); 3] = [
    (Duration::from_secs(0), 15),
    (Duration::from_secs(5 * 60), 10),
    (Duration::from_secs(10 * 60), 5),
];
/// ARK: Survival Ascended's shared install. Its countdown says "All ASA servers" rather than listing every map.
const ARK_ASA_APP_ID: u32 = 2_430_930;

/// Where the rollout's alerts and player warnings go. The real one posts to the Discord webhook and broadcasts over RCON;
/// neither is in this wave.
pub trait Notifier: Send + Sync {
    /// A message for the panel's alert channel (Node's `sendUpdateAlert`).
    fn alert<'a>(&'a self, message: &'a str) -> BoxFuture<'a, ()>;
    /// A message for the players of one server (Node's `broadcastToGroup`). The notifier decides whether it can reach them.
    fn broadcast<'a>(&'a self, server: &'a str, message: &'a str) -> BoxFuture<'a, ()>;
}

/// One app id on one branch: the key of a build change.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BuildKey {
    pub app_id: u32,
    pub branch: String,
}

/// What one tick did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// Countdowns that started on this tick.
    pub started: Vec<BuildKey>,
    /// Warnings sent on this tick.
    pub notices: usize,
    /// Rollouts that finished and were marked as seen.
    pub updated: Vec<BuildKey>,
    /// Rollouts that failed. They are not marked, so the next tick starts them again.
    pub failed: Vec<(BuildKey, String)>,
    /// Build changes with no server opted in on that branch. Not marked, as Node does.
    pub not_opted_in: Vec<BuildKey>,
    /// The build check itself failed; nothing else ran.
    pub check_error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct Rollout {
    key: BuildKey,
    old_build: String,
    new_build: String,
    started: Instant,
    notices_sent: usize,
    /// The opted-in servers the countdown is for.
    targets: Vec<String>,
}

/// The automatic update rule set. Holds the countdowns in progress.
pub struct AutoUpdater {
    update: Arc<UpdateService>,
    source: Arc<dyn AppInfoSource>,
    notifier: Arc<dyn Notifier>,
    rollouts: Vec<Rollout>,
}

impl AutoUpdater {
    /// `source` is the build check's SteamCMD (the real one, or a fake in tests).
    pub fn new(
        update: Arc<UpdateService>,
        source: Arc<dyn AppInfoSource>,
        notifier: Arc<dyn Notifier>,
    ) -> Self {
        Self {
            update,
            source,
            notifier,
            rollouts: Vec::new(),
        }
    }

    /// The number of countdowns in progress.
    pub fn pending(&self) -> usize {
        self.rollouts.len()
    }

    /// One pass: check the builds, start countdowns for new changes, send the warnings that are due, and run the updates
    /// whose countdown has ended.
    pub async fn tick(&mut self, now: Instant) -> TickReport {
        let mut report = TickReport::default();
        self.detect(now, &mut report).await;
        self.advance(now, &mut report).await;
        report
    }

    /// The loop: [`Self::tick`] every `interval` until `shutdown` is cancelled.
    pub async fn run(mut self, interval: Duration, shutdown: CancelToken) {
        let mut ticker = tokio::time::interval(interval.max(Duration::from_secs(1)));
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let _ = self.tick(Instant::now()).await;
                }
                _ = shutdown.cancelled() => break,
            }
        }
    }

    async fn detect(&mut self, now: Instant, report: &mut TickReport) {
        let servers = self.update.store().all().await;
        let paths = self.update.paths().clone();
        let settings = read_settings(&paths.auto_update_file);
        let tracked: Vec<TrackedServer> = servers.iter().filter_map(tracked_of).collect();
        let check = match build_tracker::check_for_updates(
            self.source.as_ref(),
            &paths.build_state_file,
            &tracked,
            &paths.managed_steamcmd,
        )
        .await
        {
            Ok(check) => check,
            Err(err) => {
                report.check_error = Some(err.to_string());
                return;
            }
        };
        report.warnings.extend(check.warnings);

        for change in check.changes {
            let key = BuildKey {
                app_id: change.app_id,
                branch: change.branch.clone(),
            };
            if self.rollouts.iter().any(|r| r.key == key) {
                continue;
            }
            let targets: Vec<String> = servers
                .iter()
                .filter(|s| app_id_of(s) == Some(change.app_id))
                .filter(|s| steamcmd::effective_branch(branch_of(s).as_deref()) == change.branch)
                .filter(|s| is_enabled(&settings, s))
                .filter_map(name_of)
                .map(str::to_string)
                .collect();
            if targets.is_empty() {
                report.not_opted_in.push(key);
                continue;
            }
            let rollout = Rollout {
                key: key.clone(),
                old_build: change.old_build_id.clone(),
                new_build: change.new_build_id.clone(),
                started: now,
                notices_sent: 0,
                targets,
            };
            self.announce_detected(&rollout, &servers).await;
            self.rollouts.push(rollout);
            report.started.push(key);
        }
    }

    async fn announce_detected(&self, rollout: &Rollout, servers: &[Value]) {
        let names = target_names(servers, &rollout.targets);
        let label = targets_label(rollout.key.app_id, &names);
        let minutes = NOTICES[0].1;
        self.notifier
            .alert(&format!(
                "Update detected (build `{}` → `{}`) for: {label}\nAuto-update countdown starting now — restart in {minutes} minutes.",
                rollout.old_build, rollout.new_build
            ))
            .await;
    }

    async fn advance(&mut self, now: Instant, report: &mut TickReport) {
        let pending = std::mem::take(&mut self.rollouts);
        let mut keep = Vec::new();
        for mut rollout in pending {
            let elapsed = now.saturating_duration_since(rollout.started);
            while rollout.notices_sent < NOTICES.len() && elapsed >= NOTICES[rollout.notices_sent].0
            {
                let minutes = NOTICES[rollout.notices_sent].1;
                self.send_notice(&rollout, minutes).await;
                report.notices += 1;
                rollout.notices_sent += 1;
            }
            if elapsed < COUNTDOWN {
                keep.push(rollout);
                continue;
            }
            match self.roll_out(&rollout).await {
                Ok(()) => report.updated.push(rollout.key.clone()),
                Err(message) => report.failed.push((rollout.key.clone(), message)),
            }
        }
        self.rollouts = keep;
    }

    async fn send_notice(&self, rollout: &Rollout, minutes: u32) {
        let servers = self.update.store().all().await;
        let groups = groups_of(&servers, &rollout.targets);
        let names: Vec<String> = groups.iter().flatten().cloned().collect();
        let label = targets_label(rollout.key.app_id, &names);
        let when = minutes_label(minutes);
        for group in &groups {
            for member in group {
                self.notifier
                    .broadcast(
                        member,
                        &format!("Server update in {when} — please find a safe place to log off!"),
                    )
                    .await;
            }
        }
        self.notifier
            .alert(&format!("{when} until update/restart: {label}"))
            .await;
    }

    /// Updates each group of the rollout. Returns `Err` with the reasons when any group could not be updated; the build is
    /// then not marked as seen.
    async fn roll_out(&self, rollout: &Rollout) -> Result<(), String> {
        let servers = self.update.store().all().await;
        let groups = groups_of(&servers, &rollout.targets);
        let names: Vec<String> = groups.iter().flatten().cloned().collect();
        let label = targets_label(rollout.key.app_id, &names);

        for group in &groups {
            for member in group {
                self.notifier
                    .broadcast(member, "Server updating NOW — see you in a bit!")
                    .await;
            }
        }
        self.notifier.alert(&format!("Updating now: {label}")).await;

        let mut failures: Vec<String> = Vec::new();
        for group in &groups {
            let Some(representative) = group.first() else {
                continue;
            };
            let opts = UpdateOptions {
                restart: true,
                ..UpdateOptions::default()
            };
            match self.update.update(representative, opts).await {
                Ok(report) => {
                    // The health watch runs in the background, as Node's `watchRestarted` does.
                    let _ = UpdateService::spawn_health_watch(&self.update, &report);
                }
                Err(err) => {
                    let text = format!("Failed to start update for {}: {err}", group.join(", "));
                    self.notifier.alert(&format!("Update failed. {text}")).await;
                    failures.push(text);
                }
            }
        }

        if !failures.is_empty() {
            return Err(failures.join("; "));
        }
        self.notifier
            .alert(&format!(
                "Update rollout complete for build `{}` — servers restarting now, may take a few minutes to come back online.",
                rollout.new_build
            ))
            .await;
        let state = self.update.paths().build_state_file.clone();
        let branch = rollout.key.branch.as_str();
        build_tracker::mark_seen(&state, rollout.key.app_id, branch, &rollout.new_build)
            .map_err(|err: BuildError| err.to_string())
    }
}

// ---- settings -----------------------------------------------------------------------------------------------------

/// The per-server toggles (`state/auto-update-settings.json`): a flat object of server name to boolean. A missing or
/// unreadable file is empty (Node's `loadSettings`).
pub fn read_settings(path: &Path) -> Map<String, Value> {
    match std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Whether a server is opted in: its stored toggle when there is one, else its own `autoUpdate` default (Node's
/// `isAutoUpdateEnabled`, with JavaScript truthiness for the default).
pub fn is_enabled(settings: &Map<String, Value>, server: &Value) -> bool {
    match name_of(server).and_then(|name| settings.get(name)) {
        Some(stored) if !stored.is_null() => truthy(stored),
        _ => truthy(server.get("autoUpdate").unwrap_or(&Value::Null)),
    }
}

/// Stores a server's toggle, in Node's layout (two-space indent, no trailing newline).
pub fn set_enabled(path: &Path, name: &str, enabled: bool) -> Result<(), String> {
    let mut settings = read_settings(path);
    settings.insert(name.to_string(), Value::Bool(enabled));
    let text = serde_json::to_string_pretty(&Value::Object(settings)).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    gp_fs::atomic::write_atomic(path, text.as_bytes(), false).map_err(|e| e.to_string())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

// ---- helpers ------------------------------------------------------------------------------------------------------

fn tracked_of(server: &Value) -> Option<TrackedServer> {
    Some(TrackedServer {
        name: name_of(server)?.to_string(),
        update_app_id: app_id_text(server),
        update_branch: branch_of(server),
        steam_cmd_path: text_of(server, "steamCmdPath").map(std::path::PathBuf::from),
    })
}

/// The distinct install folders among the targets, each with the servers that share it (Node's `groupByInstall`).
fn groups_of(all: &[Value], targets: &[String]) -> Vec<Vec<String>> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut groups = Vec::new();
    for target in targets {
        let Some(value) = value_for(all, target) else {
            continue;
        };
        let key = install_dir_of(value).unwrap_or_else(|| target.clone());
        if seen.insert(key) {
            groups.push(update_group(all, value));
        }
    }
    groups
}

fn target_names(all: &[Value], targets: &[String]) -> Vec<String> {
    groups_of(all, targets).into_iter().flatten().collect()
}

fn targets_label(app_id: u32, names: &[String]) -> String {
    if app_id == ARK_ASA_APP_ID {
        "All ASA servers".to_string()
    } else {
        names.join(", ")
    }
}

fn minutes_label(minutes: u32) -> String {
    format!("{minutes} minute{}", if minutes == 1 { "" } else { "s" })
}
