//! Export: a server's folder, settings, schedules and mod list as one .gpserver zip. Ports exportServer in serverBundle.js.
//!
//! The file never holds a path of this PC (paths become tokens that the importer fills in) and, unless asked for, no
//! password (a token stands in for it). Files on this PC are never changed: the export copies them into a staging folder
//! (hard links where the system allows, else copies) and archives that folder.
//!
//! Scrubbing when `secrets` is off goes further than the Node panel. Node scrubbed only the few files the record names
//! and copied every other file verbatim. Here every text file in the bundle is scrubbed. A text file of 1 MiB or more
//! cannot be scrubbed safely, so it is left out and listed in [`ExportReport::skipped_unscrubbed`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::error::{io_error, BundleError};
use crate::model::{Include, BUNDLE_VERSION, MANIFEST_NAME, MARKER_NAME, TEXT_LIMIT};
use crate::text::{
    drop_machine_paths, is_secret_key, join_rel, lex, rel_of, rewrite, rewrite_value, Pair,
    NAME_TOKEN, ROOT_TOKEN,
};
use crate::util::{basename, iso_now, short_of_headroom, with_neighbours, FreeSpace};

/// A folder of the server to archive, from its backup specs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSpec {
    /// The folder, as an absolute path. Ignored in `all` mode, where the whole install is archived.
    pub path: PathBuf,
    /// Paths inside this folder, with forward slashes, to leave out with everything under them.
    pub exclude: Vec<String>,
}

/// What the export needs, as the caller reads it from its own store. This crate reads no store.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportSpec {
    /// The server entry as stored. `id`, `createdAt`, `source` and `autoUpdate` are left out of the bundle.
    pub record: Map<String, Value>,
    /// The game's id (the panel's template id).
    pub game: String,
    /// True when the game's servers share one install. Such a server cannot be exported.
    pub shared_install: bool,
    /// True when the panel may delete this server's files: a server it created, in a folder of its own.
    pub exportable: bool,
    /// True when the server is running. A running server cannot be exported.
    pub running: bool,
    pub include: Include,
    /// Whether passwords are carried. When false, every text file is scrubbed.
    pub secrets: bool,
    /// The panel's version, as `1.2.3`.
    pub panel_version: String,
    /// The backup folders of the server (saves mode only).
    pub folders: Vec<FolderSpec>,
    /// The backup files of the server (saves mode only), as absolute paths.
    pub files: Vec<PathBuf>,
    /// The mods folder, if the server has one (saves mode only).
    pub mods_folder: Option<PathBuf>,
    /// The server's ports, by key.
    pub ports: BTreeMap<String, u16>,
    /// The server's options as stored, or `None` for none.
    pub options: Option<Map<String, Value>>,
    /// The schedules that cover this server, as stored. Each has a `servers` list.
    pub schedules: Vec<Map<String, Value>>,
    pub auto_update: bool,
    /// The server's mod list as stored.
    pub mod_lock: Vec<Value>,
}

/// Options for [`export`].
#[derive(Default)]
pub struct ExportOptions {
    /// Free bytes on the drive of a folder. When given, an export that would leave less than 20 % spare is refused
    /// with `disk_full` before anything is written.
    pub free_bytes: Option<FreeSpace>,
}

/// Everything an export met. Nothing is dropped without being listed here.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExportReport {
    /// The file written.
    pub path: PathBuf,
    /// The size of the file written.
    pub bytes: u64,
    /// The files in the bundle, the manifest not counted.
    pub files: u64,
    /// The folders in the bundle.
    pub directories: u64,
    /// Settings that held a path of another place and were not carried (manifest `dropped.fields`).
    pub dropped_fields: Vec<String>,
    /// Files outside the install folder that were not carried (manifest `dropped.files`).
    pub dropped_files: Vec<String>,
    /// The keys whose values were replaced by tokens (manifest `secretFields`).
    pub secret_fields: Vec<String>,
    /// Archive paths of the text files whose text was changed to carry tokens.
    pub scrubbed: Vec<String>,
    /// Text files of 1 MiB or more that could not be scrubbed, and so were left out. Only with `secrets` off.
    pub skipped_unscrubbed: Vec<String>,
    /// Symbolic links that were not followed or carried.
    pub skipped_links: Vec<String>,
    /// Schedules that also covered other servers and were not carried.
    pub omitted_schedules: u64,
}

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
const RECORD_DROP: [&str; 4] = ["id", "createdAt", "source", "autoUpdate"];
const TRASH_NAME: &str = ".godlypanel-trash";

/// Writes the bundle for `spec` to `out_path`. The file must not exist yet. Nothing is changed on this PC.
///
/// The preconditions the Node panel checks before it copies (a game the panel knows, a server in a folder of its own,
/// a stopped server, a game that can be downloaded again for saves-only bundles) are the caller's, and arrive as flags
/// on `spec`. This function refuses the ones it can see from the spec itself.
pub fn export(
    spec: &ExportSpec,
    out_path: &Path,
    opts: &ExportOptions,
) -> Result<ExportReport, BundleError> {
    check_preconditions(spec)?;
    let install = spec
        .record
        .get("installDir")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if install.trim().is_empty() {
        return Err(BundleError::bad(
            "bad_input",
            "The server has no install folder.",
        ));
    }
    let root = lex(install);
    let root_path = PathBuf::from(&root);
    let root_pairs = vec![
        Pair::plain(&root, ROOT_TOKEN),
        Pair::plain(&root.replace('\\', "/"), ROOT_TOKEN),
    ];
    let source_name = spec
        .record
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let mut secrets = Secrets {
        keep: spec.secrets,
        values: Vec::new(),
        fields: Vec::new(),
    };
    let mut dropped = Dropped::default();

    // The record and the options: every string is rebased, passwords are replaced, and paths of other places are dropped.
    let mut record_src = spec.record.clone();
    for key in RECORD_DROP {
        record_src.remove(key);
    }
    let mut record = prepare_map(
        record_src,
        "",
        &root_pairs,
        &mut secrets,
        &mut dropped.fields,
    );
    record.insert("name".into(), Value::String(NAME_TOKEN.into()));
    record.insert("installDir".into(), Value::String(ROOT_TOKEN.into()));
    let options = prepare_map(
        spec.options.clone().unwrap_or_default(),
        "options",
        &root_pairs,
        &mut secrets,
        &mut dropped.fields,
    );
    let (schedules, omitted_schedules) = gather_schedules(&spec.schedules, &source_name);

    let (folders, named, excludes) = plan_contents(spec, &root, &mut dropped.files);

    // Walk the folders that go in whole and collect every file that goes in.
    let mut walk = Walk {
        named: &named,
        excludes: &excludes,
        all: spec.include == Include::All,
        files: Vec::new(),
        dirs: Vec::new(),
        links: Vec::new(),
    };
    for rel in topmost_folders(&folders) {
        let dir = if rel.is_empty() {
            root_path.clone()
        } else {
            walk.dirs.push(rel.clone());
            root_path.join(&rel)
        };
        walk_dir(&mut walk, &dir, &rel)?;
    }
    for (rel, abs) in &named {
        let size = fs::metadata(abs)
            .map_err(|e| io_error("archive_failed", e))?
            .len();
        walk.files.push(Planned {
            rel: rel.clone(),
            abs: abs.clone(),
            size,
        });
    }
    let Walk {
        files, dirs, links, ..
    } = walk;

    // The room check, before anything is written.
    let out_dir: PathBuf = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    fs::create_dir_all(&out_dir).map_err(|e| io_error("archive_failed", e))?;
    let needed = files.iter().fold(0u64, |sum, f| sum.saturating_add(f.size));
    if let Some(free) = &opts.free_bytes {
        if let Some(avail) = free(&out_dir) {
            if needed > 0 && short_of_headroom(avail, needed) {
                return Err(BundleError::new(
                    "disk_full",
                    507,
                    format!(
                        "Not enough free disk space: about {needed} bytes needed, {avail} bytes free."
                    ),
                ));
            }
        }
    }

    // Copy into a staging folder beside the output, with the scrubbed text written in full. The zip is made from there.
    let stage = out_dir.join(format!(
        ".gpserver-stage-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _stage_guard = Guard(stage.clone());
    fs::create_dir(&stage).map_err(|e| io_error("archive_failed", e))?;

    let text_pairs = {
        let mut pairs = root_pairs.clone();
        if !spec.secrets {
            for (key, value) in &secrets.values {
                pairs.push(Pair::exact(value, &format!("{{{{secret:{key}}}}}")));
            }
        }
        pairs
    };
    for rel in &dirs {
        fs::create_dir_all(stage.join(rel)).map_err(|e| io_error("archive_failed", e))?;
    }
    let mut scrubbed: Vec<String> = Vec::new();
    let mut skipped_unscrubbed: Vec<String> = Vec::new();
    let mut included: u64 = 0;
    for file in &files {
        let dst = stage.join(&file.rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| io_error("archive_failed", e))?;
        }
        let is_named = named.contains_key(&file.rel);
        // With secrets off every text file is scrubbed. With them on, only the record's own files get their paths rebased.
        let scrub = !spec.secrets || is_named;
        if !scrub {
            link_or_copy(&file.abs, &dst)?;
            included += 1;
            continue;
        }
        if file.size >= TEXT_LIMIT {
            if !spec.secrets && !is_binary(&file.abs)? {
                skipped_unscrubbed.push(file.rel.clone());
                continue;
            }
            link_or_copy(&file.abs, &dst)?;
            included += 1;
            continue;
        }
        let bytes = fs::read(&file.abs).map_err(|e| io_error("archive_failed", e))?;
        let pairs = if spec.secrets {
            &root_pairs
        } else {
            &text_pairs
        };
        if bytes.contains(&0) {
            link_or_copy(&file.abs, &dst)?;
        } else {
            let out = rewrite(&bytes, pairs);
            if out == bytes {
                link_or_copy(&file.abs, &dst)?;
            } else {
                fs::write(&dst, &out).map_err(|e| io_error("archive_failed", e))?;
                scrubbed.push(file.rel.clone());
            }
        }
        included += 1;
    }

    let ports: Map<String, Value> = spec
        .ports
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let manifest = json!({
        "version": BUNDLE_VERSION,
        "panelVersion": spec.panel_version,
        "sourceName": source_name,
        "createdAt": iso_now(),
        "game": spec.game,
        "include": spec.include.as_str(),
        "secretsIncluded": spec.secrets,
        "server": record,
        "ports": ports,
        "options": options,
        "autoUpdate": spec.auto_update,
        "schedules": schedules,
        "modLock": spec.mod_lock,
        "omitted": { "schedules": omitted_schedules },
        "dropped": { "fields": dropped.fields, "files": dropped.files },
        "secretFields": secrets.fields,
        "scrubbed": scrubbed,
    });
    let text = serde_json::to_string_pretty(&manifest).map_err(|e| {
        BundleError::new(
            "archive_failed",
            500,
            format!("the manifest can't be written: {e}"),
        )
    })?;
    fs::write(stage.join(MANIFEST_NAME), text).map_err(|e| io_error("archive_failed", e))?;

    // The zip is written beside the output and renamed into place, so a failure leaves no half-written file.
    if out_path.exists() {
        return Err(BundleError::new(
            "already_exists",
            409,
            format!("{} already exists.", out_path.display()),
        ));
    }
    let partial = out_path.with_file_name(format!("{}.partial", basename(out_path)));
    let _partial_guard = Guard(partial.clone());
    let _ = fs::remove_file(&partial);
    gp_archive::create_zip(&stage, &partial, &gp_archive::ZipOptions::default())
        .map_err(|e| BundleError::new("archive_failed", 500, e.to_string()))?;
    fs::rename(&partial, out_path).map_err(|e| io_error("archive_failed", e))?;
    let bytes = fs::metadata(out_path)
        .map_err(|e| io_error("archive_failed", e))?
        .len();

    Ok(ExportReport {
        path: out_path.to_path_buf(),
        bytes,
        files: included,
        directories: dirs.len() as u64,
        dropped_fields: dropped.fields,
        dropped_files: dropped.files,
        secret_fields: secrets.fields,
        scrubbed,
        skipped_unscrubbed,
        skipped_links: links,
        omitted_schedules,
    })
}

fn check_preconditions(spec: &ExportSpec) -> Result<(), BundleError> {
    if spec.game.is_empty() {
        return Err(BundleError::bad(
            "unknown_game",
            "The panel doesn't know this game, so it can't be exported.",
        ));
    }
    if spec.shared_install {
        return Err(BundleError::bad(
            "shared_install",
            "This game's servers share one install, so only a server in a folder of its own can be exported.",
        ));
    }
    if !spec.exportable {
        return Err(BundleError::bad(
            "not_exportable",
            "Only a server the panel created, in a folder of its own, can be exported.",
        ));
    }
    if spec.running {
        return Err(BundleError::new(
            "server_running",
            409,
            "Stop the server first, so its files are copied in one piece.",
        ));
    }
    let has_app_id = match spec.record.get("updateAppId") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(_) => true,
    };
    if spec.include == Include::Saves && !has_app_id {
        return Err(BundleError::bad(
            "saves_unsupported",
            "This game can't be downloaded again, so export everything instead.",
        ));
    }
    Ok(())
}

/// Removes a path when dropped: the staging folder and a partial zip. A path that is already gone is not an error.
struct Guard(PathBuf);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        let _ = fs::remove_file(&self.0);
    }
}

/// Secret values found while preparing the record and options.
struct Secrets {
    keep: bool,
    /// Field name and value, in the order they were found.
    values: Vec<(String, String)>,
    /// Field names replaced, once each, in the order they were found.
    fields: Vec<String>,
}

#[derive(Default)]
struct Dropped {
    fields: Vec<String>,
    files: Vec<String>,
}

/// Replaces the secrets of a value with tokens (unless they are kept), recording each one.
fn hide_secrets(value: Value, key: &str, secrets: &mut Secrets) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| hide_secrets(v, key, secrets))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let hidden = hide_secrets(v, &k, secrets);
                    (k, hidden)
                })
                .collect(),
        ),
        Value::String(text) if !text.is_empty() && is_secret_key(key) => {
            secrets.values.push((key.to_string(), text.clone()));
            if !secrets.fields.iter().any(|f| f == key) {
                secrets.fields.push(key.to_string());
            }
            if secrets.keep {
                Value::String(text)
            } else {
                Value::String(format!("{{{{secret:{key}}}}}"))
            }
        }
        other => other,
    }
}

/// A value as the manifest carries it: strings rebased, passwords replaced, paths of other places dropped.
fn prepare(
    value: Value,
    where_: &str,
    pairs: &[Pair],
    secrets: &mut Secrets,
    dropped_fields: &mut Vec<String>,
) -> Value {
    let rebased = rewrite_value(&value, pairs);
    let hidden = hide_secrets(rebased, "", secrets);
    drop_machine_paths(hidden, where_, dropped_fields)
}

fn prepare_map(
    map: Map<String, Value>,
    where_: &str,
    pairs: &[Pair],
    secrets: &mut Secrets,
    dropped_fields: &mut Vec<String>,
) -> Map<String, Value> {
    match prepare(Value::Object(map), where_, pairs, secrets, dropped_fields) {
        Value::Object(out) => out,
        _ => Map::new(),
    }
}

/// The schedules that cover this server, with the fields of one run taken out and the server named by its token. A
/// schedule that also covers other servers is not this server's to hand over, so it is counted and left out.
fn gather_schedules(tasks: &[Map<String, Value>], name: &str) -> (Vec<Value>, u64) {
    let mut out = Vec::new();
    let mut omitted = 0u64;
    for task in tasks {
        let servers = task.get("servers").and_then(Value::as_array);
        let covers_this = servers.is_some_and(|list| list.iter().any(|s| s.as_str() == Some(name)));
        if !covers_this {
            continue;
        }
        if servers.map_or(0, Vec::len) > 1 {
            omitted += 1;
            continue;
        }
        let mut rest = task.clone();
        for key in SCHEDULE_DROP {
            rest.remove(key);
        }
        rest.insert("servers".into(), json!([NAME_TOKEN]));
        out.push(Value::Object(rest));
    }
    (out, omitted)
}

/// The folders that go in whole, the files the record and the backup specs name, and the excludes. Paths are
/// install-relative, with forward slashes.
fn plan_contents(
    spec: &ExportSpec,
    root: &str,
    dropped_files: &mut Vec<String>,
) -> (BTreeSet<String>, BTreeMap<String, PathBuf>, Vec<String>) {
    let mut folders: BTreeSet<String> = BTreeSet::new();
    let mut named: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut excludes: Vec<String> = Vec::new();

    if spec.include == Include::All {
        folders.insert(String::new());
    } else {
        for folder in &spec.folders {
            if !folder.path.is_dir() {
                continue;
            }
            let abs = folder.path.to_string_lossy();
            match rel_of(root, &abs) {
                None => dropped_files.push(basename(&folder.path)),
                Some(rel) => {
                    for ex in &folder.exclude {
                        excludes.push(join_rel(&rel, ex));
                    }
                    folders.insert(rel);
                }
            }
        }
        for file in &spec.files {
            if !file.exists() {
                continue;
            }
            match rel_of(root, &file.to_string_lossy()) {
                None => dropped_files.push(basename(file)),
                Some(rel) => {
                    named.insert(rel, file.clone());
                }
            }
        }
        if let Some(mods) = &spec.mods_folder {
            if mods.is_dir() {
                match rel_of(root, &mods.to_string_lossy()) {
                    None => dropped_files.push("mods folder".to_string()),
                    Some(rel) => {
                        folders.insert(rel);
                    }
                }
            }
        }
    }

    // The files the record names, and the small text files beside them. Only these get their paths rebased on the way in.
    let mut record_files: Vec<PathBuf> = Vec::new();
    let mut record_paths: Vec<String> = Vec::new();
    for key in ["startScriptPath", "configPath"] {
        if let Some(text) = spec.record.get(key).and_then(Value::as_str) {
            record_paths.push(text.to_string());
        }
    }
    if let Some(Value::Object(paths)) = spec.record.get("configPaths") {
        record_paths.extend(paths.values().filter_map(Value::as_str).map(str::to_string));
    }
    for text in record_paths.iter().filter(|t| !t.is_empty()) {
        let file = PathBuf::from(text);
        match rel_of(root, text) {
            None => dropped_files.push(basename(&file)),
            Some(_) => record_files.push(file),
        }
    }
    for file in with_neighbours(&record_files) {
        if !file.is_file() {
            continue;
        }
        let Some(rel) = rel_of(root, &file.to_string_lossy()) else {
            continue;
        };
        let name = basename(&file);
        if name == MANIFEST_NAME || name == MARKER_NAME {
            continue;
        }
        named.insert(rel, file);
    }
    (folders, named, excludes)
}

/// The folders in the list that are not inside another one in the list, so that each file is archived once.
fn topmost_folders(folders: &BTreeSet<String>) -> Vec<String> {
    let mut list: Vec<&String> = folders.iter().collect();
    list.sort_by_key(|f| f.len());
    let mut kept: Vec<String> = Vec::new();
    for rel in list {
        let covered = kept.iter().any(|k| {
            k.is_empty()
                || rel == k
                || rel
                    .strip_prefix(k.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        });
        if !covered {
            kept.push(rel.clone());
        }
    }
    kept
}

struct Planned {
    rel: String,
    abs: PathBuf,
    size: u64,
}

struct Walk<'a> {
    named: &'a BTreeMap<String, PathBuf>,
    excludes: &'a [String],
    all: bool,
    files: Vec<Planned>,
    dirs: Vec<String>,
    links: Vec<String>,
}

/// Lists a folder's files and folders below `rel`. Links are not followed. Control files, excluded paths, the trash
/// and `.bak` files (in `all` mode) are left out. Named files are added by the caller.
fn walk_dir(walk: &mut Walk<'_>, dir: &Path, rel: &str) -> Result<(), BundleError> {
    let mut children: Vec<fs::DirEntry> = fs::read_dir(dir)
        .map_err(|e| io_error("archive_failed", e))?
        .collect::<Result<Vec<fs::DirEntry>, std::io::Error>>()
        .map_err(|e| io_error("archive_failed", e))?;
    children.sort_by_key(fs::DirEntry::file_name);
    for child in children {
        let name = child.file_name().to_string_lossy().into_owned();
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let path = child.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| io_error("archive_failed", e))?;
        if meta.file_type().is_symlink() {
            walk.links.push(child_rel);
            continue;
        }
        if name == MANIFEST_NAME || name == MARKER_NAME {
            continue;
        }
        if walk.named.contains_key(&child_rel) {
            continue;
        }
        if walk.excludes.iter().any(|e| {
            child_rel == *e
                || child_rel
                    .strip_prefix(e.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        }) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if walk.all && (lower == TRASH_NAME || lower.ends_with(".bak")) {
            continue;
        }
        if meta.is_dir() {
            walk.dirs.push(child_rel.clone());
            walk_dir(walk, &path, &child_rel)?;
        } else if meta.is_file() {
            walk.files.push(Planned {
                rel: child_rel,
                abs: path,
                size: meta.len(),
            });
        }
    }
    Ok(())
}

/// Whether a file holds a zero byte in its first part. Reads in chunks and stops at the first zero, so a large binary
/// file is decided quickly. A file with no zero byte at all is text.
fn is_binary(path: &Path) -> Result<bool, BundleError> {
    let mut file = File::open(path).map_err(|e| io_error("archive_failed", e))?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| io_error("archive_failed", e))?;
        if n == 0 {
            return Ok(false);
        }
        if buf[..n].contains(&0) {
            return Ok(true);
        }
    }
}

fn link_or_copy(src: &Path, dst: &Path) -> Result<(), BundleError> {
    if fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst)
        .map(|_| ())
        .map_err(|e| io_error("archive_failed", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_on_other_servers_are_omitted() {
        let mut solo = Map::new();
        solo.insert("id".into(), json!("a"));
        solo.insert("servers".into(), json!(["Mine"]));
        solo.insert("kind".into(), json!("command"));
        let mut shared = Map::new();
        shared.insert("servers".into(), json!(["Mine", "Other"]));
        let (out, omitted) = gather_schedules(&[solo, shared], "Mine");
        assert_eq!(omitted, 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], json!({"kind": "command", "servers": [NAME_TOKEN]}));
    }

    #[test]
    fn topmost_keeps_outer_folders_only() {
        let folders: BTreeSet<String> =
            ["a", "a/b", "c"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(
            topmost_folders(&folders),
            vec!["a".to_string(), "c".to_string()]
        );
    }
}
