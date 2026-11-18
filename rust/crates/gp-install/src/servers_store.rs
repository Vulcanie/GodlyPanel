//! The one writer of `<data>/servers.json` (ADR-013). Port of `src/server/data/serverStore.js`.
//!
//! The file is `{"schemaVersion": 1, "servers": [...]}`, written tab-indented with a trailing newline by
//! [`gp_store::atomic::write_json_atomic`] (temp file, fsync, previous version kept as `.bak`, rename). Entries are
//! kept as `serde_json::Value` objects, so fields this crate does not know about, and their key order, survive a
//! round trip. Writers are serialised by a tokio mutex; every write persists the whole document.
//!
//! Fixes over the Node store (ADR-013 item 7 and the S5 brief): a damaged file that has no usable `.bak` is an error,
//! and is never overwritten with an empty list. Node would start over from `[]` in that case.

use std::path::{Path, PathBuf};

use gp_core::error::Error as CoreError;
use gp_store::atomic::{read_json, read_json_strict, write_json_atomic};
use serde_json::{json, Map, Value};
use tokio::sync::{broadcast, Mutex};

const SCHEMA_VERSION: u64 = 1;
/// Events a slow subscriber can fall behind by before it sees a lag error. Subscribers are notified, never awaited.
const EVENT_BACKLOG: usize = 64;

/// A change made to the store, sent to every subscriber after it has been written (Node's `onChange` events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Add { name: String },
    AddMany { count: usize },
    Update { name: String, previous_name: String },
    Remove { name: String },
}

/// Why a store call failed. The display text matches the Node messages the panel shows.
#[derive(Debug)]
pub enum StoreError {
    /// Another server already has this name.
    Duplicate(String),
    /// No server has this name.
    NotFound(String),
    /// The argument is not a usable entry (an object with a text name, a patch that is an object).
    Invalid(String),
    /// The file could not be read, parsed or written.
    Storage(CoreError),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Duplicate(name) => write!(f, "A server named \"{name}\" already exists."),
            Self::NotFound(name) => write!(f, "No server named \"{name}\"."),
            Self::Invalid(message) => f.write_str(message),
            Self::Storage(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<CoreError> for StoreError {
    fn from(err: CoreError) -> Self {
        Self::Storage(err)
    }
}

/// The `servers.json` store. Create one with [`ServerStore::open`] and share it behind an `Arc`.
pub struct ServerStore {
    path: PathBuf,
    servers: Mutex<Vec<Value>>,
    events: broadcast::Sender<Change>,
}

impl ServerStore {
    /// Opens the store at `path` (Node's `initServerStore`).
    ///
    /// A missing file is created with an empty list. An unreadable file is an error and is left alone. A damaged file
    /// falls back to its `.bak`, and the good copy is written back as the file, so the damaged text is kept in `.bak`
    /// instead of being lost. A damaged file with no usable `.bak` is an error, never an empty list.
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let load_path = path.clone();
        let servers = blocking(move || load(&load_path)).await?;
        let (events, _) = broadcast::channel(EVENT_BACKLOG);
        Ok(Self {
            path,
            servers: Mutex::new(servers),
            events,
        })
    }

    /// The file this store writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every server, in file order.
    pub async fn all(&self) -> Vec<Value> {
        self.servers.lock().await.clone()
    }

    /// The server with this name, if there is one.
    pub async fn get(&self, name: &str) -> Option<Value> {
        self.servers
            .lock()
            .await
            .iter()
            .find(|s| name_of(s) == Some(name))
            .cloned()
    }

    /// Whether a server with this name exists.
    pub async fn has(&self, name: &str) -> bool {
        self.servers
            .lock()
            .await
            .iter()
            .any(|s| name_of(s) == Some(name))
    }

    /// A receiver for changes made from now on. Dropping it unsubscribes.
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.events.subscribe()
    }

    /// Adds a server. `id` defaults to a new UUID v4, `createdAt` to now (UTC, millisecond precision) and `source` to
    /// `"created"`. Fields given in `entry` win over those defaults and keep their place in the object.
    pub async fn add(&self, entry: Value) -> Result<Value, StoreError> {
        let object = object_of(&entry, "A server entry must be an object.")?;
        let name = required_name(object)?;
        let mut servers = self.servers.lock().await;
        if servers.iter().any(|s| name_of(s) == Some(name.as_str())) {
            return Err(StoreError::Duplicate(name));
        }
        let record = new_record(object, "created");
        servers.push(record.clone());
        self.persist(&servers).await?;
        self.emit(Change::Add { name });
        Ok(record)
    }

    /// Adds several servers with one write and one event (Node's `addMany`, used by the importer). Names that already
    /// exist, including names repeated within `entries`, are skipped. Returns the entries that were added.
    pub async fn add_many(&self, entries: Vec<Value>) -> Result<Vec<Value>, StoreError> {
        let mut objects = Vec::with_capacity(entries.len());
        for entry in &entries {
            let object = object_of(entry, "A server entry must be an object.")?;
            required_name(object)?;
            objects.push(object);
        }
        let mut servers = self.servers.lock().await;
        let mut added = Vec::new();
        for object in objects {
            let name = required_name(object)?;
            if servers.iter().any(|s| name_of(s) == Some(name.as_str())) {
                continue;
            }
            let record = new_record(object, "imported");
            servers.push(record.clone());
            added.push(record);
        }
        self.persist(&servers).await?;
        self.emit(Change::AddMany { count: added.len() });
        Ok(added)
    }

    /// Merges `patch` into the server called `name` (Node's `update`). Fields not in the patch keep their values. A
    /// `name` in the patch renames the server, unless another server already has that name.
    pub async fn update(&self, name: &str, patch: Value) -> Result<Value, StoreError> {
        let patch = object_of(&patch, "A server patch must be an object.")?;
        let mut servers = self.servers.lock().await;
        let index = servers
            .iter()
            .position(|s| name_of(s) == Some(name))
            .ok_or_else(|| StoreError::NotFound(name.to_string()))?;

        let new_name = match patch.get("name") {
            None | Some(Value::Null) => name.to_string(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => {
                return Err(StoreError::Invalid(
                    "A server's name must be text.".to_string(),
                ))
            }
        };
        if new_name != name
            && servers
                .iter()
                .any(|s| name_of(s) == Some(new_name.as_str()))
        {
            return Err(StoreError::Duplicate(new_name));
        }

        let mut updated = servers[index].as_object().cloned().unwrap_or_default();
        for (key, value) in patch {
            updated.insert(key.clone(), value.clone());
        }
        updated.insert("name".to_string(), Value::String(new_name.clone()));
        servers[index] = Value::Object(updated);
        let record = servers[index].clone();
        self.persist(&servers).await?;
        self.emit(Change::Update {
            name: new_name,
            previous_name: name.to_string(),
        });
        Ok(record)
    }

    /// Removes the server called `name` (Node's `remove`).
    pub async fn remove(&self, name: &str) -> Result<(), StoreError> {
        let mut servers = self.servers.lock().await;
        if !servers.iter().any(|s| name_of(s) == Some(name)) {
            return Err(StoreError::NotFound(name.to_string()));
        }
        servers.retain(|s| name_of(s) != Some(name));
        self.persist(&servers).await?;
        self.emit(Change::Remove {
            name: name.to_string(),
        });
        Ok(())
    }

    /// Writes the whole list. Called with the list lock held, so writes are serial.
    async fn persist(&self, servers: &[Value]) -> Result<(), StoreError> {
        let document = document(servers);
        let path = self.path.clone();
        blocking(move || write_json_atomic(&path, &document).map_err(StoreError::from)).await
    }

    fn emit(&self, change: Change) {
        // No subscribers is not an error: nobody is listening.
        let _ = self.events.send(change);
    }
}

/// The `{schemaVersion, servers}` document for a list of entries.
fn document(servers: &[Value]) -> Value {
    json!({ "schemaVersion": SCHEMA_VERSION, "servers": servers })
}

/// Reads the list from `path`, creating the file when there is none. Runs on a blocking thread.
fn load(path: &Path) -> Result<Vec<Value>, StoreError> {
    match read_json(path) {
        Ok(None) => {
            let empty: Vec<Value> = Vec::new();
            write_json_atomic(path, &document(&empty))?;
            Ok(empty)
        }
        Ok(Some(value)) => servers_of(&value, path),
        // The file is there but damaged. The strict read takes the last good copy from `.bak`, or fails.
        Err(CoreError::Json(_)) => {
            let good = read_json_strict(path)?.unwrap_or(Value::Null);
            let servers = servers_of(&good, path)?;
            write_json_atomic(path, &document(&servers))?;
            Ok(servers)
        }
        Err(err) => Err(err.into()),
    }
}

fn servers_of(value: &Value, path: &Path) -> Result<Vec<Value>, StoreError> {
    value
        .get("servers")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| {
            StoreError::Storage(CoreError::Json(format!(
                "{}: no \"servers\" list",
                path.display()
            )))
        })
}

/// Runs blocking file work off the async runtime.
async fn blocking<T, F>(work: F) -> Result<T, StoreError>
where
    F: FnOnce() -> Result<T, StoreError> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(err) => Err(StoreError::Storage(CoreError::Io(
            format!("background file task failed: {err}"),
            PathBuf::new(),
        ))),
    }
}

fn name_of(entry: &Value) -> Option<&str> {
    entry.get("name").and_then(Value::as_str)
}

fn object_of<'a>(value: &'a Value, message: &str) -> Result<&'a Map<String, Value>, StoreError> {
    value
        .as_object()
        .ok_or_else(|| StoreError::Invalid(message.to_string()))
}

fn required_name(object: &Map<String, Value>) -> Result<String, StoreError> {
    match object.get("name").and_then(Value::as_str) {
        Some(name) => Ok(name.to_string()),
        None => Err(StoreError::Invalid("A server needs a name.".to_string())),
    }
}

/// A new entry: defaults first (`id`, `createdAt`, `source`), then every field of `entry` over them, as Node's
/// `{ id: entry.id ?? uuid, createdAt: ..., source: ..., ...entry }` does.
fn new_record(entry: &Map<String, Value>, default_source: &str) -> Value {
    let mut record = Map::new();
    record.insert(
        "id".to_string(),
        present_or(entry, "id", || {
            Value::String(uuid::Uuid::new_v4().to_string())
        }),
    );
    record.insert(
        "createdAt".to_string(),
        present_or(entry, "createdAt", || Value::String(now_iso())),
    );
    record.insert(
        "source".to_string(),
        present_or(entry, "source", || {
            Value::String(default_source.to_string())
        }),
    );
    for (key, value) in entry {
        record.insert(key.clone(), value.clone());
    }
    Value::Object(record)
}

/// The entry's own value for `key` unless it is missing or null, else what `fallback` makes.
fn present_or(entry: &Map<String, Value>, key: &str, fallback: impl FnOnce() -> Value) -> Value {
    match entry.get(key) {
        None | Some(Value::Null) => fallback(),
        Some(value) => value.clone(),
    }
}

/// The current time as ISO-8601 UTC with millisecond precision, like JavaScript's `toISOString()`.
fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn read_text(path: &Path) -> String {
        std::fs::read_to_string(path).expect("read servers.json")
    }

    fn entry(name: &str) -> Value {
        json!({ "name": name, "type": "valheim", "port": 2456 })
    }

    async fn store_in(dir: &tempfile::TempDir) -> (ServerStore, PathBuf) {
        let path = dir.path().join("servers.json");
        (ServerStore::open(path.clone()).await.unwrap(), path)
    }

    #[tokio::test]
    async fn creates_a_missing_file_in_node_format() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir).await;
        assert!(store.all().await.is_empty());
        assert_eq!(
            read_text(&path),
            "{\n\t\"schemaVersion\": 1,\n\t\"servers\": []\n}\n"
        );
    }

    #[tokio::test]
    async fn add_fills_defaults_and_keeps_given_fields() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir).await;
        let added = store.add(entry("Alpha")).await.unwrap();

        let id = added["id"].as_str().unwrap();
        assert_eq!(id.len(), 36, "a UUID");
        assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 4);
        let created = added["createdAt"].as_str().unwrap();
        // 2026-11-18T12:34:56.789Z
        assert_eq!(created.len(), 24);
        assert!(created.ends_with('Z') && created.as_bytes()[19] == b'.');
        assert_eq!(added["source"], "created");
        assert_eq!(added["type"], "valheim");

        let text = read_text(&path);
        assert!(
            text.starts_with("{\n\t\"schemaVersion\": 1,\n\t\"servers\": [\n\t\t{\n\t\t\t\"id\": ")
        );
        assert!(text.ends_with("\t]\n}\n"));
    }

    #[tokio::test]
    async fn add_keeps_a_given_id_and_source() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir).await;
        let added = store
            .add(json!({ "id": "fixed", "name": "B", "source": "imported", "createdAt": "2020-01-01T00:00:00.000Z" }))
            .await
            .unwrap();
        assert_eq!(added["id"], "fixed");
        assert_eq!(added["source"], "imported");
        assert_eq!(added["createdAt"], "2020-01-01T00:00:00.000Z");
        // Field order: defaults first, then the entry's own keys in their order.
        let keys: Vec<&str> = added
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["id", "createdAt", "source", "name"]);
    }

    #[tokio::test]
    async fn duplicate_add_uses_the_node_message() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir).await;
        store.add(entry("Alpha")).await.unwrap();
        let err = store.add(entry("Alpha")).await.unwrap_err();
        assert_eq!(err.to_string(), "A server named \"Alpha\" already exists.");
    }

    #[tokio::test]
    async fn get_and_has_read_memory() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir).await;
        store.add(entry("Alpha")).await.unwrap();
        assert!(store.has("Alpha").await);
        assert!(!store.has("Beta").await);
        assert_eq!(store.get("Alpha").await.unwrap()["port"], 2456);
        assert!(store.get("Beta").await.is_none());
    }

    #[tokio::test]
    async fn update_merges_and_renames() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir).await;
        store.add(entry("Alpha")).await.unwrap();
        let updated = store
            .update("Alpha", json!({ "port": 2457, "sessionLabel": "x" }))
            .await
            .unwrap();
        assert_eq!(updated["port"], 2457);
        assert_eq!(updated["type"], "valheim", "untouched fields stay");
        assert_eq!(updated["name"], "Alpha");

        let renamed = store
            .update("Alpha", json!({ "name": "Gamma" }))
            .await
            .unwrap();
        assert_eq!(renamed["name"], "Gamma");
        assert!(!store.has("Alpha").await);
        assert!(store.has("Gamma").await);
        assert!(read_text(&path).contains("\"name\": \"Gamma\""));
    }

    #[tokio::test]
    async fn update_errors_match_node() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir).await;
        store.add(entry("Alpha")).await.unwrap();
        store.add(entry("Beta")).await.unwrap();
        let missing = store.update("Nope", json!({})).await.unwrap_err();
        assert_eq!(missing.to_string(), "No server named \"Nope\".");
        let clash = store
            .update("Alpha", json!({ "name": "Beta" }))
            .await
            .unwrap_err();
        assert_eq!(clash.to_string(), "A server named \"Beta\" already exists.");
    }

    #[tokio::test]
    async fn remove_and_its_error() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir).await;
        store.add(entry("Alpha")).await.unwrap();
        store.remove("Alpha").await.unwrap();
        assert!(!store.has("Alpha").await);
        let err = store.remove("Alpha").await.unwrap_err();
        assert_eq!(err.to_string(), "No server named \"Alpha\".");
    }

    #[tokio::test]
    async fn add_many_skips_duplicates_and_writes_once() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir).await;
        store.add(entry("Alpha")).await.unwrap();
        let mut events = store.subscribe();
        let added = store
            .add_many(vec![
                entry("Alpha"),
                entry("Beta"),
                entry("Beta"),
                entry("Gamma"),
            ])
            .await
            .unwrap();
        let names: Vec<&str> = added.iter().filter_map(name_of).collect();
        assert_eq!(names, ["Beta", "Gamma"]);
        assert_eq!(added[0]["source"], "imported");
        assert_eq!(events.recv().await.unwrap(), Change::AddMany { count: 2 });
        assert_eq!(store.all().await.len(), 3);
    }

    #[tokio::test]
    async fn subscribers_hear_each_change() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = store_in(&dir).await;
        let mut events = store.subscribe();
        store.add(entry("Alpha")).await.unwrap();
        store
            .update("Alpha", json!({ "name": "Beta" }))
            .await
            .unwrap();
        store.remove("Beta").await.unwrap();
        assert_eq!(
            events.recv().await.unwrap(),
            Change::Add {
                name: "Alpha".into()
            }
        );
        assert_eq!(
            events.recv().await.unwrap(),
            Change::Update {
                name: "Beta".into(),
                previous_name: "Alpha".into()
            }
        );
        assert_eq!(
            events.recv().await.unwrap(),
            Change::Remove {
                name: "Beta".into()
            }
        );
    }

    #[tokio::test]
    async fn reopening_reads_what_was_written_and_keeps_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        std::fs::write(
            &path,
            "{\n\t\"schemaVersion\": 1,\n\t\"servers\": [\n\t\t{\n\t\t\t\"zeta\": 1,\n\t\t\t\"name\": \"Old\",\n\t\t\t\"future\": {\"x\": [true, null]}\n\t\t}\n\t]\n}\n",
        )
        .unwrap();
        let store = ServerStore::open(path.clone()).await.unwrap();
        store.update("Old", json!({ "port": 1 })).await.unwrap();
        let text = read_text(&path);
        assert!(text.find("\"zeta\"").unwrap() < text.find("\"name\"").unwrap());
        assert!(text.contains(
            "\"future\": {\n\t\t\t\t\"x\": [\n\t\t\t\t\ttrue,\n\t\t\t\t\tnull\n\t\t\t\t]\n\t\t\t}"
        ));

        let reopened = ServerStore::open(path).await.unwrap();
        assert_eq!(reopened.get("Old").await.unwrap()["future"]["x"][0], true);
    }

    #[tokio::test]
    async fn a_damaged_file_falls_back_to_bak_and_is_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        std::fs::write(
            path.with_file_name("servers.json.bak"),
            "{\"schemaVersion\":1,\"servers\":[{\"name\":\"Saved\"}]}",
        )
        .unwrap();
        std::fs::write(
            &path,
            "{\"schemaVersion\": 1, \"servers\": [{\"name\": \"Hal",
        )
        .unwrap();

        let store = ServerStore::open(path.clone()).await.unwrap();
        assert!(store.has("Saved").await);
        // The good copy is now the file; the damaged text is what .bak holds.
        assert!(read_text(&path).contains("\"Saved\""));
        assert!(read_text(&path.with_file_name("servers.json.bak")).contains("\"Hal"));
    }

    #[tokio::test]
    async fn a_damaged_file_with_no_good_copy_is_an_error_and_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        let damaged = "{\"servers\": [{\"name\": \"Hal";
        std::fs::write(&path, damaged).unwrap();
        let err = ServerStore::open(path.clone())
            .await
            .err()
            .expect("must fail");
        assert!(matches!(err, StoreError::Storage(CoreError::Json(_))));
        assert_eq!(read_text(&path), damaged);
        assert!(!path.with_file_name("servers.json.bak").exists());
    }

    #[tokio::test]
    async fn a_file_without_a_server_list_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        std::fs::write(&path, "{\"schemaVersion\": 1}").unwrap();
        assert!(ServerStore::open(path.clone()).await.is_err());
        assert_eq!(read_text(&path), "{\"schemaVersion\": 1}");
    }

    #[tokio::test]
    async fn concurrent_writers_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir).await;
        let store = Arc::new(store);
        let mut tasks = Vec::new();
        for i in 0..20 {
            let store = Arc::clone(&store);
            tasks.push(tokio::spawn(async move {
                store.add(entry(&format!("Server {i}"))).await.unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(store.all().await.len(), 20);
        let reopened = ServerStore::open(path).await.unwrap();
        assert_eq!(reopened.all().await.len(), 20);
    }

    #[tokio::test]
    async fn gp_process_reloads_what_this_store_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = store_in(&dir).await;
        let reader = gp_process::store::ServerStore::new(path.clone());
        assert!(reader.all().is_empty());

        store
            .add(json!({ "name": "Alpha", "type": "valheim", "port": 2456 }))
            .await
            .unwrap();
        let names: Vec<String> = reader.all().iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, ["Alpha"]);
        assert_eq!(reader.get("Alpha").unwrap().port, Some(2456));

        // A longer change, so the size stamp moves even on a coarse clock.
        store
            .add(json!({ "name": "Beta-with-a-longer-name", "type": "minecraft" }))
            .await
            .unwrap();
        store
            .update("Alpha", json!({ "port": 2457 }))
            .await
            .unwrap();
        assert_eq!(reader.all().len(), 2);
        assert_eq!(reader.get("Alpha").unwrap().port, Some(2457));
        assert_eq!(
            reader.get("Beta-with-a-longer-name").unwrap().kind,
            "minecraft"
        );
    }
}
