//! A lock file beside a data file, `<path>.lock`, holding the owner's pid.
//! A lock older than 30 seconds is treated as left behind by a crash and replaced.

use gp_core::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// A lock this old is assumed stale and may be taken over.
const STALE_AFTER: Duration = Duration::from_secs(30);
/// How long `acquire` keeps trying before giving up.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Pause between attempts in `acquire`.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// A held lock. The lock file is removed when this is dropped.
#[derive(Debug)]
pub struct FileLock {
    lock_path: PathBuf,
    pid: String,
}

impl FileLock {
    /// Take the lock for `path`, waiting up to 10 seconds for another holder to release it.
    pub fn acquire(path: &Path) -> Result<FileLock, Error> {
        let started = Instant::now();
        loop {
            if let Some(lock) = FileLock::try_acquire(path)? {
                return Ok(lock);
            }
            if started.elapsed() >= WAIT_TIMEOUT {
                return Err(Error::Io(
                    "timed out waiting for another process to release the lock".to_string(),
                    lock_path(path),
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// Take the lock for `path` if it is free (or stale). `Ok(None)` means a live
    /// holder has it; this never waits.
    pub fn try_acquire(path: &Path) -> Result<Option<FileLock>, Error> {
        let lock_path = lock_path(path);
        // Two attempts: the first may remove a stale lock, the second takes it.
        for _ in 0..2 {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    let pid = std::process::id().to_string();
                    let written = file
                        .write_all(pid.as_bytes())
                        .and_then(|()| file.sync_all());
                    if let Err(err) = written {
                        drop(file);
                        let _ = fs::remove_file(&lock_path);
                        return Err(Error::io(err, &lock_path));
                    }
                    return Ok(Some(FileLock { lock_path, pid }));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !is_stale(&lock_path) {
                        return Ok(None);
                    }
                    match fs::remove_file(&lock_path) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => return Err(Error::io(err, &lock_path)),
                    }
                }
                Err(err) => return Err(Error::io(err, &lock_path)),
            }
        }
        Ok(None)
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Only remove the file if it still names us. If it was taken over as
        // stale, it now belongs to someone else.
        if fs::read_to_string(&self.lock_path).is_ok_and(|held| held.trim() == self.pid) {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

/// A lock file that vanished counts as stale: the next attempt just creates it.
fn is_stale(lock_path: &Path) -> bool {
    match fs::metadata(lock_path).and_then(|meta| meta.modified()) {
        Ok(modified) => SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age > STALE_AFTER),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn lock_file(path: &Path) -> PathBuf {
        lock_path(path)
    }

    #[test]
    fn acquire_writes_pid_and_second_try_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.json");
        let lock = FileLock::acquire(&target).unwrap();
        let held = fs::read_to_string(lock_file(&target)).unwrap();
        assert_eq!(held, std::process::id().to_string());
        assert!(FileLock::try_acquire(&target).unwrap().is_none());
        drop(lock);
    }

    #[test]
    fn lock_is_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.json");
        {
            let _lock = FileLock::acquire(&target).unwrap();
            assert!(lock_file(&target).exists());
        }
        assert!(!lock_file(&target).exists());
        assert!(FileLock::try_acquire(&target).unwrap().is_some());
    }

    #[test]
    fn stale_lock_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.json");
        fs::write(lock_file(&target), "99999").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        OpenOptions::new()
            .write(true)
            .open(lock_file(&target))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let lock = FileLock::try_acquire(&target).unwrap();
        assert!(lock.is_some(), "a 60-second-old lock should be taken over");
        let held = fs::read_to_string(lock_file(&target)).unwrap();
        assert_eq!(held, std::process::id().to_string());
    }

    #[test]
    fn fresh_foreign_lock_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.json");
        fs::write(lock_file(&target), "99999").unwrap();
        assert!(FileLock::try_acquire(&target).unwrap().is_none());
        assert_eq!(fs::read_to_string(lock_file(&target)).unwrap(), "99999");
    }

    #[test]
    fn drop_leaves_a_lock_that_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("config.json");
        let lock = FileLock::acquire(&target).unwrap();
        fs::write(lock_file(&target), "424242").unwrap();
        drop(lock);
        assert_eq!(fs::read_to_string(lock_file(&target)).unwrap(), "424242");
    }
}
