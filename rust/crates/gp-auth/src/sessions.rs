//! Sign-in sessions, `<data>/state/sessions.json`. Mirrors `src/server/services/sessionStore.js`.
//!
//! Every sign-in is a record: when, from where, on what, and when it was last used. A token carries the record's id,
//! so one sign-in can end without signing the person out everywhere. A token is good only while its record exists.
//!
//! Records are kept as `serde_json` objects, so unknown fields and key order survive a save. The store takes `&self`
//! and keeps its state behind a `Mutex`. The methods take `now_ms` so tests need not sleep. Nothing here runs a timer:
//! where Node schedules a save for "last used" changes, the caller calls [`SessionStore::flush`].
//! Nothing here drops live event streams either: removed ids are returned so the caller can do that.

use crate::users::random_hex;
use gp_core::error::Error;
use gp_store::atomic::{read_json_strict, write_json_atomic};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Most sign-ins one account can have. The oldest by last use is dropped to make room.
pub const MAX_PER_USER: usize = 20;
/// A session used again within this many milliseconds is not saved again, unless its IP changed.
pub const TOUCH_EVERY_MS: i64 = 30_000;
/// The longest user agent kept, in characters.
pub const USER_AGENT_MAX_CHARS: usize = 300;

/// The path Node uses: `<data>/state/sessions.json`.
pub fn default_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("sessions.json")
}

/// The fields for a new sign-in record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewSession<'a> {
    /// The account the sign-in is for.
    pub user_id: &'a str,
    /// The account's username when the sign-in was made.
    pub username: &'a str,
    /// The account's session version when the sign-in was made.
    pub session_version: i64,
    /// Where the sign-in came from. Empty if unknown.
    pub ip: &'a str,
    /// The browser's user agent. Cut to [`USER_AGENT_MAX_CHARS`].
    pub user_agent: &'a str,
    /// How the sign-in was made, for example `panel`.
    pub via: &'a str,
    /// When the sign-in stops being good, in ms since the epoch.
    pub expires_at: i64,
}

/// What [`SessionStore::create`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// The new record's id, which goes in the token.
    pub id: String,
    /// Ids of older sign-ins of the same account that were dropped to stay under the cap. Drop their streams.
    pub evicted: Vec<String>,
}

/// One sign-in record, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The record id.
    pub id: String,
    /// The account id.
    pub user_id: String,
    /// The username when the sign-in was made.
    pub username: String,
    /// The session version when the sign-in was made. It must still match the account's.
    pub sv: i64,
    /// When the sign-in was made, in ms since the epoch.
    pub created_at: i64,
    /// When the sign-in was last used, in ms since the epoch.
    pub last_seen: i64,
    /// When the sign-in stops being good, in ms since the epoch.
    pub expires_at: i64,
    /// The IP it was last used from.
    pub ip: String,
    /// The user agent, cut to [`USER_AGENT_MAX_CHARS`].
    pub user_agent: String,
    /// How the sign-in was made.
    pub via: String,
}

impl Session {
    fn from_record(record: &Map<String, Value>) -> Session {
        Session {
            id: text(record, "id"),
            user_id: text(record, "userId"),
            username: text(record, "username"),
            sv: number(record, "sv"),
            created_at: number(record, "createdAt"),
            last_seen: number(record, "lastSeen"),
            expires_at: number(record, "expiresAt"),
            ip: text(record, "ip"),
            user_agent: text(record, "userAgent"),
            via: text(record, "via"),
        }
    }
}

/// The account facts [`SessionStore::list`] needs to decide whether a sign-in still counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountState {
    /// The account's role id, shown next to each sign-in.
    pub role: String,
    /// Whether the account is suspended.
    pub disabled: bool,
    /// The account's current session version.
    pub session_version: i64,
}

/// One row of [`SessionStore::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The sign-in record.
    pub session: Session,
    /// The account's role at the time of listing.
    pub role: String,
}

/// The result of [`SessionStore::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The live sign-ins, most recently used first.
    pub sessions: Vec<Listed>,
    /// Ids dropped while listing (expired, or the account is gone, suspended, or its password changed). Drop their streams.
    pub removed: Vec<String>,
}

#[derive(Debug)]
struct Inner {
    path: PathBuf,
    /// Top-level fields other than `sessions`, kept as they were read.
    extra: Map<String, Value>,
    /// Record id to record object, in file order.
    records: Map<String, Value>,
    /// True when a change has not been saved yet.
    dirty: bool,
}

/// The sign-in store over `sessions.json`.
#[derive(Debug)]
pub struct SessionStore {
    inner: Mutex<Inner>,
}

impl SessionStore {
    /// Read the store at `path`. A missing file is an empty store. Expired records stay until [`prune`](Self::prune)
    /// or a list removes them.
    ///
    /// A damaged file falls back to `<path>.bak`. Node instead starts empty, which would then overwrite the file.
    pub fn load(path: impl Into<PathBuf>) -> Result<SessionStore, Error> {
        let path = path.into();
        let mut extra = Map::new();
        let mut records = Map::new();
        if let Some(doc) = read_json_strict(&path)? {
            let Value::Object(top) = doc else {
                return Err(Error::Json(format!(
                    "{}: top level is not an object",
                    path.display()
                )));
            };
            match top.get("sessions") {
                None | Some(Value::Null) => {}
                Some(Value::Object(map)) => records = map.clone(),
                Some(_) => {
                    return Err(Error::Json(format!(
                        "{}: sessions is not an object",
                        path.display()
                    )))
                }
            }
            if records.values().any(|v| !v.is_object()) {
                return Err(Error::Json(format!(
                    "{}: a session is not an object",
                    path.display()
                )));
            }
            for (key, value) in top {
                if key != "sessions" {
                    extra.insert(key, value);
                }
            }
        }
        Ok(SessionStore {
            inner: Mutex::new(Inner {
                path,
                extra,
                records,
                dirty: false,
            }),
        })
    }

    /// Make the record for a new sign-in and save. Drops the account's oldest sign-ins by last use first, so it keeps
    /// at most [`MAX_PER_USER`]. On a save failure the change stays in memory and the store stays dirty; the error
    /// is returned.
    pub fn create(&self, new: NewSession<'_>, now_ms: i64) -> Result<Created, Error> {
        let mut guard = self.lock();
        let inner = &mut *guard;

        let mut mine: Vec<(i64, String)> = inner
            .records
            .iter()
            .filter_map(|(id, v)| v.as_object().map(|r| (id, r)))
            .filter(|(_, r)| text(r, "userId") == new.user_id)
            .map(|(id, r)| (number(r, "lastSeen"), id.clone()))
            .collect();
        mine.sort_by_key(|(last_seen, _)| *last_seen);
        let excess = mine.len().saturating_sub(MAX_PER_USER - 1);
        let evicted: Vec<String> = mine.into_iter().take(excess).map(|(_, id)| id).collect();
        drop_ids(inner, &evicted);

        let id = random_hex(16);
        let mut record = Map::new();
        record.insert("id".to_string(), Value::String(id.clone()));
        record.insert("userId".to_string(), Value::String(new.user_id.to_string()));
        record.insert(
            "username".to_string(),
            Value::String(new.username.to_string()),
        );
        record.insert("sv".to_string(), json!(new.session_version));
        record.insert("createdAt".to_string(), json!(now_ms));
        record.insert("lastSeen".to_string(), json!(now_ms));
        record.insert("expiresAt".to_string(), json!(new.expires_at));
        record.insert("ip".to_string(), Value::String(new.ip.to_string()));
        record.insert(
            "userAgent".to_string(),
            Value::String(new.user_agent.chars().take(USER_AGENT_MAX_CHARS).collect()),
        );
        record.insert("via".to_string(), Value::String(new.via.to_string()));
        inner.records.insert(id.clone(), Value::Object(record));

        inner.dirty = true;
        persist(inner)?;
        Ok(Created { id, evicted })
    }

    /// The record for this id if it is still good at `now_ms`, else `None`. An expired record is dropped here.
    pub fn find(&self, id: &str, now_ms: i64) -> Option<Session> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let session = Session::from_record(inner.records.get(id)?.as_object()?);
        if session.expires_at <= now_ms {
            drop_ids(inner, &[id.to_string()]);
            inner.dirty = true;
            return None;
        }
        Some(session)
    }

    /// Note that a sign-in was used at `now_ms` from `ip` (empty if unknown). Updates the record only if the last
    /// update was at least [`TOUCH_EVERY_MS`] ago, or the IP changed. Marks the store dirty; call [`flush`](Self::flush)
    /// to save. Returns whether anything changed.
    pub fn touch(&self, id: &str, ip: &str, now_ms: i64) -> bool {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let Some(record) = inner.records.get_mut(id).and_then(Value::as_object_mut) else {
            return false;
        };
        let same_ip = ip.is_empty() || text(record, "ip") == ip;
        if now_ms - number(record, "lastSeen") < TOUCH_EVERY_MS && same_ip {
            return false;
        }
        record.insert("lastSeen".to_string(), json!(now_ms));
        if !ip.is_empty() {
            record.insert("ip".to_string(), Value::String(ip.to_string()));
        }
        inner.dirty = true;
        true
    }

    /// The live sign-ins, optionally for one account, most recently used first. Expired sign-ins are dropped, and so
    /// are sign-ins whose account is gone, suspended, or whose password changed since. `get_user` looks an account up
    /// by id. Saves if anything was dropped.
    pub fn list(
        &self,
        user_id: Option<&str>,
        get_user: impl Fn(&str) -> Option<AccountState>,
        now_ms: i64,
    ) -> Result<Listing, Error> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let mut removed = Vec::new();
        let mut kept: Vec<Listed> = Vec::new();
        for record in inner.records.values().filter_map(Value::as_object) {
            let session = Session::from_record(record);
            if session.expires_at <= now_ms {
                removed.push(session.id);
                continue;
            }
            if user_id.is_some_and(|wanted| session.user_id != wanted) {
                continue;
            }
            match get_user(&session.user_id) {
                Some(account) if !account.disabled && account.session_version == session.sv => {
                    kept.push(Listed {
                        session,
                        role: account.role,
                    });
                }
                _ => removed.push(session.id),
            }
        }
        if !removed.is_empty() {
            drop_ids(inner, &removed);
            inner.dirty = true;
            persist(inner)?;
        }
        kept.sort_by_key(|listed| std::cmp::Reverse(listed.session.last_seen));
        Ok(Listing {
            sessions: kept,
            removed,
        })
    }

    /// End one sign-in. Returns `[id]` if it existed (drop its stream), else an empty list.
    pub fn revoke(&self, id: &str) -> Result<Vec<String>, Error> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        if !inner.records.contains_key(id) {
            return Ok(Vec::new());
        }
        drop_ids(inner, &[id.to_string()]);
        inner.dirty = true;
        persist(inner)?;
        Ok(vec![id.to_string()])
    }

    /// End all of an account's sign-ins, keeping `except` if given. Returns the ids ended (drop their streams).
    pub fn revoke_user_sessions(
        &self,
        user_id: &str,
        except: Option<&str>,
    ) -> Result<Vec<String>, Error> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let ids: Vec<String> = inner
            .records
            .iter()
            .filter(|(id, v)| {
                v.as_object().is_some_and(|r| text(r, "userId") == user_id)
                    && except != Some(id.as_str())
            })
            .map(|(id, _)| id.clone())
            .collect();
        if !ids.is_empty() {
            drop_ids(inner, &ids);
            inner.dirty = true;
            persist(inner)?;
        }
        Ok(ids)
    }

    /// Drop expired sign-ins and save if any were dropped. Returns their ids (drop their streams, if any are open).
    pub fn prune(&self, now_ms: i64) -> Result<Vec<String>, Error> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let expired: Vec<String> = inner
            .records
            .iter()
            .filter(|(_, v)| {
                v.as_object()
                    .is_some_and(|r| number(r, "expiresAt") <= now_ms)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if !expired.is_empty() {
            drop_ids(inner, &expired);
            inner.dirty = true;
            persist(inner)?;
        }
        Ok(expired)
    }

    /// Save now, whether or not anything changed. The Node `flushSessions` test hook.
    pub fn flush(&self) -> Result<(), Error> {
        let mut guard = self.lock();
        persist(&mut guard)
    }

    /// True when a change has not been saved yet.
    pub fn is_dirty(&self) -> bool {
        self.lock().dirty
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while the lock was held leaves the map usable, so a poisoned lock is still read.
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Write the records to disk. Sets `dirty` to match the outcome.
fn persist(inner: &mut Inner) -> Result<(), Error> {
    let mut doc = Map::new();
    doc.insert("sessions".to_string(), Value::Object(inner.records.clone()));
    for (key, value) in &inner.extra {
        doc.insert(key.clone(), value.clone());
    }
    match write_json_atomic(&inner.path, &Value::Object(doc)) {
        Ok(()) => {
            inner.dirty = false;
            Ok(())
        }
        Err(err) => {
            inner.dirty = true;
            Err(err)
        }
    }
}

/// Remove records by id, keeping the order of the rest.
fn drop_ids(inner: &mut Inner, ids: &[String]) {
    let old = std::mem::take(&mut inner.records);
    inner.records = old
        .into_iter()
        .filter(|(id, _)| !ids.iter().any(|gone| gone == id))
        .collect();
}

fn text(record: &Map<String, Value>, key: &str) -> String {
    record
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_default()
}

fn number(record: &Map<String, Value>, key: &str) -> i64 {
    record
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::fs;

    /// Written by the Node panel's `sessionStore.js` (initSessions, createSession, flushSessions) into a scratch data dir.
    const NODE_SESSIONS: &str = r#"{
	"sessions": {
		"2ea0318f1e4b66c7439b3e2eeb78690a": {
			"id": "2ea0318f1e4b66c7439b3e2eeb78690a",
			"userId": "d39bc6d7-e6a6-403e-8df5-dfac98d96d1c",
			"username": "Admin.One",
			"sv": 1,
			"createdAt": 1794884996610,
			"lastSeen": 1794884996610,
			"expiresAt": 1794971396610,
			"ip": "10.0.0.5",
			"userAgent": "UA/1",
			"via": "panel"
		}
	}
}
"#;

    const NODE_SESSION_ID: &str = "2ea0318f1e4b66c7439b3e2eeb78690a";
    const USER: &str = "d39bc6d7-e6a6-403e-8df5-dfac98d96d1c";
    const FAR_FUTURE: i64 = i64::MAX / 4;

    fn store_with(text: Option<&str>) -> (tempfile::TempDir, PathBuf, SessionStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = default_path(dir.path());
        if let Some(text) = text {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
        }
        let store = SessionStore::load(&path).unwrap();
        (dir, path, store)
    }

    fn new_session<'a>(user_id: &'a str, expires_at: i64) -> NewSession<'a> {
        NewSession {
            user_id,
            username: "alice",
            session_version: 1,
            ip: "10.0.0.5",
            user_agent: "UA",
            via: "panel",
            expires_at,
        }
    }

    fn account(session_version: i64) -> AccountState {
        AccountState {
            role: "moderator".to_string(),
            disabled: false,
            session_version,
        }
    }

    #[test]
    fn node_file_round_trips_byte_for_byte() {
        let (_dir, path, store) = store_with(Some(NODE_SESSIONS));
        assert!(store.find(NODE_SESSION_ID, 1_794_884_997_000).is_some());
        store.flush().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), NODE_SESSIONS);
    }

    #[test]
    fn unknown_fields_survive_a_save() {
        let text = r#"{"sessions":{},"futureTop":[1,2]}"#;
        let (_dir, path, store) = store_with(Some(text));
        store.create(new_session(USER, FAR_FUTURE), 1_000).unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["futureTop"], json!([1, 2]));
        assert_eq!(saved["sessions"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn created_record_has_node_key_order_and_reloads() {
        let (_dir, path, store) = store_with(None);
        let created = store.create(new_session(USER, FAR_FUTURE), 5_000).unwrap();
        assert_eq!(created.id.len(), 32);
        assert!(created.evicted.is_empty());
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let keys: Vec<&str> = saved["sessions"][&created.id]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "id",
                "userId",
                "username",
                "sv",
                "createdAt",
                "lastSeen",
                "expiresAt",
                "ip",
                "userAgent",
                "via"
            ]
        );
        let reloaded = SessionStore::load(&path).unwrap();
        assert!(reloaded.find(&created.id, 6_000).is_some());
    }

    #[test]
    fn create_caps_sessions_per_user_and_evicts_the_least_recently_used() {
        let (_dir, _path, store) = store_with(None);
        let mut ids: Vec<String> = Vec::new();
        for i in 0..21 {
            let created = store
                .create(new_session(USER, FAR_FUTURE), 1_000 + i)
                .unwrap();
            if i < 20 {
                assert!(created.evicted.is_empty());
            } else {
                assert_eq!(created.evicted, vec![ids[0].clone()]);
            }
            ids.push(created.id);
        }
        let listed = store.list(Some(USER), |_| Some(account(1)), 2_000).unwrap();
        assert_eq!(listed.sessions.len(), 20);
        assert!(!listed.sessions.iter().any(|l| l.session.id == ids[0]));
        // Another account is not affected by this one's cap.
        store
            .create(new_session("other", FAR_FUTURE), 1_000)
            .unwrap();
        assert_eq!(
            store
                .list(Some("other"), |_| Some(account(1)), 2_000)
                .unwrap()
                .sessions
                .len(),
            1
        );
    }

    #[test]
    fn user_agent_is_cut_to_300_characters() {
        let (_dir, _path, store) = store_with(None);
        let long = "y".repeat(400);
        let created = store
            .create(
                NewSession {
                    user_agent: &long,
                    ..new_session(USER, FAR_FUTURE)
                },
                1,
            )
            .unwrap();
        let session = store.find(&created.id, 2).unwrap();
        assert_eq!(session.user_agent.chars().count(), USER_AGENT_MAX_CHARS);
    }

    #[test]
    fn find_drops_expired_sessions() {
        let (_dir, path, store) = store_with(None);
        let created = store.create(new_session(USER, 10_000), 1_000).unwrap();
        assert!(store.find(&created.id, 9_999).is_some());
        assert!(store.find(&created.id, 10_000).is_none());
        assert!(store.is_dirty());
        store.flush().unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved["sessions"].as_object().unwrap().is_empty());
    }

    #[test]
    fn touch_is_throttled_to_thirty_seconds_unless_the_ip_changes() {
        let (_dir, _path, store) = store_with(None);
        let created = store.create(new_session(USER, FAR_FUTURE), 1_000).unwrap();
        let id = created.id;
        assert!(!store.touch(&id, "", 1_000 + 29_999));
        assert!(!store.touch(&id, "10.0.0.5", 1_000 + 29_999));
        assert!(store.touch(&id, "10.9.9.9", 1_000 + 29_999));
        let session = store.find(&id, 2_000).unwrap();
        assert_eq!(session.ip, "10.9.9.9");
        assert_eq!(session.last_seen, 30_999);
        assert!(!store.touch(&id, "", 30_999 + 1_000));
        assert!(store.touch(&id, "", 30_999 + 30_000));
        assert!(!store.touch("missing", "", 1_000_000));
    }

    #[test]
    fn list_drops_sessions_whose_account_changed_and_reports_them() {
        let (_dir, _path, store) = store_with(None);
        let keep = store
            .create(new_session(USER, FAR_FUTURE), 1_000)
            .unwrap()
            .id;
        let stale = store
            .create(new_session(USER, FAR_FUTURE), 2_000)
            .unwrap()
            .id;
        let listing = store.list(Some(USER), |_| Some(account(1)), 3_000).unwrap();
        assert_eq!(listing.sessions.len(), 2);
        assert_eq!(listing.sessions[0].session.id, stale);
        assert_eq!(listing.sessions[0].role, "moderator");
        assert!(listing.removed.is_empty());

        // The password changed (session version 2), so the older sign-ins go.
        let listing = store.list(Some(USER), |_| Some(account(2)), 3_000).unwrap();
        assert!(listing.sessions.is_empty());
        assert_eq!(listing.removed.len(), 2);
        assert!(listing.removed.contains(&keep) && listing.removed.contains(&stale));
        assert!(store.find(&keep, 3_000).is_none());
    }

    #[test]
    fn suspended_accounts_lose_their_sessions_in_listings() {
        let (_dir, _path, store) = store_with(None);
        let id = store
            .create(new_session(USER, FAR_FUTURE), 1_000)
            .unwrap()
            .id;
        let suspended = |_: &str| {
            Some(AccountState {
                disabled: true,
                ..account(1)
            })
        };
        let listing = store.list(None, suspended, 2_000).unwrap();
        assert_eq!(listing.removed, vec![id]);
    }

    #[test]
    fn revoke_ends_one_sign_in() {
        let (_dir, _path, store) = store_with(None);
        let first = store
            .create(new_session(USER, FAR_FUTURE), 1_000)
            .unwrap()
            .id;
        assert_eq!(store.revoke(&first).unwrap(), vec![first.clone()]);
        assert!(store.revoke(&first).unwrap().is_empty());
        assert!(store.find(&first, 2_000).is_none());
    }

    #[test]
    fn revoke_user_sessions_keeps_the_excepted_one() {
        let (_dir, _path, store) = store_with(None);
        let keep = store
            .create(new_session(USER, FAR_FUTURE), 1_000)
            .unwrap()
            .id;
        let other_a = store
            .create(new_session(USER, FAR_FUTURE), 1_000)
            .unwrap()
            .id;
        let other_b = store
            .create(new_session(USER, FAR_FUTURE), 1_000)
            .unwrap()
            .id;
        let elsewhere = store
            .create(new_session("someone-else", FAR_FUTURE), 1_000)
            .unwrap()
            .id;

        let mut ended = store
            .revoke_user_sessions(USER, Some(keep.as_str()))
            .unwrap();
        ended.sort();
        let mut expected = vec![other_a, other_b];
        expected.sort();
        assert_eq!(ended, expected);
        assert!(store.find(&keep, 2_000).is_some());
        assert!(store.find(&elsewhere, 2_000).is_some());
    }

    #[test]
    fn prune_removes_only_expired_records() {
        let (_dir, _path, store) = store_with(None);
        store.create(new_session(USER, 5_000), 1_000).unwrap();
        let live = store
            .create(new_session(USER, FAR_FUTURE), 1_000)
            .unwrap()
            .id;
        assert_eq!(store.prune(6_000).unwrap().len(), 1);
        assert!(store.find(&live, 6_000).is_some());
        assert!(store.prune(6_000).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_file_is_an_error_not_an_empty_store() {
        let (_dir, path, _store) = store_with(None);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ broken").unwrap();
        assert!(SessionStore::load(&path).is_err());
    }
}
