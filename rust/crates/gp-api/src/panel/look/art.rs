//! Game artwork (Node's `routes/art.js` and `services/artService.js`): an uploaded banner, the artwork the panel finds on Steam
//! by itself, or nothing (a colour, or a 404 that makes the dashboard draw its gradient). A 404 is a normal answer here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxPath, State};
use axum::http::header;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use gp_net::{Client, DownloadOpts};
use serde_json::{Map, Value};

use super::appearance::{custom_file_name, stored_entry};
use super::util::{js_or_empty, js_text, safe_type_key};
use super::LookHost;
use crate::identity::now_ms;
use crate::routes::{require_viewer, Caller};

/// The Steam host artwork is fetched from; nothing else is reachable from here.
const STEAM_CDN: &str = "cdn.cloudflare.steamstatic.com";
/// The two artwork files tried in turn for each candidate app id.
const ASSETS: [&str; 2] = ["library_hero.jpg", "header.jpg"];
/// How long a fetch may take (Node's 15 second timeout).
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// The largest artwork file taken. Steam's own banners are a few hundred KB.
const MAX_ART_BYTES: u64 = 16 * 1024 * 1024;
/// How long a type with no artwork is not looked up again (Node's 10 minute TTL).
const MISS_TTL_MS: i64 = 10 * 60 * 1000;
/// The most types remembered as having no artwork.
const MAX_MISSES: usize = 200;
/// Directory walks are bounded: an install can be a quarter of a million files.
const MAX_DEPTH: usize = 6;
const MAX_DIRS: usize = 300;
/// Directories that are large, deep, and never hold steam_appid.txt.
const SKIP_DIRS: [&str; 21] = [
    "content",
    "saved",
    "savegames",
    "logs",
    "mods",
    "world",
    "worlds",
    "backup",
    "backups",
    "cache",
    "appcache",
    "depotcache",
    "shadercache",
    "userdata",
    "package",
    "crashes",
    "libraries",
    "node_modules",
    "paks",
    "downloading",
    "temp",
];

/// The state the artwork needs between requests: the misses, the per-type locks that share one lookup, and the fetch client.
pub struct ArtCache {
    misses: Mutex<HashMap<String, i64>>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    net: Client,
}

impl ArtCache {
    pub fn new() -> ArtCache {
        let net = Client::builder()
            .allow_hosts([STEAM_CDN])
            .download_timeout(FETCH_TIMEOUT)
            .download_max_bytes(MAX_ART_BYTES)
            .max_attempts(1)
            .build();
        ArtCache {
            misses: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            net,
        }
    }

    fn lock_for(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        locks
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn recently_missed(&self, key: &str) -> bool {
        let misses = self.misses.lock().unwrap_or_else(|e| e.into_inner());
        misses
            .get(key)
            .is_some_and(|at| now_ms() - at < MISS_TTL_MS)
    }

    fn record_miss(&self, key: &str) {
        let mut misses = self.misses.lock().unwrap_or_else(|e| e.into_inner());
        misses.insert(key.to_string(), now_ms());
        if misses.len() > MAX_MISSES {
            if let Some(oldest) = misses.keys().next().cloned() {
                misses.remove(&oldest);
            }
        }
    }

    fn forget_miss(&self, key: &str) {
        let mut misses = self.misses.lock().unwrap_or_else(|e| e.into_inner());
        misses.remove(key);
    }
}

impl Default for ArtCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Every server the content store holds (Node's `allServers`).
pub async fn servers(look: &LookHost) -> Vec<Value> {
    look.panel.content.servers.all().await
}

/// The art routes: GET only, for any signed-in account.
pub fn routes(look: Arc<LookHost>) -> Router {
    Router::new()
        .route("/api/art/{type}", get(serve))
        .with_state(look)
}

fn empty_404() -> Response {
    super::image::empty(404)
}

fn file_response(bytes: Vec<u8>, content_type: &str) -> Response {
    Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "public, max-age=604800")
        .body(Body::from(bytes))
        .unwrap_or_default()
}

async fn serve(
    State(look): State<Arc<LookHost>>,
    AxPath(raw): AxPath<String>,
    caller: Caller,
) -> Response {
    if let Err(refused) = require_viewer(&look.panel.state, &caller) {
        return refused;
    }
    let Some(key) = safe_type_key(&raw) else {
        return empty_404();
    };
    let entry = stored_entry(&look, &key);
    let mode = entry
        .as_ref()
        .and_then(|e| e.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();

    if mode == "image" {
        let Some(entry) = entry else {
            return empty_404();
        };
        let Some(path) = custom_path(&look, &entry) else {
            return empty_404();
        };
        let content_type = entry
            .get("image")
            .and_then(|i| i.get("contentType"))
            .and_then(Value::as_str)
            .unwrap_or("image/png")
            .to_string();
        return match std::fs::read(&path) {
            Ok(bytes) => file_response(bytes, &content_type),
            Err(_) => empty_404(),
        };
    }
    // A solid colour needs no image, and asking Steam would mean walking installs for nothing.
    if mode == "color" {
        return empty_404();
    }
    match ensure_steam_art(&look, &key).await {
        Some(path) => match std::fs::read(&path) {
            Ok(bytes) => file_response(bytes, "image/jpeg"),
            Err(_) => empty_404(),
        },
        None => empty_404(),
    }
}

/// The uploaded banner's file, when its stored name is a bare file name and the file is there.
fn custom_path(look: &LookHost, entry: &Map<String, Value>) -> Option<PathBuf> {
    let name = custom_file_name(entry)?;
    let full = look.custom_art_dir().join(name);
    full.exists().then_some(full)
}

fn cache_path(look: &LookHost, key: &str) -> PathBuf {
    look.art_cache_dir().join(format!("{key}.jpg"))
}

/// Whether a type is one the panel has any reason to draw (Node's `isKnownType`): a server or a template has it, or it has a
/// saved look. A made-up name in a URL costs nothing and leaves nothing behind.
async fn is_known_type(look: &LookHost, key: &str) -> bool {
    let by_server = servers(look)
        .await
        .iter()
        .any(|s| safe_type_key(&js_or_empty(s.get("type"))).as_deref() == Some(key));
    by_server
        || look
            .catalog
            .templates
            .iter()
            .any(|t| safe_type_key(&t.kind).as_deref() == Some(key))
        || stored_entry(look, key).is_some()
}

/// The cached Steam artwork for a type, fetched once when needed (Node's `ensureSteamArt`).
pub async fn ensure_steam_art(look: &LookHost, key: &str) -> Option<PathBuf> {
    let file = cache_path(look, key);
    if file.exists() {
        return Some(file);
    }
    if !is_known_type(look, key).await || look.art.recently_missed(key) {
        return None;
    }
    // The dashboard asks for every card's artwork at once on first load: concurrent requests share one lookup.
    let lock = look.art.lock_for(key);
    let _guard = lock.lock().await;
    if file.exists() {
        return Some(file);
    }
    if look.art.recently_missed(key) {
        return None;
    }
    if fetch_steam_art(look, key).await {
        Some(file)
    } else {
        look.art.record_miss(key);
        None
    }
}

/// Tries each candidate app id's artwork in turn and keeps the first real JPEG. True when one was cached.
async fn fetch_steam_art(look: &LookHost, key: &str) -> bool {
    let app_ids = resolve_app_ids(look, key).await;
    if app_ids.is_empty() {
        return false;
    }
    let dir = look.art_cache_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let temp = dir.join(format!("{key}.download"));
    let final_path = cache_path(look, key);
    for app_id in &app_ids {
        for asset in ASSETS {
            let url = format!("https://{STEAM_CDN}/steam/apps/{app_id}/{asset}");
            let opts = DownloadOpts {
                max_bytes: Some(MAX_ART_BYTES),
                sha256: None,
                sha1: None,
                md5: None,
                progress_cb: None,
            };
            if look
                .art
                .net
                .download_to_file(&url, &temp, opts)
                .await
                .is_err()
            {
                continue;
            }
            let real = std::fs::read(&temp)
                .map(|buf| buf.len() >= 1024 && buf[0] == 0xff && buf[1] == 0xd8)
                .unwrap_or(false);
            if real && std::fs::rename(&temp, &final_path).is_ok() {
                tracing::info!(game = %key, app = %app_id, asset, "cached artwork from Steam");
                return true;
            }
            let _ = std::fs::remove_file(&temp);
        }
    }
    false
}

/// Drops the cached artwork and its miss, so the next request looks again (Node's `forgetSteamArt`).
pub async fn forget_steam_art(look: &LookHost, key: &str) {
    look.art.forget_miss(key);
    let _ = std::fs::remove_file(cache_path(look, key));
}

/// Every app id worth trying for a type, best first, deduplicated (Node's `resolveAppIds`): the one the user typed, the ones
/// the install's `steam_appid.txt` names, the catalogue's store and server ids, and the server entries' own update ids.
pub async fn resolve_app_ids(look: &LookHost, key: &str) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let push = |candidates: &mut Vec<String>, id: String| {
        let value = id.trim().to_string();
        if image_digits(&value) && !candidates.contains(&value) {
            candidates.push(value);
        }
    };

    if let Some(app) = stored_entry(look, key).and_then(|e| e.get("appId").cloned()) {
        if !app.is_null() {
            push(&mut candidates, js_text(Some(&app)));
        }
    }

    let all = servers(look).await;
    let of_type: Vec<&Value> = all
        .iter()
        .filter(|s| js_or_empty(s.get("type")).to_lowercase() == key)
        .collect();

    let roots = discovery_roots(&of_type);
    let discovered = tokio::task::spawn_blocking(move || {
        let mut found: Vec<String> = Vec::new();
        for root in roots {
            if let Some(id) = find_steam_app_id_file(&root) {
                if !found.contains(&id) {
                    found.push(id);
                }
            }
        }
        found
    })
    .await
    .unwrap_or_default();
    for id in discovered {
        push(&mut candidates, id);
    }

    for template in &look.catalog.templates {
        if template.kind.to_lowercase() != key {
            continue;
        }
        if let Some(store) = &template.store_app_id {
            push(&mut candidates, store.clone());
        }
        if let Some(update) = &template.update_app_id {
            push(&mut candidates, update.clone());
        }
    }
    for server in &of_type {
        if let Some(update) = server.get("updateAppId") {
            if !update.is_null() {
                push(&mut candidates, js_text(Some(update)));
            }
        }
    }
    candidates
}

/// Only a short number is an app id.
fn image_digits(text: &str) -> bool {
    super::util::is_digits(text, 1, 10)
}

/// The existing folders of the servers of one type that may hold `steam_appid.txt` (the working and install folders).
fn discovery_roots(servers: &[&Value]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for server in servers {
        for field in ["workingDir", "installDir"] {
            let Some(dir) = server.get(field).and_then(Value::as_str) else {
                continue;
            };
            if dir.trim().is_empty() {
                continue;
            }
            let path = PathBuf::from(super::util::resolve_path(dir));
            if path.exists() && !roots.contains(&path) {
                roots.push(path);
            }
        }
    }
    roots
}

/// Breadth-first, so a shallow `Binaries/Win64` is found before a deep asset tree. The first run of 3 to 10 digits in the file
/// is the app id.
fn find_steam_app_id_file(root: &Path) -> Option<String> {
    let mut queue = vec![root.to_path_buf()];
    let mut visited = 0usize;
    for _depth in 0..=MAX_DEPTH {
        if queue.is_empty() {
            break;
        }
        let mut next: Vec<PathBuf> = Vec::new();
        for dir in queue {
            if visited >= MAX_DIRS {
                return None;
            }
            visited += 1;
            let Ok(read) = std::fs::read_dir(&dir) else {
                continue; // Unreadable or gone; not worth reporting.
            };
            let mut entries: Vec<(String, PathBuf, bool)> = read
                .filter_map(Result::ok)
                .map(|e| {
                    let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        e.path(),
                        is_dir,
                    )
                })
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, path, is_dir) in &entries {
                if !is_dir && name.to_lowercase() == "steam_appid.txt" {
                    if let Ok(raw) = std::fs::read(path) {
                        let text = String::from_utf8_lossy(&raw);
                        if let Some(id) = first_app_digits(&text) {
                            return Some(id);
                        }
                    }
                }
            }
            for (name, path, is_dir) in entries {
                if is_dir && !SKIP_DIRS.contains(&name.to_lowercase().as_str()) {
                    next.push(path);
                }
            }
        }
        queue = next;
    }
    None
}

/// The first run of 3 to 10 ASCII digits in a text, as `/\d{3,10}/` finds it.
fn first_app_digits(text: &str) -> Option<String> {
    let mut run = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            run.push(c);
        } else {
            if (3..).contains(&run.len()) {
                return Some(run.chars().take(10).collect());
            }
            run.clear();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn finds_the_first_run_of_three_to_ten_digits() {
        assert_eq!(first_app_digits("appid 730\n").as_deref(), Some("730"));
        assert_eq!(
            first_app_digits("12 345678901234").as_deref(),
            Some("3456789012")
        );
        assert_eq!(first_app_digits("no number here"), None);
        assert_eq!(first_app_digits("42"), None, "two digits is not an app id");
    }

    #[test]
    fn walks_for_steam_appid_and_skips_large_folders() {
        let dir = tempfile::tempdir().unwrap();
        let shallow = dir.path().join("Binaries");
        std::fs::create_dir_all(&shallow).unwrap();
        std::fs::write(shallow.join("steam_appid.txt"), "2400\n").unwrap();
        let skipped = dir.path().join("Content");
        std::fs::create_dir_all(&skipped).unwrap();
        std::fs::write(skipped.join("steam_appid.txt"), "9999999\n").unwrap();
        assert_eq!(find_steam_app_id_file(dir.path()).as_deref(), Some("2400"));
    }

    #[test]
    fn a_bare_custom_file_name_only() {
        let mut entry = Map::new();
        entry.insert("image".into(), serde_json::json!({ "file": "../x.png" }));
        assert!(custom_file_name(&entry).is_none());
        entry.insert(
            "image".into(),
            serde_json::json!({ "file": "minecraft.jpg" }),
        );
        assert_eq!(custom_file_name(&entry).as_deref(), Some("minecraft.jpg"));
    }
}
