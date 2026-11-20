//! The folder check the first-run setup shows (Node's `services/folderCheck.js`). It inspects a folder without making anything:
//! it walks up to the nearest folder that exists and tests that one, so nothing is left behind.

use std::path::{Component, Path, PathBuf, MAIN_SEPARATOR};

use serde_json::{json, Value};

use super::random_hex;

/// Node's `inspectFolder`. A blank `input` means the default servers folder under `data_dir`.
pub fn check_folder(input: &str, data_dir: &Path) -> Value {
    let raw = input.trim();
    let uses_default = raw.is_empty();
    if !uses_default && !is_absolute(raw) {
        return json!({
            "ok": false,
            "resolved": raw,
            "usingDefault": uses_default,
            "exists": false,
            "freeBytes": null,
            "insideAppFolder": false,
            "errors": ["Use a full path, like D:\\GameServers."],
            "warnings": [],
        });
    }

    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let base = if uses_default {
        data_dir.join("servers")
    } else {
        PathBuf::from(raw)
    };
    let resolved = resolve(&base);
    let lower = lowered(&resolved);
    let inside_app = within(&lower, &lowered(&resolve(data_dir)));

    if env_dir_contains(&["SystemRoot", "windir"], &lower) {
        errors.push("That's inside the Windows folder. Pick somewhere else.".into());
    }
    if resolved.parent().is_none() {
        warnings.push(
            "That's the top of a drive. A subfolder like GameServers keeps things tidy.".into(),
        );
    }
    if env_dir_contains(&["ProgramFiles", "ProgramFiles(x86)"], &lower) {
        warnings.push(
            "Program Files is usually write-protected, so installs there tend to fail.".into(),
        );
    }
    let text = resolved.to_string_lossy().into_owned();
    if text.starts_with("\\\\") {
        warnings
            .push("Network shares work, but game servers run noticeably slower from them.".into());
    }

    let existing = nearest_existing(&resolved);
    let exists = existing.as_deref() == Some(resolved.as_path());
    match &existing {
        None => errors.push("That drive isn't available.".into()),
        Some(dir) if !can_write(dir) => errors.push(if exists {
            "GodlyPanel can't write to that folder.".into()
        } else {
            format!(
                "The folder doesn't exist and GodlyPanel can't create it inside {}.",
                dir.to_string_lossy()
            )
        }),
        Some(_) => {}
    }

    let free = gp_backup::destinations::free_bytes(&resolved);
    json!({
        "ok": errors.is_empty(),
        "resolved": text,
        "usingDefault": uses_default,
        "exists": exists,
        "freeBytes": free,
        "insideAppFolder": inside_app,
        "errors": errors,
        "warnings": warnings,
    })
}

/// Node's `path.isAbsolute` on the platform the panel runs on.
fn is_absolute(raw: &str) -> bool {
    if cfg!(windows) {
        let bytes = raw.as_bytes();
        matches!(bytes.first(), Some(b'/' | b'\\'))
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'/' | b'\\'))
    } else {
        raw.starts_with('/')
    }
}

/// Node's `path.resolve` for an absolute path: `.` and `..` are taken out and trailing separators dropped.
fn resolve(path: &Path) -> PathBuf {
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

fn lowered(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// True when the folder named by any of these environment variables holds `lower`.
fn env_dir_contains(vars: &[&str], lower: &str) -> bool {
    vars.iter().any(|var| {
        std::env::var(var).is_ok_and(|dir| within(lower, &lowered(&resolve(Path::new(&dir)))))
    })
}

/// Node's `within`: the child is the parent, or sits under it.
fn within(child: &str, parent: &str) -> bool {
    child == parent || child.starts_with(&format!("{parent}{MAIN_SEPARATOR}"))
}

/// The nearest folder that exists, starting at `dir` and walking up.
fn nearest_existing(dir: &Path) -> Option<PathBuf> {
    let mut current = dir.to_path_buf();
    loop {
        if std::fs::metadata(&current).is_ok_and(|meta| meta.is_dir()) {
            return Some(current);
        }
        current = current.parent()?.to_path_buf();
    }
}

/// Whether a file can be made in `dir` (and removed again).
fn can_write(dir: &Path) -> bool {
    let probe = dir.join(format!(".ghp-write-test-{}", random_hex(4)));
    if std::fs::write(&probe, b"").is_err() {
        return false;
    }
    let _ = std::fs::remove_file(&probe);
    true
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_relative_path_is_refused_with_node_s_message() {
        let report = check_folder("games/servers", Path::new("/data"));
        assert_eq!(report["ok"], false);
        assert_eq!(
            report["errors"][0],
            "Use a full path, like D:\\GameServers."
        );
        assert!(report["freeBytes"].is_null());
    }

    #[test]
    fn the_default_folder_is_inside_the_app_folder() {
        let dir = tempfile::tempdir().unwrap();
        let report = check_folder("", dir.path());
        assert_eq!(report["usingDefault"], true);
        assert_eq!(report["insideAppFolder"], true);
        assert_eq!(report["exists"], false);
        assert_eq!(report["ok"], true);
    }

    #[test]
    fn resolve_takes_out_dots_and_trailing_separators() {
        let resolved = resolve(Path::new("/a/b/../c/./d/"));
        assert_eq!(resolved, PathBuf::from("/a/c/d"));
    }

    #[test]
    fn within_needs_a_separator_after_the_parent() {
        let sep = MAIN_SEPARATOR;
        assert!(within(&format!("/x{sep}y"), "/x"));
        assert!(!within("/xy", "/x"));
        assert!(within("/x", "/x"));
    }
}
