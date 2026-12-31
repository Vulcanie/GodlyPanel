//! The version history of the settings and start-script files (Node's `services/configHistory.js`, and the `history` routes of
//! `routes/api.js`). Every change the panel writes is kept, so it can be compared and put back, including the very first one.
//! The folder per file, the index and the version files are Node's layout, so history written before the move still reads.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::fs;

use super::managed::{self, file_error_response, write_managed};
use super::{
    admin_and_server, history_file, history_files, is_running, launch_from_script, roots_of,
    store_launch, CfgHost,
};
use crate::panel::PanelHost;
use crate::routes::{error_response, json_response, Caller};

/// The most versions kept per file (the first is always kept too).
const MAX_VERSIONS: usize = 60;
/// Larger texts are not recorded at all.
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
/// The most text kept across every file's history.
const MAX_TOTAL_BYTES: u64 = 40 * 1024 * 1024;

const FIRST_SOURCE: &str = "before the panel's first change";
const RESTORED_SOURCE: &str = "restored an earlier version";

/// One history write at a time, as Node's single thread gave it.
static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One version of a file, as the history lists it (the field order is Node's).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Version {
    pub id: String,
    pub at: String,
    pub bytes: u64,
    pub sha: String,
    pub source: String,
}

/// A file's `index.json`: the file's path and its versions, oldest first.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    file: String,
    #[serde(default)]
    versions: Vec<Version>,
}

/// The folder that keeps the history: `state/config-history` under the data folder.
fn root(host: &PanelHost) -> PathBuf {
    host.state
        .dirs
        .data_dir
        .join("state")
        .join("config-history")
}

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    Sha1::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The folder of one file: the first 16 hex digits of the SHA-1 of its resolved, lower-case path.
fn folder_for(root: &Path, file: &str) -> PathBuf {
    let resolved = managed::resolve(file).to_string_lossy().into_owned();
    let digest = sha1_hex(resolved.to_lowercase().as_bytes());
    root.join(&digest[..16])
}

/// A version id is `<milliseconds>-<six hex digits>` (Node's `/^[0-9]+-[0-9a-f]{6}$/`).
fn is_version_id(id: &str) -> bool {
    let Some((at, hash)) = id.split_once('-') else {
        return false;
    };
    !at.is_empty()
        && at.bytes().all(|b| b.is_ascii_digit())
        && hash.len() == 6
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn read_index(dir: &Path) -> Option<Index> {
    let bytes = fs::read(dir.join("index.json")).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn write_index(dir: &Path, index: &Index) -> io::Result<()> {
    fs::write(
        dir.join("index.json"),
        serde_json::to_vec(index).unwrap_or_default(),
    )
    .await
}

/// Removes a file, a file that is already gone being fine (Node's `fs.rm` with `force`).
async fn remove_if_present(file: &Path) -> io::Result<()> {
    match fs::remove_file(file).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `new Date(ms).toISOString()`.
fn iso(ms: i64) -> String {
    gp_fs::time::iso_millis(UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64))
}

/// Adds a version unless it is the same text as the newest one.
async fn add_version(
    dir: &Path,
    index: &mut Index,
    content: &str,
    source: &str,
    at: i64,
) -> io::Result<()> {
    let hash = sha1_hex(content.as_bytes());
    if index.versions.last().is_some_and(|v| v.sha == hash) {
        return Ok(());
    }
    let id = format!("{at}-{}", &hash[..6]);
    fs::write(dir.join(format!("{id}.txt")), content).await?;
    index.versions.push(Version {
        id,
        at: iso(at),
        bytes: content.len() as u64,
        sha: hash,
        source: source.to_string(),
    });
    Ok(())
}

/// The write itself: the first version from `before` (when the file had text and no history yet), then `after`.
async fn record_inner(
    host: &PanelHost,
    file: &str,
    before: Option<&str>,
    after: &str,
    source: &str,
) -> io::Result<()> {
    if after.len() > MAX_FILE_BYTES {
        return Ok(());
    }
    let base = root(host);
    let dir = folder_for(&base, file);
    fs::create_dir_all(&dir).await?;
    let mut index = match read_index(&dir).await {
        Some(index) => index,
        None => Index {
            file: managed::resolve(file).to_string_lossy().into_owned(),
            versions: Vec::new(),
        },
    };
    let now = now_ms();
    if index.versions.is_empty() {
        if let Some(before) = before.filter(|b| b.len() <= MAX_FILE_BYTES) {
            add_version(&dir, &mut index, before, FIRST_SOURCE, now - 1).await?;
        }
    }
    add_version(&dir, &mut index, after, source, now).await?;
    // Trim the oldest, always keeping the very first.
    while index.versions.len() > MAX_VERSIONS {
        let doomed = index.versions.remove(1);
        remove_if_present(&dir.join(format!("{}.txt", doomed.id))).await?;
    }
    write_index(&dir, &index).await?;
    trim_total(&base).await
}

/// Drops the oldest versions anywhere (never a file's first) until the whole history fits in its size cap.
async fn trim_total(base: &Path) -> io::Result<()> {
    let mut entries = match fs::read_dir(base).await {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    let mut folders: Vec<(PathBuf, Index)> = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let dir = entry.path();
        if let Some(index) = read_index(&dir).await {
            folders.push((dir, index));
        }
    }
    let mut total: u64 = folders
        .iter()
        .flat_map(|(_, index)| index.versions.iter())
        .map(|v| v.bytes)
        .sum();
    if total <= MAX_TOTAL_BYTES {
        return Ok(());
    }
    let mut all: Vec<(String, usize, String)> = Vec::new();
    for (i, (_, index)) in folders.iter().enumerate() {
        for v in &index.versions {
            all.push((v.at.clone(), i, v.id.clone()));
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, i, id) in all {
        if total <= MAX_TOTAL_BYTES {
            break;
        }
        let (dir, index) = &mut folders[i];
        if index.versions.first().is_some_and(|v| v.id == id) {
            continue;
        }
        let Some(pos) = index.versions.iter().position(|v| v.id == id) else {
            continue;
        };
        let removed = index.versions.remove(pos);
        remove_if_present(&dir.join(format!("{id}.txt"))).await?;
        total = total.saturating_sub(removed.bytes);
        write_index(dir.as_path(), index).await?;
    }
    Ok(())
}

/// Notes a write of `file`: `before` is what it held (`None` when it did not exist), `after` what it holds now. Called by
/// the code that writes managed files; it never fails the save, so an error is only logged.
pub(crate) async fn record_version(
    host: &PanelHost,
    file: &str,
    before: Option<&str>,
    after: &str,
    source: &str,
) {
    let _writes = WRITES.lock().await;
    if let Err(err) = record_inner(host, file, before, after, source).await {
        tracing::warn!("[history] Could not record a version: {err}");
    }
}

/// The versions of `file`, newest first.
pub(crate) async fn list_versions(host: &PanelHost, file: &str) -> Vec<Version> {
    let dir = folder_for(&root(host), file);
    match read_index(&dir).await {
        Some(index) => index.versions.into_iter().rev().collect(),
        None => Vec::new(),
    }
}

/// The text of one version of `file`, or `None` when the id is malformed or there is no such version.
pub(crate) async fn read_version(host: &PanelHost, file: &str, id: &str) -> Option<String> {
    if !is_version_id(id) {
        return None;
    }
    let path = folder_for(&root(host), file).join(format!("{id}.txt"));
    let bytes = fs::read(path).await.ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `GET /api/server/:serverName/history`: each file the server has, with how many versions it holds.
pub(super) async fn list_all(
    State(host): State<Arc<CfgHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let mut out = Vec::new();
    for (key, file) in history_files(&host, &server) {
        let versions = list_versions(&host.panel, &file).await.len();
        out.push(json!({ "key": key, "versions": versions }));
    }
    json_response(200, &Value::Array(out))
}

/// `GET /api/server/:serverName/history/:key`: the versions of one file, newest first.
pub(super) async fn list_key(
    State(host): State<Arc<CfgHost>>,
    caller: Caller,
    UrlPath((name, key)): UrlPath<(String, String)>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(file) = history_file(&host, &server, &key) else {
        return error_response(404, "No such file.", None);
    };
    let versions = list_versions(&host.panel, &file).await;
    json_response(200, &json!(versions))
}

/// `GET /api/server/:serverName/history/:key/:id`: the text of one version.
pub(super) async fn show_version(
    State(host): State<Arc<CfgHost>>,
    caller: Caller,
    UrlPath((name, key, id)): UrlPath<(String, String, String)>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(file) = history_file(&host, &server, &key) else {
        return error_response(404, "No such file.", None);
    };
    match read_version(&host.panel, &file, &id).await {
        Some(content) => json_response(200, &json!({ "content": content })),
        None => error_response(404, "No such version.", None),
    }
}

/// `POST /api/server/:serverName/history/:key/:id/restore`: puts an earlier version back. The restore is itself a version,
/// so it can be undone too. Refused while the server runs, since a running game writes its settings back when it stops.
pub(super) async fn restore(
    State(host): State<Arc<CfgHost>>,
    caller: Caller,
    UrlPath((name, key, id)): UrlPath<(String, String, String)>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(file) = history_file(&host, &server, &key) else {
        return error_response(404, "No such file.", None);
    };
    let Some(content) = read_version(&host.panel, &file, &id).await else {
        return error_response(404, "No such version.", None);
    };
    if is_running(&host.panel, &server).await {
        return error_response(
            409,
            "Stop the server first: a running game writes its settings back when it stops.",
            Some("server_running"),
        );
    }
    let launch = match launch_from_script(&server, &file, content.trim_start_matches('\u{feff}')) {
        Ok(launch) => launch,
        Err(refused) => return *refused,
    };
    let roots = roots_of(&host.panel).await;
    match write_managed(&host.panel, &file, &content, RESTORED_SOURCE, &roots).await {
        Ok(()) => match store_launch(&host.panel, &server, launch).await {
            Ok(()) => json_response(200, &json!({ "success": true })),
            Err(failed) => *failed,
        },
        Err(err) => file_error_response(err, &format!("the {key} file")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn version_ids_must_match_nodes_pattern() {
        assert!(is_version_id("1700000000000-abcdef"));
        assert!(is_version_id("1-0a1b2c"));
        assert!(!is_version_id("not-an-id"));
        assert!(!is_version_id("1-abcdeg"));
        assert!(!is_version_id("1-abcde"));
        assert!(!is_version_id("-abcdef"));
        assert!(!is_version_id("../../index"));
        assert!(!is_version_id("1-ABCDEF"));
    }

    #[test]
    fn iso_matches_to_iso_string() {
        assert_eq!(iso(1_000_000_000_000), "2001-09-09T01:46:40.000Z");
    }

    #[test]
    fn folder_name_is_sixteen_hex_digits() {
        let folder = folder_for(Path::new("root"), "C:\\Servers\\x\\Settings.ini");
        let name = folder.file_name().and_then(|n| n.to_str()).expect("name");
        assert_eq!(name.len(), 16);
        assert!(name.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
