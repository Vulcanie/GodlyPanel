//! Offsite destinations: the list in `state/backup-destinations.json`, its validation, the S3 secret in `secrets.json`
//! under `destinationKeys[id]`, and the two kinds of place a copy can go (a folder, or S3-compatible storage). Port of
//! the storing, validating and testing parts of backupDestinations.js. Copying is in `replication.rs`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat, Utc};
use gp_core::error::Error;
use gp_store::atomic::{read_json, read_json_strict, write_json_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::s3::{S3Client, S3Config, S3Error};
use crate::types::BackupError;

/// The largest number a keep rule may hold.
pub const MAX_KEEP: i64 = 3650;
/// The longest destination name, in characters.
pub const MAX_NAME: usize = 60;

/// Where a destination sends its copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DestKind {
    Folder,
    S3,
}

/// A folder destination: the absolute path copies go into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSpec {
    pub path: String,
}

/// An S3 destination. The secret is never here; `has_secret` is filled in only for what the API returns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3Spec {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub has_secret: Option<bool>,
}

/// One saved destination, in the key order Node writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: DestKind,
    pub enabled: bool,
    /// `None` follows the panel-wide rule.
    pub keep_count: Option<i64>,
    pub keep_days: Option<i64>,
    /// Milliseconds. Only backups made after this are copied unless someone asks for more.
    pub since: i64,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub folder: Option<FolderSpec>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub s3: Option<S3Spec>,
}

/// A form or API body. A field left `None` keeps the saved value (or the default for a new destination).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DestinationDraft {
    /// The saved destination this edits or tests, if any.
    pub id: Option<String>,
    /// `folder` or `s3`.
    pub kind: Option<String>,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    /// `Some(None)` clears the value back to the panel-wide rule.
    pub keep_count: Option<Option<i64>>,
    pub keep_days: Option<Option<i64>>,
    /// Copy backups made before the destination existed too.
    pub include_existing: bool,
    pub folder_path: Option<String>,
    pub s3: Option<S3Draft>,
}

/// The S3 part of a draft.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct S3Draft {
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub bucket: Option<String>,
    pub prefix: Option<String>,
    pub path_style: Option<bool>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
}

/// What "test" checks: a saved destination by id, or a draft that is not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum TestTarget {
    Saved(String),
    Draft(DestinationDraft),
}

/// A successful test. `free_bytes` is `None` when the place does not report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestReport {
    pub where_: String,
    pub free_bytes: Option<u64>,
}

/// The panel settings the destinations need.
pub trait OffsiteConfig: Send + Sync {
    /// The local backup folder (`config.backups.dir`).
    fn local_backup_dir(&self) -> PathBuf;
    /// `config.backups.keepCount`.
    fn keep_count(&self) -> i64;
    /// `config.backups.keepDays`.
    fn keep_days(&self) -> i64;
    /// `notifications.destinationStaleHours`.
    fn stale_hours(&self) -> i64;
}

/// Holds the S3 secret per destination. The file behind it is shared with the rest of the panel, so unknown keys stay.
pub trait SecretStore: Send + Sync {
    fn destination_key(&self, id: &str) -> Result<Option<String>, Error>;
    fn set_destination_key(&self, id: &str, secret: &str) -> Result<(), Error>;
    fn remove_destination_key(&self, id: &str) -> Result<(), Error>;
}

/// `secrets.json`, with the keys under `destinationKeys`.
pub struct FileSecretStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileSecretStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn load_root(&self) -> Result<Map<String, Value>, Error> {
        match read_json_strict(&self.path)? {
            None => Ok(Map::new()),
            Some(Value::Object(map)) => Ok(map),
            Some(_) => Err(Error::Json(format!(
                "{} is not a JSON object",
                self.path.display()
            ))),
        }
    }

    fn keys_of(root: &Map<String, Value>) -> Map<String, Value> {
        match root.get("destinationKeys") {
            Some(Value::Object(keys)) => keys.clone(),
            _ => Map::new(),
        }
    }
}

impl SecretStore for FileSecretStore {
    fn destination_key(&self, id: &str) -> Result<Option<String>, Error> {
        let root = self.load_root()?;
        Ok(Self::keys_of(&root)
            .get(id)
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    fn set_destination_key(&self, id: &str, secret: &str) -> Result<(), Error> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut root = self.load_root()?;
        let mut keys = Self::keys_of(&root);
        keys.insert(id.to_string(), Value::String(secret.to_string()));
        root.insert("destinationKeys".into(), Value::Object(keys));
        write_json_atomic(&self.path, &Value::Object(root))
    }

    fn remove_destination_key(&self, id: &str) -> Result<(), Error> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut root = self.load_root()?;
        let mut keys = Self::keys_of(&root);
        keys.remove(id);
        root.insert("destinationKeys".into(), Value::Object(keys));
        write_json_atomic(&self.path, &Value::Object(root))
    }
}

/// The saved destinations, validated and kept in step with `state/backup-destinations.json`.
pub struct DestinationStore {
    file: PathBuf,
    secrets: Arc<dyn SecretStore>,
    config: Arc<dyn OffsiteConfig>,
    items: Mutex<Vec<Destination>>,
}

impl DestinationStore {
    /// Reads the list. A missing or damaged file is an empty list, as in Node.
    pub fn open(
        file: PathBuf,
        secrets: Arc<dyn SecretStore>,
        config: Arc<dyn OffsiteConfig>,
    ) -> Self {
        let items = load_list(&file);
        Self {
            file,
            secrets,
            config,
            items: Mutex::new(items),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Destination>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every destination, with `has_secret` set on the S3 ones.
    pub fn list(&self) -> Vec<Destination> {
        let items = self.lock().clone();
        items.iter().map(|d| self.public_view(d)).collect()
    }

    /// One destination as saved (no `has_secret`). Used inside the service.
    pub fn get(&self, id: &str) -> Option<Destination> {
        self.lock().iter().find(|d| d.id == id).cloned()
    }

    /// The enabled destinations, in list order.
    pub fn enabled(&self) -> Vec<Destination> {
        self.lock().iter().filter(|d| d.enabled).cloned().collect()
    }

    /// The local backup folder, as the destination rules see it.
    pub fn local_dir(&self) -> PathBuf {
        self.config.local_backup_dir()
    }

    /// Creates (`id` is `None`) or updates a destination. Validates first, then saves the secret, then the list.
    pub fn save(
        &self,
        draft: &DestinationDraft,
        id: Option<&str>,
    ) -> Result<Destination, BackupError> {
        let mut items = self.lock();
        let existing = match id {
            Some(id) => Some(
                items
                    .iter()
                    .find(|d| d.id == id)
                    .cloned()
                    .ok_or_else(not_found)?,
            ),
            None => None,
        };
        let next = build(draft, existing.as_ref(), &self.config.local_backup_dir())?;

        let secret = draft
            .s3
            .as_ref()
            .and_then(|s| s.secret_access_key.clone())
            .filter(|s| !s.is_empty());
        if next.kind == DestKind::S3 && existing.is_none() && secret.is_none() {
            return Err(BackupError::bad("bad_key", "Enter the secret access key."));
        }
        let lower = next.name.to_lowercase();
        if items
            .iter()
            .any(|d| d.id != next.id && d.name.to_lowercase() == lower)
        {
            return Err(BackupError::bad(
                "name_taken",
                "Another destination already has that name.",
            ));
        }
        if let Some(secret) = &secret {
            self.secrets
                .set_destination_key(&next.id, secret)
                .map_err(store_error)?;
        }

        let mut updated = items.clone();
        match items.iter().position(|d| d.id == next.id) {
            Some(index) => updated[index] = next.clone(),
            None => updated.push(next.clone()),
        }
        self.write_list(&updated)?;
        *items = updated;
        Ok(self.public_view(&next))
    }

    /// Stops copying to a destination. Copies already made there stay.
    pub fn remove(&self, id: &str) -> Result<(), BackupError> {
        let mut items = self.lock();
        let position = items
            .iter()
            .position(|d| d.id == id)
            .ok_or_else(not_found)?;
        let mut updated = items.clone();
        updated.remove(position);
        self.secrets
            .remove_destination_key(id)
            .map_err(store_error)?;
        self.write_list(&updated)?;
        *items = updated;
        Ok(())
    }

    /// The place a destination is, for copying, listing and testing. `secret_override` is a secret typed into a draft.
    pub fn adapter(&self, dest: &Destination, secret_override: Option<String>) -> Adapter {
        match dest.kind {
            DestKind::Folder => Adapter::Folder {
                root: dest
                    .folder
                    .as_ref()
                    .map(|f| PathBuf::from(&f.path))
                    .unwrap_or_default(),
            },
            DestKind::S3 => {
                let s3 = dest.s3.clone().unwrap_or_default();
                let secret = secret_override
                    .or_else(|| self.secrets.destination_key(&dest.id).ok().flatten())
                    .unwrap_or_default();
                let config = S3Config {
                    endpoint: s3.endpoint.clone(),
                    region: s3.region.clone(),
                    bucket: s3.bucket.clone(),
                    access_key_id: s3.access_key_id.clone(),
                    secret_access_key: secret.clone(),
                    path_style: s3.path_style,
                };
                Adapter::S3 {
                    client: S3Client::new(&config),
                    describe: format!("{} at {}", s3.bucket, url_host(&s3.endpoint)),
                    prefix: s3.prefix,
                    secret,
                }
            }
        }
    }

    /// Checks a place before it is saved, or a saved one. Nothing is saved by this.
    pub async fn test(&self, target: TestTarget) -> Result<TestReport, BackupError> {
        let (dest, secret_override) = match target {
            TestTarget::Saved(id) => (self.get(&id).ok_or_else(not_found)?, None),
            TestTarget::Draft(draft) => {
                let existing = draft.id.as_deref().and_then(|id| self.get(id));
                let mut dest = build(&draft, existing.as_ref(), &self.config.local_backup_dir())?;
                dest.id = existing
                    .as_ref()
                    .map(|d| d.id.clone())
                    .unwrap_or_else(|| "draft".to_string());
                let secret = draft
                    .s3
                    .as_ref()
                    .and_then(|s| s.secret_access_key.clone())
                    .filter(|s| !s.is_empty());
                (dest, secret)
            }
        };
        let adapter = self.adapter(&dest, secret_override);
        let free_bytes = adapter.test().await?;
        Ok(TestReport {
            where_: adapter.describe(),
            free_bytes,
        })
    }

    fn public_view(&self, dest: &Destination) -> Destination {
        let mut out = dest.clone();
        if let Some(s3) = out.s3.as_mut() {
            let has = self
                .secrets
                .destination_key(&dest.id)
                .ok()
                .flatten()
                .is_some_and(|s| !s.is_empty());
            s3.has_secret = Some(has);
        }
        out
    }

    fn write_list(&self, list: &[Destination]) -> Result<(), BackupError> {
        let value = serde_json::json!({ "destinations": list });
        write_json_atomic(&self.file, &value).map_err(store_error)
    }
}

/// The list as saved. A damaged entry is skipped; a damaged file is an empty list.
fn load_list(file: &Path) -> Vec<Destination> {
    match read_json(file) {
        Ok(Some(value)) => value
            .get("destinations")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| serde_json::from_value::<Destination>(entry.clone()).ok())
                    .collect()
            })
            .unwrap_or_default(),
        Ok(None) => Vec::new(),
        Err(err) => {
            tracing::warn!("[backup] Reading the offsite destinations failed: {err}");
            Vec::new()
        }
    }
}

/// Node's `clean`: the destination a draft describes, checked. `existing` supplies whatever the draft leaves out.
pub fn build(
    draft: &DestinationDraft,
    existing: Option<&Destination>,
    local_dir: &Path,
) -> Result<Destination, BackupError> {
    let kind = match draft.kind.as_deref() {
        Some("folder") => DestKind::Folder,
        Some("s3") => DestKind::S3,
        Some(_) => {
            return Err(BackupError::bad(
                "bad_type",
                "type must be \"folder\" or \"s3\".",
            ))
        }
        None => existing
            .map(|d| d.kind)
            .ok_or_else(|| BackupError::bad("bad_type", "type must be \"folder\" or \"s3\"."))?,
    };

    let raw_name = draft
        .name
        .clone()
        .or_else(|| existing.map(|d| d.name.clone()))
        .unwrap_or_default();
    let name: String = raw_name.trim().chars().take(MAX_NAME).collect();
    if name.is_empty() {
        return Err(BackupError::bad("bad_name", "Give the destination a name."));
    }

    let keep_count = draft
        .keep_count
        .unwrap_or_else(|| existing.and_then(|d| d.keep_count));
    let keep_days = draft
        .keep_days
        .unwrap_or_else(|| existing.and_then(|d| d.keep_days));
    for (key, value, min) in [("keepCount", keep_count, 1), ("keepDays", keep_days, 0)] {
        if let Some(value) = value {
            if value < min || value > MAX_KEEP {
                let floor = if min > 0 {
                    format!(" of at least {min}")
                } else {
                    String::new()
                };
                return Err(BackupError::bad(
                    "bad_number",
                    format!("{key} must be a whole number{floor} or blank."),
                ));
            }
        }
    }

    let mut out = Destination {
        id: match existing {
            Some(d) => d.id.clone(),
            None => new_id()?,
        },
        name,
        kind,
        enabled: draft
            .enabled
            .or_else(|| existing.map(|d| d.enabled))
            .unwrap_or(true),
        keep_count,
        keep_days,
        since: match existing {
            Some(d) => d.since,
            None if draft.include_existing => 0,
            None => Utc::now().timestamp_millis(),
        },
        created_at: match existing {
            Some(d) => d.created_at.clone(),
            None => iso_now(),
        },
        folder: None,
        s3: None,
    };

    match kind {
        DestKind::Folder => {
            let path = draft
                .folder_path
                .clone()
                .or_else(|| {
                    existing
                        .and_then(|d| d.folder.as_ref())
                        .map(|f| f.path.clone())
                })
                .unwrap_or_default()
                .trim()
                .to_string();
            if path.is_empty() {
                return Err(BackupError::bad(
                    "bad_path",
                    "Choose the folder to copy backups into.",
                ));
            }
            if !is_absolute(&path) {
                return Err(BackupError::bad(
                    "bad_path",
                    "Use a full folder path, such as D:\\Backups or \\\\nas\\share\\backups.",
                ));
            }
            if same_place(local_dir, &path) {
                return Err(BackupError::bad(
                    "same_place",
                    "That folder is inside (or contains) the local backup folder, so it wouldn't be a separate copy.",
                ));
            }
            out.folder = Some(FolderSpec { path });
        }
        DestKind::S3 => {
            out.s3 = Some(build_s3(draft, existing)?);
        }
    }
    Ok(out)
}

fn build_s3(
    draft: &DestinationDraft,
    existing: Option<&Destination>,
) -> Result<S3Spec, BackupError> {
    let base = existing.and_then(|d| d.s3.clone()).unwrap_or_default();
    let input = draft.s3.clone().unwrap_or_default();
    // Path style is the default for a new destination, as in Node (`pathStyle !== false`).
    let base_path_style = existing
        .and_then(|d| d.s3.as_ref())
        .map(|s| s.path_style)
        .unwrap_or(true);

    let endpoint = input
        .endpoint
        .or(Some(base.endpoint))
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_string();
    let lower = endpoint.to_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(BackupError::bad(
            "bad_endpoint",
            "The endpoint must start with https:// (or http:// for a server on your own network).",
        ));
    }
    if reqwest::Url::parse(&endpoint).is_err() {
        return Err(BackupError::bad(
            "bad_endpoint",
            "That endpoint isn't a valid address.",
        ));
    }

    let bucket = input
        .bucket
        .or(Some(base.bucket))
        .unwrap_or_default()
        .trim()
        .to_string();
    if bucket.is_empty() {
        return Err(BackupError::bad("bad_bucket", "Enter the bucket name."));
    }

    let access_key_id = input
        .access_key_id
        .or(Some(base.access_key_id))
        .unwrap_or_default()
        .trim()
        .to_string();
    if access_key_id.is_empty() {
        return Err(BackupError::bad("bad_key", "Enter the access key ID."));
    }

    let region = input
        .region
        .or(Some(base.region))
        .unwrap_or_default()
        .trim()
        .to_string();
    let prefix = input
        .prefix
        .or(Some(base.prefix))
        .unwrap_or_default()
        .trim()
        .trim_matches('/')
        .to_string();

    Ok(S3Spec {
        endpoint,
        region: if region.is_empty() {
            "us-east-1".to_string()
        } else {
            region
        },
        bucket,
        prefix,
        path_style: input.path_style.unwrap_or(base_path_style),
        access_key_id,
        has_secret: None,
    })
}

/// Where a copy goes. The folder and S3 places offer the same few operations; a copy is the same file in both.
#[allow(clippy::large_enum_variant)]
pub enum Adapter {
    Folder {
        root: PathBuf,
    },
    S3 {
        client: Result<S3Client, S3Error>,
        describe: String,
        prefix: String,
        secret: String,
    },
}

/// One object at a place, as the replication code reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteObject {
    pub name: String,
    pub size: u64,
    pub modified: Option<String>,
}

impl Adapter {
    /// What the place is, for messages: a folder path, or `bucket at host`.
    pub fn describe(&self) -> String {
        match self {
            Adapter::Folder { root } => root.display().to_string(),
            Adapter::S3 { describe, .. } => describe.clone(),
        }
    }

    /// Checks the place is reachable and writable. A folder reports its free space when the drive does.
    pub async fn test(&self) -> Result<Option<u64>, BackupError> {
        match self {
            Adapter::Folder { root } => folder_test(root).await,
            Adapter::S3 { secret, .. } => {
                if secret.is_empty() {
                    return Err(BackupError::bad(
                        "bad_key",
                        "The secret access key isn't saved. Enter it again.",
                    ));
                }
                let client = self.client()?;
                client
                    .test()
                    .await
                    .map_err(|err| BackupError::new("unreachable", 502, err.message))?;
                Ok(None)
            }
        }
    }

    /// Stores one file under `<dir>/<name>`. Returns its size. The folder place writes `.partial` first.
    pub async fn put(&self, file: &Path, dir: &str, name: &str) -> Result<u64, String> {
        match self {
            Adapter::Folder { root } => {
                let folder = root.join(dir);
                tokio::fs::create_dir_all(&folder)
                    .await
                    .map_err(|err| err.to_string())?;
                let final_path = folder.join(name);
                let partial = PathBuf::from(format!("{}.partial", final_path.display()));
                tokio::fs::copy(file, &partial)
                    .await
                    .map_err(|err| err.to_string())?;
                tokio::fs::rename(&partial, &final_path)
                    .await
                    .map_err(|err| err.to_string())?;
                let size = tokio::fs::metadata(&final_path)
                    .await
                    .map_err(|err| err.to_string())?
                    .len();
                Ok(size)
            }
            Adapter::S3 { prefix, .. } => {
                let client = self.client().map_err(|e| e.message)?;
                let key = object_key(prefix, dir, name);
                client
                    .put_file(&key, file)
                    .await
                    .map(|report| report.size)
                    .map_err(|err| err.message)
            }
        }
    }

    /// Fetches `<dir>/<name>` into `dest`.
    pub async fn get(&self, dir: &str, name: &str, dest: &Path) -> Result<(), String> {
        match self {
            Adapter::Folder { root } => tokio::fs::copy(root.join(dir).join(name), dest)
                .await
                .map(|_| ())
                .map_err(|err| err.to_string()),
            Adapter::S3 { prefix, .. } => {
                let client = self.client().map_err(|e| e.message)?;
                client
                    .get_file(&object_key(prefix, dir, name), dest)
                    .await
                    .map_err(|err| err.message)
            }
        }
    }

    /// The files in `<dir>`. A folder that does not exist is empty.
    pub async fn list(&self, dir: &str) -> Result<Vec<RemoteObject>, String> {
        match self {
            Adapter::Folder { root } => Ok(list_folder(&root.join(dir)).await),
            Adapter::S3 { prefix, .. } => {
                let client = self.client().map_err(|e| e.message)?;
                let folder_prefix = format!("{}/", object_key(prefix, dir, ""));
                let objects = client
                    .list(&folder_prefix)
                    .await
                    .map_err(|err| err.message)?;
                Ok(objects
                    .into_iter()
                    .map(|object| RemoteObject {
                        name: object
                            .key
                            .strip_prefix(&folder_prefix)
                            .unwrap_or(&object.key)
                            .to_string(),
                        size: object.size,
                        modified: object.modified,
                    })
                    .filter(|object| !object.name.is_empty() && !object.name.contains('/'))
                    .collect())
            }
        }
    }

    /// Deletes `<dir>/<name>`. A file that is not there is fine.
    pub async fn remove(&self, dir: &str, name: &str) -> Result<(), String> {
        match self {
            Adapter::Folder { root } => {
                match tokio::fs::remove_file(root.join(dir).join(name)).await {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(err.to_string()),
                }
            }
            Adapter::S3 { prefix, .. } => {
                let client = self.client().map_err(|e| e.message)?;
                client
                    .remove(&object_key(prefix, dir, name))
                    .await
                    .map_err(|err| err.message)
            }
        }
    }

    fn client(&self) -> Result<&S3Client, BackupError> {
        match self {
            Adapter::S3 { client, .. } => client
                .as_ref()
                .map_err(|err| BackupError::new("unreachable", 502, err.message.clone())),
            Adapter::Folder { .. } => Err(BackupError::new("internal", 500, "Not an S3 place.")),
        }
    }
}

async fn folder_test(root: &Path) -> Result<Option<u64>, BackupError> {
    tokio::fs::create_dir_all(root).await.map_err(|err| {
        BackupError::new(
            "unreachable",
            502,
            format!(
                "Couldn't open or create {}: {err}. For a network share, check it is reachable and that this PC is signed in to it.",
                root.display()
            ),
        )
    })?;
    let probe = root.join(format!(".godlypanel-test-{}", random_hex(3)));
    let written = async {
        tokio::fs::write(&probe, b"ok").await?;
        tokio::fs::remove_file(&probe).await
    }
    .await;
    written.map_err(|err| {
        BackupError::new(
            "not_writable",
            502,
            format!("Can't write to {}: {err}.", root.display()),
        )
    })?;
    Ok(free_bytes(root))
}

/// Free space on the drive a path sits on, from `sysinfo`. `None` when no drive matches.
pub fn free_bytes(root: &Path) -> Option<u64> {
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    let wanted = mount_key(root);
    let sep = std::path::MAIN_SEPARATOR;
    disks
        .iter()
        .filter(|disk| {
            // A mount point holds a path when it is the path, or the path starts with it and a separator.
            let mount = mount_key(disk.mount_point());
            let prefix = if mount.ends_with(sep) {
                mount.clone()
            } else {
                format!("{mount}{sep}")
            };
            wanted == mount || wanted.starts_with(&prefix)
        })
        .max_by_key(|disk| mount_key(disk.mount_point()).len())
        .map(|disk| disk.available_space())
}

fn mount_key(path: &Path) -> String {
    let text = path
        .to_string_lossy()
        .replace('/', std::path::MAIN_SEPARATOR_STR);
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

async fn list_folder(folder: &Path) -> Vec<RemoteObject> {
    let mut out = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(folder).await else {
        return out;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".partial") {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        out.push(RemoteObject {
            name,
            size: meta.len(),
            modified: meta.modified().ok().map(iso_from_system),
        });
    }
    out
}

/// The key of a file at an S3 destination: `[prefix, server folder, name]`, joined with slashes, empty parts left out.
pub fn object_key(prefix: &str, dir: &str, name: &str) -> String {
    [prefix, dir, name]
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/")
}

/// ISO 8601 UTC with milliseconds, as JavaScript's `toISOString` writes it.
pub fn iso_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn iso_from_system(time: SystemTime) -> String {
    DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn url_host(endpoint: &str) -> String {
    match reqwest::Url::parse(endpoint) {
        Ok(url) => match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_string(),
            _ => endpoint.to_string(),
        },
        Err(_) => endpoint.to_string(),
    }
}

fn is_absolute(path: &str) -> bool {
    Path::new(path).is_absolute() || path.starts_with('\\') || path.starts_with('/')
}

/// True when the two folders are the same, or one holds the other (case-insensitive, as Node compares them).
fn same_place(local: &Path, target: &str) -> bool {
    let local = normal(&local.to_string_lossy());
    let target = normal(target);
    let sep = std::path::MAIN_SEPARATOR;
    target == local
        || target.starts_with(&format!("{local}{sep}"))
        || local.starts_with(&format!("{target}{sep}"))
}

fn normal(text: &str) -> String {
    text.replace('/', std::path::MAIN_SEPARATOR_STR)
        .trim_end_matches(['\\', '/'])
        .to_lowercase()
}

fn new_id() -> Result<String, BackupError> {
    let mut bytes = [0u8; 4];
    getrandom::getrandom(&mut bytes)
        .map_err(|err| BackupError::new("internal", 500, format!("No random numbers: {err}")))?;
    Ok(format!("dest-{}", hex(&bytes)))
}

fn random_hex(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    if getrandom::getrandom(&mut bytes).is_err() {
        // Only a name for a probe file: the time is enough.
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        bytes = nanos.to_le_bytes()[..len.min(8)].to_vec();
    }
    hex(&bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn not_found() -> BackupError {
    BackupError::new("not_found", 404, "That destination doesn't exist.")
}

fn store_error(err: Error) -> BackupError {
    BackupError::new("save_failed", 500, err.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn same_place_is_case_insensitive_and_catches_nesting() {
        let local = Path::new("D:\\Backups");
        assert!(same_place(local, "d:\\backups"));
        assert!(same_place(local, "D:\\Backups\\copies"));
        assert!(same_place(local, "D:\\"));
        assert!(!same_place(local, "E:\\Backups"));
        assert!(!same_place(local, "D:\\Backups2"));
    }

    #[test]
    fn object_keys_skip_empty_parts() {
        assert_eq!(
            object_key("vault", "Srv-ab12cd", "x.zip"),
            "vault/Srv-ab12cd/x.zip"
        );
        assert_eq!(object_key("", "Srv-ab12cd", "x.zip"), "Srv-ab12cd/x.zip");
        assert_eq!(object_key("", "Srv", ""), "Srv");
    }

    #[test]
    fn absolute_paths() {
        assert!(is_absolute("\\\\nas\\share\\backups") || cfg!(not(windows)));
        assert!(!is_absolute("relative\\dir"));
    }

    #[test]
    fn url_host_keeps_a_port() {
        assert_eq!(url_host("http://127.0.0.1:9000"), "127.0.0.1:9000");
        assert_eq!(url_host("https://s3.example.com"), "s3.example.com");
    }

    #[test]
    fn secret_file_keeps_its_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        std::fs::write(
            &path,
            r#"{"jwtSecret":"keep-me","destinationKeys":{"dest-old":"a"}}"#,
        )
        .unwrap();
        let store = FileSecretStore::new(path.clone());
        store.set_destination_key("dest-new", "b").unwrap();
        assert_eq!(
            store.destination_key("dest-old").unwrap().as_deref(),
            Some("a")
        );
        assert_eq!(
            store.destination_key("dest-new").unwrap().as_deref(),
            Some("b")
        );
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["jwtSecret"], "keep-me");
        store.remove_destination_key("dest-old").unwrap();
        assert_eq!(store.destination_key("dest-old").unwrap(), None);
        assert_eq!(
            store.destination_key("dest-new").unwrap().as_deref(),
            Some("b")
        );
    }

    #[test]
    fn random_hex_has_the_right_length() {
        assert_eq!(random_hex(4).len(), 8);
        assert_eq!(new_id().unwrap().len(), "dest-".len() + 8);
    }
}
