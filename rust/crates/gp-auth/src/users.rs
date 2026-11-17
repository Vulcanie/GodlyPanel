//! The account store, `<data>/users.json`. Mirrors `src/server/data/userStore.js`.
//!
//! Each record is kept as a `serde_json` object, so fields this version does not know about, and the key order of
//! every record, survive a read and a write. [`User`] is a typed snapshot read from a record. Password hashing is not
//! done here: callers pass in a hash that is already made.
//!
//! Every change builds the new list first, saves it with `write_json_atomic`, and only then replaces the list in
//! memory, so a failed save leaves the store as it was.

use gp_core::error::Error;
use gp_store::atomic::{read_json_strict, write_json_atomic};
use rand::RngCore;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The value written to `schemaVersion`.
pub const SCHEMA_VERSION: i64 = 1;
/// The role with every permission. Its accounts cannot be limited to a list of servers.
pub const ADMIN_ROLE: &str = "admin";
/// The guest role. Like admin, its accounts cannot be limited to a list of servers.
pub const GUEST_ROLE: &str = "guest";
/// The most per-server roles one account can carry.
pub const MAX_SERVER_ROLES: usize = 50;

const MS_PER_DAY: i64 = 86_400_000;

/// A problem with an account operation. The messages are the ones the Node panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserError {
    /// The file could not be read, parsed or written.
    Storage(Error),
    /// The username is not 3 to 32 letters, numbers, dots, dashes or underscores.
    InvalidUsername,
    /// The role is not one the role store knows.
    UnknownRole(String),
    /// Another account already has this username, ignoring case.
    DuplicateUsername(String),
    /// The server list is not a list of server names.
    InvalidServers,
    /// The per-server roles are not a map of server name to role.
    InvalidServerRoles,
    /// More than [`MAX_SERVER_ROLES`] per-server roles were given.
    TooManyServerRoles,
    /// A server name is empty, longer than 100 characters, or has control characters.
    InvalidServerName,
    /// A per-server role is unknown, or is `admin`. Carries the server name.
    InvalidServerRole(String),
    /// An administrator already has every permission, so per-server roles would do nothing.
    AdminHasEveryPermission,
    /// No account has this id.
    NoSuchUser,
    /// The change would leave no active administrator.
    LastAdmin(LastAdminAction),
    /// A preference key is not on the list, or its value has the wrong shape. Carries the key.
    PreferenceRefused(String),
}

/// What would leave no active administrator, for the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastAdminAction {
    /// Deleting the account.
    Delete,
    /// Disabling the account.
    Disable,
    /// Changing the account's role.
    ChangeRole,
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UserError::Storage(err) => write!(f, "{err}"),
            UserError::InvalidUsername => f.write_str("A username is 3 to 32 characters long and can use letters, numbers, dots, dashes and underscores (no spaces)."),
            UserError::UnknownRole(role) => write!(f, "Unknown role \"{role}\"."),
            UserError::DuplicateUsername(name) => write!(f, "A user named \"{name}\" already exists."),
            UserError::InvalidServers => f.write_str("The server list must be a list of server names."),
            UserError::InvalidServerRoles => f.write_str("The per-server roles must be a list of server names, each with one role."),
            UserError::TooManyServerRoles => write!(f, "An account can have at most {MAX_SERVER_ROLES} per-server roles."),
            UserError::InvalidServerName => f.write_str("Each server name is 1 to 100 characters with no control characters."),
            UserError::InvalidServerRole(server) => write!(f, "Server \"{server}\" needs a role that exists. Administrator can't be given for a single server."),
            UserError::AdminHasEveryPermission => f.write_str("Administrators already have every permission."),
            UserError::NoSuchUser => f.write_str("No such user."),
            UserError::LastAdmin(action) => {
                let verb = match action {
                    LastAdminAction::Delete => "delete",
                    LastAdminAction::Disable => "disable",
                    LastAdminAction::ChangeRole => "change the role of",
                };
                write!(f, "Cannot {verb} the only admin account.")
            }
            UserError::PreferenceRefused(key) => write!(f, "Not a setting that can be kept: {key}"),
        }
    }
}

impl std::error::Error for UserError {}

impl From<Error> for UserError {
    fn from(err: Error) -> UserError {
        UserError::Storage(err)
    }
}

/// A typed snapshot of one account record. Changes go through [`UserStore`], not this struct.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    /// The account id (a UUID).
    pub id: String,
    /// The login name, as typed when the account was made.
    pub username: String,
    /// The role id.
    pub role: String,
    /// The password hash. Never send this to a client; see [`UserStore::public_views`].
    pub password_hash: String,
    /// Bumped on password change, role change, or an explicit revoke. Tokens carry the value they were issued with.
    pub session_version: i64,
    /// `None` means the account may act on every server; a list limits it to those servers.
    pub servers: Option<Vec<String>>,
    /// `None` means no per-server roles. Otherwise, server name to the role that applies on that server.
    pub server_roles: Option<BTreeMap<String, String>>,
    /// Whether the account is suspended.
    pub disabled: bool,
    /// The creation time as written by the Node panel, an ISO 8601 UTC string.
    pub created_at: String,
    /// The preferences the person has chosen for themselves. Empty when there are none.
    pub prefs: Map<String, Value>,
}

impl User {
    fn from_record(record: &Map<String, Value>) -> User {
        User {
            id: text(record, "id"),
            username: text(record, "username"),
            role: text(record, "role"),
            password_hash: text(record, "passwordHash"),
            session_version: number(record, "sessionVersion"),
            servers: record
                .get("servers")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                }),
            server_roles: record
                .get("serverRoles")
                .and_then(Value::as_object)
                .map(|map| {
                    map.iter()
                        .filter_map(|(server, role)| {
                            role.as_str().map(|r| (server.clone(), r.to_owned()))
                        })
                        .collect()
                }),
            disabled: flag(record, "disabled"),
            created_at: text(record, "createdAt"),
            prefs: record
                .get("prefs")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        }
    }
}

/// The fields for a new account.
#[derive(Debug, Clone, PartialEq)]
pub struct NewUser {
    /// The login name. Checked against the username rules.
    pub username: String,
    /// The password hash, already made by the caller.
    pub password_hash: String,
    /// The role id. Checked with the `known_role` callback given to [`UserStore::create`].
    pub role: String,
    /// `Value::Null` for every server, or a JSON list of server names.
    pub servers: Value,
}

/// The account store over `users.json`. Changes need `&mut self`, so the caller serialises them.
#[derive(Debug)]
pub struct UserStore {
    path: PathBuf,
    /// Top-level fields other than `schemaVersion` and `users`, kept as they were read.
    extra: Map<String, Value>,
    /// One object per account, in file order.
    records: Vec<Map<String, Value>>,
}

impl UserStore {
    /// Read the store at `path`. A missing file is an empty store, and nothing is written until a change is made.
    ///
    /// A damaged file falls back to `<path>.bak`, as the Node panel's strict read does. A file that parses but has no
    /// `users` list is an error, rather than an empty store the next save would overwrite.
    pub fn load(path: impl Into<PathBuf>) -> Result<UserStore, UserError> {
        let path = path.into();
        let mut extra = Map::new();
        let mut records = Vec::new();
        if let Some(doc) = read_json_strict(&path)? {
            let Value::Object(top) = doc else {
                return Err(
                    Error::Json(format!("{}: top level is not an object", path.display())).into(),
                );
            };
            let users = match top.get("users") {
                Some(Value::Array(items)) => items.clone(),
                _ => {
                    return Err(Error::Json(format!("{}: no users list", path.display())).into());
                }
            };
            for (key, value) in top {
                if key != "schemaVersion" && key != "users" {
                    extra.insert(key, value);
                }
            }
            for item in users {
                match item {
                    Value::Object(record) => records.push(record),
                    _ => {
                        return Err(Error::Json(format!(
                            "{}: a user is not an object",
                            path.display()
                        ))
                        .into())
                    }
                }
            }
        }
        Ok(UserStore {
            path,
            extra,
            records,
        })
    }

    /// The file this store saves to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The account with this id, if any.
    pub fn get_by_id(&self, id: &str) -> Option<User> {
        self.records
            .iter()
            .find(|r| is_text(r, "id", id))
            .map(User::from_record)
    }

    /// The account with this username, ignoring case, if any.
    pub fn get_by_username(&self, username: &str) -> Option<User> {
        let wanted = username.to_lowercase();
        self.records
            .iter()
            .find(|r| {
                r.get("username")
                    .and_then(Value::as_str)
                    .is_some_and(|u| u.to_lowercase() == wanted)
            })
            .map(User::from_record)
    }

    /// Every account, as typed snapshots.
    pub fn list(&self) -> Vec<User> {
        self.records.iter().map(User::from_record).collect()
    }

    /// Every account as the panel may send it to a client: no password hash, and `serverRoles` is `null` when absent.
    pub fn public_views(&self) -> Vec<Value> {
        self.records.iter().map(public_record).collect()
    }

    /// How many accounts there are.
    pub fn count(&self) -> usize {
        self.records.len()
    }

    /// True on a brand-new install: no active administrator, so setup must run.
    pub fn needs_setup(&self) -> bool {
        !self
            .records
            .iter()
            .any(|r| is_text(r, "role", ADMIN_ROLE) && !flag(r, "disabled"))
    }

    /// How many accounts use this role, as their own role or on one server. An account counts once.
    pub fn count_with_role(&self, role: &str) -> usize {
        self.records
            .iter()
            .filter(|r| {
                is_text(r, "role", role)
                    || r.get("serverRoles")
                        .and_then(Value::as_object)
                        .is_some_and(|map| map.values().any(|v| v.as_str() == Some(role)))
            })
            .count()
    }

    /// Make a new account. Checks the username, the role (with `known_role`), that the username is free, and the
    /// server list. Returns the new account.
    pub fn create(
        &mut self,
        new: NewUser,
        known_role: impl Fn(&str) -> bool,
    ) -> Result<User, UserError> {
        if !valid_username(&new.username) {
            return Err(UserError::InvalidUsername);
        }
        if !known_role(&new.role) {
            return Err(UserError::UnknownRole(new.role));
        }
        if self.get_by_username(&new.username).is_some() {
            return Err(UserError::DuplicateUsername(new.username));
        }
        let servers = if can_be_limited(&new.role) {
            valid_servers(&new.servers)?
        } else {
            Value::Null
        };

        let mut record = Map::new();
        record.insert("id".to_string(), s(uuid_v4()));
        record.insert("username".to_string(), s(new.username));
        record.insert("role".to_string(), s(new.role));
        record.insert("passwordHash".to_string(), s(new.password_hash));
        record.insert("sessionVersion".to_string(), json!(1));
        record.insert("servers".to_string(), servers);
        record.insert("serverRoles".to_string(), Value::Null);
        record.insert("disabled".to_string(), Value::Bool(false));
        record.insert("createdAt".to_string(), s(iso_now()));

        let user = User::from_record(&record);
        let mut next = self.records.clone();
        next.push(record);
        self.save(&next)?;
        self.records = next;
        Ok(user)
    }

    /// Replace an account's password hash. Bumps the session version, which ends its sign-ins.
    pub fn set_password_hash(&mut self, id: &str, password_hash: &str) -> Result<User, UserError> {
        let index = self.index_or_err(id)?;
        self.change(index, vec![("passwordHash", s(password_hash))], true)
    }

    /// Give an account a new role. Bumps the session version. Admin accounts keep no per-server roles, and a role
    /// that can't be limited drops the server list.
    pub fn set_role(
        &mut self,
        id: &str,
        role: &str,
        known_role: impl Fn(&str) -> bool,
    ) -> Result<User, UserError> {
        if !known_role(role) {
            return Err(UserError::UnknownRole(role.to_string()));
        }
        let index = self.index_or_err(id)?;
        let record = self.record_at(index)?;
        let user = User::from_record(record);
        if user.role != role {
            self.assert_not_last_admin(&user, LastAdminAction::ChangeRole)?;
        }
        let servers = if can_be_limited(role) {
            field_or_null(record, "servers")
        } else {
            Value::Null
        };
        let server_roles = if role == ADMIN_ROLE {
            Value::Null
        } else {
            field_or_null(record, "serverRoles")
        };
        self.change(
            index,
            vec![
                ("role", s(role)),
                ("servers", servers),
                ("serverRoles", server_roles),
            ],
            true,
        )
    }

    /// Limit an account to some servers, or pass `Value::Null` to allow all. Admin and guest accounts are never
    /// limited. Bumps the session version.
    pub fn set_servers(&mut self, id: &str, servers: &Value) -> Result<User, UserError> {
        let index = self.index_or_err(id)?;
        let role = text(self.record_at(index)?, "role");
        let value = if can_be_limited(&role) {
            valid_servers(servers)?
        } else {
            Value::Null
        };
        self.change(index, vec![("servers", value)], true)
    }

    /// Set an account's per-server roles: a JSON object of server name to role id, or `Value::Null` for none.
    /// Admin accounts can't have them. Bumps the session version.
    pub fn set_server_roles(
        &mut self,
        id: &str,
        map: &Value,
        known_role: impl Fn(&str) -> bool,
    ) -> Result<User, UserError> {
        let index = self.index_or_err(id)?;
        if is_text(self.record_at(index)?, "role", ADMIN_ROLE) {
            return Err(UserError::AdminHasEveryPermission);
        }
        let value = clean_server_roles(map, &known_role)?;
        self.change(index, vec![("serverRoles", value)], true)
    }

    /// Suspend or restore an account. Suspending the last active administrator is refused. Bumps the session version.
    pub fn set_disabled(&mut self, id: &str, disabled: bool) -> Result<User, UserError> {
        let index = self.index_or_err(id)?;
        if disabled {
            let user = User::from_record(self.record_at(index)?);
            self.assert_not_last_admin(&user, LastAdminAction::Disable)?;
        }
        self.change(index, vec![("disabled", Value::Bool(disabled))], true)
    }

    /// Delete an account. Deleting the last active administrator is refused.
    pub fn delete(&mut self, id: &str) -> Result<(), UserError> {
        let index = self.index_or_err(id)?;
        let user = User::from_record(self.record_at(index)?);
        self.assert_not_last_admin(&user, LastAdminAction::Delete)?;
        let next: Vec<Map<String, Value>> = self
            .records
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, r)| r.clone())
            .collect();
        self.save(&next)?;
        self.records = next;
        Ok(())
    }

    /// An account's preferences. Empty when there are none or the account does not exist.
    pub fn get_preferences(&self, id: &str) -> Map<String, Value> {
        self.index_of(id)
            .and_then(|i| self.records.get(i))
            .and_then(|r| r.get("prefs"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }

    /// Merge preferences into an account's. Only the keys listed in [`preference_ok`] are accepted. A `null` or `false`
    /// value removes the key. Returns the preferences after the merge. Does not bump the session version.
    pub fn set_preferences(
        &mut self,
        id: &str,
        patch: &Map<String, Value>,
    ) -> Result<Map<String, Value>, UserError> {
        let index = self.index_or_err(id)?;
        let mut merged = self.get_preferences(id);
        for (key, value) in patch {
            if !preference_ok(key, value) {
                return Err(UserError::PreferenceRefused(key.clone()));
            }
            merged.insert(key.clone(), value.clone());
        }
        let kept: Map<String, Value> = merged
            .into_iter()
            .filter(|(_, v)| !(v.is_null() || v.as_bool() == Some(false)))
            .collect();
        self.change(index, vec![("prefs", Value::Object(kept))], false)?;
        Ok(self.get_preferences(id))
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        self.records.iter().position(|r| is_text(r, "id", id))
    }

    fn index_or_err(&self, id: &str) -> Result<usize, UserError> {
        self.index_of(id).ok_or(UserError::NoSuchUser)
    }

    fn record_at(&self, index: usize) -> Result<&Map<String, Value>, UserError> {
        self.records.get(index).ok_or(UserError::NoSuchUser)
    }

    fn assert_not_last_admin(&self, user: &User, action: LastAdminAction) -> Result<(), UserError> {
        if user.role != ADMIN_ROLE || user.disabled {
            return Ok(());
        }
        let other_active_admin = self.records.iter().any(|r| {
            !is_text(r, "id", &user.id) && is_text(r, "role", ADMIN_ROLE) && !flag(r, "disabled")
        });
        if other_active_admin {
            Ok(())
        } else {
            Err(UserError::LastAdmin(action))
        }
    }

    /// Apply `changes` to the account at `index`, bump its session version if asked, and save. Returns the account.
    fn change(
        &mut self,
        index: usize,
        changes: Vec<(&str, Value)>,
        bump_session: bool,
    ) -> Result<User, UserError> {
        let mut next = self.records.clone();
        let record = next.get_mut(index).ok_or(UserError::NoSuchUser)?;
        for (key, value) in changes {
            record.insert(key.to_string(), value);
        }
        if bump_session {
            let bumped = number(record, "sessionVersion") + 1;
            record.insert("sessionVersion".to_string(), json!(bumped));
        }
        let user = User::from_record(record);
        self.save(&next)?;
        self.records = next;
        Ok(user)
    }

    /// Write the whole list. Keeps unknown top-level fields; `schemaVersion` comes first, as Node writes it.
    fn save(&self, records: &[Map<String, Value>]) -> Result<(), UserError> {
        let mut doc = Map::new();
        doc.insert("schemaVersion".to_string(), json!(SCHEMA_VERSION));
        doc.insert(
            "users".to_string(),
            Value::Array(records.iter().cloned().map(Value::Object).collect()),
        );
        for (key, value) in &self.extra {
            doc.insert(key.clone(), value.clone());
        }
        write_json_atomic(&self.path, &Value::Object(doc))?;
        Ok(())
    }
}

// ---- helpers -----------------------------------------------------------------------------------

/// The username rule: 3 to 32 ASCII letters, numbers, dots, dashes or underscores.
fn valid_username(name: &str) -> bool {
    (3..=32).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Admin and guest accounts always have full access, so they are never limited to a list of servers.
fn can_be_limited(role: &str) -> bool {
    role != ADMIN_ROLE && role != GUEST_ROLE
}

/// Check a server list. `null` stays `null`; a list of strings is returned with duplicates removed, first one kept.
fn valid_servers(value: &Value) -> Result<Value, UserError> {
    match value {
        Value::Null => Ok(Value::Null),
        Value::Array(items) => {
            let mut out: Vec<String> = Vec::new();
            for item in items {
                let name = item.as_str().ok_or(UserError::InvalidServers)?;
                if !out.iter().any(|known| known == name) {
                    out.push(name.to_string());
                }
            }
            Ok(Value::Array(out.into_iter().map(Value::String).collect()))
        }
        _ => Err(UserError::InvalidServers),
    }
}

/// Check a per-server role map. Returns the map to store, or `Value::Null` for "no per-server roles". Keeps the
/// order the caller gave.
fn clean_server_roles(
    value: &Value,
    known_role: &impl Fn(&str) -> bool,
) -> Result<Value, UserError> {
    match value {
        Value::Null => Ok(Value::Null),
        Value::Object(map) => {
            if map.is_empty() {
                return Ok(Value::Null);
            }
            if map.len() > MAX_SERVER_ROLES {
                return Err(UserError::TooManyServerRoles);
            }
            for (server, role) in map {
                let len = server.chars().count();
                if !(1..=100).contains(&len) || server.chars().any(char::is_control) {
                    return Err(UserError::InvalidServerName);
                }
                match role.as_str() {
                    Some(role_id) if role_id != ADMIN_ROLE && known_role(role_id) => {}
                    _ => return Err(UserError::InvalidServerRole(server.clone())),
                }
            }
            Ok(Value::Object(map.clone()))
        }
        _ => Err(UserError::InvalidServerRoles),
    }
}

/// Whether `value` is an allowed value for the preference `key`.
fn preference_ok(key: &str, value: &Value) -> bool {
    match key {
        "checklistDismissed" => value.is_boolean(),
        "updateBannerDismissed" => {
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(|v| (1..=64).contains(&v.chars().count()))
        }
        "language" => value.is_null() || value.as_str().is_some_and(is_language_code),
        _ => false,
    }
}

/// `^[a-z]{2,3}(-[A-Z]{2})?$`.
fn is_language_code(code: &str) -> bool {
    let (base, region) = match code.split_once('-') {
        Some((base, region)) => (base, Some(region)),
        None => (code, None),
    };
    let base_ok = (2..=3).contains(&base.len()) && base.bytes().all(|b| b.is_ascii_lowercase());
    let region_ok =
        region.is_none_or(|r| r.len() == 2 && r.bytes().all(|b| b.is_ascii_uppercase()));
    base_ok && region_ok
}

/// A record without `passwordHash`, with `serverRoles` set to `null` when the record has none.
fn public_record(record: &Map<String, Value>) -> Value {
    let mut out: Map<String, Value> = record
        .iter()
        .filter(|(key, _)| key.as_str() != "passwordHash")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if !out.contains_key("serverRoles") {
        out.insert("serverRoles".to_string(), Value::Null);
    }
    Value::Object(out)
}

fn is_text(record: &Map<String, Value>, key: &str, value: &str) -> bool {
    record.get(key).and_then(Value::as_str) == Some(value)
}

fn text(record: &Map<String, Value>, key: &str) -> String {
    record
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_default()
}

fn flag(record: &Map<String, Value>, key: &str) -> bool {
    record.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn number(record: &Map<String, Value>, key: &str) -> i64 {
    record
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

fn field_or_null(record: &Map<String, Value>, key: &str) -> Value {
    record.get(key).cloned().unwrap_or(Value::Null)
}

fn s(value: impl Into<String>) -> Value {
    Value::String(value.into())
}

/// `n` random bytes as lowercase hex.
pub(crate) fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(n * 2);
    for b in &bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// A random version 4 UUID, in the form `crypto.randomUUID()` gives.
fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// The current time as `new Date().toISOString()` gives it.
fn iso_now() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    iso_from_millis(millis)
}

/// Milliseconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn iso_from_millis(millis: i64) -> String {
    let days = millis.div_euclid(MS_PER_DAY);
    let rem = millis.rem_euclid(MS_PER_DAY);
    // Civil date from a day count (Howard Hinnant's algorithm), days counted from 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1_000 % 60,
        rem % 1_000,
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::fs;

    /// Written by the Node panel's `userStore.js` (createUser, setServerRoles, setPreferences) into a scratch data dir.
    const NODE_USERS: &str = r#"{
	"schemaVersion": 1,
	"users": [
		{
			"id": "d39bc6d7-e6a6-403e-8df5-dfac98d96d1c",
			"username": "Admin.One",
			"role": "admin",
			"passwordHash": "$2b$12$T.FA8WslspHBqleVI0Sc8u1dnDBMWraeX0R9mQdv7zd/Ux3qeElVi",
			"sessionVersion": 1,
			"servers": null,
			"serverRoles": null,
			"disabled": false,
			"createdAt": "2026-11-17T03:09:56.370Z"
		},
		{
			"id": "d0e30956-56f4-40a9-bbc8-f6920addfc5e",
			"username": "mod_two",
			"role": "moderator",
			"passwordHash": "$2b$12$uBzt/4VU.1BEkXTTaYiB1eYw3RY.AP0Fb0DdFLuUfBCzULnyV3gjm",
			"sessionVersion": 2,
			"servers": [
				"alpha",
				"beta"
			],
			"serverRoles": {
				"alpha": "moderator"
			},
			"disabled": false,
			"createdAt": "2026-11-17T03:09:56.596Z",
			"prefs": {
				"checklistDismissed": true,
				"language": "es"
			}
		}
	]
}
"#;

    const ADMIN_ID: &str = "d39bc6d7-e6a6-403e-8df5-dfac98d96d1c";
    const MOD_ID: &str = "d0e30956-56f4-40a9-bbc8-f6920addfc5e";

    fn known(role: &str) -> bool {
        matches!(role, "admin" | "guest" | "moderator" | "member")
    }

    fn fixture(dir: &tempfile::TempDir, text: &str) -> PathBuf {
        let path = dir.path().join("users.json");
        fs::write(&path, text).unwrap();
        path
    }

    fn new_user(name: &str, role: &str, servers: Value) -> NewUser {
        NewUser {
            username: name.to_string(),
            password_hash: "$2b$12$hash".to_string(),
            role: role.to_string(),
            servers,
        }
    }

    #[test]
    fn node_file_round_trips_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, NODE_USERS);
        let mut store = UserStore::load(&path).unwrap();
        // An empty patch still rewrites the file, so this checks the whole format.
        store.set_preferences(MOD_ID, &Map::new()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), NODE_USERS);
    }

    #[test]
    fn unknown_fields_survive_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"schemaVersion":1,"futureTop":{"a":[1,true]},"users":[{"id":"u1","username":"Future","role":"guest","passwordHash":"h","sessionVersion":1,"servers":null,"serverRoles":null,"disabled":false,"createdAt":"2026-01-01T00:00:00.000Z","futureField":{"x":[true,null]}}]}"#;
        let path = fixture(&dir, text);
        let mut store = UserStore::load(&path).unwrap();
        store
            .create(new_user("newcomer", "member", Value::Null), known)
            .unwrap();

        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["futureTop"], json!({"a": [1, true]}));
        assert_eq!(saved["users"][0]["futureField"], json!({"x": [true, null]}));
        assert_eq!(saved["users"][1]["username"], "newcomer");
        let keys: Vec<&str> = saved["users"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.last().copied(), Some("futureField"));
    }

    #[test]
    fn lookup_by_username_ignores_case() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        assert_eq!(store.get_by_username("ADMIN.one").unwrap().id, ADMIN_ID);
        assert_eq!(store.get_by_id(MOD_ID).unwrap().username, "mod_two");
        assert!(store.get_by_username("nobody").is_none());
        assert!(store.get_by_id("missing").is_none());
    }

    #[test]
    fn duplicate_username_is_refused_ignoring_case() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        let err = store
            .create(new_user("mod_TWO", "member", Value::Null), known)
            .unwrap_err();
        assert_eq!(err, UserError::DuplicateUsername("mod_TWO".to_string()));
        assert_eq!(err.to_string(), "A user named \"mod_TWO\" already exists.");
        assert_eq!(store.count(), 2);
    }

    #[test]
    fn username_rules_match_node() {
        assert!(valid_username("abc"));
        assert!(valid_username("a.b-c_d"));
        assert!(valid_username(&"x".repeat(32)));
        assert!(!valid_username("ab"));
        assert!(!valid_username(&"x".repeat(33)));
        assert!(!valid_username("has space"));
        assert!(!valid_username("café"));
    }

    #[test]
    fn create_makes_a_node_shaped_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, r#"{"schemaVersion":1,"users":[]}"#);
        let mut store = UserStore::load(&path).unwrap();
        let user = store
            .create(
                new_user("alice", "moderator", json!(["beta", "alpha", "beta"])),
                known,
            )
            .unwrap();
        assert_eq!(user.session_version, 1);
        assert_eq!(
            user.servers,
            Some(vec!["beta".to_string(), "alpha".to_string()])
        );
        assert!(!user.disabled);
        assert!(user.created_at.ends_with('Z') && user.created_at.len() == 24);
        let id = &user.id;
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));

        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let keys: Vec<&str> = saved["users"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "id",
                "username",
                "role",
                "passwordHash",
                "sessionVersion",
                "servers",
                "serverRoles",
                "disabled",
                "createdAt"
            ]
        );
        assert_eq!(saved["schemaVersion"], 1);
    }

    #[test]
    fn create_refuses_unknown_role_and_admin_gets_no_server_list() {
        let dir = tempfile::tempdir().unwrap();
        let mut store =
            UserStore::load(fixture(&dir, r#"{"schemaVersion":1,"users":[]}"#)).unwrap();
        let err = store
            .create(new_user("bob", "wizard", Value::Null), known)
            .unwrap_err();
        assert_eq!(err.to_string(), "Unknown role \"wizard\".");
        let admin = store
            .create(new_user("root", "admin", json!(["alpha"])), known)
            .unwrap();
        assert_eq!(admin.servers, None);
    }

    #[test]
    fn set_role_bumps_session_and_guards_the_last_admin() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        let err = store.set_role(ADMIN_ID, "moderator", known).unwrap_err();
        assert_eq!(err, UserError::LastAdmin(LastAdminAction::ChangeRole));
        assert_eq!(
            err.to_string(),
            "Cannot change the role of the only admin account."
        );

        let before = store.get_by_id(MOD_ID).unwrap().session_version;
        let moved = store.set_role(MOD_ID, "member", known).unwrap();
        assert_eq!(moved.session_version, before + 1);
        assert_eq!(moved.role, "member");
        // member can be limited, so the list is kept; per-server roles are kept too.
        assert_eq!(
            moved.servers,
            Some(vec!["alpha".to_string(), "beta".to_string()])
        );
    }

    #[test]
    fn set_role_to_admin_drops_per_server_roles() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        let user = store.set_role(MOD_ID, "admin", known).unwrap();
        assert_eq!(user.role, "admin");
        assert_eq!(user.server_roles, None);
        assert_eq!(user.servers, None);
    }

    #[test]
    fn disabling_or_deleting_the_last_admin_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        assert_eq!(
            store.set_disabled(ADMIN_ID, true).unwrap_err().to_string(),
            "Cannot disable the only admin account."
        );
        assert_eq!(
            store.delete(ADMIN_ID).unwrap_err().to_string(),
            "Cannot delete the only admin account."
        );
        // A second admin makes both allowed.
        store
            .create(new_user("second", "admin", Value::Null), known)
            .unwrap();
        store.set_disabled(ADMIN_ID, true).unwrap();
        assert!(store.get_by_id(ADMIN_ID).unwrap().disabled);
        store.delete(ADMIN_ID).unwrap();
        assert!(store.get_by_id(ADMIN_ID).is_none());
    }

    #[test]
    fn set_password_hash_bumps_session_version() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        let user = store.set_password_hash(MOD_ID, "$2b$12$new").unwrap();
        assert_eq!(user.password_hash, "$2b$12$new");
        assert_eq!(user.session_version, 3);
        assert_eq!(
            store.set_password_hash("nope", "x").unwrap_err(),
            UserError::NoSuchUser
        );
    }

    #[test]
    fn server_list_and_server_role_rules() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        assert_eq!(
            store.set_servers(ADMIN_ID, &json!(["x"])).unwrap().servers,
            None
        );
        assert_eq!(
            store.set_servers(MOD_ID, &json!("nope")).unwrap_err(),
            UserError::InvalidServers
        );

        assert_eq!(
            store
                .set_server_roles(ADMIN_ID, &json!({"alpha": "member"}), known)
                .unwrap_err(),
            UserError::AdminHasEveryPermission
        );
        assert_eq!(
            store.set_server_roles(MOD_ID, &json!({"alpha": "admin"}), known).unwrap_err().to_string(),
            "Server \"alpha\" needs a role that exists. Administrator can't be given for a single server."
        );
        assert_eq!(
            store.set_server_roles(MOD_ID, &json!({"alpha": "wizard"}), known).unwrap_err().to_string(),
            "Server \"alpha\" needs a role that exists. Administrator can't be given for a single server."
        );
        assert_eq!(
            store
                .set_server_roles(MOD_ID, &json!({"": "member"}), known)
                .unwrap_err(),
            UserError::InvalidServerName
        );
        assert_eq!(
            store
                .set_server_roles(MOD_ID, &json!(["alpha"]), known)
                .unwrap_err(),
            UserError::InvalidServerRoles
        );
        let big: Map<String, Value> = (0..=MAX_SERVER_ROLES)
            .map(|i| (format!("s{i}"), json!("member")))
            .collect();
        assert_eq!(
            store
                .set_server_roles(MOD_ID, &Value::Object(big), known)
                .unwrap_err()
                .to_string(),
            "An account can have at most 50 per-server roles."
        );

        let user = store
            .set_server_roles(
                MOD_ID,
                &json!({"gamma": "member", "alpha": "moderator"}),
                known,
            )
            .unwrap();
        let roles: Vec<(&str, &str)> = user
            .server_roles
            .as_ref()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(roles, vec![("alpha", "moderator"), ("gamma", "member")]);
        assert_eq!(store.count_with_role("member"), 1);
        assert_eq!(store.count_with_role("moderator"), 1);
    }

    #[test]
    fn preferences_are_checked_and_null_or_false_removes_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        let refused = store
            .set_preferences(MOD_ID, json!({"theme": "dark"}).as_object().unwrap())
            .unwrap_err();
        assert_eq!(refused.to_string(), "Not a setting that can be kept: theme");
        assert!(store
            .set_preferences(MOD_ID, json!({"language": "EN"}).as_object().unwrap())
            .is_err());

        let prefs = store
            .set_preferences(
                MOD_ID,
                json!({"checklistDismissed": false, "updateBannerDismissed": "1.2.3", "language": null})
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
        assert!(!prefs.contains_key("checklistDismissed"));
        assert!(!prefs.contains_key("language"));
        assert_eq!(prefs.get("updateBannerDismissed"), Some(&json!("1.2.3")));
        // A preference change does not end sign-ins.
        assert_eq!(store.get_by_id(MOD_ID).unwrap().session_version, 2);
    }

    #[test]
    fn public_views_hide_the_hash_and_default_server_roles() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(
            &dir,
            r#"{"schemaVersion":1,"users":[{"id":"u1","username":"old","role":"guest","passwordHash":"h","sessionVersion":1,"servers":null,"disabled":false,"createdAt":"x"}]}"#,
        );
        let store = UserStore::load(&path).unwrap();
        let views = store.public_views();
        assert!(views[0].get("passwordHash").is_none());
        assert_eq!(views[0]["serverRoles"], Value::Null);
        assert!(fs::read_to_string(&path).unwrap().contains("passwordHash"));
    }

    #[test]
    fn needs_setup_and_damaged_files() {
        let dir = tempfile::tempdir().unwrap();
        let empty = UserStore::load(dir.path().join("none.json")).unwrap();
        assert!(empty.needs_setup());
        assert_eq!(empty.count(), 0);
        let store = UserStore::load(fixture(&dir, NODE_USERS)).unwrap();
        assert!(!store.needs_setup());

        fs::write(dir.path().join("users.json"), r#"{"schemaVersion":1}"#).unwrap();
        assert!(matches!(
            UserStore::load(dir.path().join("users.json")),
            Err(UserError::Storage(_))
        ));
    }

    #[test]
    fn saved_changes_reload_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, NODE_USERS);
        let mut store = UserStore::load(&path).unwrap();
        store
            .create(new_user("carol", "member", Value::Null), known)
            .unwrap();
        let reloaded = UserStore::load(&path).unwrap();
        assert_eq!(reloaded.count(), 3);
        assert!(reloaded.get_by_username("CAROL").is_some());
    }

    #[test]
    fn iso_timestamps_match_javascript() {
        assert_eq!(iso_from_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            iso_from_millis(1_700_000_000_123),
            "2023-11-14T22:13:20.123Z"
        );
        assert_eq!(iso_from_millis(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }
}
