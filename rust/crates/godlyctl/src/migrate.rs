//! `godlyctl migrate`: the one-time data folder migration of the 1.0 cutover (ADR-007).
//!
//! * every core data file gets `schemaVersion` when it has none;
//! * Windows absolute paths inside `servers.json` and `config.json` (`C:\x\y`, `\\host\share`) become `/` paths;
//! * a copy of every file it will change is made first, under `<data>/backups-migration/<unix seconds>/`;
//! * `--dry-run` prints what would change and writes nothing;
//! * a file that cannot be parsed stops the whole run before anything is written.
//!
//! The run is idempotent: a migrated folder reports "already up to date".

use std::io::Write;
use std::path::{Path, PathBuf};

use gp_core::paths::DataDirs;
use gp_store::atomic::{read_json_strict, write_json_atomic};
use serde_json::Value;

/// The schema version every migrated file carries.
pub const SCHEMA_VERSION: u64 = 1;

/// Core data files that carry a `schemaVersion`.
const VERSIONED: &[&str] = &[
    "config.json",
    "users.json",
    "roles.json",
    "servers.json",
    "schedules.json",
    "presets.json",
    "appearance.json",
];

/// Files whose string values may hold Windows paths.
const PATH_FILES: &[&str] = &["config.json", "servers.json"];

/// What migrating one file changes.
#[derive(Debug, PartialEq, Eq)]
struct Change {
    file: &'static str,
    add_version: bool,
    paths_rewritten: usize,
}

/// True for `C:\...` and `\\host\share`: the shapes of a Windows absolute path.
fn is_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
        && text.contains('\\');
    let unc = text.starts_with("\\\\") && text.len() > 2 && !text[2..].starts_with('\\');
    drive || unc
}

/// Rewrite every Windows path string in `value` to forward slashes. Returns how many were changed.
fn normalise_paths(value: &mut Value) -> usize {
    match value {
        Value::String(text) if is_windows_path(text) => {
            *text = text.replace('\\', "/");
            1
        }
        Value::Array(items) => items.iter_mut().map(normalise_paths).sum(),
        Value::Object(map) => map.values_mut().map(normalise_paths).sum(),
        _ => 0,
    }
}

/// Work out the migrated form of one file. `None` means the file needs no change.
fn plan_file(file: &'static str, value: &Value) -> Result<Option<(Value, Change)>, String> {
    let Value::Object(_) = value else {
        return Err(format!("{file}: expected a JSON object at the top level"));
    };
    let mut next = value.clone();
    let mut change = Change {
        file,
        add_version: false,
        paths_rewritten: 0,
    };
    if let Value::Object(map) = &mut next {
        if !map.contains_key("schemaVersion") {
            // Put it first, as the stores write it.
            let rest = std::mem::take(map);
            map.insert("schemaVersion".to_string(), Value::from(SCHEMA_VERSION));
            map.extend(rest);
            change.add_version = true;
        } else if let Some(found) = map.get("schemaVersion").and_then(Value::as_u64) {
            if found > SCHEMA_VERSION && file != "config.json" {
                return Err(format!(
                    "{file}: schemaVersion {found} is newer than this tool understands ({SCHEMA_VERSION})"
                ));
            }
        }
    }
    if PATH_FILES.contains(&file) {
        change.paths_rewritten = normalise_paths(&mut next);
    }
    if !change.add_version && change.paths_rewritten == 0 {
        return Ok(None);
    }
    Ok(Some((next, change)))
}

fn describe(change: &Change) -> String {
    let mut parts = Vec::new();
    if change.add_version {
        parts.push(format!("add schemaVersion {SCHEMA_VERSION}"));
    }
    if change.paths_rewritten > 0 {
        parts.push(format!("rewrite {} path(s) to /", change.paths_rewritten));
    }
    format!("{}: {}", change.file, parts.join(", "))
}

fn backup_dir(data: &Path) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    data.join("backups-migration").join(secs.to_string())
}

/// Run the migration. Exit codes: 0 done or nothing to do, 1 failed (nothing half-written).
pub fn run(dirs: &DataDirs, dry_run: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let data = &dirs.data_dir;
    if !data.is_dir() {
        let _ = writeln!(err, "migrate failed: {} is not a folder", data.display());
        return 1;
    }

    // Plan everything first; one bad file stops the run before anything is written.
    let mut plan: Vec<(&'static str, Value, Change)> = Vec::new();
    for file in VERSIONED {
        let path = data.join(file);
        let value = match read_json_strict(&path) {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(error) => {
                let _ = writeln!(err, "migrate failed: {error}");
                return 1;
            }
        };
        match plan_file(file, &value) {
            Ok(Some((next, change))) => plan.push((file, next, change)),
            Ok(None) => {}
            Err(message) => {
                let _ = writeln!(err, "migrate failed: {message}");
                return 1;
            }
        }
    }

    if plan.is_empty() {
        let _ = writeln!(out, "already up to date");
        return 0;
    }
    for (_, _, change) in &plan {
        let _ = writeln!(out, "{}", describe(change));
    }
    if dry_run {
        let _ = writeln!(out, "dry run: nothing was written");
        return 0;
    }

    let backup = backup_dir(data);
    if let Err(error) = std::fs::create_dir_all(&backup) {
        let _ = writeln!(
            err,
            "migrate failed: cannot create {}: {error}",
            backup.display()
        );
        return 1;
    }
    for (file, _, _) in &plan {
        if let Err(error) = std::fs::copy(data.join(file), backup.join(file)) {
            let _ = writeln!(err, "migrate failed: backup of {file}: {error}");
            return 1;
        }
    }
    let _ = writeln!(out, "backed up the old files to {}", backup.display());

    for (file, next, _) in &plan {
        if let Err(error) = write_json_atomic(&data.join(file), next) {
            let _ = writeln!(
                err,
                "migrate failed while writing {file}: {error}\nthe old files are in {}",
                backup.display()
            );
            return 1;
        }
    }
    let _ = writeln!(out, "migrated {} file(s)", plan.len());
    0
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    fn dirs(files: &[(&str, &str)]) -> (tempfile::TempDir, DataDirs) {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        for (name, text) in files {
            std::fs::write(data.join(name), text).unwrap();
        }
        let dirs = DataDirs::new(data, root.path().join("secrets"), None);
        (root, dirs)
    }

    fn go(dirs: &DataDirs, dry: bool) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(dirs, dry, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn read(dirs: &DataDirs, name: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(dirs.data_dir.join(name)).unwrap()).unwrap()
    }

    #[test]
    fn recognises_windows_paths_only() {
        assert!(is_windows_path("C:\\games\\ark"));
        assert!(is_windows_path("\\\\nas\\share\\x"));
        assert!(!is_windows_path("C:/already/fine"));
        assert!(!is_windows_path("/srv/games"));
        assert!(!is_windows_path("plain text with \\ in it"));
    }

    #[test]
    fn adds_versions_and_rewrites_paths_and_keeps_unknown_fields() {
        let (_root, dirs) = dirs(&[
            (
                "servers.json",
                r#"{"servers":[{"name":"a","workingDir":"C:\\srv\\a\\","configPaths":{"x.ini":"C:\\srv\\a\\x.ini"},"note":"keep \\ me","extra":{"k":1}}]}"#,
            ),
            ("users.json", r#"{"schemaVersion":1,"users":[]}"#),
            ("presets.json", r#"{"presets":[]}"#),
        ]);
        let (code, out, err) = go(&dirs, false);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("servers.json: add schemaVersion 1, rewrite 2 path(s) to /"));
        assert!(out.contains("presets.json: add schemaVersion 1"));
        assert!(!out.contains("users.json"));

        let servers = read(&dirs, "servers.json");
        assert_eq!(servers["schemaVersion"], json!(1));
        let first = &servers["servers"][0];
        assert_eq!(first["workingDir"], json!("C:/srv/a/"));
        assert_eq!(first["configPaths"]["x.ini"], json!("C:/srv/a/x.ini"));
        assert_eq!(first["note"], json!("keep \\ me"));
        assert_eq!(first["extra"], json!({"k": 1}));
        // schemaVersion first.
        assert_eq!(
            servers.as_object().unwrap().keys().next().unwrap(),
            "schemaVersion"
        );

        // The old files were copied first.
        let backups = dirs.data_dir.join("backups-migration");
        let stamp = std::fs::read_dir(&backups)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let old: Value =
            serde_json::from_str(&std::fs::read_to_string(stamp.join("servers.json")).unwrap())
                .unwrap();
        assert_eq!(old["servers"][0]["workingDir"], json!("C:\\srv\\a\\"));
        assert!(!stamp.join("users.json").exists());
    }

    #[test]
    fn dry_run_writes_nothing_and_a_second_run_is_a_no_op() {
        let (_root, dirs) = dirs(&[("servers.json", r#"{"servers":[{"p":"D:\\x"}]}"#)]);
        let before = std::fs::read_to_string(dirs.data_dir.join("servers.json")).unwrap();
        let (code, out, _) = go(&dirs, true);
        assert_eq!(code, 0);
        assert!(out.contains("dry run: nothing was written"));
        assert_eq!(
            std::fs::read_to_string(dirs.data_dir.join("servers.json")).unwrap(),
            before
        );
        assert!(!dirs.data_dir.join("backups-migration").exists());

        assert_eq!(go(&dirs, false).0, 0);
        let (code, out, _) = go(&dirs, false);
        assert_eq!((code, out.trim()), (0, "already up to date"));
    }

    #[test]
    fn a_broken_file_stops_everything_before_any_write() {
        let (_root, dirs) = dirs(&[
            ("servers.json", r#"{"servers":[{"p":"D:\\x"}]}"#),
            ("users.json", "{ not json"),
        ]);
        let before = std::fs::read_to_string(dirs.data_dir.join("servers.json")).unwrap();
        let (code, _, err) = go(&dirs, false);
        assert_eq!(code, 1);
        assert!(err.contains("migrate failed"));
        assert_eq!(
            std::fs::read_to_string(dirs.data_dir.join("servers.json")).unwrap(),
            before
        );
        assert!(!dirs.data_dir.join("backups-migration").exists());
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let (_root, dirs) = dirs(&[("users.json", r#"{"schemaVersion":9,"users":[]}"#)]);
        let (code, _, err) = go(&dirs, false);
        assert_eq!(code, 1);
        assert!(err.contains("newer than this tool"));
    }

    #[test]
    fn an_empty_folder_is_up_to_date() {
        let (_root, dirs) = dirs(&[]);
        let (code, out, _) = go(&dirs, false);
        assert_eq!((code, out.trim()), (0, "already up to date"));
    }
}
