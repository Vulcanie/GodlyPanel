//! Reading a bundle without extracting it: the entry list, the checks on names and kinds, and the manifest. Ports the
//! checks in readBundle (bundleImport.js). Bundles are zip files; a bundle in a tar format is refused, because its manifest
//! cannot be read without extracting it.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use gp_archive::{EntryInfo, EntryKind};
use serde_json::Value;

use crate::error::BundleError;
use crate::model::{
    self, Catalog, Manifest, DEFAULT_MANIFEST_BYTES, DEFAULT_MAX_ENTRIES, MANIFEST_NAME,
};
use crate::text::{unsafe_entry, unsafe_name};
use crate::util::clip;

/// One entry of a bundle, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleEntry {
    /// The name as stored in the archive.
    pub name: String,
    pub is_dir: bool,
    /// The uncompressed size the archive declares.
    pub size: u64,
    /// The compressed size, for zip entries.
    pub compressed_size: Option<u64>,
}

/// A bundle's manifest and entries, read without extracting anything.
#[derive(Debug, Clone, PartialEq)]
pub struct BundleInfo {
    pub path: PathBuf,
    pub manifest: Manifest,
    pub entries: Vec<BundleEntry>,
    /// The sum of the declared sizes of the entries.
    pub bytes: u64,
    /// The notes that come with the bundle, as the import would show them.
    pub warnings: Vec<String>,
}

/// The entries and manifest of a bundle that has passed the checks on the file.
pub(crate) struct Opened {
    pub(crate) entries: Vec<EntryInfo>,
    pub(crate) manifest: Manifest,
}

/// Reads and checks a bundle's entry list and manifest. Nothing is extracted or written.
pub(crate) fn read_bundle(
    path: &Path,
    catalog: &Catalog,
    max_entries: u64,
    manifest_limit: u64,
) -> Result<Opened, BundleError> {
    let text = path.to_string_lossy();
    if text.trim().is_empty() || !text.to_lowercase().ends_with(".gpserver") || !path.is_file() {
        return Err(BundleError::bad("bad_file", "Choose a .gpserver file."));
    }
    let entries = gp_archive::inspect(path).map_err(|_| {
        BundleError::bad(
            "not_a_bundle",
            "This file isn't a GodlyPanel bundle: it can't be read as an archive.",
        )
    })?;
    if entries.len() as u64 > max_entries {
        return Err(BundleError::bad(
            "too_many_entries",
            format!("The bundle holds more than {max_entries} entries, so it was refused."),
        ));
    }
    if entries
        .iter()
        .any(|e| !matches!(e.kind, EntryKind::File | EntryKind::Directory))
    {
        return Err(BundleError::bad(
            "unsafe_bundle",
            "The bundle holds a link or special file, so it was refused.",
        ));
    }
    if let Some(bad) = entries.iter().find(|e| unsafe_entry(&e.name)) {
        return Err(BundleError::bad(
            "unsafe_bundle",
            format!(
                "The bundle holds an entry outside its folder (\"{}\"), so it was refused.",
                clip(&bad.name, 80)
            ),
        ));
    }
    let mut seen = HashSet::new();
    for entry in &entries {
        if unsafe_name(&entry.name) {
            return Err(BundleError::bad(
                "unsafe_bundle",
                format!(
                    "The bundle holds a name that isn't safe (\"{}\"), so it was refused.",
                    clip(&entry.name, 80)
                ),
            ));
        }
        // Two names that differ only by case, or by the slash used, would land on one file on Windows.
        let key = entry
            .name
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase();
        if !seen.insert(key) {
            return Err(BundleError::bad(
                "unsafe_bundle",
                format!(
                    "The bundle holds two entries with the same name (\"{}\"), so it was refused.",
                    clip(&entry.name, 80)
                ),
            ));
        }
    }

    let manifest_prefix = format!("{MANIFEST_NAME}/");
    let hits: Vec<&EntryInfo> = entries
        .iter()
        .filter(|e| e.name == MANIFEST_NAME || e.name.starts_with(&manifest_prefix))
        .collect();
    let manifest_entry = match hits.as_slice() {
        [only] if only.name == MANIFEST_NAME && only.kind == EntryKind::File => *only,
        _ => {
            return Err(BundleError::bad(
                "not_a_bundle",
                "This file has no manifest, so it isn't a GodlyPanel bundle.",
            ))
        }
    };
    if manifest_entry.size > manifest_limit {
        return Err(BundleError::bad(
            "bad_manifest",
            "The bundle's manifest is too large, so the bundle was refused.",
        ));
    }

    let not_readable = || {
        BundleError::bad(
            "not_a_bundle",
            "This file isn't a GodlyPanel bundle: its manifest can't be read.",
        )
    };
    let file = File::open(path).map_err(|_| not_readable())?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).map_err(|_| not_readable())?;
    let mut raw = Vec::new();
    {
        let mut member = archive.by_name(MANIFEST_NAME).map_err(|_| not_readable())?;
        Read::take(&mut member, manifest_limit + 1)
            .read_to_end(&mut raw)
            .map_err(|_| not_readable())?;
    }
    if raw.len() as u64 > manifest_limit {
        return Err(BundleError::bad(
            "bad_manifest",
            "The bundle's manifest is too large, so the bundle was refused.",
        ));
    }
    let value: Value = serde_json::from_slice(&raw).map_err(|_| not_readable())?;
    let manifest = model::parse(&value, catalog)?;
    Ok(Opened { entries, manifest })
}

/// Reads a bundle's manifest and entry list, with the same checks an import makes before it writes anything.
///
/// `catalog` is what the panel knows of its games and its own version; it decides whether the game is one the panel
/// has and what the warnings say.
pub fn inspect(path: &Path, catalog: &Catalog) -> Result<BundleInfo, BundleError> {
    let opened = read_bundle(path, catalog, DEFAULT_MAX_ENTRIES, DEFAULT_MANIFEST_BYTES)?;
    let warnings = model::warnings(&opened.manifest, &catalog.panel_version);
    let bytes = opened
        .entries
        .iter()
        .fold(0u64, |sum, e| sum.saturating_add(e.size));
    let entries = opened
        .entries
        .into_iter()
        .map(|e| BundleEntry {
            is_dir: e.kind == EntryKind::Directory,
            name: e.name,
            size: e.size,
            compressed_size: e.compressed_size,
        })
        .collect();
    Ok(BundleInfo {
        path: path.to_path_buf(),
        manifest: opened.manifest,
        entries,
        bytes,
        warnings,
    })
}
