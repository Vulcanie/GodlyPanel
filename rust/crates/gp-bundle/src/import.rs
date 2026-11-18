//! Import: a bundle becomes a new server in a new folder. Ports importServer in bundleImport.js.
//!
//! The file came from someone else, so it is treated as hostile. Its names, its manifest and the size of every entry are
//! all checked before anything is written. Then the folder is created, the zip is extracted into it through gp_archive
//! (which refuses links, odd names and anything over the limits), and the settings are rebuilt from the manifest. A failure
//! after the first write takes back everything this call made, and never touches a folder that was there before.
//!
//! This crate writes nothing to the server store. The caller stores the [`ImportReport`]'s server entry, options,
//! schedules and mod list, applies `port_changes` to the files, and starts the game download if `needs_game_download`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use gp_archive::{ArchiveError, EntryInfo, EntryKind};
use serde_json::{json, Map, Value};

use crate::error::{io_error, BundleError};
use crate::inspect::read_bundle;
use crate::model::{
    self, Catalog, GameInfo, Include, Manifest, DEFAULT_MANIFEST_BYTES, DEFAULT_MAX_ENTRIES,
    MANIFEST_NAME, MARKER_NAME, TEXT_LIMIT,
};
use crate::text::{
    bytes_to_string, fill_tokens, inside, leaves_folder, rewrite, unsafe_entry, Pair,
};
use crate::util::{clip, iso_now, random_password, short_of_headroom, with_neighbours, FreeSpace};

const GIB: u64 = 1024 * 1024 * 1024;
/// Ratio checks only apply once an entry is this large, so a small file that compresses well is not refused.
const RATIO_FLOOR: u64 = 1024 * 1024;
const SCHEDULE_DROP: [&str; 8] = [
    "id",
    "createdAt",
    "lastRunAt",
    "lastStatus",
    "lastMessage",
    "nextRunAt",
    "running",
    "servers",
];
const RECORD_DROP: [&str; 7] = [
    "id",
    "createdAt",
    "source",
    "autoUpdate",
    "steamCmdPath",
    "name",
    "installDir",
];
const MARKER_NOTE: &str =
    "Created by GodlyPanel. Safe to leave; the panel checks it before deleting this folder.";

/// The most an import will take in. Read by the checks; a test can lower them to try a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportLimits {
    /// The largest manifest that is read.
    pub manifest_bytes: u64,
    /// The most entries a bundle may hold.
    pub max_entries: u64,
    /// The most bytes the bundle may unpack to.
    pub max_total_bytes: u64,
    /// The largest single file.
    pub max_file_bytes: u64,
    /// The largest unpacked size per compressed byte, for files over 1 MiB.
    pub max_ratio: u64,
}

impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            manifest_bytes: DEFAULT_MANIFEST_BYTES,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_total_bytes: 20 * GIB,
            max_file_bytes: 10 * GIB,
            // Deflate cannot compress more than about 1032 to 1, so a bound above that never refuses a deflated
            // file that the Node panel would have imported (Node has no ratio check at all).
            max_ratio: 1100,
        }
    }
}

/// Whether a port is free for a new server.
pub type PortFreeFn = Box<dyn Fn(u16) -> bool + Send + Sync>;
/// Checks a whole port set the way the panel checks a new server's. The text is shown when it fails.
pub type PortCheckFn = Box<dyn Fn(&BTreeMap<String, u16>) -> Result<(), String> + Send + Sync>;

/// The ports a new server of the game gets, supplied by the caller from its own port records.
pub struct PortPolicy {
    /// The next free port for each of the game's port keys (the panel's suggestion for a new server of the game).
    pub suggested: BTreeMap<String, u16>,
    /// Whether a port is free for a new server: not used by another server, another program, the panel, or reserved.
    pub is_free: PortFreeFn,
    /// Checks the whole port set the way the panel checks a new server's.
    pub validate: PortCheckFn,
}

/// What the caller decides before the import: the name, the parent folder and the ports, and what the store holds.
pub struct ImportPlan {
    /// The panel's catalog of games and version.
    pub catalog: Catalog,
    /// The new server's name. Checked against `existing_names` without regard to case.
    pub name: String,
    /// The folder the new server's folder is made in. The server's folder is `<parent>/<slug of name>`.
    pub parent: PathBuf,
    /// The names of the servers that already exist.
    pub existing_names: Vec<String>,
    /// Ports the user chose, which take the place of the bundle's and the suggestions.
    pub wanted_ports: BTreeMap<String, u16>,
    pub ports: PortPolicy,
    /// The path of this PC's SteamCMD, as a new server of the game gets it.
    pub steam_cmd_path: String,
    /// Free bytes on the drive of a folder. When given, an import that would leave less than 20 % spare is refused
    /// with `disk_full` before anything is written.
    pub free_bytes: Option<FreeSpace>,
}

/// What the import is doing, for a progress display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportProgress<'a> {
    Checking,
    /// `written` and `total` are the bytes written so far and the declared size of the bundle. `entry` is the file
    /// being written.
    Extracting {
        written: u64,
        total: u64,
        entry: &'a str,
    },
    Registering,
    Done,
}

/// The result of an import. The caller stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportReport {
    /// The new server's folder.
    pub dest: PathBuf,
    /// The game's id.
    pub game: String,
    pub include: Include,
    /// The server entry to store. Its folder, name and ports are this import's; its passwords are new unless the bundle
    /// carried them.
    pub server: Map<String, Value>,
    /// The options to store for the server, with `autoStart` off.
    pub options: Map<String, Value>,
    pub auto_update: bool,
    /// The schedules to add for the server (each with the server's name). The caller checks each one before it adds it.
    pub schedules: Vec<Value>,
    /// The mod list to store for the server. The caller checks each entry before it stores it.
    pub mod_lock: Vec<Value>,
    /// Port keys whose value in the files differs from the chosen port. The caller rewrites those files with the chosen
    /// value (the record already holds it).
    pub port_changes: BTreeMap<String, u16>,
    /// True for a saves bundle: the game itself must be downloaded.
    pub needs_game_download: bool,
    /// The field names that got a new password.
    pub generated_secrets: Vec<String>,
    /// The files written into the new folder.
    pub files: u64,
    /// The bytes written, as measured from the archive.
    pub bytes: u64,
    /// The notes for the user, in the order the Node panel gives them.
    pub warnings: Vec<String>,
}

/// Imports the bundle at `bundle_path` as a new server, as `plan` says.
///
/// Nothing is written until the file has been checked: its names, its manifest, its declared sizes, and the real size of
/// every file (measured by decompressing it into nowhere). If the import fails after the folder is made, the folder and
/// any parent folder this call made are removed.
pub fn import<F>(
    bundle_path: &Path,
    plan: &ImportPlan,
    limits: &ImportLimits,
    mut progress: F,
) -> Result<ImportReport, BundleError>
where
    F: FnMut(ImportProgress<'_>),
{
    progress(ImportProgress::Checking);
    let opened = read_bundle(
        bundle_path,
        &plan.catalog,
        limits.max_entries,
        limits.manifest_bytes,
    )?;
    check_declared(&opened.entries, limits)?;
    let actual = measure(bundle_path, limits)?;
    let mut undo = Undo::default();
    match run(
        bundle_path,
        plan,
        limits,
        opened.manifest,
        actual,
        &mut progress,
        &mut undo,
    ) {
        Ok(report) => Ok(report),
        Err(err) => {
            undo.run();
            Err(err)
        }
    }
}

/// The steps an import has made, so a failure can take them back.
#[derive(Default)]
struct Undo {
    steps: Vec<Step>,
}

enum Step {
    RemoveTree(PathBuf),
    RemoveEmptyDir(PathBuf),
}

impl Undo {
    /// Takes everything back, newest first. A step that fails is skipped, so the rest still run.
    fn run(self) {
        for step in self.steps.into_iter().rev() {
            match step {
                Step::RemoveTree(path) => {
                    let _ = fs::remove_dir_all(&path);
                }
                Step::RemoveEmptyDir(path) => {
                    let _ = fs::remove_dir(&path);
                }
            }
        }
    }
}

fn run<F>(
    path: &Path,
    plan: &ImportPlan,
    limits: &ImportLimits,
    manifest: Manifest,
    actual_total: u64,
    progress: &mut F,
    undo: &mut Undo,
) -> Result<ImportReport, BundleError>
where
    F: FnMut(ImportProgress<'_>),
{
    let catalog = &plan.catalog;
    let game = catalog
        .games
        .iter()
        .find(|g| g.id == manifest.game)
        .ok_or_else(|| {
            BundleError::bad(
                "unknown_game",
                "This bundle is for a game this panel doesn't have.",
            )
        })?;
    if game.shared_install {
        return Err(BundleError::bad(
            "shared_install",
            "This game's servers share one install, so only a server in a folder of its own can be imported.",
        ));
    }

    let name = plan.name.trim().to_string();
    if name.is_empty() {
        return Err(BundleError::bad("no_name", "Give the new server a name."));
    }
    let lower = name.to_lowercase();
    if plan
        .existing_names
        .iter()
        .any(|existing| existing.trim().to_lowercase() == lower)
    {
        return Err(BundleError::new(
            "name_taken",
            409,
            format!("A server named \"{name}\" already exists."),
        ));
    }

    let chosen = choose_ports(game, &manifest.ports, &plan.ports)?;
    let mut ports = chosen.clone();
    for key in &game.port_keys {
        if let Some(port) = plan.wanted_ports.get(key) {
            ports.insert(key.clone(), *port);
        }
    }
    (plan.ports.validate)(&ports).map_err(|msg| BundleError::bad("bad_ports", msg))?;

    let slug = slugify(&name);
    if slug.is_empty() {
        return Err(BundleError::bad(
            "bad_name",
            "Choose a name with a letter or a number in it.",
        ));
    }
    let dest = plan.parent.join(&slug);
    let dest_text = dest.to_string_lossy().into_owned();
    if dest.exists() {
        return Err(folder_exists(&dest));
    }

    if let Some(free) = &plan.free_bytes {
        if let Some(avail) = free(&dest) {
            if actual_total > 0 && short_of_headroom(avail, actual_total) {
                return Err(BundleError::new(
                    "disk_full",
                    507,
                    format!(
                        "Not enough free disk space: about {actual_total} bytes needed, {avail} bytes free."
                    ),
                ));
            }
        }
    }

    // The parent folders this call has to make, shallowest last in the list so they are made deepest-first.
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut cur = plan.parent.clone();
    while !cur.exists() {
        missing.push(cur.clone());
        match cur.parent() {
            Some(p) if !p.as_os_str().is_empty() => cur = p.to_path_buf(),
            _ => break,
        }
    }
    for dir in missing.iter().rev() {
        fs::create_dir(dir).map_err(|e| io_error("import_failed", e))?;
        undo.steps.push(Step::RemoveEmptyDir(dir.clone()));
    }
    match fs::create_dir(&dest) {
        Ok(()) => undo.steps.push(Step::RemoveTree(dest.clone())),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(folder_exists(&dest)),
        Err(e) => return Err(io_error("import_failed", e)),
    }

    let gp_limits = gp_archive::Limits {
        max_entries: limits.max_entries,
        max_total_bytes: limits.max_total_bytes,
        max_file_bytes: limits.max_file_bytes,
        max_ratio: limits.max_ratio,
        overwrite: false,
        strip_single_root: false,
    };
    let extracted = gp_archive::extract(path, &dest, &gp_limits, |written, total, entry| {
        progress(ImportProgress::Extracting {
            written,
            total,
            entry,
        });
    })
    .map_err(|e| archive_refusal(&e))?;
    match fs::remove_file(dest.join(MANIFEST_NAME)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_error("import_failed", e)),
    }
    assert_no_links(&dest)?;

    // The record is rebuilt from the manifest, never taken as it is: the folder and name are this import's, passwords are
    // new (unless the bundle carries them), and every string must stay inside the new folder.
    let mut filler = Filler {
        root: dest_text.clone(),
        name: name.clone(),
        generated: Vec::new(),
        failed: false,
    };
    let mut rest = manifest.server.clone();
    for key in RECORD_DROP {
        rest.remove(key);
    }
    let filled = match filler.fill_value(&Value::Object(rest)) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if any_string_leaves(&Value::Object(filled.clone()), &dest_text) {
        return Err(unsafe_bundle(
            "The settings point outside the new folder, so the bundle was refused.",
        ));
    }
    let mut entry = filled;
    entry.insert("name".into(), json!(name));
    entry.insert("installDir".into(), json!(dest_text));
    entry.insert("source".into(), json!("created"));
    entry.insert("autoUpdate".into(), json!(false));
    entry.insert("steamCmdPath".into(), json!(plan.steam_cmd_path));

    // The record holds the chosen ports. Where the files still hold the bundle's value, the caller must rewrite the file.
    let mut port_changes: BTreeMap<String, u16> = BTreeMap::new();
    for key in &game.port_keys {
        if entry.get(key).and_then(Value::as_u64).is_none() {
            if let Some(bundle_port) = manifest.ports.get(key) {
                entry.insert(key.clone(), json!(bundle_port));
            }
        }
        let want = ports.get(key).copied().unwrap_or_default();
        if let Some(have) = entry.get(key).and_then(Value::as_u64) {
            if have != u64::from(want) {
                port_changes.insert(key.clone(), want);
            }
        }
        entry.insert(key.clone(), json!(want));
    }

    let named_paths = named_paths(&entry);
    for file in &named_paths {
        if !inside(file, &dest_text) {
            return Err(unsafe_bundle(
                "A settings file points outside the new folder, so the bundle was refused.",
            ));
        }
    }
    let source_name = manifest.source_name.as_deref().map_or("", str::trim);
    let source_pairs: Vec<Pair> = if source_name.is_empty() {
        Vec::new()
    } else {
        vec![Pair::plain(
            &format!("\"{source_name}\""),
            &format!("\"{name}\""),
        )]
    };
    let named_files: Vec<PathBuf> = named_paths.iter().map(PathBuf::from).collect();
    for file in with_neighbours(&named_files) {
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let filled_bytes = filler.fill_bytes(&bytes);
        let next = rewrite(&filled_bytes, &source_pairs);
        if next != bytes {
            fs::write(&file, &next).map_err(|e| io_error("import_failed", e))?;
        }
    }

    // Files the export scrubbed (not named by the record) carry tokens too. Only paths inside the new folder are touched.
    for rel in &manifest.scrubbed {
        if rel.is_empty() || unsafe_entry(rel) {
            return Err(unsafe_bundle(
                "The settings point outside the new folder, so the bundle was refused.",
            ));
        }
        let target = dest.join(rel);
        if !inside(&target.to_string_lossy(), &dest_text) {
            return Err(unsafe_bundle(
                "The settings point outside the new folder, so the bundle was refused.",
            ));
        }
        let Ok(meta) = fs::symlink_metadata(&target) else {
            continue;
        };
        if !meta.is_file() || meta.len() >= TEXT_LIMIT {
            continue;
        }
        let Ok(bytes) = fs::read(&target) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let next = filler.fill_bytes(&bytes);
        if next != bytes {
            fs::write(&target, &next).map_err(|e| io_error("import_failed", e))?;
        }
    }

    progress(ImportProgress::Registering);
    let marker = json!({
        "name": name,
        "createdAt": iso_now(),
        "note": MARKER_NOTE,
    });
    fs::write(dest.join(MARKER_NAME), pretty(&marker)?)
        .map_err(|e| io_error("import_failed", e))?;

    let mut extra: Vec<String> = Vec::new();
    let options = clean_options(
        manifest.options.as_ref(),
        &dest_text,
        &mut filler,
        catalog,
        &mut extra,
    );
    let schedules: Vec<Value> = manifest
        .schedules
        .iter()
        .map(|task| {
            let mut rest = task.as_object().cloned().unwrap_or_default();
            for key in SCHEDULE_DROP {
                rest.remove(key);
            }
            rest.insert("servers".into(), json!([name]));
            Value::Object(rest)
        })
        .collect();

    if filler.failed {
        return Err(BundleError::new(
            "import_failed",
            500,
            "A new password could not be made: the system's random source is not available.",
        ));
    }
    let mut warnings = model::warnings(&manifest, &catalog.panel_version);
    warnings.extend(extra);
    let generated_secrets: Vec<String> = filler.generated.iter().map(|(f, _)| f.clone()).collect();
    if !generated_secrets.is_empty() {
        warnings.push(format!(
            "New passwords were made for: {}.",
            generated_secrets.join(", ")
        ));
    }
    progress(ImportProgress::Done);
    Ok(ImportReport {
        dest,
        game: manifest.game.clone(),
        include: manifest.include,
        server: entry,
        options,
        auto_update: manifest.auto_update,
        schedules,
        mod_lock: manifest.mod_lock.clone(),
        port_changes,
        needs_game_download: manifest.include == Include::Saves,
        generated_secrets,
        files: extracted.files,
        bytes: actual_total,
        warnings,
    })
}

fn folder_exists(dest: &Path) -> BundleError {
    BundleError::bad(
        "folder_exists",
        format!("The folder {} already exists.", dest.display()),
    )
}

fn unsafe_bundle(why: &str) -> BundleError {
    BundleError::bad("unsafe_bundle", why)
}

fn pretty(value: &Value) -> Result<String, BundleError> {
    serde_json::to_string_pretty(value)
        .map_err(|e| BundleError::new("import_failed", 500, e.to_string()))
}

/// The declared sizes, checked before anything is measured: no file over the limit, and no more in total than allowed.
fn check_declared(entries: &[EntryInfo], limits: &ImportLimits) -> Result<(), BundleError> {
    let mut total: u64 = 0;
    for entry in entries.iter().filter(|e| e.kind == EntryKind::File) {
        if entry.size > limits.max_file_bytes {
            return Err(too_large(format!(
                "entry \"{}\" is larger than {} bytes",
                clip(&entry.name, 80),
                limits.max_file_bytes
            )));
        }
        total = total.saturating_add(entry.size);
    }
    if total > limits.max_total_bytes {
        return Err(too_large(format!(
            "the bundle would unpack to more than {} bytes",
            limits.max_total_bytes
        )));
    }
    Ok(())
}

fn too_large(message: String) -> BundleError {
    BundleError::bad("bundle_too_large", message)
}

fn damaged(err: impl std::fmt::Display) -> BundleError {
    BundleError::bad("not_a_bundle", format!("The bundle is damaged: {err}"))
}

/// The real size of every file in the bundle, found by reading each one through to the end. A declared size can be a lie,
/// so the total used for the room check comes from here. A file that does not decompress, or fails its check, refuses the
/// bundle before anything is written.
fn measure(path: &Path, limits: &ImportLimits) -> Result<u64, BundleError> {
    let file = File::open(path).map_err(|e| io_error("import_failed", e))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).map_err(damaged)?;
    let mut total: u64 = 0;
    for index in 0..archive.len() {
        let mut member = archive.by_index(index).map_err(damaged)?;
        if member.is_dir() {
            continue;
        }
        let name = member.name().to_string();
        let compressed = member.compressed_size();
        // One byte past the limit is read, so an over-size file is seen without reading all of it.
        let copied = io::copy(
            &mut (&mut member).take(limits.max_file_bytes.saturating_add(1)),
            &mut io::sink(),
        )
        .map_err(damaged)?;
        if copied > limits.max_file_bytes {
            return Err(too_large(format!(
                "entry \"{}\" is larger than {} bytes",
                clip(&name, 80),
                limits.max_file_bytes
            )));
        }
        if copied > RATIO_FLOOR && copied > compressed.max(1).saturating_mul(limits.max_ratio) {
            return Err(too_large(format!(
                "entry \"{}\" compresses too well to be genuine",
                clip(&name, 80)
            )));
        }
        total = total.saturating_add(copied);
        if total > limits.max_total_bytes {
            return Err(too_large(format!(
                "the bundle would unpack to more than {} bytes",
                limits.max_total_bytes
            )));
        }
    }
    Ok(total)
}

/// Maps a refusal from gp_archive to the code a bundle import gives. Nothing from the archive is trusted: each refusal is
/// a reason to refuse the bundle.
fn archive_refusal(err: &ArchiveError) -> BundleError {
    let (code, status) = match err {
        ArchiveError::UnknownFormat
        | ArchiveError::Unsupported(_)
        | ArchiveError::Corrupt(_)
        | ArchiveError::InvalidSource(_) => ("not_a_bundle", 400),
        ArchiveError::UnsafeName { .. }
        | ArchiveError::SpecialEntry { .. }
        | ArchiveError::Encrypted { .. }
        | ArchiveError::LinkInPath { .. }
        | ArchiveError::Duplicate { .. }
        | ArchiveError::Conflict { .. } => ("unsafe_bundle", 400),
        ArchiveError::TooManyEntries { .. } => ("too_many_entries", 400),
        ArchiveError::TotalTooLarge { .. }
        | ArchiveError::FileTooLarge { .. }
        | ArchiveError::RatioExceeded { .. } => ("bundle_too_large", 400),
        ArchiveError::Io(_) | ArchiveError::AlreadyExists { .. } => ("import_failed", 500),
    };
    BundleError::new(code, status, err.to_string())
}

/// A folder must hold no links once extracted, and no special files. This checks the folder as it now is.
fn assert_no_links(dir: &Path) -> Result<(), BundleError> {
    let entries = fs::read_dir(dir).map_err(|e| io_error("import_failed", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_error("import_failed", e))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| io_error("import_failed", e))?;
        if meta.file_type().is_symlink() {
            return Err(unsafe_bundle("The bundle holds a link, so it was refused."));
        }
        if meta.is_dir() {
            assert_no_links(&path)?;
        } else if !meta.is_file() {
            return Err(unsafe_bundle(
                "The bundle holds a special file, so it was refused.",
            ));
        }
    }
    Ok(())
}

/// The ports for a new server made from the bundle: the bundle's own where they are free, else the next free ones the
/// panel would suggest. If the whole set fails the panel's check, the suggested set is used for the whole server.
fn choose_ports(
    game: &GameInfo,
    wanted: &BTreeMap<String, u16>,
    policy: &PortPolicy,
) -> Result<BTreeMap<String, u16>, BundleError> {
    let suggested_for = |key: &str| {
        policy.suggested.get(key).copied().ok_or_else(|| {
            BundleError::bad("bad_ports", format!("No free port was found for {key}."))
        })
    };
    let mut picked: BTreeMap<String, u16> = BTreeMap::new();
    for key in &game.port_keys {
        let value = wanted.get(key).copied();
        let taken = value.is_some_and(|v| picked.values().any(|p| *p == v));
        let usable = value.filter(|v| *v >= 1024 && (policy.is_free)(*v) && !taken);
        let chosen = match usable {
            Some(v) => v,
            None => suggested_for(key)?,
        };
        picked.insert(key.clone(), chosen);
    }
    if (policy.validate)(&picked).is_err() {
        for key in &game.port_keys {
            let fallback = suggested_for(key)?;
            picked.insert(key.clone(), fallback);
        }
    }
    Ok(picked)
}

/// The options the bundle carries, limited to the keys the panel knows, with autoStart off (a new server does not start on
/// its own). Backup folders must be inside the new folder; any that are not are dropped, with a note.
fn clean_options(
    raw: Option<&Map<String, Value>>,
    dest: &str,
    filler: &mut Filler,
    catalog: &Catalog,
    warnings: &mut Vec<String>,
) -> Map<String, Value> {
    let empty = Map::new();
    let raw = raw.unwrap_or(&empty);
    let mut out = Map::new();
    for key in &catalog.option_keys {
        if key == "backup" {
            continue;
        }
        if let Some(value) = raw.get(key).filter(|v| is_scalar(v)) {
            out.insert(key.clone(), value.clone());
        }
    }
    out.insert("autoStart".into(), json!(false));

    let backup_in = raw
        .get("backup")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut backup = Map::new();
    for key in &catalog.backup_option_keys {
        if key == "paths" {
            continue;
        }
        if let Some(value) = backup_in.get(key).filter(|v| is_scalar(v)) {
            backup.insert(key.clone(), value.clone());
        }
    }
    if let Some(items) = backup_in.get("paths").and_then(Value::as_array) {
        let mut kept: Vec<Value> = Vec::new();
        let mut dropped = false;
        for item in items {
            let text = item
                .as_object()
                .and_then(|o| o.get("path"))
                .and_then(Value::as_str);
            match text.map(|t| filler.fill_str(t)) {
                Some(path) if !leaves_folder(&path, dest) && inside(&path, dest) => {
                    let mut folder = Map::new();
                    folder.insert("path".into(), json!(path));
                    let label = item
                        .get("label")
                        .and_then(Value::as_str)
                        .map(|l| clip(l, 200))
                        .filter(|l| !l.is_empty());
                    if let Some(label) = label {
                        folder.insert("label".into(), json!(label));
                    }
                    kept.push(Value::Object(folder));
                }
                _ => dropped = true,
            }
        }
        if dropped {
            warnings.push(
                "A backup folder that was outside the new server folder was not carried.".into(),
            );
        }
        let paths = if kept.is_empty() {
            Value::Null
        } else {
            Value::Array(kept)
        };
        backup.insert("paths".into(), paths);
    }
    out.insert("backup".into(), Value::Object(backup));
    out
}

fn is_scalar(value: &Value) -> bool {
    !matches!(value, Value::Array(_) | Value::Object(_))
}

/// The files the record names: the start script, the config file and the config paths.
fn named_paths(entry: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in ["startScriptPath", "configPath"] {
        if let Some(text) = entry.get(key).and_then(Value::as_str) {
            if !text.is_empty() {
                out.push(text.to_string());
            }
        }
    }
    if let Some(Value::Object(paths)) = entry.get("configPaths") {
        for text in paths.values().filter_map(Value::as_str) {
            if !text.is_empty() {
                out.push(text.to_string());
            }
        }
    }
    out
}

/// Whether any string in the value makes it leave the folder.
fn any_string_leaves(value: &Value, dest: &str) -> bool {
    match value {
        Value::String(text) => leaves_folder(text, dest),
        Value::Array(items) => items.iter().any(|v| any_string_leaves(v, dest)),
        Value::Object(map) => map.values().any(|v| any_string_leaves(v, dest)),
        _ => false,
    }
}

/// The folder name for a server: lower case, each run of other characters a dash, no dash at either end, at most 40
/// characters. The same as the Node panel's slugify.
fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').chars().take(40).collect()
}

/// Fills the tokens of the export: the install folder, the server's name, and a password for each field (one password
/// per field, made the first time the field is seen).
struct Filler {
    root: String,
    name: String,
    /// Field name and new password, in the order they were made.
    generated: Vec<(String, String)>,
    /// Set when the system's random source failed. The import is refused then.
    failed: bool,
}

impl Filler {
    fn secret(&mut self, field: &str) -> String {
        if let Some((_, value)) = self.generated.iter().find(|(f, _)| f.as_str() == field) {
            return value.clone();
        }
        let value = match random_password() {
            Ok(value) => value,
            Err(_) => {
                self.failed = true;
                String::new()
            }
        };
        self.generated.push((field.to_string(), value.clone()));
        value
    }

    fn fill_bytes(&mut self, input: &[u8]) -> Vec<u8> {
        let root = self.root.clone();
        let name = self.name.clone();
        fill_tokens(input, |token| match token {
            "serverRoot" => Some(root.clone()),
            "serverName" => Some(name.clone()),
            other => other
                .strip_prefix("secret:")
                .filter(|field| !field.is_empty())
                .map(|field| self.secret(field)),
        })
    }

    fn fill_str(&mut self, text: &str) -> String {
        bytes_to_string(self.fill_bytes(text.as_bytes()))
    }

    /// A value with every string filled. A key that would set the prototype is left out.
    fn fill_value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.fill_str(text)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.fill_value(v)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(k, _)| k.as_str() != "__proto__")
                    .map(|(k, v)| (k.clone(), self.fill_value(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_match_the_panel() {
        assert_eq!(slugify("Bundle Test"), "bundle-test");
        assert_eq!(slugify("  --A__b!!c--  "), "a-b-c");
        assert_eq!(slugify("!!!"), "");
        assert_eq!(slugify(&"x".repeat(60)).len(), 40);
    }

    #[test]
    fn scalar_options_only() {
        assert!(is_scalar(&json!(1)));
        assert!(is_scalar(&Value::Null));
        assert!(!is_scalar(&json!([1])));
        assert!(!is_scalar(&json!({})));
    }
}
