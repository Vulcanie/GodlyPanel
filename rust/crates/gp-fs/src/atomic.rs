//! Atomic file replacement: the bytes go to a temporary file in the same folder, which is then renamed over the
//! target. A reader sees the old content or the new content, never a half-written file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::FsError;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Replaces `target` with `bytes`. When `keep_bak` is set and `target` is an existing file, its previous content is
/// first copied to `<name>.bak` beside it. A failed write removes its temporary file and leaves the target alone.
pub fn write_atomic(target: &Path, bytes: &[u8], keep_bak: bool) -> Result<(), FsError> {
    let (tmp, file) = create_temp(target)?;
    let outcome = commit(&tmp, file, target, bytes, keep_bak);
    if outcome.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    outcome
}

/// The `.bak` path for a target: the same name with `.bak` added.
pub fn bak_path(target: &Path) -> Result<PathBuf, FsError> {
    let name = file_name(target)?;
    Ok(target.with_file_name(format!("{name}.bak")))
}

fn commit(
    tmp: &Path,
    mut file: File,
    target: &Path,
    bytes: &[u8],
    keep_bak: bool,
) -> Result<(), FsError> {
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    if keep_bak && matches!(fs::metadata(target), Ok(md) if md.is_file()) {
        fs::copy(target, bak_path(target)?)?;
    }
    fs::rename(tmp, target)?;
    Ok(())
}

/// Creates a new, uniquely named temporary file beside `target`.
fn create_temp(target: &Path) -> Result<(PathBuf, File), FsError> {
    let dir = target.parent().ok_or_else(invalid_input)?;
    let name = file_name(target)?;
    for _ in 0..16 {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{name}.{}-{sequence}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free temporary name").into())
}

fn file_name(target: &Path) -> Result<String, FsError> {
    target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| invalid_input().into())
}

fn invalid_input() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "path has no file name")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn creates_a_new_file_and_leaves_no_temporary_behind() {
        let dir = tempfile::tempdir().expect("temp");
        let target = dir.path().join("notes.txt");
        write_atomic(&target, b"hello", true).expect("write");
        assert_eq!(fs::read(&target).expect("read"), b"hello");
        // No previous file, so no .bak either.
        assert_eq!(names_in(dir.path()), ["notes.txt"]);
    }

    #[test]
    fn replaces_and_keeps_the_previous_content_as_bak() {
        let dir = tempfile::tempdir().expect("temp");
        let target = dir.path().join("server.properties");
        fs::write(&target, b"old").expect("seed");
        write_atomic(&target, b"new", true).expect("write");
        assert_eq!(fs::read(&target).expect("read"), b"new");
        assert_eq!(
            fs::read(dir.path().join("server.properties.bak")).expect("bak"),
            b"old"
        );
        assert_eq!(
            names_in(dir.path()),
            ["server.properties", "server.properties.bak"]
        );
    }

    #[test]
    fn no_bak_when_not_asked_for() {
        let dir = tempfile::tempdir().expect("temp");
        let target = dir.path().join("a.txt");
        fs::write(&target, b"old").expect("seed");
        write_atomic(&target, b"new", false).expect("write");
        assert_eq!(names_in(dir.path()), ["a.txt"]);
    }

    #[test]
    fn a_failed_write_leaves_the_target_and_no_temporary() {
        let dir = tempfile::tempdir().expect("temp");
        let target = dir.path().join("missing-folder").join("a.txt");
        let err = write_atomic(&target, b"x", true).expect_err("parent is missing");
        assert!(matches!(err, FsError::Io(ref e) if e.kind() == io::ErrorKind::NotFound));
        assert!(names_in(dir.path()).is_empty());
    }

    #[test]
    fn bak_path_adds_the_suffix() {
        let p = bak_path(Path::new("x").join("a.cfg").as_path()).expect("name");
        assert_eq!(p.file_name().and_then(|n| n.to_str()), Some("a.cfg.bak"));
    }
}
