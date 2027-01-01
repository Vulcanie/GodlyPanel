//! Panel area: `POST /api/uploads/modpack` (Node's `routes/api.js` and `services/modpackService.js`). A CurseForge modpack export is
//! streamed to `uploads/incoming`, checked and unpacked into `uploads/modpack-<ms>-<8 hex>/extracted` (with a copy of the zip as
//! `original.zip`), and its manifest read. Nothing is downloaded here; the creation job does that. Stale uploads are swept hourly.

#![allow(clippy::result_large_err)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::multipart::Multipart;
use axum::extract::{DefaultBodyLimit, State};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::identity::now_ms;
use crate::panel::PanelHost;
use crate::routes::{error_response, json_response, require_admin, Caller};

/// The form field the zip arrives on.
const FIELD: &str = "modpackZip";
/// The largest upload (Node's multer limit).
const UPLOAD_LIMIT: u64 = 500 * 1024 * 1024;
/// What a zip may unpack to, by its own declared sizes.
const MAX_UNPACKED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 50_000;
/// The modloaders the creation takes.
pub(crate) const SUPPORTED_FAMILIES: [&str; 3] = ["neoforge", "forge", "fabric"];
/// An upload cut off before it arrived is removed after an hour; an unused unpacked one after a day.
const INCOMING_TTL: Duration = Duration::from_secs(60 * 60);
const UPLOAD_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// What an accepted upload says about itself.
struct Summary {
    upload_id: String,
    mc_version: Value,
    family: String,
    loader_version: String,
    mod_count: usize,
    has_overrides: bool,
    pack_name: Value,
}

/// The route, merged in front of the 404. Admin only, and the body may be the whole upload plus the form around it.
pub fn routes(host: Arc<PanelHost>) -> Router {
    Router::new()
        .route("/api/uploads/modpack", post(upload))
        .layer(DefaultBodyLimit::max(UPLOAD_LIMIT as usize + 1024 * 1024))
        .with_state(host)
}

/// Background work: the stale-upload sweep, once at start and then hourly.
pub fn start(host: &Arc<PanelHost>) {
    let uploads = host.content.dirs.data_dir.join("uploads");
    tokio::spawn(async move {
        loop {
            sweep(&uploads).await;
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    });
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    let _ = getrandom::getrandom(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn failure() -> Response {
    error_response(
        500,
        "The request failed. The panel's log has the details.",
        None,
    )
}

fn unreadable() -> Response {
    error_response(400, "That upload could not be read.", None)
}

/// `POST /api/uploads/modpack`: the zip, checked and unpacked, with what the creation needs to know about it.
async fn upload(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    mut multipart: Multipart,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let uploads = host.content.dirs.data_dir.join("uploads");
    let incoming = uploads.join("incoming");
    if tokio::fs::create_dir_all(&incoming).await.is_err() {
        return failure();
    }
    let staged = incoming.join(format!("{}-{}.upload", now_ms(), random_hex(8)));
    match receive(&mut multipart, &staged).await {
        Ok(true) => {}
        Ok(false) => {
            let _ = tokio::fs::remove_file(&staged).await;
            return error_response(400, "A modpackZip file is required.", None);
        }
        Err(refusal) => {
            let _ = tokio::fs::remove_file(&staged).await;
            return refusal;
        }
    }
    let source = staged.clone();
    let inspected = tokio::task::spawn_blocking(move || inspect(&source, &uploads)).await;
    // Removed before the answer, so the answer is never ahead of the tidying.
    let _ = tokio::fs::remove_file(&staged).await;
    let summary = match inspected {
        Ok(Ok(summary)) => summary,
        Ok(Err(message)) => return error_response(400, &message, None),
        Err(_) => return failure(),
    };
    if !SUPPORTED_FAMILIES.contains(&summary.family.as_str()) {
        let message = format!(
            "Unsupported modloader \"{}\" — only NeoForge, Forge, and Fabric modpacks are supported.",
            summary.family
        );
        remove_upload(&host, &summary.upload_id).await;
        return error_response(400, &message, None);
    }
    json_response(
        200,
        &json!({
            "uploadId": summary.upload_id,
            "mcVersion": summary.mc_version,
            "modLoaderFamily": summary.family,
            "modLoaderVersion": summary.loader_version,
            "modCount": summary.mod_count,
            "hasOverrides": summary.has_overrides,
            "packName": summary.pack_name,
        }),
    )
}

/// Streams the one `modpackZip` part to `path`. `Ok(false)` when no such file came. Other file parts are refused, text fields ignored.
async fn receive(multipart: &mut Multipart, path: &Path) -> Result<bool, Response> {
    let mut seen = false;
    let mut total: u64 = 0;
    let mut out: Option<tokio::fs::File> = None;
    loop {
        let next = multipart.next_field().await.map_err(|_| unreadable())?;
        let Some(mut field) = next else {
            break;
        };
        if field.file_name().is_none() {
            continue;
        }
        if field.name() != Some(FIELD) || seen {
            return Err(error_response(
                400,
                &format!("Send the file as \"{FIELD}\"."),
                None,
            ));
        }
        seen = true;
        let mut file = tokio::fs::File::create(path).await.map_err(|_| failure())?;
        while let Some(chunk) = field.chunk().await.map_err(|_| unreadable())? {
            total += chunk.len() as u64;
            if total > UPLOAD_LIMIT {
                return Err(error_response(
                    413,
                    "That file is too large — the limit is 500 MB.",
                    None,
                ));
            }
            file.write_all(&chunk).await.map_err(|_| failure())?;
        }
        file.flush().await.map_err(|_| failure())?;
        out = Some(file);
    }
    drop(out);
    Ok(seen)
}

/// Checks the zip, unpacks it into a fresh upload folder and reads the manifest. Any failure removes the folder and says why.
fn inspect(source: &Path, uploads: &Path) -> Result<Summary, String> {
    let upload_id = format!("modpack-{}-{}", now_ms(), random_hex(4));
    let upload_dir = uploads.join(&upload_id);
    let extract_dir = upload_dir.join("extracted");
    let outcome = unpack(source, &upload_dir, &extract_dir);
    if outcome.is_err() {
        let _ = fs::remove_dir_all(&upload_dir);
    }
    let manifest = outcome?;
    let overrides_present = extract_dir.join(&manifest.overrides).exists();
    Ok(Summary {
        upload_id,
        mc_version: manifest.mc_version,
        family: manifest.family,
        loader_version: manifest.loader_version,
        mod_count: manifest.files.len(),
        has_overrides: overrides_present,
        pack_name: manifest.pack_name,
    })
}

/// What the manifest says, as the upload answer needs it.
pub(crate) struct Manifest {
    pub(crate) mc_version: Value,
    pub(crate) family: String,
    pub(crate) loader_version: String,
    /// The mods, as (project id, file id).
    pub(crate) files: Vec<(u64, u64)>,
    pub(crate) overrides: String,
    pack_name: Value,
}

/// Opens, checks and extracts the zip, copies it as `original.zip`, then reads `manifest.json`.
fn unpack(source: &Path, upload_dir: &Path, extract_dir: &Path) -> Result<Manifest, String> {
    let file = fs::File::open(source).map_err(|_| "That upload could not be read.".to_owned())?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|_| "That file is not a zip archive.".to_owned())?;
    let count = archive.len();
    if count > MAX_ENTRIES {
        return Err(format!(
            "That zip holds {count} files, far more than a modpack does, so it was refused."
        ));
    }
    let mut declared: u64 = 0;
    let mut names = Vec::with_capacity(count);
    for i in 0..count {
        let entry = archive
            .by_index(i)
            .map_err(|_| "That zip could not be read.".to_owned())?;
        declared = declared.saturating_add(entry.size());
        names.push(entry.name().to_owned());
    }
    if declared > MAX_UNPACKED_BYTES {
        return Err(
            "That zip would unpack to far more than a modpack ever does, so it was refused."
                .to_owned(),
        );
    }
    for name in &names {
        if !entry_is_inside(name) {
            return Err(format!("Unsafe zip entry path rejected: {name}"));
        }
    }
    fs::create_dir_all(extract_dir).map_err(|_| "That upload could not be stored.".to_owned())?;
    fs::copy(source, upload_dir.join("original.zip"))
        .map_err(|_| "That upload could not be stored.".to_owned())?;
    for i in 0..count {
        let mut entry = archive
            .by_index(i)
            .map_err(|_| "That zip could not be read.".to_owned())?;
        let target = extract_dir.join(
            entry
                .name()
                .split(['/', '\\'])
                .filter(|p| !p.is_empty())
                .collect::<PathBuf>(),
        );
        if entry.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|_| "That zip could not be unpacked.".to_owned())?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|_| "That zip could not be unpacked.".to_owned())?;
        }
        let mut out =
            fs::File::create(&target).map_err(|_| "That zip could not be unpacked.".to_owned())?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|_| "That zip could not be unpacked.".to_owned())?;
    }
    parse_manifest(extract_dir)
}

/// Whether a zip entry's name stays inside its folder: no absolute path, no drive, no "..".
fn entry_is_inside(name: &str) -> bool {
    if name.starts_with('/') || name.starts_with('\\') || name.contains(':') {
        return false;
    }
    name.split(['/', '\\']).all(|part| part != "..")
}

/// Node's `parseManifest`: the CurseForge manifest, with its primary modloader split into family and version.
pub(crate) fn parse_manifest(extract_dir: &Path) -> Result<Manifest, String> {
    let path = extract_dir.join("manifest.json");
    if !path.exists() {
        return Err(
            "manifest.json not found at the root of the zip — is this a CurseForge modpack export?"
                .to_owned(),
        );
    }
    let text =
        fs::read_to_string(&path).map_err(|_| "manifest.json could not be read.".to_owned())?;
    let manifest: Value =
        serde_json::from_str(&text).map_err(|_| "manifest.json is not valid JSON.".to_owned())?;
    let loaders: Vec<Value> = manifest
        .get("minecraft")
        .and_then(|m| m.get("modLoaders"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let primary = loaders
        .iter()
        .find(|l| l.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| loaders.first());
    let id = primary
        .and_then(|p| p.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "No modloader found in manifest.json's minecraft.modLoaders.".to_owned())?;
    let dash = id
        .find('-')
        .ok_or_else(|| format!("Unrecognized modloader id format: \"{id}\""))?;
    let overrides = match manifest.get("overrides") {
        None | Some(Value::Null) => "overrides".to_owned(),
        Some(Value::String(s)) if s.is_empty() => "overrides".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => String::new(),
    };
    if !is_plain_file_name(&overrides) {
        return Err(
            "The modpack's manifest names an overrides folder the panel won't use.".to_owned(),
        );
    }
    let mc_version = manifest
        .get("minecraft")
        .and_then(|m| m.get("version"))
        .cloned()
        .unwrap_or(Value::Null);
    let files = manifest
        .get("files")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |files| {
            files
                .iter()
                .filter_map(|f| Some((f.get("projectID")?.as_u64()?, f.get("fileID")?.as_u64()?)))
                .collect()
        });
    let pack_name = match manifest.get("name") {
        Some(Value::String(s)) if !s.is_empty() => Value::from(s.as_str()),
        _ => Value::Null,
    };
    Ok(Manifest {
        mc_version,
        family: id[..dash].to_lowercase(),
        loader_version: id[dash + 1..].to_owned(),
        files,
        overrides,
        pack_name,
    })
}

/// Node's `isPlainFileName`: one name, not a path, at most 200 characters.
pub fn is_plain_file_name(name: &str) -> bool {
    let len = name.encode_utf16().count();
    (1..=200).contains(&len)
        && name != "."
        && name != ".."
        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(|c| (c as u32) < 0x20)
}

/// Removes one upload folder, when the id is one this module made.
async fn remove_upload(host: &PanelHost, upload_id: &str) {
    if !is_upload_id(upload_id) {
        return;
    }
    let dir = host.content.dirs.data_dir.join("uploads").join(upload_id);
    let _ = tokio::fs::remove_dir_all(dir).await;
}

/// The ids this module hands out: `modpack-<digits>-<8 hex>`.
fn is_upload_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    matches!(parts.as_slice(), ["modpack", ms, hex]
        if !ms.is_empty()
            && ms.bytes().all(|b| b.is_ascii_digit())
            && hex.len() == 8
            && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
}

/// Node's `cleanupStaleUploads`: old files in `incoming`, and unpacked uploads older than a day.
async fn sweep(uploads: &Path) {
    let now = SystemTime::now();
    let incoming = uploads.join("incoming");
    if let Ok(mut entries) = tokio::fs::read_dir(&incoming).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if older_than(&entry.path(), INCOMING_TTL, now).await {
                let _ = tokio::fs::remove_file(entry.path()).await;
            }
        }
    }
    let Ok(mut entries) = tokio::fs::read_dir(uploads).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_upload_id(&name) {
            continue;
        }
        // An upload with no original.zip (partly made) is left alone, as Node leaves it.
        let zip = path.join("original.zip");
        if zip.exists() && older_than(&zip, UPLOAD_TTL, now).await {
            let _ = tokio::fs::remove_dir_all(&path).await;
        }
    }
}

async fn older_than(path: &Path, ttl: Duration, now: SystemTime) -> bool {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    now.duration_since(modified).is_ok_and(|age| age > ttl)
}
