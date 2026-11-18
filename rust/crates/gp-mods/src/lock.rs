//! The mod lock: for each server, the mods the panel installed into its mods folder, the files each one put there and their
//! SHA-256 hashes. It lets the panel say later which file was changed or removed by hand. The file lives in the panel's data
//! folder, at `modlocks/<sha256(serverName)[:24]>.json`, with the same JSON shape Node writes, so either side reads the other's.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::ModError;
use crate::util::{hex, is_safe_name, now_iso, present};

/// The schema number written to every lock file.
pub const SCHEMA: u32 = 1;
/// A lock entry names at most this many files or folders.
pub const MAX_NAMES: usize = 50;
/// A lock entry holds at most this many files.
pub const MAX_FILES: usize = 5000;
const DISABLED: &str = ".disabled";

/// One file a mod put in the folder, with its SHA-256. The path is relative to the mods folder, with forward slashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockFile {
    pub path: String,
    pub sha256: String,
}

/// One mod the panel installed. Field order is the order Node writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEntry {
    pub id: String,
    pub source: String,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(default)]
    pub version: String,
    #[serde(default = "both")]
    pub side: String,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub files: Vec<LockFile>,
    #[serde(default, rename = "dependencyOf")]
    pub dependency_of: Vec<String>,
    #[serde(default, rename = "installedAt")]
    pub installed_at: String,
}

fn both() -> String {
    "both".to_owned()
}

#[derive(Serialize, Deserialize)]
struct Document {
    schema: u32,
    mods: Vec<LockEntry>,
}

/// A recorded file that is in the lock but not as recorded on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftFile {
    pub id: String,
    pub path: String,
}

/// How the mods folder differs from the lock: files whose bytes changed, files that are gone, and names no entry owns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Drift {
    pub changed: Vec<DriftFile>,
    pub missing: Vec<DriftFile>,
    pub untracked: Vec<String>,
}

/// The lock files of every server under one data folder. One writer at a time, so two installs can't overwrite each other's record.
#[derive(Debug)]
pub struct ModLocks {
    data_dir: PathBuf,
    gate: Mutex<()>,
}

/// A safe relative path in the mods folder: each piece is a plain name.
pub(crate) fn is_safe_path(rel: &str) -> bool {
    !rel.is_empty() && rel.split('/').all(is_safe_name)
}

/// A mod that is turned off has ".disabled" added to its name, and that is the same mod.
fn normalize_name(name: &str) -> &str {
    name.strip_suffix(DISABLED).unwrap_or(name)
}

/// The top-level name of a relative path.
fn top_of(rel: &str) -> &str {
    rel.split('/').next().unwrap_or(rel)
}

/// An entry's id for a mod: its source and reference, without any "@version" pin. A direct link's id is its whole address.
pub fn id_of(source: &str, reference: &str) -> String {
    if source == "url" {
        return format!("url:{reference}");
    }
    let base = reference.find('@').map_or(reference, |at| &reference[..at]);
    format!("{source}:{base}")
}

/// The id of a parent given as "source:ref", the form the installer reports dependencies in.
pub fn id_of_key(key: &str) -> String {
    match key.find(':') {
        None => key.to_owned(),
        Some(at) => id_of(&key[..at], &key[at + 1..]),
    }
}

/// The SHA-256 of a file's bytes, read in chunks so a big mod never has to fit in memory.
pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// The names among `names` that are in the mods folder now. A name that is not a plain name, or not there, is dropped.
pub fn present_names(mods_dir: &Path, names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| is_safe_name(n) && present(&mods_dir.join(n)))
        .cloned()
        .collect()
}

/// The files under each name, hashed, sorted by path. Links are skipped: they are not part of the mod, and following one could
/// hash a file outside the mods folder.
pub fn hash_entry(mods_dir: &Path, names: &[String]) -> Result<Vec<LockFile>, ModError> {
    let mut files = Vec::new();
    for name in names {
        if is_safe_name(name) {
            collect(mods_dir, &mods_dir.join(name), &mut files)?;
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn collect(mods_dir: &Path, full: &Path, files: &mut Vec<LockFile>) -> Result<(), ModError> {
    let Ok(meta) = fs::symlink_metadata(full) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_file() {
        if files.len() >= MAX_FILES {
            return Err(ModError::new(
                "lock_too_big",
                500,
                "This mod has more files than the lock will hold.",
            ));
        }
        let rel = full.strip_prefix(mods_dir).unwrap_or(full);
        let path = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let sha256 =
            hash_file(full).map_err(|_| ModError::new("io", 500, "That file operation failed."))?;
        files.push(LockFile { path, sha256 });
        return Ok(());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    let entries =
        fs::read_dir(full).map_err(|_| ModError::new("io", 500, "That file operation failed."))?;
    for entry in entries.flatten() {
        collect(mods_dir, &entry.path(), files)?;
    }
    Ok(())
}

/// Where a recorded file is now. A turned-off mod is renamed with ".disabled", and the lock still holds the name it had.
fn on_disk(mods_dir: &Path, rel: &str) -> PathBuf {
    let mut parts = rel.split('/');
    let top = parts.next().unwrap_or("");
    let top_name = if present(&mods_dir.join(top)) {
        top.to_owned()
    } else {
        format!("{top}{DISABLED}")
    };
    let mut path = mods_dir.join(top_name);
    for part in parts {
        path.push(part);
    }
    path
}

/// Checks an entry before it is stored. A wrong entry is refused, so the install that wanted it can take its files back out.
fn normalize(entry: LockEntry) -> Result<LockEntry, ModError> {
    let bad = || {
        ModError::new(
            "lock_invalid",
            500,
            "A mod lock entry is damaged, so it wasn't saved.",
        )
    };
    if entry.id.is_empty() || entry.id.len() > 600 {
        return Err(bad());
    }
    if entry.names.len() > MAX_NAMES || !entry.names.iter().all(|n| is_safe_name(n)) {
        return Err(bad());
    }
    if entry.files.len() > MAX_FILES {
        return Err(bad());
    }
    for file in &entry.files {
        let hash_ok = file.sha256.len() == 64
            && file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !is_safe_path(&file.path) || !hash_ok {
            return Err(bad());
        }
    }
    Ok(LockEntry {
        installed_at: if entry.installed_at.is_empty() {
            now_iso()
        } else {
            entry.installed_at
        },
        ..entry
    })
}

impl ModLocks {
    /// The lock files under `data_dir` (the panel's data folder).
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            gate: Mutex::new(()),
        }
    }

    /// Where a server's lock file is. The name is hashed, so whatever the server is called the file stays in `modlocks`.
    pub fn file_of(&self, server_name: &str) -> PathBuf {
        let key = Sha256::digest(server_name.as_bytes());
        let short: String = hex(&key).chars().take(24).collect();
        self.data_dir.join("modlocks").join(format!("{short}.json"))
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The server's recorded mods. A missing or damaged file reads as none; an entry without an id is skipped.
    pub fn read(&self, server_name: &str) -> Vec<LockEntry> {
        let _held = self.guard();
        read_unlocked(&self.file_of(server_name))
    }

    /// Records a mod. An entry with the same id is replaced.
    pub fn add(&self, server_name: &str, entry: LockEntry) -> Result<(), ModError> {
        let next = normalize(entry)?;
        let _held = self.guard();
        let mut mods = read_unlocked(&self.file_of(server_name));
        mods.retain(|m| m.id != next.id);
        mods.push(next);
        write_unlocked(&self.file_of(server_name), &mods)
    }

    /// Takes a name out of the record: a mod that was removed from the folder. An entry whose last name goes is dropped.
    pub fn forget_name(&self, server_name: &str, name: &str) -> Result<(), ModError> {
        let target = normalize_name(name).to_owned();
        let _held = self.guard();
        let path = self.file_of(server_name);
        let mods = read_unlocked(&path);
        let mut touched = false;
        let mut next = Vec::new();
        for m in mods {
            let names: Vec<String> = m
                .names
                .iter()
                .filter(|n| normalize_name(n) != target)
                .cloned()
                .collect();
            if names.len() == m.names.len() {
                next.push(m);
                continue;
            }
            touched = true;
            if !names.is_empty() {
                let files = m
                    .files
                    .iter()
                    .filter(|f| normalize_name(top_of(&f.path)) != target)
                    .cloned()
                    .collect();
                next.push(LockEntry { names, files, ..m });
            }
        }
        if touched {
            write_unlocked(&path, &next)?;
        }
        Ok(())
    }

    /// Drops an entry by id, such as a mod the panel has just taken back out after a failed install.
    pub fn remove(&self, server_name: &str, id: &str) -> Result<(), ModError> {
        let _held = self.guard();
        let path = self.file_of(server_name);
        let mods = read_unlocked(&path);
        let before = mods.len();
        let next: Vec<LockEntry> = mods.into_iter().filter(|m| m.id != id).collect();
        if next.len() != before {
            write_unlocked(&path, &next)?;
        }
        Ok(())
    }

    /// Puts the record back exactly as an earlier read gave it, order included.
    pub fn restore(&self, server_name: &str, mods: &[LockEntry]) -> Result<(), ModError> {
        let _held = self.guard();
        write_unlocked(&self.file_of(server_name), mods)
    }

    /// How the mods folder differs from the record. A turned-off mod is compared under its own name.
    pub fn diff_against_disk(&self, server_name: &str, mods_dir: &Path) -> Result<Drift, ModError> {
        let mods = self.read(server_name);
        let mut drift = Drift::default();
        let mut owned: Vec<&str> = Vec::new();
        for m in &mods {
            owned.extend(m.names.iter().map(|n| normalize_name(n)));
            for f in &m.files {
                if !is_safe_path(&f.path) {
                    drift.missing.push(DriftFile {
                        id: m.id.clone(),
                        path: f.path.clone(),
                    });
                    continue;
                }
                let full = on_disk(mods_dir, &f.path);
                match fs::symlink_metadata(&full) {
                    Err(_) => drift.missing.push(DriftFile {
                        id: m.id.clone(),
                        path: f.path.clone(),
                    }),
                    Ok(meta) => {
                        let same = meta.is_file() && hash_file(&full).is_ok_and(|h| h == f.sha256);
                        if !same {
                            drift.changed.push(DriftFile {
                                id: m.id.clone(),
                                path: f.path.clone(),
                            });
                        }
                    }
                }
            }
        }
        if let Ok(entries) = fs::read_dir(mods_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if !owned.contains(&normalize_name(&name)) {
                    drift.untracked.push(name);
                }
            }
        }
        drift.untracked.sort();
        Ok(drift)
    }

    /// The ids of dependencies whose parents are all gone from the record. Offered to the person to remove; never removed here.
    pub fn orphans(&self, server_name: &str) -> Vec<String> {
        let mods = self.read(server_name);
        let live: Vec<&str> = mods.iter().map(|m| m.id.as_str()).collect();
        mods.iter()
            .filter(|m| {
                !m.dependency_of.is_empty()
                    && m.dependency_of.iter().all(|p| !live.contains(&p.as_str()))
            })
            .map(|m| m.id.clone())
            .collect()
    }
}

/// Reads the lock file. Entries are kept only when they are objects with a text id; a missing or unreadable file is none.
fn read_unlocked(path: &Path) -> Vec<LockEntry> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    doc.get("mods")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|m| m.is_object() && m.get("id").and_then(Value::as_str).is_some())
                .filter_map(|m| serde_json::from_value::<LockEntry>(m.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn write_unlocked(path: &Path, mods: &[LockEntry]) -> Result<(), ModError> {
    let doc = Document {
        schema: SCHEMA,
        mods: mods.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|_| {
        ModError::new(
            "lock_write_failed",
            500,
            "The mod lock couldn't be written.",
        )
    })?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| {
            ModError::new(
                "lock_write_failed",
                500,
                "The mod lock couldn't be written.",
            )
        })?;
    }
    gp_fs::atomic::write_atomic(path, &bytes, false).map_err(|_| {
        ModError::new(
            "lock_write_failed",
            500,
            "The mod lock couldn't be written.",
        )
    })
}
