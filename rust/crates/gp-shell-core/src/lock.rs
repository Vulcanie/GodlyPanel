//! The single-instance lock (ADR-016 item 2 and `electron/main/index.cjs`).
//!
//! One exclusive lock on `<data>/.instance.lock`, held for the life of the [`InstanceLock`]. A second
//! instance asks the first to show itself by writing `<data>/.show-window`, which the first polls with
//! [`take_show_request`].
//!
//! Note: on Windows an exclusive file lock also blocks reads from other handles, so the holder's pid
//! can only be read on Unix. The pid in [`LockError::Held`] is best effort.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const LOCK_FILE: &str = ".instance.lock";
pub const SHOW_FILE: &str = ".show-window";

/// Held for as long as the value lives. Dropping it releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
    path: PathBuf,
}

#[derive(Debug)]
pub enum LockError {
    /// Another instance holds the lock. `pid` is the holder's pid if it could be read.
    Held {
        pid: Option<u32>,
    },
    Io(io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockError::Held { pid: Some(pid) } => {
                write!(f, "another instance holds the lock (pid {pid})")
            }
            LockError::Held { pid: None } => write!(f, "another instance holds the lock"),
            LockError::Io(err) => write!(f, "cannot take the instance lock: {err}"),
        }
    }
}

impl std::error::Error for LockError {}

impl From<io::Error> for LockError {
    fn from(err: io::Error) -> Self {
        LockError::Io(err)
    }
}

impl InstanceLock {
    /// Take the lock on `dir` (created if missing) and write this process's pid into the file.
    pub fn acquire(dir: &Path) -> Result<InstanceLock, LockError> {
        fs::create_dir_all(dir)?;
        let path = dir.join(LOCK_FILE);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(LockError::Held {
                    pid: read_pid(&path),
                })
            }
            Err(TryLockError::Error(err)) => return Err(LockError::Io(err)),
        }
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(std::process::id().to_string().as_bytes())?;
        file.flush()?;
        Ok(InstanceLock { file, path })
    }

    /// The lock file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Ask the running instance on `dir` to show its window.
pub fn request_show(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join(SHOW_FILE), b"")
}

/// True once per request: removes the marker and reports whether it was there.
pub fn take_show_request(dir: &Path) -> bool {
    fs::remove_file(dir.join(SHOW_FILE)).is_ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_is_refused_until_the_first_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let first = InstanceLock::acquire(dir.path()).unwrap();
        let second = InstanceLock::acquire(dir.path());
        assert!(matches!(second, Err(LockError::Held { .. })));
        drop(first);
        let third = InstanceLock::acquire(dir.path());
        assert!(third.is_ok());
    }

    #[test]
    fn creates_the_folder_and_writes_our_pid() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("nested").join("data");
        let lock = InstanceLock::acquire(&dir).unwrap();
        assert_eq!(lock.path(), dir.join(LOCK_FILE));
        if cfg!(unix) {
            assert_eq!(read_pid(lock.path()), Some(std::process::id()));
        }
    }

    #[test]
    fn held_error_reports_a_pid_on_unix() {
        let dir = tempfile::tempdir().unwrap();
        let _first = InstanceLock::acquire(dir.path()).unwrap();
        match InstanceLock::acquire(dir.path()) {
            Err(LockError::Held { pid }) => {
                if cfg!(unix) {
                    assert_eq!(pid, Some(std::process::id()));
                }
            }
            other => panic!("expected Held, got {other:?}"),
        }
    }

    #[test]
    fn show_request_is_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!take_show_request(dir.path()));
        request_show(dir.path()).unwrap();
        assert!(dir.path().join(SHOW_FILE).exists());
        assert!(take_show_request(dir.path()));
        assert!(!take_show_request(dir.path()));
    }

    #[test]
    fn io_problem_is_not_reported_as_held() {
        let root = tempfile::tempdir().unwrap();
        // A file where the folder should be cannot hold the lock.
        let blocker = root.path().join("blocked");
        fs::write(&blocker, "x").unwrap();
        assert!(matches!(
            InstanceLock::acquire(&blocker),
            Err(LockError::Io(_))
        ));
    }
}
