//! The settings and start-script files the panel reads and writes (Node's `util/managedFiles.js` and `util/safePath.js`): only
//! under the servers root and each server's own folders, written through a `.bak` copy and a replace in one step, with the
//! previous text kept in the file's history.

use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf, MAIN_SEPARATOR};

use axum::response::Response;
use gp_fs::FsError;
use serde_json::Value;

use super::history;
use crate::panel::PanelHost;
use crate::routes::error_response;

/// The byte-order mark some games and Windows editors put in front of a file.
pub(crate) const BOM: char = '\u{feff}';

/// Node's message for a path outside the managed folders.
pub(crate) const OUTSIDE: &str =
    "That file is outside the folders GodlyPanel manages, so it wasn't touched.";

/// Why a managed read or write failed.
#[derive(Debug)]
pub(crate) enum FileError {
    NotAllowed,
    Io(io::Error),
}

/// Node's `path.resolve`: an absolute path with `.` and `..` settled.
pub(crate) fn resolve(text: &str) -> PathBuf {
    let path = Path::new(text);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = PathBuf::new();
    for part in absolute.components() {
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

/// Node's `normalise`: resolved, lower case, no trailing separator.
pub(crate) fn normalise(text: &str) -> String {
    resolve(text)
        .to_string_lossy()
        .to_lowercase()
        .trim_end_matches(['/', '\\'])
        .to_string()
}

/// Whether `child` is `parent` or sits under it (Node's `inside`, on normalised paths).
pub(crate) fn inside(child: &str, parent: &str) -> bool {
    child == parent || child.starts_with(&format!("{parent}{MAIN_SEPARATOR}"))
}

/// The folders the panel may read and write under (Node's `allowedRoots`): the servers root and each server's folders.
pub(crate) fn allowed_roots(servers: &[Value], config: &Value) -> Vec<String> {
    let mut roots = Vec::new();
    if let Some(root) = config
        .pointer("/paths/serversRoot")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty())
    {
        roots.push(normalise(root));
    }
    for server in servers {
        for field in ["installDir", "workingDir"] {
            if let Some(dir) = server
                .get(field)
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                roots.push(normalise(dir));
            }
        }
    }
    roots
}

/// Node's `isWithinAllowedRoots`: an empty path is never inside.
pub(crate) fn within_roots(candidate: &str, roots: &[String]) -> bool {
    if candidate.is_empty() {
        return false;
    }
    let target = normalise(candidate);
    roots.iter().any(|root| inside(&target, root))
}

/// Node's `readManagedFile`: the check first, then the read (the text as UTF-8, with bad bytes replaced).
pub(crate) fn read_managed(file: &str, roots: &[String]) -> Result<String, FileError> {
    if !within_roots(file, roots) {
        return Err(FileError::NotAllowed);
    }
    let bytes = std::fs::read(file).map_err(FileError::Io)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Node's `writeManagedFile`: the check, a `.bak` copy of the old file, the new text written whole, then the version is
/// recorded in the file's history under `source`. The check comes before the copy too, since the backup lands beside the
/// target.
pub(crate) async fn write_managed(
    host: &PanelHost,
    file: &str,
    content: &str,
    source: &str,
    roots: &[String],
) -> Result<(), FileError> {
    if !within_roots(file, roots) {
        return Err(FileError::NotAllowed);
    }
    let before = match tokio::fs::copy(file, format!("{file}.bak")).await {
        Ok(_) => match tokio::fs::read(file).await {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(FileError::Io(err)),
        },
        // Saving a file that doesn't exist yet is fine; there's nothing to keep.
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(FileError::Io(err)),
    };
    write_whole(Path::new(file), content).map_err(FileError::Io)?;
    history::record_version(host, file, before.as_deref(), content, source).await;
    Ok(())
}

/// The file replaced in one step, so a crash never leaves it half written. Where Windows won't let one file replace another
/// (a program has the old one open), it is written in place, as Node does.
fn write_whole(target: &Path, content: &str) -> io::Result<()> {
    match gp_fs::atomic::write_atomic(target, content.as_bytes(), false) {
        Ok(()) => Ok(()),
        Err(FsError::Io(err)) if is_locked(&err) => std::fs::write(target, content),
        Err(FsError::Io(err)) => Err(err),
        Err(other) => Err(io::Error::other(other.to_string())),
    }
}

/// The errors Node retries by writing in place: access denied, or a sharing or lock violation on Windows.
fn is_locked(err: &io::Error) -> bool {
    err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// Node's `sendFileError`: the answer for a failed managed read or write. `what` names the file for the message.
pub(crate) fn file_error_response(err: FileError, what: &str) -> Response {
    match err {
        FileError::NotAllowed => error_response(400, OUTSIDE, None),
        FileError::Io(err) if err.kind() == ErrorKind::NotFound => {
            let mut chars = what.chars();
            let shown = match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            };
            error_response(
                404,
                &format!("{shown} doesn't exist yet."),
                Some("file_missing"),
            )
        }
        FileError::Io(err) => {
            tracing::warn!("Error handling {what}: {err}");
            let code = match err.kind() {
                ErrorKind::PermissionDenied => "EPERM",
                ErrorKind::AlreadyExists => "EEXIST",
                _ => "unknown",
            };
            error_response(
                500,
                &format!("Failed to handle {what}. System error: {code}"),
                None,
            )
        }
    }
}
