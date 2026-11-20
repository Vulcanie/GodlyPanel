//! "Can game servers live here?" (Node's `services/folderCheck.js`). Inspecting never leaves anything behind: it walks up to the
//! nearest folder that exists and tests that one.

use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

/// Node's `path.resolve` for a path that is already known to be usable: `.` and `..` folded, trailing separators dropped.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// `child` is `parent` or inside it, comparing without case as Windows does.
fn within(child: &str, parent: &str) -> bool {
    let c = child.to_lowercase();
    let p = parent.to_lowercase();
    c == p || c.starts_with(&format!("{p}{}", std::path::MAIN_SEPARATOR))
}

fn env_dirs(names: &[&str]) -> Vec<String> {
    names
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
        .map(|value| lower(&lexical(Path::new(&value))))
        .collect()
}

/// The nearest folder that exists, walking up from `dir`.
fn nearest_existing(dir: &Path) -> Option<PathBuf> {
    let mut current = dir.to_path_buf();
    loop {
        if current.is_dir() {
            return Some(current);
        }
        let parent = current.parent()?.to_path_buf();
        if parent == current {
            return None;
        }
        current = parent;
    }
}

/// Whether a file can be made and removed in `dir`.
fn can_write(dir: &Path) -> bool {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let probe = dir.join(format!(".ghp-write-test-{nonce:x}"));
    let written = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    written
}

/// Free bytes on the volume `dir` is on, or would be on.
pub fn free_bytes_for(dir: &Path) -> Option<u64> {
    let existing = nearest_existing(&lexical(dir))?;
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    disks
        .iter()
        .filter(|disk| existing.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len())
        .map(|disk| disk.available_space())
}

/// The folder the data folder keeps servers in when none is chosen: `<data folder>/servers`.
pub fn default_servers_root(data_dir: &Path) -> PathBuf {
    data_dir.join("servers")
}

/// Node's `inspectFolder`: whether `input` can hold servers. A blank input means the default folder inside the data folder.
pub fn inspect(input: &str, data_dir: &Path) -> Value {
    let raw = input.trim();
    let using_default = raw.is_empty();
    let mut errors: Vec<&str> = Vec::new();
    let mut warnings: Vec<&str> = Vec::new();

    let absolute = Path::new(raw).is_absolute() || raw.starts_with('\\') || raw.starts_with('/');
    if !using_default && !absolute {
        return json!({
            "ok": false,
            "resolved": raw,
            "usingDefault": using_default,
            "exists": false,
            "freeBytes": Value::Null,
            "insideAppFolder": false,
            "errors": ["Use a full path, like D:\\GameServers."],
            "warnings": warnings,
        });
    }

    let target = if using_default {
        default_servers_root(data_dir)
    } else {
        PathBuf::from(raw)
    };
    let resolved = lexical(&target);
    let lower_resolved = lower(&resolved);
    let inside_app = within(&lower_resolved, &lower(&lexical(data_dir)));

    let system = env_dirs(&["SystemRoot", "windir"]);
    if system.iter().any(|dir| within(&lower_resolved, dir)) {
        errors.push("That's inside the Windows folder. Pick somewhere else.");
    }
    let is_root = resolved.parent().is_none();
    if is_root {
        warnings.push("That's the top of a drive. A subfolder like GameServers keeps things tidy.");
    }
    let programs = env_dirs(&["ProgramFiles", "ProgramFiles(x86)"]);
    if programs.iter().any(|dir| within(&lower_resolved, dir)) {
        warnings.push("Program Files is usually write-protected, so installs there tend to fail.");
    }
    if resolved.to_string_lossy().starts_with("\\\\") {
        warnings.push("Network shares work, but game servers run noticeably slower from them.");
    }

    let existing = nearest_existing(&resolved);
    let exists = existing.as_deref() == Some(resolved.as_path());
    let mut owned_errors: Vec<String> = errors.iter().map(|e| (*e).to_string()).collect();
    match &existing {
        None => owned_errors.push("That drive isn't available.".into()),
        Some(dir) if !can_write(dir) => owned_errors.push(if exists {
            "GodlyPanel can't write to that folder.".into()
        } else {
            format!(
                "The folder doesn't exist and GodlyPanel can't create it inside {}.",
                dir.display()
            )
        }),
        Some(_) => {}
    }

    json!({
        "ok": owned_errors.is_empty(),
        "resolved": resolved.to_string_lossy(),
        "usingDefault": using_default,
        "exists": exists,
        "freeBytes": free_bytes_for(&resolved).map_or(Value::Null, |b| json!(b)),
        "insideAppFolder": inside_app,
        "errors": owned_errors,
        "warnings": warnings,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_relative_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let result = inspect("games/here", dir.path());
        assert_eq!(result["ok"], json!(false));
        assert_eq!(
            result["errors"],
            json!(["Use a full path, like D:\\GameServers."])
        );
        assert_eq!(result["exists"], json!(false));
    }

    #[test]
    fn an_existing_writable_folder_is_ok_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("games");
        std::fs::create_dir_all(&target).unwrap();
        let before = std::fs::read_dir(&target).unwrap().count();
        let result = inspect(&target.to_string_lossy(), dir.path());
        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["exists"], json!(true));
        // The data folder is the temp dir here, so the target is inside it.
        assert_eq!(result["insideAppFolder"], json!(true));
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), before);
    }

    #[test]
    fn a_missing_folder_is_ok_when_it_can_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("not").join("yet");
        let result = inspect(&target.to_string_lossy(), dir.path());
        assert_eq!(result["ok"], json!(true));
        assert_eq!(result["exists"], json!(false));
        assert!(!target.exists());
    }

    #[test]
    fn a_blank_folder_means_the_default_inside_the_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        let result = inspect("   ", dir.path());
        assert_eq!(result["usingDefault"], json!(true));
        assert_eq!(result["insideAppFolder"], json!(true));
        assert_eq!(
            result["resolved"],
            json!(default_servers_root(dir.path()).to_string_lossy())
        );
    }

    #[test]
    fn dot_segments_are_folded() {
        assert_eq!(
            lexical(Path::new("C:\\a\\b\\..\\c\\")),
            PathBuf::from("C:\\a\\c")
        );
    }
}
