//! Backup archives in zip, `.tar.zst` and `.tar.xz`, as the Node app's bsdtar writes them (ADR-014).
//!
//! Writing streams each file from disk into the archive, so no file is held in memory. Reading uses the same entry
//! checks as `gp-archive`. Names are written as UTF-8. On reading, a name is UTF-8 when its bytes are valid UTF-8 and
//! windows-1252 otherwise, which is what bsdtar wrote on Windows.

mod read;
mod write;

use std::fmt::Display;
use std::path::Path;

use crate::types::{BackupError, Format};

pub use read::{
    extract_entry, list_names, read_manifest, recompress, top_level_sizes, unsafe_entries, verify,
};
pub use write::{create_archive, ArchiveSpec};

/// The manifest's file name inside every archive.
pub const MANIFEST_NAME: &str = "gp-backup.json";

/// What an archive operation wrote or extracted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArchiveReport {
    pub files: u64,
    pub dirs: u64,
    /// Uncompressed bytes of the files.
    pub bytes: u64,
}

/// The format a file name is written in, by its ending (case-insensitive), or `None`.
pub fn format_of_name(name: &str) -> Option<Format> {
    let lower = name.to_ascii_lowercase();
    Format::ALL
        .into_iter()
        .find(|format| lower.ends_with(format.extension()))
}

/// Refuses zstd and xz when this build was made without `native-compression`.
pub(crate) fn check_available(format: Format) -> Result<(), BackupError> {
    if format == Format::Zip || cfg!(feature = "native-compression") {
        Ok(())
    } else {
        Err(unavailable())
    }
}

/// The error for zstd and xz in a build without `native-compression`.
pub(crate) fn unavailable() -> BackupError {
    BackupError::bad(
        "format_unavailable",
        "This build can't write or read .tar.zst or .tar.xz archives. Use zip.",
    )
}

/// A failure while writing or extracting.
pub(crate) fn failed(what: &str, error: impl Display) -> BackupError {
    BackupError::new("archive_failed", 500, format!("{what}: {error}"))
}

/// A failure to open or parse an archive.
pub(crate) fn unreadable(error: impl Display) -> BackupError {
    BackupError::bad("unreadable", format!("That backup can't be read: {error}"))
}

/// Replaces `\` with `/`, as the names are compared and reported.
pub(crate) fn normal_name(name: &str) -> String {
    name.replace('\\', "/")
}

/// The name without leading `./` segments. A backup made by hand may store the manifest as `./gp-backup.json`.
pub(crate) fn bare_name(name: &str) -> &str {
    let mut rest = name;
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    rest
}

/// The file name part of a path, for messages.
pub(crate) fn file_label(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("the archive")
        .to_owned()
}
