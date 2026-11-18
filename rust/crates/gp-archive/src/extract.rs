use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use crate::detect::{detect, Format};
use crate::error::ArchiveError;
use crate::fsutil::is_link_like;
use crate::names::{decode_name, validate_entry_name};
use crate::read::{open_tar_stream, read_entries, tar_error, EntryInfo, EntryKind};

/// Ratio checks only apply once this many bytes exist: a small file may compress well without being a bomb.
const RATIO_FLOOR_BYTES: u64 = 1024 * 1024;
const COPY_CHUNK: usize = 64 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

/// Resource limits for extraction. Declared sizes are checked before writing; written bytes are checked while streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub max_entries: u64,
    pub max_total_bytes: u64,
    pub max_file_bytes: u64,
    /// Largest allowed uncompressed size per compressed byte (zip entries), or per archive byte (tar streams).
    pub max_ratio: u64,
    /// Replace existing files. Off by default; an existing file is then an error and nothing is changed.
    pub overwrite: bool,
    /// If every entry sits under one top-level folder, extract that folder's contents directly into the destination.
    pub strip_single_root: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 200_000,
            max_total_bytes: 20 * GIB,
            max_file_bytes: 10 * GIB,
            max_ratio: 1000,
            overwrite: false,
            strip_single_root: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractReport {
    pub format: Format,
    pub files: u64,
    pub directories: u64,
    pub bytes_written: u64,
    /// The top-level folder removed by `strip_single_root`, if it was applied.
    pub stripped_root: Option<String>,
}

/// One entry that will be written, after the name check.
struct Action {
    name: String,
    components: Vec<String>,
    kind: EntryKind,
    compressed: Option<u64>,
    executable: bool,
}

struct Plan {
    /// Indexed like the archive's own entry order. `None` is the archive root, which writes nothing.
    actions: Vec<Option<Action>>,
    declared_total: u64,
    stripped_root: Option<String>,
}

/// Paths created by a run. If the run fails they are removed again, newest first. Files that existed before
/// (overwrite mode) are never touched by cleanup.
#[derive(Default)]
struct Created {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    kept: bool,
}

impl Drop for Created {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        for file in self.files.iter().rev() {
            let _ = fs::remove_file(file);
        }
        for dir in self.dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
}

struct Run<'a, P> {
    dest: &'a Path,
    limits: &'a Limits,
    created: Created,
    report: ExtractReport,
    declared_total: u64,
    /// Whole-archive ratio cap for tar streams. `u64::MAX` for zip, which is checked per entry.
    total_ratio_cap: u64,
    progress: P,
}

/// Extracts `source` into `dest`.
///
/// The whole archive is validated first: format, entry kinds (links, devices, pipes and encrypted entries refuse the
/// archive), names, counts, declared sizes, duplicate and conflicting names, existing targets and links in the
/// destination path. Nothing is written until all of that passes. While writing, the bytes actually produced are
/// counted against the same limits; on any failure the files and folders this call created are removed.
///
/// `progress` gets `(bytes_written_so_far, declared_total_bytes, entry_name)` after each chunk.
pub fn extract<P>(
    source: &Path,
    dest: &Path,
    limits: &Limits,
    progress: P,
) -> Result<ExtractReport, ArchiveError>
where
    P: FnMut(u64, u64, &str),
{
    let format = detect(source)?;
    if format == Format::TarXz {
        return Err(ArchiveError::Unsupported(
            "tar.xz archives are not supported by this build".to_owned(),
        ));
    }
    let entries = read_entries(source, format)?;
    let source_len = fs::metadata(source)?.len();
    let plan = validate(&entries, limits, dest)?;

    let mut run = Run {
        dest,
        limits,
        created: Created::default(),
        report: ExtractReport {
            format,
            files: 0,
            directories: 0,
            bytes_written: 0,
            stripped_root: plan.stripped_root,
        },
        declared_total: plan.declared_total,
        total_ratio_cap: match format {
            Format::Zip => u64::MAX,
            _ => source_len.saturating_mul(limits.max_ratio),
        },
        progress,
    };

    if !dest.exists() {
        fs::create_dir_all(dest)?;
        run.created.dirs.push(dest.to_path_buf());
    }
    match format {
        Format::Zip => run.write_zip(source, &plan.actions)?,
        _ => run.write_tar(source, format, &plan.actions)?,
    }
    run.created.kept = true;
    Ok(run.report)
}

fn validate(entries: &[EntryInfo], limits: &Limits, dest: &Path) -> Result<Plan, ArchiveError> {
    if u64::try_from(entries.len()).unwrap_or(u64::MAX) > limits.max_entries {
        return Err(ArchiveError::TooManyEntries {
            limit: limits.max_entries,
        });
    }
    let mut declared_total: u64 = 0;
    for entry in entries {
        if entry.encrypted {
            return Err(ArchiveError::Encrypted {
                name: entry.name.clone(),
            });
        }
        if entry.kind.is_refused() {
            return Err(ArchiveError::SpecialEntry {
                name: entry.name.clone(),
                kind: entry.kind.name(),
            });
        }
        if entry.kind == EntryKind::File {
            declared_total = declared_total.saturating_add(entry.size);
            if entry.size > limits.max_file_bytes {
                return Err(ArchiveError::FileTooLarge {
                    name: entry.name.clone(),
                    limit: limits.max_file_bytes,
                });
            }
            if let Some(compressed) = entry.compressed_size {
                if entry.size > RATIO_FLOOR_BYTES
                    && entry.size > compressed.max(1).saturating_mul(limits.max_ratio)
                {
                    return Err(ArchiveError::RatioExceeded {
                        name: entry.name.clone(),
                    });
                }
            }
        }
    }
    if declared_total > limits.max_total_bytes {
        return Err(ArchiveError::TotalTooLarge {
            limit: limits.max_total_bytes,
        });
    }

    let mut actions: Vec<Option<Action>> = Vec::with_capacity(entries.len());
    for entry in entries {
        let components = validate_entry_name(&entry.name)?;
        if components.is_empty() {
            if entry.kind == EntryKind::File {
                return Err(ArchiveError::UnsafeName {
                    name: entry.name.clone(),
                    reason: "empty name",
                });
            }
            actions.push(None);
            continue;
        }
        actions.push(Some(Action {
            name: entry.name.clone(),
            components,
            kind: entry.kind,
            compressed: entry.compressed_size,
            executable: entry.executable,
        }));
    }

    let stripped_root = if limits.strip_single_root {
        strip_single_root(&mut actions)
    } else {
        None
    };
    check_conflicts(&actions)?;
    for action in actions.iter().flatten() {
        precheck(dest, action, limits.overwrite)?;
    }
    Ok(Plan {
        actions,
        declared_total,
        stripped_root,
    })
}

/// Removes one shared top-level folder when every entry is under it and at least one entry is nested.
/// Returns the folder's name when it did.
fn strip_single_root(actions: &mut [Option<Action>]) -> Option<String> {
    let mut root: Option<String> = None;
    let mut nested = false;
    for action in actions.iter().flatten() {
        let first = action.components.first()?;
        if root.is_none() {
            root = Some(first.clone());
        } else if root.as_deref() != Some(first.as_str()) {
            return None;
        }
        if action.components.len() > 1 {
            nested = true;
        } else if action.kind != EntryKind::Directory {
            return None;
        }
    }
    if !nested {
        return None;
    }
    for slot in actions.iter_mut() {
        let is_root_folder = slot.as_ref().is_some_and(|a| a.components.len() == 1);
        if is_root_folder {
            *slot = None;
        } else if let Some(action) = slot {
            action.components.remove(0);
        }
    }
    root
}

fn fold_case(component: &str) -> String {
    if cfg!(windows) {
        component.to_lowercase()
    } else {
        component.to_owned()
    }
}

/// Duplicate names, a file and a folder with the same path, and a file used as a folder. Compared case-insensitively
/// on Windows, where those names are the same file.
fn check_conflicts(actions: &[Option<Action>]) -> Result<(), ArchiveError> {
    let mut seen: HashMap<Vec<String>, bool> = HashMap::new();
    let mut implied: HashSet<Vec<String>> = HashSet::new();
    for action in actions.iter().flatten() {
        let key: Vec<String> = action.components.iter().map(|c| fold_case(c)).collect();
        for depth in 1..key.len() {
            let prefix = key[..depth].to_vec();
            if seen.get(&prefix) == Some(&false) {
                return Err(ArchiveError::Conflict {
                    name: action.name.clone(),
                });
            }
            implied.insert(prefix);
        }
        let is_dir = action.kind == EntryKind::Directory;
        if let Some(&previous_is_dir) = seen.get(&key) {
            if !(is_dir && previous_is_dir) {
                return Err(if !is_dir && !previous_is_dir {
                    ArchiveError::Duplicate {
                        name: action.name.clone(),
                    }
                } else {
                    ArchiveError::Conflict {
                        name: action.name.clone(),
                    }
                });
            }
        }
        if !is_dir && implied.contains(&key) {
            return Err(ArchiveError::Conflict {
                name: action.name.clone(),
            });
        }
        seen.insert(key, is_dir);
    }
    Ok(())
}

/// Read-only walk of the destination for one entry: no component may be a link, existing parents must be folders,
/// and the target must be free (or replaceable when overwrite is on).
fn precheck(dest: &Path, action: &Action, overwrite: bool) -> Result<(), ArchiveError> {
    let mut current = dest.to_path_buf();
    let last = action.components.len().saturating_sub(1);
    for (i, part) in action.components.iter().enumerate() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(md) => {
                if is_link_like(&md) {
                    return Err(ArchiveError::LinkInPath {
                        name: action.name.clone(),
                    });
                }
                let is_target = i == last && action.kind == EntryKind::File;
                if is_target {
                    if !overwrite {
                        return Err(ArchiveError::AlreadyExists {
                            name: action.name.clone(),
                        });
                    }
                    if md.is_dir() {
                        return Err(ArchiveError::Conflict {
                            name: action.name.clone(),
                        });
                    }
                } else if !md.is_dir() {
                    return Err(ArchiveError::Conflict {
                        name: action.name.clone(),
                    });
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Creates the folders for `parts` under `dest`, one component at a time, refusing any link on the way.
fn ensure_dirs(
    dest: &Path,
    parts: &[String],
    created: &mut Created,
    name: &str,
) -> Result<PathBuf, ArchiveError> {
    let mut current = dest.to_path_buf();
    for part in parts {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(md) => {
                if is_link_like(&md) {
                    return Err(ArchiveError::LinkInPath {
                        name: name.to_owned(),
                    });
                }
                if !md.is_dir() {
                    return Err(ArchiveError::Conflict {
                        name: name.to_owned(),
                    });
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                created.dirs.push(current.clone());
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(current)
}

impl<P: FnMut(u64, u64, &str)> Run<'_, P> {
    fn write_zip(&mut self, source: &Path, actions: &[Option<Action>]) -> Result<(), ArchiveError> {
        let mut archive = zip::ZipArchive::new(BufReader::new(File::open(source)?))?;
        for (index, slot) in actions.iter().enumerate() {
            let Some(action) = slot else {
                continue;
            };
            if action.kind == EntryKind::Directory {
                ensure_dirs(
                    self.dest,
                    &action.components,
                    &mut self.created,
                    &action.name,
                )?;
                self.report.directories += 1;
            } else {
                let mut entry = archive.by_index(index)?;
                self.write_file(&mut entry, action)?;
            }
        }
        Ok(())
    }

    fn write_tar(
        &mut self,
        source: &Path,
        format: Format,
        actions: &[Option<Action>],
    ) -> Result<(), ArchiveError> {
        let mut archive = tar::Archive::new(open_tar_stream(source, format)?);
        for (index, entry) in archive.entries().map_err(tar_error)?.enumerate() {
            let mut entry = entry.map_err(tar_error)?;
            let Some(slot) = actions.get(index) else {
                return Err(ArchiveError::Corrupt(
                    "the archive changed between the check and the extraction".to_owned(),
                ));
            };
            let Some(action) = slot else {
                continue;
            };
            if decode_name(&entry.path_bytes()) != action.name {
                return Err(ArchiveError::Corrupt(
                    "the archive changed between the check and the extraction".to_owned(),
                ));
            }
            if action.kind == EntryKind::Directory {
                ensure_dirs(
                    self.dest,
                    &action.components,
                    &mut self.created,
                    &action.name,
                )?;
                self.report.directories += 1;
            } else {
                self.write_file(&mut entry, action)?;
            }
        }
        Ok(())
    }

    fn write_file<R: Read>(&mut self, reader: &mut R, action: &Action) -> Result<(), ArchiveError> {
        let (last, parents) = action
            .components
            .split_last()
            .ok_or_else(|| ArchiveError::Corrupt("empty entry name".to_owned()))?;
        let parent = ensure_dirs(self.dest, parents, &mut self.created, &action.name)?;
        let path = parent.join(last);
        let existed = fs::symlink_metadata(&path).is_ok();

        let mut options = OpenOptions::new();
        options.write(true);
        if self.limits.overwrite {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(ArchiveError::AlreadyExists {
                    name: action.name.clone(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        if !existed {
            self.created.files.push(path.clone());
        }
        self.copy_capped(reader, &mut file, action)?;
        file.flush()?;
        drop(file);
        if action.executable {
            mark_executable(&path)?;
        }
        self.report.files += 1;
        Ok(())
    }

    /// Copies one entry, refusing as soon as the file, the total, or the ratio is over its limit.
    fn copy_capped<R: Read>(
        &mut self,
        reader: &mut R,
        out: &mut File,
        action: &Action,
    ) -> Result<u64, ArchiveError> {
        let file_ratio_cap = action
            .compressed
            .map(|c| c.max(1).saturating_mul(self.limits.max_ratio));
        let mut buf = vec![0u8; COPY_CHUNK];
        let mut written: u64 = 0;
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(match e.kind() {
                        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
                            ArchiveError::Corrupt(format!("{}: {e}", action.name))
                        }
                        _ => ArchiveError::Io(e),
                    });
                }
            };
            let chunk = u64::try_from(n).unwrap_or(u64::MAX);
            let next_file = written.saturating_add(chunk);
            if next_file > self.limits.max_file_bytes {
                return Err(ArchiveError::FileTooLarge {
                    name: action.name.clone(),
                    limit: self.limits.max_file_bytes,
                });
            }
            if next_file > RATIO_FLOOR_BYTES && file_ratio_cap.is_some_and(|cap| next_file > cap) {
                return Err(ArchiveError::RatioExceeded {
                    name: action.name.clone(),
                });
            }
            let next_total = self.report.bytes_written.saturating_add(chunk);
            if next_total > self.limits.max_total_bytes {
                return Err(ArchiveError::TotalTooLarge {
                    limit: self.limits.max_total_bytes,
                });
            }
            if next_total > RATIO_FLOOR_BYTES && next_total > self.total_ratio_cap {
                return Err(ArchiveError::RatioExceeded {
                    name: action.name.clone(),
                });
            }
            out.write_all(&buf[..n])?;
            written = next_file;
            self.report.bytes_written = next_total;
            (self.progress)(next_total, self.declared_total, &action.name);
        }
        Ok(written)
    }
}

#[cfg(unix)]
fn mark_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn mark_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}
