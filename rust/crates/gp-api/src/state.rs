//! What the daemon's own routes share: the account store, the sign-in store, the login limiter and the keys.

use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use gp_auth::limiter::{LoginLimiter, DEFAULT_MAX_PER_ACCOUNT, DEFAULT_MAX_PER_ADDRESS};
use gp_auth::secrets::{self, Secrets};
use gp_auth::sessions::{self, SessionStore};
use gp_auth::users::UserStore;
use gp_core::paths::DataDirs;

/// Shared by every request. Held in an `Arc`.
#[derive(Debug)]
pub struct AppState {
    /// Where the files live.
    pub dirs: DataDirs,
    /// `users.json`. Changes need the write lock, which is never held across an `.await`.
    users: RwLock<UserStore>,
    /// `state/sessions.json`. Flush it on a timer and at shutdown.
    pub sessions: SessionStore,
    /// Wrong-password counting for the sign-in route.
    pub limiter: LoginLimiter,
    /// The signing key and the key shared with the Node app.
    pub secrets: Secrets,
}

impl AppState {
    /// Open the stores under `dirs`. A missing file is an empty store; a damaged one is an error.
    pub fn open(dirs: DataDirs) -> Result<AppState, String> {
        let users = UserStore::load(dirs.users_path()).map_err(|e| format!("users: {e}"))?;
        let sessions = SessionStore::load(sessions::default_path(&dirs.data_dir))
            .map_err(|e| format!("sessions: {e}"))?;
        let secrets =
            secrets::load_or_create(&dirs.secrets_path()).map_err(|e| format!("secrets: {e}"))?;
        Ok(AppState {
            dirs,
            users: RwLock::new(users),
            sessions,
            limiter: LoginLimiter::new(DEFAULT_MAX_PER_ACCOUNT, DEFAULT_MAX_PER_ADDRESS),
            secrets,
        })
    }

    /// Read access to the accounts. A poisoned lock is used as it is: the store keeps its own invariants.
    pub fn users_read(&self) -> RwLockReadGuard<'_, UserStore> {
        self.users.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Write access to the accounts.
    pub fn users_write(&self) -> RwLockWriteGuard<'_, UserStore> {
        self.users.write().unwrap_or_else(|e| e.into_inner())
    }
}
