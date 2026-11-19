//! Unpacking a zip beside itself. The checks Node makes come first, on every entry, before anything is written: the name, the
//! panel's own items, duplicates, what is already there, and the size and count. The writing and the rollback are gp-archive's.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use gp_archive::{ArchiveError, EntryInfo, EntryKind, Format, Limits};
use gp_fs::classify::is_protected_path;
use gp_fs::error::NOT_FOUND_MSG;
use gp_fs::{FsError, SafePath};

use super::{mb, Fail};

const MIB: u64 = 1024 * 1024;
/// The largest zip that is opened here.
const MAX_ZIP_OPEN: u64 = 1024 * MIB;
/// Most entries a zip may hold to be unpacked here.
const MAX_ENTRIES: u64 = 5000;
/// Most bytes a zip may unpack to here.
const MAX_UNPACK: u64 = 500 * MIB;

/// What an unpack made: the files written, and the folders that were not there before.
pub(crate) struct Counts {
    pub(crate) files: u64,
    pub(crate) folders: u64,
}

/// Unpacks the zip at `rel` into the folder it is in. Refused outright, with nothing written, when any entry breaks a rule.
pub(crate) fn unzip_here(root: &Path, rel: &str) -> Result<Counts, Fail> {
    let zip = SafePath::resolve(root, rel)?;
    if zip.is_root() {
        return Err(FsError::NotAFile.into());
    }
    let md = match fs::symlink_metadata(zip.abs()) {
        Ok(md) => md,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(FsError::NotFound(NOT_FOUND_MSG).into());
        }
        Err(err) => return Err(FsError::Io(err).into()),
    };
    if !md.is_file() {
        return Err(FsError::NotAFile.into());
    }
    let name = zip.name().unwrap_or("").to_lowercase();
    if !name.ends_with(".zip") {
        return Err(not_a_zip());
    }
    if md.len() > MAX_ZIP_OPEN {
        return Err(Fail::coded(
            413,
            &format!(
                "This zip is {} MB, and the most that can be opened here is {} MB.",
                mb(md.len()),
                mb(MAX_ZIP_OPEN)
            ),
            "too_big",
        ));
    }

    let source = zip.abs().to_path_buf();
    match gp_archive::detect(&source) {
        Ok(Format::Zip) => {}
        _ => return Err(not_a_zip()),
    }
    let entries = gp_archive::inspect(&source).map_err(|_| not_a_zip())?;
    if entries.len() as u64 > MAX_ENTRIES {
        return Err(Fail::coded(
            413,
            &format!(
                "This zip holds {} items, and the most that can be unpacked here is {MAX_ENTRIES}.",
                entries.len()
            ),
            "too_many",
        ));
    }

    let base = zip.parts()[..zip.parts().len() - 1].join("/");
    let folders = check_entries(root, &base, &entries)?;
    let dest = source
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.to_path_buf());
    let limits = Limits {
        max_entries: MAX_ENTRIES,
        max_total_bytes: MAX_UNPACK,
        max_file_bytes: MAX_UNPACK,
        ..Limits::default()
    };
    let report =
        gp_archive::extract(&source, &dest, &limits, |_, _, _| {}).map_err(archive_failure)?;
    Ok(Counts {
        files: report.files,
        folders,
    })
}

/// Checks every entry against the rules Node applies, and returns how many folders the unpack would make.
fn check_entries(root: &Path, base: &str, entries: &[EntryInfo]) -> Result<u64, Fail> {
    let mut seen = HashSet::new();
    let mut declared: u64 = 0;
    let mut would_make = BTreeSet::new();
    for entry in entries {
        let segments = entry_segments(&entry.name).ok_or_else(unsafe_archive)?;
        let rel = join_rel(base, &segments);
        // The name is checked the way a path a person typed is: no link on the way, no reserved name, nothing outside.
        let target = SafePath::resolve(root, &rel).map_err(|_| unsafe_archive())?;
        if is_protected_path(&rel) {
            return Err(unsafe_archive());
        }
        // Windows is case-blind, so two entries that differ only by case would be one file.
        if !seen.insert(rel.to_lowercase()) {
            return Err(unsafe_archive());
        }

        let is_dir = entry.kind == EntryKind::Directory;
        if let Ok(existing) = fs::symlink_metadata(target.abs()) {
            if !(is_dir && existing.is_dir()) {
                return Err(FsError::Exists.into());
            }
        }

        declared = declared.saturating_add(entry.size);
        if declared > MAX_UNPACK {
            return Err(Fail::coded(
                413,
                &format!(
                    "This zip unpacks to {} MB, and the most that can be unpacked here is {} MB.",
                    mb(declared),
                    mb(MAX_UNPACK)
                ),
                "too_big",
            ));
        }

        let levels = if is_dir {
            segments.len()
        } else {
            segments.len().saturating_sub(1)
        };
        for k in 1..=levels {
            let prefix = join_rel(base, &segments[..k]);
            let folder = SafePath::resolve(root, &prefix).map_err(|_| unsafe_archive())?;
            if fs::symlink_metadata(folder.abs()).is_err() {
                would_make.insert(prefix);
            }
        }
    }
    Ok(would_make.len() as u64)
}

/// The pieces of an entry's name, or `None` when the name is one this panel will not write. Backslashes read as separators, and
/// empty, `.` and `..` pieces are refused.
fn entry_segments(entry_name: &str) -> Option<Vec<String>> {
    let raw = entry_name.replace('\\', "/");
    if raw.trim().is_empty() || raw.starts_with('/') || raw.contains(':') || raw.contains('\0') {
        return None;
    }
    let body = raw.strip_suffix('/').unwrap_or(&raw);
    let segments: Vec<String> = body.split('/').map(str::to_string).collect();
    if segments
        .iter()
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    Some(segments)
}

fn join_rel(base: &str, segments: &[String]) -> String {
    let body = segments.join("/");
    if base.is_empty() {
        body
    } else {
        format!("{base}/{body}")
    }
}

fn unsafe_archive() -> Fail {
    Fail::coded(
        400,
        "The zip holds a path that isn't allowed.",
        "unsafe_archive",
    )
}

fn not_a_zip() -> Fail {
    Fail::coded(
        415,
        "That isn't a zip file this panel can open.",
        "not_a_zip",
    )
}

/// The answer for a failure that gp-archive found while checking or writing.
fn archive_failure(err: ArchiveError) -> Fail {
    match err {
        ArchiveError::AlreadyExists { .. } => FsError::Exists.into(),
        ArchiveError::UnsafeName { .. }
        | ArchiveError::SpecialEntry { .. }
        | ArchiveError::Encrypted { .. }
        | ArchiveError::LinkInPath { .. }
        | ArchiveError::Duplicate { .. }
        | ArchiveError::Conflict { .. } => unsafe_archive(),
        ArchiveError::TooManyEntries { .. } => Fail::coded(
            413,
            &format!(
                "This zip holds more items than the most that can be unpacked here, which is {MAX_ENTRIES}."
            ),
            "too_many",
        ),
        ArchiveError::TotalTooLarge { .. }
        | ArchiveError::FileTooLarge { .. }
        | ArchiveError::RatioExceeded { .. } => Fail::coded(
            413,
            &format!(
                "This zip unpacks to more than {} MB, which is the most that can be unpacked here.",
                mb(MAX_UNPACK)
            ),
            "too_big",
        ),
        ArchiveError::Io(err) => FsError::Io(err).into(),
        ArchiveError::UnknownFormat
        | ArchiveError::Unsupported(_)
        | ArchiveError::Corrupt(_)
        | ArchiveError::InvalidSource(_) => not_a_zip(),
    }
}
