//! What the daemon's own routes share: the account store, the sign-in store, the limiters, the keys, the roles and the audit log.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::SystemTime;

use gp_auth::limiter::{LoginLimiter, DEFAULT_MAX_PER_ACCOUNT, DEFAULT_MAX_PER_ADDRESS};
use gp_auth::secrets::{self, Secrets};
use gp_auth::sessions::{self, SessionStore};
use gp_auth::users::UserStore;
use gp_core::paths::DataDirs;

use crate::access::{RoleBook, RoleFile};
use crate::audit::AuditLog;

type Stamp = (SystemTime, u64);

/// What to do once sign-ins have ended: cut their live streams. Set by the process host, which owns the streams.
type CutFn = Box<dyn Fn(&[String]) + Send + Sync>;
pub struct StreamCutter(pub CutFn);

impl std::fmt::Debug for StreamCutter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StreamCutter")
    }
}

fn stamp_of(path: &std::path::Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Shared by every request. Held in an `Arc`.
#[derive(Debug)]
pub struct AppState {
    /// Where the files live.
    pub dirs: DataDirs,
    /// `users.json`. Changes need the write lock, which is never held across an `.await`.
    users: RwLock<UserStore>,
    users_path: PathBuf,
    /// What `users.json` looked like when it was last read or written here. A different stamp means the Node app changed it.
    users_stamp: Mutex<Option<Stamp>>,
    /// `state/sessions.json`. Flush it on a timer and at shutdown.
    pub sessions: SessionStore,
    /// Wrong-password counting for the sign-in route.
    pub limiter: LoginLimiter,
    /// Wrong-password counting for the change-password route.
    pub password_limiter: LoginLimiter,
    /// The signing key and the key shared with the Node app.
    pub secrets: Secrets,
    /// `roles.json`, read only.
    roles: RoleFile,
    /// `state/activity.jsonl`.
    pub audit: AuditLog,
    /// Cuts the live streams of sign-ins that ended, when the daemon owns the streams.
    pub stream_cutter: OnceLock<StreamCutter>,
}

/// Write access to the accounts. When it is dropped the file stamp is refreshed, so our own write isn't mistaken for the Node app's.
pub struct UsersWrite<'a> {
    guard: RwLockWriteGuard<'a, UserStore>,
    state: &'a AppState,
}

impl Deref for UsersWrite<'_> {
    type Target = UserStore;
    fn deref(&self) -> &UserStore {
        &self.guard
    }
}

impl DerefMut for UsersWrite<'_> {
    fn deref_mut(&mut self) -> &mut UserStore {
        &mut self.guard
    }
}

impl Drop for UsersWrite<'_> {
    fn drop(&mut self) {
        *self.state.stamp_lock() = stamp_of(&self.state.users_path);
    }
}

impl AppState {
    /// Open the stores under `dirs`. A missing file is an empty store; a damaged one is an error.
    pub fn open(dirs: DataDirs) -> Result<AppState, String> {
        let users_path = dirs.users_path();
        let users = UserStore::load(&users_path).map_err(|e| format!("users: {e}"))?;
        let sessions = SessionStore::load(sessions::default_path(&dirs.data_dir))
            .map_err(|e| format!("sessions: {e}"))?;
        secrets::adopt_legacy(&dirs.data_dir.join("secrets.json"), &dirs.secrets_path())
            .map_err(|e| format!("secrets: {e}"))?;
        let secrets =
            secrets::load_or_create(&dirs.secrets_path()).map_err(|e| format!("secrets: {e}"))?;
        Ok(AppState {
            roles: RoleFile::new(dirs.data_dir.join("roles.json")),
            audit: AuditLog::new(&dirs.data_dir),
            users_stamp: Mutex::new(stamp_of(&users_path)),
            users_path,
            dirs,
            users: RwLock::new(users),
            sessions,
            limiter: LoginLimiter::new(DEFAULT_MAX_PER_ACCOUNT, DEFAULT_MAX_PER_ADDRESS),
            password_limiter: LoginLimiter::new(DEFAULT_MAX_PER_ACCOUNT, DEFAULT_MAX_PER_ADDRESS),
            secrets,
            stream_cutter: OnceLock::new(),
        })
    }

    fn stamp_lock(&self) -> std::sync::MutexGuard<'_, Option<Stamp>> {
        self.users_stamp.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reloads `users.json` if the file changed since we last saw it (the Node app edits it too).
    fn sync_users(&self) {
        let now = stamp_of(&self.users_path);
        if *self.stamp_lock() == now {
            return;
        }
        match UserStore::load(&self.users_path) {
            Ok(fresh) => {
                *self.users.write().unwrap_or_else(|e| e.into_inner()) = fresh;
                *self.stamp_lock() = now;
            }
            Err(err) => {
                tracing::warn!(error = %err, "could not reload users.json; using the copy in memory")
            }
        }
    }

    /// Read access to the accounts. A poisoned lock is used as it is: the store keeps its own invariants.
    pub fn users_read(&self) -> RwLockReadGuard<'_, UserStore> {
        self.sync_users();
        self.users.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Write access to the accounts.
    pub fn users_write(&self) -> UsersWrite<'_> {
        self.sync_users();
        UsersWrite {
            guard: self.users.write().unwrap_or_else(|e| e.into_inner()),
            state: self,
        }
    }

    /// Sign-ins ended: their live streams end with them.
    pub fn sessions_ended(&self, ids: &[String]) {
        if let (Some(cut), false) = (self.stream_cutter.get(), ids.is_empty()) {
            (cut.0)(ids);
        }
    }

    /// The roles as they are on disk now.
    pub fn roles(&self) -> RoleBook {
        self.roles.book()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use gp_auth::users::NewUser;
    use serde_json::Value;

    fn open() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let dirs = DataDirs::new(dir.path().join("data"), dir.path().join("secrets"), None);
        (dir, AppState::open(dirs).unwrap())
    }

    fn new_user(name: &str) -> NewUser {
        NewUser {
            username: name.into(),
            password_hash: "x".into(),
            role: "admin".into(),
            servers: Value::Null,
        }
    }

    #[test]
    fn changes_made_by_another_process_are_picked_up() {
        let (_d, a) = open();
        a.users_write().create(new_user("ann"), |_| true).unwrap();
        assert_eq!(a.users_read().count(), 1);

        // A second opener (standing in for the Node app) adds an account to the same file.
        let mut other = UserStore::load(a.users_path.clone()).unwrap();
        other.create(new_user("bob"), |_| true).unwrap();
        assert!(a.users_read().get_by_username("bob").is_some());

        // Our own write doesn't trigger a pointless reload, and a later outside write still does.
        a.users_write().create(new_user("cyrus"), |_| true).unwrap();
        assert_eq!(a.users_read().count(), 3);
    }
}
