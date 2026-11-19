//! Reading an archive: names, the manifest, verification, one-folder extraction and recompression.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::path::Path;

use gp_archive::{decode_legacy_name, validate_entry_name, Limits};

use super::write::Writer;
use super::{
    bare_name, check_available, failed, file_label, normal_name, unreadable, ArchiveReport,
    MANIFEST_NAME,
};
use crate::types::{BackupError, Format, Level};

/// The largest manifest read. A real one is a few kilobytes.
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
/// Ratio checks only apply once this many bytes exist, as in gp-archive.
const RATIO_FLOOR_BYTES: u64 = 1024 * 1024;
const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryType {
    File,
    Dir,
    /// A link, device, pipe or anything else. Never extracted.
    Other,
}

/// One entry as the archive stores it. The data is read from the reader given with it.
pub(crate) struct Listed {
    /// Decoded, with `\` read as `/`.
    pub name: String,
    pub kind: EntryType,
    pub size: u64,
    /// Compressed size, for zip entries.
    pub compressed: Option<u64>,
    pub mtime: u64,
}

/// Whether the walk goes on after an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Next,
    Stop,
}

/// Characters 0x80 to 0xFF of code page 437, the default code page of zip names without the UTF-8 flag. bsdtar
/// writes zip names this way on Windows (checked against a `tar.exe` fixture), so this is what they decode to.
const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// Zip names: UTF-8 when valid, otherwise code page 437.
fn decode_zip_name(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes
            .iter()
            .map(|&byte| {
                if byte < 0x80 {
                    char::from(byte)
                } else {
                    CP437_HIGH
                        .chars()
                        .nth(usize::from(byte - 0x80))
                        .unwrap_or('\u{fffd}')
                }
            })
            .collect(),
    }
}

/// Tar names: UTF-8 when valid, otherwise windows-1252 (what bsdtar writes for tar on Windows).
fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => decode_legacy_name(bytes),
    }
}

/// Visits every entry in archive order. The callback reads the entry's data only when it needs it.
pub(crate) fn visit<F>(path: &Path, mut f: F) -> Result<(), BackupError>
where
    F: FnMut(&Listed, &mut dyn Read) -> Result<Flow, BackupError>,
{
    let format = super::format_of_name(&file_label(path))
        .ok_or_else(|| BackupError::bad("unreadable", "That file is not a backup archive."))?;
    check_available(format)?;
    let file = File::open(path).map_err(unreadable)?;
    match format {
        Format::Zip => visit_zip(file, &mut f),
        tar_format => visit_tar(file, tar_format, &mut f),
    }
}

fn visit_zip<F>(file: File, f: &mut F) -> Result<(), BackupError>
where
    F: FnMut(&Listed, &mut dyn Read) -> Result<Flow, BackupError>,
{
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).map_err(unreadable)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(unreadable)?;
        let name = normal_name(&decode_zip_name(entry.name_raw()));
        let kind = if entry.is_dir() {
            EntryType::Dir
        } else {
            match entry.unix_mode().map(|mode| mode & S_IFMT) {
                None | Some(0 | S_IFREG) if !entry.is_symlink() => EntryType::File,
                Some(S_IFDIR) => EntryType::Dir,
                _ => EntryType::Other,
            }
        };
        let listed = Listed {
            name,
            kind,
            size: entry.size(),
            compressed: Some(entry.compressed_size()),
            mtime: 0,
        };
        if f(&listed, &mut entry)? == Flow::Stop {
            break;
        }
    }
    Ok(())
}

fn visit_tar<F>(file: File, format: Format, f: &mut F) -> Result<(), BackupError>
where
    F: FnMut(&Listed, &mut dyn Read) -> Result<Flow, BackupError>,
{
    let stream = open_stream(file, format)?;
    let mut archive = tar::Archive::new(stream);
    let entries = archive.entries().map_err(unreadable)?;
    for entry in entries {
        let mut entry = entry.map_err(unreadable)?;
        let raw = entry.path_bytes();
        let name = normal_name(&decode(&raw));
        let kind = match entry.header().entry_type() {
            tar::EntryType::Regular | tar::EntryType::Continuous => EntryType::File,
            tar::EntryType::Directory => EntryType::Dir,
            _ => EntryType::Other,
        };
        let size = entry.header().size().unwrap_or(0);
        let mtime = entry.header().mtime().unwrap_or(0);
        let listed = Listed {
            name,
            kind,
            size,
            compressed: None,
            mtime,
        };
        if f(&listed, &mut entry)? == Flow::Stop {
            break;
        }
    }
    Ok(())
}

#[cfg(feature = "native-compression")]
fn open_stream(file: File, format: Format) -> Result<Box<dyn Read>, BackupError> {
    match format {
        Format::Zstd => {
            let decoder =
                zstd::stream::read::Decoder::new(BufReader::new(file)).map_err(unreadable)?;
            Ok(Box::new(decoder))
        }
        Format::Xz => Ok(Box::new(xz2::read::XzDecoder::new(BufReader::new(file)))),
        Format::Zip => Err(unreadable("zip is not a tar stream")),
    }
}

#[cfg(not(feature = "native-compression"))]
fn open_stream(_file: File, _format: Format) -> Result<Box<dyn Read>, BackupError> {
    Err(super::unavailable())
}

/// Every entry name in the archive, normalised (`\` as `/`). Directories are included.
pub fn list_names(path: &Path) -> Result<Vec<String>, BackupError> {
    let mut names = Vec::new();
    visit(path, |listed, _| {
        names.push(listed.name.clone());
        Ok(Flow::Next)
    })?;
    Ok(names)
}

/// Uncompressed size of the files under each top-level entry, by that entry's name. Restore uses it to check the
/// free space on each drive before anything is replaced.
pub fn top_level_sizes(path: &Path) -> Result<Vec<(String, u64)>, BackupError> {
    let mut sizes: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    visit(path, |listed, _| {
        if listed.kind == EntryType::File {
            let top = bare_name(&listed.name).split('/').next().unwrap_or("");
            let total = sizes.entry(top.to_owned()).or_insert(0);
            *total = total.saturating_add(listed.size);
        }
        Ok(Flow::Next)
    })?;
    Ok(sizes.into_iter().collect())
}

/// Reads `gp-backup.json` only, and stops once it is found. The manifest is the first entry in every archive
/// this app writes.
pub fn read_manifest(path: &Path) -> Result<Vec<u8>, BackupError> {
    let no_manifest = || {
        BackupError::bad(
            "no_manifest",
            "That backup has no readable record of what it holds, so it can't be restored safely.",
        )
    };
    let mut found: Option<Vec<u8>> = None;
    visit(path, |listed, data| {
        if listed.kind == EntryType::File && bare_name(&listed.name) == MANIFEST_NAME {
            let mut bytes = Vec::new();
            data.take(MAX_MANIFEST_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| no_manifest())?;
            if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
                return Err(no_manifest());
            }
            found = Some(bytes);
            return Ok(Flow::Stop);
        }
        Ok(Flow::Next)
    })
    .map_err(|_| no_manifest())?;
    found.ok_or_else(no_manifest)
}

/// Names that would land outside the folder they are extracted into: absolute paths, drive letters, UNC paths and
/// any `..` segment. Same rule as Node's `unsafeEntries`.
pub fn unsafe_entries(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            let normal = name.replace('\\', "/");
            normal.starts_with('/')
                || (normal.len() >= 2
                    && normal.as_bytes()[1] == b':'
                    && normal.as_bytes()[0].is_ascii_alphabetic())
                || normal.split('/').any(|part| part == "..")
        })
        .cloned()
        .collect()
}

/// A backup is kept only when it holds the manifest and at least one more entry. A file that can't be read at all
/// also fails.
pub fn verify(path: &Path) -> Result<(), BackupError> {
    let verify_failed = || {
        BackupError::new(
            "verify_failed",
            500,
            "The backup was written but couldn't be read back, so it was discarded.",
        )
    };
    let names = list_names(path).map_err(|_| verify_failed())?;
    let has_manifest = names.iter().any(|name| bare_name(name) == MANIFEST_NAME);
    if has_manifest && names.len() >= 2 {
        Ok(())
    } else {
        Err(verify_failed())
    }
}

/// Extracts the one top-level entry `leaf` (a folder tree or a file) into `dest_dir`, which must not already hold
/// it. Every name in the archive is checked first, then nothing is written if any is unsafe. Links and special files
/// refuse the archive. On failure what was written is removed.
pub fn extract_entry(
    path: &Path,
    leaf: &str,
    dest_dir: &Path,
) -> Result<ArchiveReport, BackupError> {
    let names = list_names(path)?;
    if let Some(first) = unsafe_entries(&names).first() {
        return Err(BackupError::bad(
            "unsafe_archive",
            format!(
                "{} holds an entry outside its own folder (\"{}\"), so nothing was extracted.",
                file_label(path),
                first
            ),
        ));
    }
    let folder_prefix = format!("{leaf}/");
    let present = names.iter().any(|name| {
        let bare = bare_name(name);
        bare == leaf || bare.starts_with(&folder_prefix)
    });
    if !present {
        return Err(failed(leaf, "was not found in the archive"));
    }
    let top = dest_dir.join(leaf);
    if top.exists() {
        return Err(failed(&top.display().to_string(), "already exists"));
    }
    let mut extractor = Extractor {
        dest: dest_dir,
        limits: Limits::default(),
        entries: 0,
        declared_total: 0,
        report: ArchiveReport::default(),
    };
    let result = visit(path, |listed, data| {
        let bare = bare_name(&listed.name);
        if !(bare == leaf || bare.starts_with(&folder_prefix)) {
            return Ok(Flow::Next);
        }
        if listed.kind == EntryType::Other {
            return Err(BackupError::bad(
                "unsafe_archive",
                format!(
                    "{} holds a link or special file ({}), so nothing was extracted.",
                    file_label(path),
                    listed.name
                ),
            ));
        }
        let parts = validate_entry_name(bare).map_err(|error| {
            BackupError::bad(
                "unsafe_archive",
                format!(
                    "{} holds an unsafe name ({error}), so nothing was extracted.",
                    listed.name
                ),
            )
        })?;
        extractor.entry(listed, &parts, data)?;
        Ok(Flow::Next)
    });
    match result {
        Ok(()) => Ok(extractor.report),
        Err(error) => {
            remove_top(&top);
            Err(error)
        }
    }
}

fn remove_top(top: &Path) {
    if top.is_dir() {
        let _ = fs::remove_dir_all(top);
    } else {
        let _ = fs::remove_file(top);
    }
}

struct Extractor<'a> {
    dest: &'a Path,
    limits: Limits,
    entries: u64,
    declared_total: u64,
    report: ArchiveReport,
}

impl Extractor<'_> {
    fn entry(
        &mut self,
        listed: &Listed,
        parts: &[String],
        data: &mut dyn Read,
    ) -> Result<(), BackupError> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(BackupError::bad(
                "unsafe_archive",
                "The archive has too many entries, so nothing was extracted.",
            ));
        }
        let target = parts
            .iter()
            .fold(self.dest.to_path_buf(), |path, part| path.join(part));
        match listed.kind {
            EntryType::Dir => {
                fs::create_dir_all(&target).map_err(|e| failed(&listed.name, e))?;
                self.report.dirs += 1;
            }
            EntryType::File => self.file(listed, &target, data)?,
            EntryType::Other => {}
        }
        Ok(())
    }

    fn file(
        &mut self,
        listed: &Listed,
        target: &Path,
        data: &mut dyn Read,
    ) -> Result<(), BackupError> {
        if listed.size > self.limits.max_file_bytes {
            return Err(BackupError::bad(
                "unsafe_archive",
                format!(
                    "{} is too large to extract, so nothing was extracted.",
                    listed.name
                ),
            ));
        }
        self.declared_total = self.declared_total.saturating_add(listed.size);
        if self.declared_total > self.limits.max_total_bytes {
            return Err(BackupError::bad(
                "unsafe_archive",
                "The archive holds more data than the extraction limit, so nothing was extracted.",
            ));
        }
        if let Some(compressed) = listed.compressed {
            let allowed = compressed.max(1).saturating_mul(self.limits.max_ratio);
            if listed.size > RATIO_FLOOR_BYTES && listed.size > allowed {
                return Err(BackupError::bad(
                    "unsafe_archive",
                    format!(
                        "{} compresses too far to be a real file, so nothing was extracted.",
                        listed.name
                    ),
                ));
            }
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| failed(&listed.name, e))?;
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(|e| failed(&listed.name, e))?;
        let copied =
            io::copy(&mut data.take(listed.size), &mut out).map_err(|e| failed(&listed.name, e))?;
        if copied != listed.size {
            return Err(failed(
                &listed.name,
                "the archive ended before the entry did",
            ));
        }
        self.report.files += 1;
        self.report.bytes += copied;
        Ok(())
    }
}

/// Re-encodes an archive into `format` and `level` at `dst_partial`, one entry at a time, without extracting to disk.
/// The manifest inside gets the new `archiveFormat` and `archiveLevel`. On failure the partial is removed and the
/// source is left alone.
pub fn recompress(
    src: &Path,
    dst_partial: &Path,
    format: Format,
    level: Level,
) -> Result<ArchiveReport, BackupError> {
    check_available(format)?;
    let result = recompress_into(src, dst_partial, format, level);
    if result.is_err() {
        let _ = fs::remove_file(dst_partial);
    }
    result
}

fn recompress_into(
    src: &Path,
    dst_partial: &Path,
    format: Format,
    level: Level,
) -> Result<ArchiveReport, BackupError> {
    let mut out = Writer::open(dst_partial, format, level)?;
    let mut seen_manifest = false;
    visit(src, |listed, data| {
        if listed.kind == EntryType::Other {
            return Err(BackupError::bad(
                "unsafe_archive",
                format!(
                    "{} holds a link or special file ({}), so it was not recompressed.",
                    file_label(src),
                    listed.name
                ),
            ));
        }
        if !unsafe_entries(std::slice::from_ref(&listed.name)).is_empty() {
            return Err(BackupError::bad(
                "unsafe_archive",
                format!(
                    "{} holds an unsafe name, so it was not recompressed.",
                    listed.name
                ),
            ));
        }
        match listed.kind {
            EntryType::Dir => {
                let folder = format!("{}/", listed.name.trim_end_matches('/'));
                out.add_dir(&folder, listed.mtime)?;
            }
            EntryType::File if bare_name(&listed.name) == MANIFEST_NAME && !seen_manifest => {
                seen_manifest = true;
                let manifest = rewrite_manifest(data, format, level)?;
                let size = u64::try_from(manifest.len()).unwrap_or(u64::MAX);
                out.add_file(MANIFEST_NAME, size, listed.mtime, &mut manifest.as_slice())?;
            }
            EntryType::File => {
                out.add_file(&listed.name, listed.size, listed.mtime, data)?;
            }
            EntryType::Other => {}
        }
        Ok(Flow::Next)
    })?;
    if !seen_manifest {
        return Err(BackupError::bad(
            "no_manifest",
            "That backup has no readable record of what it holds, so it can't be restored safely.",
        ));
    }
    out.finish()
}

/// The manifest with the archive's format and level set. Keys are written in sorted order.
fn rewrite_manifest(
    data: &mut dyn Read,
    format: Format,
    level: Level,
) -> Result<Vec<u8>, BackupError> {
    let no_manifest = || {
        BackupError::bad(
            "no_manifest",
            "That backup has no readable record of what it holds, so it can't be restored safely.",
        )
    };
    let mut bytes = Vec::new();
    data.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| no_manifest())?;
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| no_manifest())?;
    let object = value.as_object_mut().ok_or_else(no_manifest)?;
    object.insert(
        "archiveFormat".to_owned(),
        serde_json::json!(format.as_str()),
    );
    object.insert("archiveLevel".to_owned(), serde_json::json!(level.as_str()));
    serde_json::to_vec_pretty(&value).map_err(|e| failed("could not write the manifest", e))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn unsafe_rule_matches_node() {
        let names: Vec<String> = [
            "gp-backup.json",
            "Saved/world.sav",
            "../x",
            "a/../../b",
            "/abs",
            "C:/x",
            "c:\\x",
            "\\\\server\\share\\x",
            "..",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            unsafe_entries(&names),
            vec![
                "../x",
                "a/../../b",
                "/abs",
                "C:/x",
                "c:\\x",
                "\\\\server\\share\\x",
                ".."
            ]
        );
    }

    #[test]
    fn names_are_utf8_when_valid_else_windows_1252() {
        assert_eq!(decode("caf\u{e9}".as_bytes()), "caf\u{e9}");
        assert_eq!(decode(b"caf\xe9"), "caf\u{e9}");
        assert_eq!(normal_name("Saved\\a.txt"), "Saved/a.txt");
    }

    #[test]
    fn manifest_rewrite_sets_format_and_level() {
        let input = br#"{"format":1,"id":"x","archiveFormat":"zip","archiveLevel":"balanced"}"#;
        let mut data: &[u8] = input;
        let out = rewrite_manifest(&mut data, Format::Zstd, Level::Fast).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["archiveFormat"], "zstd");
        assert_eq!(value["archiveLevel"], "fast");
        assert_eq!(value["format"], 1);
    }

    #[test]
    fn zip_names_without_the_flag_decode_as_code_page_437() {
        assert_eq!(CP437_HIGH.chars().count(), 128);
        assert_eq!(decode_zip_name(b"caf\x82.txt"), "caf\u{e9}.txt");
        assert_eq!(decode_zip_name(b"\x80\xe1"), "\u{c7}\u{df}");
        assert_eq!(decode_zip_name("caf\u{e9}".as_bytes()), "caf\u{e9}");
    }

    #[test]
    fn manifest_rewrite_refuses_a_non_object() {
        let mut data: &[u8] = b"[1,2]";
        assert_eq!(
            rewrite_manifest(&mut data, Format::Zip, Level::Max)
                .unwrap_err()
                .code,
            "no_manifest"
        );
    }
}
