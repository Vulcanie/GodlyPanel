//! Panel area: the accounts (`/api/users`), the roles (`/api/roles`), the community code and its join (`/api/users/invite`,
//! `/api/auth/join`) and the first-run setup (`/api/setup/*`). Behaviour is Node's (`routes/{users,roles,setup,auth}.js`,
//! `data/{userStore,roleStore}.js`, `services/{communityInvite,folderCheck}.js`), and the files are the ones Node writes:
//! `users.json`, `roles.json`, `state/community-invite.json` and `config.json`'s `paths.serversRoot`.
#![allow(clippy::result_large_err)]

mod folder;
mod invite;
mod roles;
mod setup;
mod users;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::Router;
use gp_auth::password;
use gp_auth::sessions::AccountState;
use gp_auth::users::{NewUser, User, UserError, UserStore};
use serde_json::{Map, Value};

pub use folder::check_folder;
pub use invite::{join_create, join_info, JoinFailure, JoinInput};

use super::PanelHost;
use crate::audit::one_line;
use crate::identity::now_ms;
use crate::state::AppState;

/// What the account routes share: the account and sign-in stores (through `state`) and the community code.
pub(super) struct Accounts {
    state: Arc<AppState>,
    invites: Arc<invite::Invites>,
}

impl Accounts {
    fn of(host: &PanelHost) -> Accounts {
        Accounts {
            state: host.state.clone(),
            invites: invite::invites(host),
        }
    }
}

/// The routes of this area.
pub fn routes(host: Arc<PanelHost>) -> Router {
    router(Arc::new(Accounts::of(&host)))
}

fn router(acc: Arc<Accounts>) -> Router {
    Router::new()
        .merge(users::routes())
        .merge(roles::routes())
        .merge(setup::routes())
        .merge(invite::routes())
        .with_state(acc)
}

/// Background work of this area; called once when the panel owner starts. Loads the community code now.
pub fn start(host: &Arc<PanelHost>) {
    invite::invites(host);
}

/// Node's username rule: 3 to 32 letters, numbers, dots, dashes or underscores.
pub(super) fn valid_username(name: &str) -> bool {
    (3..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The password as sent. A value that is not text reads as empty, which the password rules refuse as too short, as Node does.
pub(super) fn password_text(body: &Map<String, Value>) -> String {
    body.get("password")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Makes an account the way Node's `createUser` does: the username, the password rules, the role, a free name, then the hash.
/// The errors are the messages Node shows.
pub(super) async fn create_account(
    state: &AppState,
    username: &str,
    password: &str,
    role: &str,
    servers: Value,
) -> Result<User, String> {
    if !valid_username(username) {
        return Err(UserError::InvalidUsername.to_string());
    }
    if let Some(problem) = password::problem(password, username) {
        return Err(problem);
    }
    let book = state.roles();
    if !book.is_known(role) {
        return Err(UserError::UnknownRole(role.to_string()).to_string());
    }
    if state.users_read().get_by_username(username).is_some() {
        return Err(UserError::DuplicateUsername(username.to_string()).to_string());
    }
    let plain = password.to_string();
    let hash = match tokio::task::spawn_blocking(move || password::hash(&plain)).await {
        Ok(Ok(hash)) => hash,
        Ok(Err(err)) => return Err(err),
        Err(err) => return Err(err.to_string()),
    };
    let new = NewUser {
        username: username.to_string(),
        password_hash: hash,
        role: role.to_string(),
        servers,
    };
    let mut users = state.users_write();
    let made = users.create(new, |r| book.is_known(r));
    made.map_err(|err| err.to_string())
}

/// The account as the panel may send it (no password hash), or `null` when there is none.
pub(super) fn public_of(users: &UserStore, id: &str) -> Value {
    users
        .public_views()
        .into_iter()
        .find(|v| v.get("id").and_then(Value::as_str) == Some(id))
        .unwrap_or(Value::Null)
}

/// Node's `nameOf` for the audit line: the account's name, or `account <id>` once it is gone.
pub(super) fn name_of(state: &AppState, id: &str) -> String {
    let found = state.users_read().get_by_id(id);
    found.map_or_else(|| format!("account {}", one_line(id, 12)), |u| u.username)
}

/// Ends the live streams of an account's sign-ins (Node's `dropSessionsFor`). The sign-ins still listed are ended too.
pub(super) fn end_streams_of(state: &AppState, user_id: &str) {
    let lookup = |id: &str| {
        let found = state.users_read().get_by_id(id);
        found.map(|u| AccountState {
            role: u.role,
            disabled: u.disabled,
            session_version: u.session_version,
        })
    };
    match state.sessions.list(Some(user_id), lookup, now_ms()) {
        Ok(listing) => {
            let mut ids: Vec<String> = listing
                .sessions
                .iter()
                .map(|listed| listed.session.id.clone())
                .collect();
            ids.extend(listing.removed);
            state.sessions_ended(&ids);
        }
        Err(err) => tracing::warn!("couldn't list sign-ins: {err}"),
    }
}

/// `n` random bytes from the operating system.
pub(super) fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if let Err(err) = getrandom::getrandom(&mut buf) {
        tracing::error!("no operating system randomness: {err}");
    }
    buf
}

/// `n` random bytes as lowercase hex.
pub(super) fn random_hex(n: usize) -> String {
    random_bytes(n).iter().map(|b| format!("{b:02x}")).collect()
}
