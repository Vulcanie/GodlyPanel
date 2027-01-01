//! Unpacking a downloaded update and checking what came out (Node's `unpackAndCheck` in `services/selfUpdate.js`): the zip-level
//! checks (no paths outside the folder, no links or special files, sane entry and size counts) and then the update's own list.
//! Anything wrong removes the unpacked folder and says why, in the words the user sees.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use gp_archive::{ArchiveError, EntryKind, Limits};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The largest update the unpacker will write: far above the package (a few hundred MB), so it only catches a bad archive.
const GIB: u64 = 1024 * 1024 * 1024;

const APP: &str = "app";
const MANIFEST_NAME: &str = "update-manifest.json";

/// Unpacks `zip` into `stage` and checks it. `kind` is `app` (the app-only update) or `full` (the whole package). `running`
/// is the Electron version the app runs on, when there is one.
pub fn unpack_and_check(
    zip: &Path,
    stage: &Path,
    kind: &str,
    version: &str,
    running: Option<&str>,
) -> Result<(), String> {
    let outcome = unpack_inner(zip, stage, kind, version, running);
    if outcome.is_err() {
        let _ = fs::remove_dir_all(stage);
    }
    outcome
}

fn unpack_inner(
    zip: &Path,
    stage: &Path,
    kind: &str,
    version: &str,
    running: Option<&str>,
) -> Result<(), String> {
    let entries = gp_archive::inspect(zip).map_err(|_| unreadable())?;
    if entries.is_empty() {
        return Err("The download is empty.".to_owned());
    }
    let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
    if let Some(bad) = names.iter().find(|n| is_outside(n)) {
        return Err(format!(
            "The download holds paths outside its own folder ({bad}), so it was not used."
        ));
    }
    if kind == APP {
        let tops = top_folders(&names);
        if let Some(stray) = tops
            .iter()
            .find(|t| t.as_str() != "resources" && t.as_str() != MANIFEST_NAME)
        {
            return Err(format!(
                "The app update holds \"{stray}\", which isn't part of the app's own files, so it was not used."
            ));
        }
    }
    if entries
        .iter()
        .any(|e| matches!(e.kind, EntryKind::Symlink | EntryKind::Hardlink))
    {
        return Err(LINK_MESSAGE.to_owned());
    }

    let _ = fs::remove_dir_all(stage);
    fs::create_dir_all(stage).map_err(|_| unreadable())?;
    let limits = Limits {
        max_entries: 200_000,
        max_total_bytes: 8 * GIB,
        max_file_bytes: 4 * GIB,
        ..Limits::default()
    };
    gp_archive::extract(zip, stage, &limits, |_, _, _| {}).map_err(|err| extract_message(&err))?;

    if kind == APP {
        check_app(stage, version, running)
    } else {
        if !stage.join("GodlyPanel.exe").exists() {
            return Err("The package has no GodlyPanel.exe, so it was not used.".to_owned());
        }
        Ok(())
    }
}

const LINK_MESSAGE: &str =
    "The update contains a link, which an update never should, so it was not used.";

fn unreadable() -> String {
    "The download isn't a readable archive, so it was not used.".to_owned()
}

fn extract_message(err: &ArchiveError) -> String {
    match err {
        ArchiveError::SpecialEntry { .. } => LINK_MESSAGE.to_owned(),
        ArchiveError::UnsafeName { .. } | ArchiveError::LinkInPath { .. } => {
            "The download holds paths outside its own folder, so it was not used.".to_owned()
        }
        _ => "The download couldn't be unpacked, so it was not used.".to_owned(),
    }
}

/// Node's `unsafeEntries`: absolute paths, drive letters and `..` segments.
fn is_outside(name: &str) -> bool {
    let normal = name.replace('\\', "/");
    let bytes = normal.as_bytes();
    normal.starts_with('/')
        || (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
        || normal.split('/').any(|part| part == "..")
}

/// The first folder of each entry, once each, in the archive's order.
fn top_folders(names: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for name in names {
        let normal = name.replace('\\', "/");
        let top = normal.split('/').next().unwrap_or("").to_owned();
        if seen.insert(top.clone()) {
            out.push(top);
        }
    }
    out
}

/// The app-only update's own list: every file in it is listed with its size and SHA-256, and every listed file is there.
fn check_app(stage: &Path, version: &str, running: Option<&str>) -> Result<(), String> {
    let manifest: Value = fs::read_to_string(stage.join(MANIFEST_NAME))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or("The app update has no readable list of its files, so it was not used.")?;
    let format_ok = manifest.get("format").and_then(Value::as_f64) == Some(1.0);
    if !format_ok || manifest.get("version").and_then(Value::as_str) != Some(version) {
        return Err(
            "The app update is for a different version than the release says, so it was not used."
                .to_owned(),
        );
    }
    let built_on = manifest.get("electron").and_then(Value::as_str);
    match (built_on, running) {
        (Some(built), Some(here)) if built == here => {}
        _ => {
            return Err("The app update was built for a different Electron than the one running here, so it was not used.".to_owned())
        }
    }
    let mut listed: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for file in manifest
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(path), Some(size), Some(sha)) = (
            file.get("path").and_then(Value::as_str),
            file.get("size").and_then(Value::as_u64),
            file.get("sha256").and_then(Value::as_str),
        ) else {
            continue;
        };
        listed.insert(path.to_owned(), (size, sha.to_owned()));
    }
    if listed.is_empty() {
        return Err("The app update lists no files, so it was not used.".to_owned());
    }

    let mut found = BTreeSet::new();
    let mut files = Vec::new();
    collect_files(stage, stage, &mut files).map_err(|_| unreadable())?;
    for (rel, full) in &files {
        if rel == MANIFEST_NAME {
            continue;
        }
        let Some((size, sha)) = listed.get(rel) else {
            return Err(format!(
                "The app update holds {rel}, which its own list doesn't mention, so it was not used."
            ));
        };
        found.insert(rel.clone());
        let same_size = fs::metadata(full)
            .map(|m| m.len() == *size)
            .unwrap_or(false);
        if !same_size || sha256_of(full).as_deref() != Some(sha.as_str()) {
            return Err(format!(
                "{rel} in the app update isn't what its list says, so it was not used."
            ));
        }
    }
    if let Some(missing) = listed.keys().find(|p| !found.contains(*p)) {
        return Err(format!(
            "{missing} is missing from the app update, so it was not used."
        ));
    }
    if !found.contains("resources/app.asar") {
        return Err("The app update has no app.asar, so it was not used.".to_owned());
    }
    Ok(())
}

/// Every file under `dir` with its path relative to `base`, '/' separated, in name order.
fn collect_files(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(base, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

fn sha256_of(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let digest = Sha256::digest(&bytes);
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_full_package_needs_the_program_and_no_electron_archive() {
        let dir = tempfile::tempdir().unwrap();
        let zip = make_zip(
            dir.path(),
            "full.zip",
            &[
                ("GodlyPanel.exe", b"exe"),
                ("resources/bin/godlyd.exe", b"d"),
            ],
        );
        let stage = dir.path().join("stage-1.2.3");
        unpack_and_check(&zip, &stage, "full", "1.2.3", None).unwrap();
    }

    #[test]
    fn names_that_would_leave_the_folder_are_outside() {
        assert!(is_outside("../evil.dll"));
        assert!(is_outside("resources/../../x"));
        assert!(is_outside("/etc/passwd"));
        assert!(is_outside("C:/Windows/x"));
        assert!(is_outside("..\\evil"));
        assert!(!is_outside("resources/app.asar"));
        assert!(!is_outside("update-manifest.json"));
    }

    #[test]
    fn the_top_folders_are_listed_once_in_order() {
        let names = vec![
            "resources/".to_owned(),
            "resources/app.asar".to_owned(),
            "update-manifest.json".to_owned(),
            "evil.dll".to_owned(),
        ];
        assert_eq!(
            top_folders(&names),
            vec![
                "resources".to_owned(),
                "update-manifest.json".to_owned(),
                "evil.dll".to_owned()
            ]
        );
    }

    #[test]
    fn sha256_is_lower_case_hex() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha256_of(&file).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    fn app_manifest(version: &str, electron: &str, files: &[(&str, &[u8])]) -> String {
        let listed: Vec<Value> = files
            .iter()
            .map(|(p, bytes)| {
                let digest = Sha256::digest(bytes);
                let sha: String = digest.iter().map(|b| format!("{b:02x}")).collect();
                serde_json::json!({"path": p, "size": bytes.len(), "sha256": sha})
            })
            .collect();
        serde_json::json!({"format": 1, "version": version, "electron": electron, "files": listed})
            .to_string()
    }

    /// Makes a folder with the given files, zips it, and returns the zip's path (in `dir`).
    fn make_zip(dir: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let src = dir.join(format!("src-{name}"));
        for (rel, bytes) in files {
            let path = src.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
        }
        let out = dir.join(name);
        gp_archive::create_zip(&src, &out, &gp_archive::ZipOptions::default()).unwrap();
        out
    }

    #[test]
    fn a_good_app_update_unpacks_and_checks() {
        let dir = tempfile::tempdir().unwrap();
        let asar: &[u8] = b"asar of 1.2.3";
        let manifest = app_manifest("1.2.3", "44.4.5", &[("resources/app.asar", asar)]);
        let zip = make_zip(
            dir.path(),
            "app.zip",
            &[
                ("resources/app.asar", asar),
                ("update-manifest.json", manifest.as_bytes()),
            ],
        );
        let stage = dir.path().join("stage-1.2.3");
        unpack_and_check(&zip, &stage, "app", "1.2.3", Some("44.4.5")).unwrap();
        assert!(stage.join("resources").join("app.asar").exists());
    }

    #[test]
    fn an_app_update_with_a_stray_file_or_wrong_electron_is_refused_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let asar: &[u8] = b"asar";
        let manifest = app_manifest("1.2.3", "44.4.5", &[("resources/app.asar", asar)]);
        let stray = make_zip(
            dir.path(),
            "stray.zip",
            &[
                ("resources/app.asar", asar),
                ("update-manifest.json", manifest.as_bytes()),
                ("evil.dll", b"x"),
            ],
        );
        let stage = dir.path().join("stage-a");
        let err = unpack_and_check(&stray, &stage, "app", "1.2.3", Some("44.4.5")).unwrap_err();
        assert!(err.contains("\"evil.dll\""), "{err}");
        assert!(!stage.exists());

        let zip = make_zip(
            dir.path(),
            "electron.zip",
            &[
                ("resources/app.asar", asar),
                ("update-manifest.json", manifest.as_bytes()),
            ],
        );
        let err = unpack_and_check(&zip, &stage, "app", "1.2.3", Some("99.0.0")).unwrap_err();
        assert!(err.contains("different Electron"), "{err}");
        let err = unpack_and_check(&zip, &stage, "app", "1.2.3", None).unwrap_err();
        assert!(
            err.contains("different Electron"),
            "no running Electron is a mismatch: {err}"
        );
    }

    #[test]
    fn a_file_that_differs_from_its_list_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = app_manifest("1.2.3", "44.4.5", &[("resources/app.asar", b"asar")]);
        let zip = make_zip(
            dir.path(),
            "tampered.zip",
            &[
                ("resources/app.asar", b"other!"),
                ("update-manifest.json", manifest.as_bytes()),
            ],
        );
        let stage = dir.path().join("stage-t");
        let err = unpack_and_check(&zip, &stage, "app", "1.2.3", Some("44.4.5")).unwrap_err();
        assert!(err.contains("isn't what its list says"), "{err}");
    }

    #[test]
    fn a_whole_package_needs_its_program() {
        let dir = tempfile::tempdir().unwrap();
        let zip = make_zip(
            dir.path(),
            "full.zip",
            &[("resources/bin/godlyd.exe", b"d")],
        );
        let stage = dir.path().join("stage-f");
        let err = unpack_and_check(&zip, &stage, "full", "1.2.3", None).unwrap_err();
        assert!(err.contains("has no"), "{err}");
        assert!(!stage.exists());
    }

    #[test]
    fn an_empty_or_unreadable_archive_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let junk = dir.path().join("junk.zip");
        fs::write(&junk, b"not a zip").unwrap();
        let stage = dir.path().join("stage-j");
        assert!(unpack_and_check(&junk, &stage, "full", "1.2.3", None).is_err());
    }
}
