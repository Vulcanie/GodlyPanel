//! Panel area: the mods a player needs to join (Node's `services/clientPack.js`). The manifest and the pack are made from the mod
//! lock: only what the panel recorded, and only the mods the players use (server-only mods never leave the server). A file that
//! changed, went missing or was turned off is left out and named, not shipped. A CurseForge mod is named, not copied. A pack is
//! built in a temp folder that is removed once it has been read.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use gp_core::paths::DataDirs;
use gp_mods::{provider, Adapter, Ctx, ModError, ModLocks, ModTemplate, Resolved};
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use crate::content_routes::mods::target::{folder_of, install_context, target_of};

/// The largest pack built from the files (checked from file sizes before any file is read).
const PACK_MAX_BYTES: u64 = 200 * 1024 * 1024;
/// Modrinth lookups per pack; the mods past this go into the pack.
const MRPACK_MAX_LOOKUPS: usize = 100;
/// A Modrinth pack names a mod's download only on Modrinth's own CDN.
const MODRINTH_CDN: &str = "cdn.modrinth.com";
/// Games whose mods are picked by id from a store or a list: a player gets a list to follow.
const LIST_ADAPTERS: [&str; 3] = ["workshop", "thunderstore", "script-ids"];
const DISABLED: &str = ".disabled";

/// One row of the lock as the pack sees it.
pub struct Row {
    pub name: String,
    pub source: String,
    pub ref_id: String,
    pub version: String,
    pub side: String,
    /// A CurseForge mod: named in the manifest, never copied.
    pub by_hand: bool,
    pub problem: Option<&'static str>,
    pub located: Vec<Located>,
    pub files: Vec<(String, String)>,
}

/// One recorded file, where it is, and (once read) its bytes.
pub struct Located {
    pub path: String,
    pub sha256: String,
    pub abs: PathBuf,
    pub size: u64,
    pub bytes: Option<Vec<u8>>,
}

/// A built pack: the file, its download name, and the temp folder to remove after it has been sent.
pub struct Pack {
    pub file: PathBuf,
    pub name: &'static str,
    pub dir: PathBuf,
}

/// Node's `ModError("This game's mods can't be shared.", "unsupported")`.
pub fn unsupported() -> ModError {
    ModError::new("unsupported", 400, "This game's mods can't be shared.")
}

fn mrpack_unsupported() -> ModError {
    ModError::new(
        "unsupported",
        400,
        "This game's mods can't be packed as a Modrinth pack.",
    )
}

/// Whether a game's mods are a folder the pack can read: the template, and its folder of mods.
pub fn mods_folder(
    name: &str,
    template: Option<&'static ModTemplate>,
    server: &Value,
    dirs: &DataDirs,
) -> Result<PathBuf, ModError> {
    let template = template
        .filter(|t| t.adapter != Adapter::ScriptIds)
        .ok_or_else(unsupported)?;
    let target = target_of(name, template, server, dirs)?;
    folder_of(&target)
        .map(Path::to_path_buf)
        .ok_or_else(unsupported)
}

/// Node's `isSafeName`: a plain name in the mods folder.
fn is_safe_name(name: &str) -> bool {
    let len = name.encode_utf16().count();
    (1..=260).contains(&len) && !name.starts_with('.') && !name.contains(['/', '\\', '\0'])
}

/// "file", "dir", "link", "other", or None when nothing is there. A link is never followed.
fn kind_of(path: &Path) -> Option<&'static str> {
    let meta = fs::symlink_metadata(path).ok()?;
    let kind = meta.file_type();
    Some(if kind.is_symlink() {
        "link"
    } else if kind.is_file() {
        "file"
    } else if kind.is_dir() {
        "dir"
    } else {
        "other"
    })
}

/// Where one recorded file is, checked without reading it: a plain file, reached through plain folders, and not turned off.
fn locate(mods_dir: &Path, rel: &str) -> Result<(PathBuf, u64), &'static str> {
    let parts: Vec<&str> = rel.split('/').collect();
    if !parts.iter().all(|p| is_safe_name(p)) {
        return Err("missing");
    }
    let Some((last, folders)) = parts.split_last() else {
        return Err("missing");
    };
    let Some(first) = parts.first() else {
        return Err("missing");
    };
    // A mod turned off is renamed with ".disabled", so a player should not get it.
    if kind_of(&mods_dir.join(format!("{first}{DISABLED}"))).is_some() {
        return Err("missing");
    }
    let mut here = mods_dir.to_path_buf();
    for part in folders {
        here.push(part);
        match kind_of(&here) {
            None => return Err("missing"),
            Some("dir") => {}
            Some(_) => return Err("changed"),
        }
    }
    let abs = here.join(last);
    match kind_of(&abs) {
        None => Err("missing"),
        Some("file") => {
            let size = fs::symlink_metadata(&abs)
                .map(|m| m.len())
                .map_err(|_| "missing")?;
            Ok((abs, size))
        }
        Some(_) => Err("changed"),
    }
}

/// The lock's mods, without reading any mod's bytes. Server-only mods are left out altogether.
pub fn gather(locks: &ModLocks, name: &str, mods_dir: &Path) -> Vec<Row> {
    let mut rows = Vec::new();
    for entry in locks.read(name) {
        if entry.side == "server" {
            continue;
        }
        let mut row = Row {
            name: entry
                .names
                .first()
                .cloned()
                .unwrap_or_else(|| entry.reference.clone()),
            source: entry.source.clone(),
            ref_id: entry.reference.clone(),
            version: entry.version.clone(),
            side: entry.side.clone(),
            by_hand: entry.source == "curseforge",
            problem: None,
            located: Vec::new(),
            files: Vec::new(),
        };
        if !row.by_hand {
            for file in &entry.files {
                match locate(mods_dir, &file.path) {
                    Err(found) => {
                        row.problem =
                            Some(if row.problem == Some("missing") || found == "missing" {
                                "missing"
                            } else {
                                found
                            });
                    }
                    Ok((abs, size)) => row.located.push(Located {
                        path: file.path.clone(),
                        sha256: file.sha256.clone(),
                        abs,
                        size,
                        bytes: None,
                    }),
                }
            }
        }
        rows.push(row);
    }
    rows
}

/// Hashes each located file as it is now, and marks a mod changed when a hash differs or a file is gone. With `keep` the bytes are
/// read and kept, so a pack holds exactly the bytes that were hashed.
pub fn verify(rows: &mut [Row], keep: bool) {
    for row in rows.iter_mut() {
        if row.by_hand || row.problem.is_some() {
            continue;
        }
        for file in row.located.iter_mut() {
            let sha256 = if keep {
                match fs::read(&file.abs) {
                    Ok(bytes) => {
                        let sum = hex(&Sha256::digest(&bytes));
                        file.bytes = Some(bytes);
                        sum
                    }
                    Err(_) => {
                        row.problem = Some("missing");
                        break;
                    }
                }
            } else {
                match gp_mods::lock::hash_file(&file.abs) {
                    Ok(sum) => sum,
                    Err(_) => {
                        row.problem = Some("missing");
                        break;
                    }
                }
            };
            if sha256 != file.sha256 {
                row.problem = Some("changed");
                break;
            }
        }
        if row.problem.is_none() {
            row.files = row
                .located
                .iter()
                .map(|f| (f.path.clone(), f.sha256.clone()))
                .collect();
        }
    }
}

/// Lower-case hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn now_iso() -> String {
    gp_fs::time::iso_millis(std::time::SystemTime::now())
}

/// The manifest from verified rows: the mods in the pack, and the ones named as left out.
pub fn manifest(template: &ModTemplate, ctx: &Ctx, rows: &[Row]) -> Value {
    let mods: Vec<Value> = rows
        .iter()
        .filter(|r| r.problem.is_none())
        .map(|r| {
            let files: Vec<Value> = r
                .files
                .iter()
                .map(|(path, sha256)| json!({ "path": path, "sha256": sha256 }))
                .collect();
            json!({
                "name": r.name,
                "source": r.source,
                "ref": r.ref_id,
                "version": r.version,
                "side": r.side,
                "files": files,
                "reference": r.by_hand,
            })
        })
        .collect();
    let omitted: Vec<Value> = rows
        .iter()
        .filter_map(|r| {
            r.problem
                .map(|reason| json!({ "name": r.name, "reason": reason }))
        })
        .collect();
    json!({
        "game": template.id,
        "gameVersion": ctx.game_version,
        "loader": ctx.loader,
        "generatedAt": now_iso(),
        "mods": mods,
        "omitted": omitted,
    })
}

/// Whether the game takes the list (the default format) rather than files.
pub fn default_format(template: Option<&ModTemplate>) -> &'static str {
    match template {
        Some(t) if LIST_ADAPTERS.contains(&t.adapter.name()) => "list",
        _ => "zip",
    }
}

/// The download address a located file can be listed under, or None. Modrinth's answer must name exactly this file (name, size and
/// sha512), and the address must be Modrinth's CDN over https (or the test stand-in, when the test hook is on).
fn listing_of(resolved: Option<Resolved>, file: &Located, ctx: &Ctx) -> Option<String> {
    let resolved = resolved?;
    let [spec] = resolved.files.as_slice() else {
        return None;
    };
    let bytes = file.bytes.as_deref()?;
    let base = file.path.rsplit('/').next().unwrap_or(&file.path);
    if spec.name != base || spec.size != Some(bytes.len() as u64) {
        return None;
    }
    let want = hex(&Sha512::digest(bytes));
    if spec.sha512.as_deref() != Some(want.as_str()) {
        return None;
    }
    let url = url::Url::parse(&spec.url).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let cdn =
        url.scheme() == "https" && url.host_str() == Some(MODRINTH_CDN) && url.port().is_none();
    let loopback = ctx.net.allow_http_loopback
        && url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1");
    (cdn || loopback).then(|| url.as_str().to_owned())
}

/// Asks Modrinth which file a mod's pinned version is. Any failure gives None, so the mod is not listed.
async fn modrinth_file_for(row: &Row, ctx: &Ctx) -> Option<Resolved> {
    if row.version.is_empty() {
        return None;
    }
    let slug = row.ref_id.split('@').next().unwrap_or_default();
    let source = provider("modrinth")?;
    source
        .resolve(&format!("{slug}@{}", row.version), ctx)
        .await
        .ok()
}

/// The Modrinth index and the zip's entries: listed downloads for Modrinth mods, every other mod in overrides/mods/.
async fn mrpack_entries(
    rows: Vec<Row>,
    ctx: &Ctx,
    server_name: &str,
) -> (Value, Vec<(String, Vec<u8>)>) {
    let mut files = Vec::new();
    let mut entries = Vec::new();
    let mut lookups = 0usize;
    for mut row in rows {
        if row.by_hand || row.problem.is_some() {
            continue;
        }
        let located = std::mem::take(&mut row.located);
        let single = located.len() == 1;
        for mut file in located {
            let mut url = None;
            if row.source == "modrinth" && single && lookups < MRPACK_MAX_LOOKUPS {
                lookups += 1;
                let resolved = modrinth_file_for(&row, ctx).await;
                url = listing_of(resolved, &file, ctx);
            }
            let Some(bytes) = file.bytes.take() else {
                continue;
            };
            match url {
                None => entries.push((format!("overrides/mods/{}", file.path), bytes)),
                Some(url) => {
                    let env = if row.side == "client" {
                        json!({ "client": "required", "server": "unsupported" })
                    } else {
                        json!({ "client": "required", "server": "required" })
                    };
                    files.push(json!({
                        "path": format!("mods/{}", file.path),
                        "hashes": {
                            "sha1": hex(&Sha1::digest(&bytes)),
                            "sha512": hex(&Sha512::digest(&bytes)),
                        },
                        "env": env,
                        "downloads": [url],
                        "fileSize": bytes.len(),
                    }));
                }
            }
        }
    }
    let index = json!({
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": now_iso(),
        "name": server_name,
        "summary": format!("Mods for {server_name}"),
        "files": files,
        "dependencies": { "minecraft": ctx.game_version },
    });
    (index, entries)
}

/// The README: what the pack is, and any mod the player has to get by hand.
fn readme(note: &str, manifest: &Value) -> String {
    let mut lines = vec![format!(
        "This pack holds the mods the server runs, so your game matches it. Put the files in the mods folder of your game, as the game's note says: {note}"
    )];
    let by_hand: Vec<String> = manifest["mods"]
        .as_array()
        .map(|mods| {
            mods.iter()
                .filter(|m| m["reference"].as_bool() == Some(true))
                .map(|m| {
                    format!(
                        "{} ({}:{})",
                        m["name"].as_str().unwrap_or_default(),
                        m["source"].as_str().unwrap_or_default(),
                        m["ref"].as_str().unwrap_or_default()
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if !by_hand.is_empty() {
        lines.push(String::new());
        lines.push("These must be added by hand from their own site:".to_owned());
        lines.extend(by_hand);
    }
    format!("{}\n", lines.join("\n"))
}

/// The list: a header, then one line per mod. A Steam Workshop mod with a numeric id also gets its page's address.
fn list_text(manifest: &Value) -> String {
    let mut lines = vec![format!(
        "Mods the server runs (made {}):",
        manifest["generatedAt"].as_str().unwrap_or_default()
    )];
    if let Some(mods) = manifest["mods"].as_array() {
        for m in mods {
            let source = m["source"].as_str().unwrap_or_default();
            let reference = m["ref"].as_str().unwrap_or_default();
            let version = m["version"].as_str().unwrap_or_default();
            let version = if version.is_empty() {
                String::new()
            } else {
                format!("  {version}")
            };
            let numeric = !reference.is_empty() && reference.bytes().all(|b| b.is_ascii_digit());
            let page = if source == "workshop" && numeric {
                format!("  https://steamcommunity.com/sharedfiles/filedetails/?id={reference}")
            } else {
                String::new()
            };
            lines.push(format!(
                "{}  ({source}:{reference}{version}){page}",
                m["name"].as_str().unwrap_or_default()
            ));
        }
    }
    format!("{}\n", lines.join("\n"))
}

/// A zip of the given entries, written to `path`.
fn write_zip(path: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), ModError> {
    let file = fs::File::create(path).map_err(failed)?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in entries {
        zip.start_file(name.as_str(), options).map_err(failed)?;
        zip.write_all(bytes).map_err(failed)?;
    }
    zip.finish().map_err(failed)?;
    Ok(())
}

/// The error for a file or archive step that failed. The detail stays out of the answer.
fn failed<E>(_: E) -> ModError {
    ModError::new("io", 500, "Building the mod pack failed.")
}

/// Builds the pack for `format` in a fresh temp folder. Errors are Node's: a bad format, a game without a mods folder, a game that
/// can't make this pack, or a pack over 200 MB.
pub async fn build_pack(
    name: &str,
    server: &Value,
    template: Option<&'static ModTemplate>,
    dirs: &DataDirs,
    format: &str,
) -> Result<Pack, ModError> {
    if !matches!(format, "zip" | "list" | "mrpack") {
        return Err(ModError::bad("bad_format", "Unknown pack format."));
    }
    let mrpack_ctx = if format == "mrpack" {
        let template = template
            .filter(|t| t.id == "minecraft-modpack")
            .ok_or_else(mrpack_unsupported)?;
        let ctx = install_context(template, server, dirs);
        if ctx.game_version.as_deref().unwrap_or_default().is_empty() {
            return Err(mrpack_unsupported());
        }
        Some(ctx)
    } else {
        None
    };

    let mods_dir = mods_folder(name, template, server, dirs)?;
    let locks = ModLocks::new(dirs.data_dir.clone());
    let mut rows = gather(&locks, name, &mods_dir);
    if format != "list" {
        let total: u64 = rows
            .iter()
            .filter(|r| !r.by_hand && r.problem.is_none())
            .flat_map(|r| r.located.iter())
            .map(|f| f.size)
            .sum();
        if total > PACK_MAX_BYTES {
            return Err(ModError::new(
                "pack_too_big",
                413,
                "This pack is too big to build. Use the list instead.",
            ));
        }
    }
    let keep = format != "list";
    let rows = tokio::task::spawn_blocking(move || {
        verify(&mut rows, keep);
        rows
    })
    .await
    .map_err(failed)?;

    let dir = std::env::temp_dir().join(format!("ghp-pack-{}", random_suffix()));
    fs::create_dir_all(&dir).map_err(failed)?;
    let made = make_files(name, server, template, dirs, format, mrpack_ctx, rows, &dir).await;
    match made {
        Ok((file, pack_name)) => Ok(Pack {
            file,
            name: pack_name,
            dir,
        }),
        Err(err) => {
            let _ = fs::remove_dir_all(&dir);
            Err(err)
        }
    }
}

/// A short random folder suffix.
fn random_suffix() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::getrandom(&mut bytes);
    hex(&bytes)
}

#[allow(clippy::too_many_arguments)]
async fn make_files(
    name: &str,
    server: &Value,
    template: Option<&'static ModTemplate>,
    dirs: &DataDirs,
    format: &str,
    mrpack_ctx: Option<Ctx>,
    rows: Vec<Row>,
    dir: &Path,
) -> Result<(PathBuf, &'static str), ModError> {
    if format == "mrpack" {
        let ctx = mrpack_ctx.ok_or_else(mrpack_unsupported)?;
        let (index, mut entries) = mrpack_entries(rows, &ctx, name).await;
        entries.push((
            "modrinth.index.json".to_owned(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&index).unwrap_or_default()
            )
            .into_bytes(),
        ));
        let file = dir.join("mod-pack.mrpack");
        write_zip(&file, &entries)?;
        return Ok((file, "mod-pack.mrpack"));
    }
    let template = template.ok_or_else(unsupported)?;
    let ctx = install_context(template, server, dirs);
    let manifest = manifest(template, &ctx, &rows);
    if format == "list" {
        let file = dir.join("mod-list.txt");
        fs::write(&file, list_text(&manifest)).map_err(failed)?;
        return Ok((file, "mod-list.txt"));
    }
    let mut entries = vec![
        (
            "manifest.json".to_owned(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&manifest).unwrap_or_default()
            )
            .into_bytes(),
        ),
        (
            "README.txt".to_owned(),
            readme(template.note, &manifest).into_bytes(),
        ),
    ];
    for row in rows {
        if row.by_hand || row.problem.is_some() {
            continue;
        }
        for file in row.located {
            if let Some(bytes) = file.bytes {
                entries.push((format!("mods/{}", file.path), bytes));
            }
        }
    }
    let file = dir.join("mod-pack.zip");
    write_zip(&file, &entries)?;
    Ok((file, "mod-pack.zip"))
}
