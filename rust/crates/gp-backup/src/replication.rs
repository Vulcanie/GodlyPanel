//! Copies of local backups to the offsite destinations, and the timers' work: the retry sweep, the stale check, trimming
//! a destination, and bringing a copy back. Port of the copy and check parts of backupDestinations.js.
//!
//! State: `replication.json` (destination id, then `<serverDir>/<backupId>`, then the status fields) and
//! `backup-destination-alerts.json`. The status is written after every copy (ADR-014 fix), not only at the end of a batch.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use gp_store::atomic::{read_json, write_json_atomic};
use serde_json::{json, Map, Value};

use crate::destinations::{
    iso_now, Adapter, Destination, DestinationStore, OffsiteConfig, RemoteObject,
};
use crate::layout::{archive_path, is_backup_id, kind_from_id_suffix, split_archive_name};
use crate::listing::{list_backups, Backup};
use crate::retention::{parse_time, plan_destination_trim, DestinationRules, Item};
use crate::types::{BackupError, Format, Kind};

/// A backup that has failed this many times is no longer retried by the sweep.
pub const MAX_ATTEMPTS: u64 = 50;
/// A destination that stays behind is reported again after this long.
pub const REMIND_MS: i64 = 24 * 3_600_000;

/// One server as the copies need it: its name, and its local backup folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSlot {
    pub name: String,
    pub backup_dir: PathBuf,
}

impl ServerSlot {
    /// The server's folder name (`<slug>-<sha1[0:6]>`), used as the folder name at every destination too.
    pub fn dir_name(&self) -> String {
        self.backup_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Every server the panel knows.
pub trait ServerDirs: Send + Sync {
    fn servers(&self) -> Vec<ServerSlot>;
}

/// Activity entries. Names and texts are Node's; delivery to the user is elsewhere.
pub trait ReplicationEvents: Send + Sync {
    /// One entry. `level` is `info` or `warn`.
    fn activity(&self, kind: &str, level: &str, server: Option<&str>, message: &str, data: Value);
}

/// What a retry sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub tried: u64,
    pub copied: u64,
}

/// A destination that is behind right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Behind {
    pub destination: String,
    pub behind: u64,
    pub oldest_hours: i64,
    pub error: Option<String>,
}

/// A copy found at a destination, as the restore screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBackup {
    pub id: String,
    pub format: Format,
    pub kind: Kind,
    pub size_bytes: u64,
    pub modified: Option<String>,
    pub has_record: bool,
    pub local: bool,
}

/// Copies, checks and trims across the destinations.
pub struct Replicator {
    destinations: Arc<DestinationStore>,
    config: Arc<dyn OffsiteConfig>,
    servers: Arc<dyn ServerDirs>,
    events: Arc<dyn ReplicationEvents>,
    status_file: PathBuf,
    alerts_file: PathBuf,
    statuses: Mutex<Map<String, Value>>,
}

impl Replicator {
    /// Reads the status file. A missing or damaged one starts empty, as in Node.
    pub fn open(
        status_file: PathBuf,
        alerts_file: PathBuf,
        destinations: Arc<DestinationStore>,
        config: Arc<dyn OffsiteConfig>,
        servers: Arc<dyn ServerDirs>,
        events: Arc<dyn ReplicationEvents>,
    ) -> Self {
        let statuses = match read_json(&status_file) {
            Ok(Some(Value::Object(map))) => map,
            Ok(_) => Map::new(),
            Err(err) => {
                tracing::warn!("[backup] Reading the replication status failed: {err}");
                Map::new()
            }
        };
        Self {
            destinations,
            config,
            servers,
            events,
            status_file,
            alerts_file,
            statuses: Mutex::new(statuses),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Map<String, Value>> {
        self.statuses.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn status(&self, dest: &str, key: &str) -> Option<Map<String, Value>> {
        match self.lock().get(dest) {
            Some(Value::Object(by_key)) => match by_key.get(key) {
                Some(Value::Object(fields)) => Some(fields.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    fn status_text(&self, dest: &str, key: &str) -> Option<String> {
        self.status(dest, key).and_then(|fields| {
            fields
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
    }

    /// Merges `patch` into one status, as Node's `setStatus` does. Nothing is written to disk here.
    fn set_status(&self, dest: &str, key: &str, patch: &[(&str, Value)]) {
        let mut all = self.lock();
        let entry = all
            .entry(dest.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(by_key) = entry {
            let mut current = match by_key.get(key) {
                Some(Value::Object(fields)) => fields.clone(),
                _ => Map::new(),
            };
            for (name, value) in patch {
                current.insert((*name).to_string(), value.clone());
            }
            by_key.insert(key.to_string(), Value::Object(current));
        }
    }

    fn remove_status(&self, dest: &str, key: &str) {
        let mut all = self.lock();
        if let Some(Value::Object(by_key)) = all.get_mut(dest) {
            by_key.remove(key);
        }
    }

    fn save_statuses(&self) -> Result<(), BackupError> {
        let snapshot = Value::Object(self.lock().clone());
        write_json_atomic(&self.status_file, &snapshot)
            .map_err(|err| BackupError::new("save_failed", 500, err.to_string()))
    }

    /// Every destination's copies of one server's backups, keyed by backup id. Node's `replicationFor`.
    pub fn replication_for(&self, server: &ServerSlot) -> Map<String, Value> {
        let prefix = format!("{}/", server.dir_name());
        let statuses = self.lock().clone();
        let mut out: Map<String, Value> = Map::new();
        for dest in self.destinations.list() {
            let Some(Value::Object(by_key)) = statuses.get(&dest.id) else {
                continue;
            };
            for (key, value) in by_key {
                let Some(id) = key.strip_prefix(&prefix) else {
                    continue;
                };
                let mut entry = Map::new();
                entry.insert("destinationId".into(), Value::String(dest.id.clone()));
                entry.insert("name".into(), Value::String(dest.name.clone()));
                if let Value::Object(fields) = value {
                    for (name, field) in fields {
                        entry.insert(name.clone(), field.clone());
                    }
                }
                let slot = out
                    .entry(id.to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Value::Array(items) = slot {
                    items.push(Value::Object(entry));
                }
            }
        }
        out
    }

    /// Copies one backup to every enabled destination it should go to. Never fails: a failed copy is recorded and retried.
    pub async fn replicate_backup(&self, server: &ServerSlot, id: &str) {
        let backups = local_backups(&server.backup_dir).await;
        let Some(backup) = backups.iter().find(|b| b.id == id) else {
            return;
        };
        let key = status_key(&server.dir_name(), id);
        for dest in self.destinations.enabled() {
            let current = self.status_text(&dest.id, &key);
            if created_before(backup, dest.since) && current.as_deref() != Some("failed") {
                continue;
            }
            if current.as_deref() == Some("ok") {
                continue;
            }
            if self.copy_one(&dest, server, backup).await {
                self.events.activity(
                    "backup.copied",
                    "info",
                    Some(&server.name),
                    &format!("Backup {id} of {} copied to {}.", server.name, dest.name),
                    json!({ "id": id, "destination": dest.name }),
                );
                if let Err(err) = self.trim(&dest, server).await {
                    tracing::warn!("[backup] Trimming {} failed: {err}", dest.name);
                }
            }
        }
    }

    /// Tries again every backup that is not yet copied somewhere. Safe to call often.
    pub async fn retry_replication(&self) -> SweepReport {
        let mut report = SweepReport::default();
        let destinations = self.destinations.enabled();
        if destinations.is_empty() {
            return report;
        }
        for server in self.servers.servers() {
            let backups = local_backups(&server.backup_dir).await;
            let dir = server.dir_name();
            for dest in &destinations {
                for backup in &backups {
                    let key = status_key(&dir, &backup.id);
                    let current = self.status(&dest.id, &key);
                    let status = current
                        .as_ref()
                        .and_then(|fields| fields.get("status"))
                        .and_then(Value::as_str);
                    if status == Some("ok") {
                        continue;
                    }
                    if current.is_none() && created_before(backup, dest.since) {
                        continue;
                    }
                    let attempts = current
                        .as_ref()
                        .and_then(|fields| fields.get("attempts"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    if attempts >= MAX_ATTEMPTS {
                        continue;
                    }
                    report.tried += 1;
                    if self.copy_one(dest, &server, backup).await {
                        report.copied += 1;
                    }
                }
            }
        }
        report
    }

    /// Which enabled destinations are behind: a backup older than `stale_hours`, made after the destination existed, is
    /// still not copied there. Logs once, reminds once a day, and says when a destination has caught up. Never fails.
    pub async fn check_destinations(&self, now_ms: i64, stale_hours: i64) -> Vec<Behind> {
        let mut alerts = self.read_alerts();
        let before = alerts.clone();
        let mut behind_now = Vec::new();
        let stale_ms = stale_hours * 3_600_000;
        let active = if stale_hours > 0 {
            self.destinations.enabled()
        } else {
            Vec::new()
        };

        for dest in &active {
            let mut behind: u64 = 0;
            let mut oldest: i64 = 0;
            let mut error: Option<String> = None;
            for server in self.servers.servers() {
                let key_dir = server.dir_name();
                for backup in local_backups(&server.backup_dir).await {
                    let key = status_key(&key_dir, &backup.id);
                    let current = self.status(&dest.id, &key);
                    let status = current
                        .as_ref()
                        .and_then(|fields| fields.get("status"))
                        .and_then(Value::as_str);
                    if status == Some("ok") {
                        continue;
                    }
                    let created = parse_ms(&backup.created_at);
                    if current.is_none() && created.is_some_and(|c| c < dest.since) {
                        continue;
                    }
                    let Some(created) = created else {
                        continue;
                    };
                    if now_ms - created < stale_ms {
                        continue;
                    }
                    behind += 1;
                    oldest = oldest.max(now_ms - created);
                    if let Some(text) = current
                        .as_ref()
                        .and_then(|fields| fields.get("error"))
                        .and_then(Value::as_str)
                    {
                        error = Some(text.to_string());
                    }
                }
            }
            if behind == 0 {
                continue;
            }
            let oldest_hours = oldest / 3_600_000;
            behind_now.push(Behind {
                destination: dest.name.clone(),
                behind,
                oldest_hours,
                error: error.clone(),
            });
            let last = alerts
                .get(&dest.id)
                .and_then(|entry| entry.get("at"))
                .and_then(Value::as_i64);
            if last.is_some_and(|at| now_ms - at < REMIND_MS) {
                continue;
            }
            alerts.insert(dest.id.clone(), json!({ "at": now_ms }));
            let what = if behind == 1 {
                "1 backup hasn't".to_string()
            } else {
                format!("{behind} backups haven't")
            };
            let last_error = error
                .map(|text| format!(" Last error: {text}"))
                .unwrap_or_default();
            self.events.activity(
                "backup.destination_stale",
                "warn",
                None,
                &format!(
                    "{what} reached {}; the oldest was made {oldest_hours} hours ago.{last_error} Check that it is reachable and has room. The panel keeps trying.",
                    dest.name
                ),
                json!({ "destination": dest.name, "behind": behind, "oldestHours": oldest_hours }),
            );
        }

        let still: HashSet<String> = behind_now.iter().map(|b| b.destination.clone()).collect();
        let ids: Vec<String> = alerts.keys().cloned().collect();
        for id in ids {
            if let Some(dest) = self.destinations.get(&id) {
                if dest.enabled && stale_hours > 0 {
                    if still.contains(&dest.name) {
                        continue;
                    }
                    self.events.activity(
                        "backup.destination_recovered",
                        "info",
                        None,
                        &format!(
                            "{} has caught up: every backup has been copied there.",
                            dest.name
                        ),
                        json!({ "destination": dest.name }),
                    );
                }
            }
            alerts.remove(&id);
        }
        if alerts != before {
            if let Err(err) = write_json_atomic(&self.alerts_file, &Value::Object(alerts)) {
                tracing::warn!("[backup] Saving the destination alerts failed: {err}");
            }
        }
        behind_now
    }

    /// Copies every backup of a server that is not yet at a destination, including old ones. Returns how many were copied.
    pub async fn backfill(&self, dest_id: &str, server: &ServerSlot) -> Result<u64, BackupError> {
        let dest = self.destinations.get(dest_id).ok_or_else(not_found)?;
        let dir = server.dir_name();
        let mut copied = 0;
        for backup in local_backups(&server.backup_dir).await {
            let key = status_key(&dir, &backup.id);
            if self.status_text(&dest.id, &key).as_deref() == Some("ok") {
                continue;
            }
            if self.copy_one(&dest, server, &backup).await {
                copied += 1;
            }
        }
        Ok(copied)
    }

    /// The copies of one server's backups at a destination, newest first, marked when they are also local.
    pub async fn list_remote(
        &self,
        dest_id: &str,
        server: &ServerSlot,
    ) -> Result<Vec<RemoteBackup>, BackupError> {
        let dest = self.destinations.get(dest_id).ok_or_else(not_found)?;
        let dir = server.dir_name();
        let adapter = self.destinations.adapter(&dest, None);
        let objects = adapter.list(&dir).await.map_err(|err| {
            BackupError::new(
                "unreachable",
                502,
                format!("Couldn't read {}: {err}", dest.name),
            )
        })?;
        let local: HashSet<String> = local_backups(&server.backup_dir)
            .await
            .into_iter()
            .map(|b| b.id)
            .collect();

        let mut seen: HashSet<String> = HashSet::new();
        let mut found = Vec::new();
        for object in &objects {
            let Some((stem, format)) = split_archive_name(&object.name) else {
                continue;
            };
            if stem.is_empty() || !seen.insert(stem.to_string()) {
                continue;
            }
            let record = format!("{stem}.json");
            found.push(RemoteBackup {
                id: stem.to_string(),
                format,
                kind: kind_from_id_suffix(stem),
                size_bytes: object.size,
                modified: object.modified.clone(),
                has_record: objects.iter().any(|x| x.name == record),
                local: local.contains(stem),
            });
        }
        found.sort_by(|a, b| {
            b.modified
                .as_deref()
                .unwrap_or("")
                .cmp(a.modified.as_deref().unwrap_or(""))
        });
        Ok(found)
    }

    /// Brings a copy back into the server's local folder, where a restore picks it up. The archive is written as
    /// `.partial` and renamed; the record is fetched last.
    pub async fn fetch_remote(
        &self,
        dest_id: &str,
        server: &ServerSlot,
        id: &str,
    ) -> Result<(), BackupError> {
        if !is_backup_id(id) {
            return Err(BackupError::bad("bad_id", "That isn't a valid backup id."));
        }
        let dest = self.destinations.get(dest_id).ok_or_else(not_found)?;
        let dir = server.dir_name();
        let local = server.backup_dir.clone();
        tokio::fs::create_dir_all(&local)
            .await
            .map_err(|err| BackupError::new("internal", 500, err.to_string()))?;
        if archive_path(&local, id)?.is_some() {
            return Err(BackupError::new(
                "already_local",
                409,
                "That backup is already in the local folder.",
            ));
        }

        let adapter = self.destinations.adapter(&dest, None);
        let objects = adapter.list(&dir).await.map_err(|err| {
            BackupError::new(
                "unreachable",
                502,
                format!("Couldn't read {}: {err}", dest.name),
            )
        })?;
        let not_there = || {
            BackupError::new(
                "not_found",
                404,
                format!("That backup isn't at {}.", dest.name),
            )
        };
        let found = objects
            .iter()
            .find(|o| split_archive_name(&o.name).is_some_and(|(stem, _)| stem == id))
            .ok_or_else(not_there)?;
        if found.name.contains('/') || found.name.contains('\\') {
            return Err(not_there());
        }

        let archive = local.join(&found.name);
        let partial = PathBuf::from(format!("{}.partial", archive.display()));
        let fetched = async {
            adapter.get(&dir, &found.name, &partial).await?;
            tokio::fs::rename(&partial, &archive)
                .await
                .map_err(|err| err.to_string())
        }
        .await;
        if let Err(err) = fetched {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(BackupError::new(
                "download_failed",
                502,
                format!("Couldn't download {id} from {}: {err}", dest.name),
            ));
        }

        // The record is optional; a copy without one still restores.
        let _ = adapter
            .get(
                &dir,
                &format!("{id}.json"),
                &local.join(format!("{id}.json")),
            )
            .await;
        self.set_status(
            &dest.id,
            &status_key(&dir, id),
            &[
                ("status", json!("ok")),
                ("at", json!(iso_now())),
                ("error", Value::Null),
            ],
        );
        self.save_statuses()?;
        self.events.activity(
            "backup.fetched",
            "info",
            Some(&server.name),
            &format!("Brought backup {id} back from {}.", dest.name),
            json!({ "id": id, "destination": dest.name }),
        );
        Ok(())
    }

    /// Stops copying to a destination: removes it from the list, its secret and its statuses. Copies already made stay.
    pub fn remove_destination(&self, id: &str) -> Result<(), BackupError> {
        self.destinations.remove(id)?;
        self.lock().remove(id);
        self.save_statuses()
    }

    /// Copies one backup to one destination, and records the outcome. Returns true when it landed.
    async fn copy_one(&self, dest: &Destination, server: &ServerSlot, backup: &Backup) -> bool {
        let dir = server.dir_name();
        let key = status_key(&dir, &backup.id);
        let attempts = self
            .status(&dest.id, &key)
            .and_then(|fields| fields.get("attempts").and_then(Value::as_u64))
            .unwrap_or(0)
            + 1;
        self.set_status(
            &dest.id,
            &key,
            &[("status", json!("copying")), ("attempts", json!(attempts))],
        );

        let adapter = self.destinations.adapter(dest, None);
        let outcome = self.upload(&adapter, server, backup, &dir).await;
        match outcome {
            Ok(bytes) => {
                self.set_status(
                    &dest.id,
                    &key,
                    &[
                        ("status", json!("ok")),
                        ("at", json!(iso_now())),
                        ("bytes", json!(bytes)),
                        ("error", Value::Null),
                    ],
                );
                self.save_logged();
                true
            }
            Err(message) => {
                self.set_status(
                    &dest.id,
                    &key,
                    &[
                        ("status", json!("failed")),
                        ("at", json!(iso_now())),
                        ("error", json!(message)),
                    ],
                );
                self.save_logged();
                self.events.activity(
                    "backup.copy_failed",
                    "warn",
                    Some(&server.name),
                    &format!(
                        "Couldn't copy backup {} of {} to {}: {message} It will be tried again.",
                        backup.id, server.name, dest.name
                    ),
                    json!({ "id": backup.id, "destination": dest.name }),
                );
                false
            }
        }
    }

    /// The archive first, then the record, so a copy with a record is complete.
    async fn upload(
        &self,
        adapter: &Adapter,
        server: &ServerSlot,
        backup: &Backup,
        dir: &str,
    ) -> Result<u64, String> {
        let archive = archive_path(&server.backup_dir, &backup.id)
            .map_err(|err| err.message)?
            .ok_or_else(|| "The backup's archive is no longer in the local folder.".to_string())?;
        let name = archive
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bytes = adapter.put(&archive, dir, &name).await?;
        let record = server.backup_dir.join(format!("{}.json", backup.id));
        if tokio::fs::metadata(&record).await.is_ok() {
            adapter
                .put(&record, dir, &format!("{}.json", backup.id))
                .await?;
        }
        Ok(bytes)
    }

    /// Writes the status file after a copy. A failure is logged and the copy stands; the next sweep sees the status again.
    fn save_logged(&self) {
        if let Err(err) = self.save_statuses() {
            tracing::warn!(
                "[backup] Saving the replication status failed: {}",
                err.message
            );
        }
    }

    /// Keeps a destination to its rules after a copy: the count and age from the destination, else the panel's.
    async fn trim(&self, dest: &Destination, server: &ServerSlot) -> Result<(), String> {
        let dir = server.dir_name();
        let adapter = self.destinations.adapter(dest, None);
        let rules = DestinationRules {
            keep_count: dest.keep_count.unwrap_or_else(|| self.config.keep_count()),
            keep_days: dest.keep_days.unwrap_or_else(|| self.config.keep_days()),
        };
        let objects = adapter.list(&dir).await?;
        let items: Vec<Item> = objects.iter().filter_map(archive_item).collect();
        let doomed = plan_destination_trim(&items, &rules, chrono::Utc::now());
        for name in doomed {
            let Some((stem, _)) = split_archive_name(&name) else {
                continue;
            };
            let id = stem.to_string();
            adapter.remove(&dir, &name).await?;
            adapter.remove(&dir, &format!("{id}.json")).await?;
            self.remove_status(&dest.id, &status_key(&dir, &id));
        }
        self.save_statuses().map_err(|err| err.message)
    }

    fn read_alerts(&self) -> Map<String, Value> {
        match read_json(&self.alerts_file) {
            Ok(Some(Value::Object(map))) => map,
            _ => Map::new(),
        }
    }
}

/// The local backups of one server folder. The listing reads the disk, so it runs off the async threads.
async fn local_backups(dir: &Path) -> Vec<Backup> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || list_backups(&dir))
        .await
        .unwrap_or_default()
}

fn archive_item(object: &RemoteObject) -> Option<Item> {
    let (stem, _) = split_archive_name(&object.name)?;
    if stem.is_empty() {
        return None;
    }
    Some(Item {
        name: object.name.clone(),
        id: stem.to_string(),
        kind: kind_from_id_suffix(stem),
        when: object.modified.clone().unwrap_or_default(),
        size_bytes: object.size,
    })
}

/// The status key of a backup at a destination: `<serverDir>/<backupId>`.
pub fn status_key(dir: &str, id: &str) -> String {
    format!("{dir}/{id}")
}

fn parse_ms(text: &str) -> Option<i64> {
    parse_time(text).map(|when| when.timestamp_millis())
}

/// Node's `Date.parse(createdAt) < since`, where an unreadable date is never before.
fn created_before(backup: &Backup, since: i64) -> bool {
    parse_ms(&backup.created_at).is_some_and(|created| created < since)
}

fn not_found() -> BackupError {
    BackupError::new("not_found", 404, "That destination doesn't exist.")
}
