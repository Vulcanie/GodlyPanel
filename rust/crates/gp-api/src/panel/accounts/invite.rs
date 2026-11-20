//! The community code (Node's `services/communityInvite.js`): the switch, the code, its limits and the sign-ups made with it, and
//! the join that makes a guest account from it. Saved as `state/community-invite.json`, as Node saves it. The owner's routes are
//! `/api/users/invite`; the join is `/api/auth/join`, and the community listener calls `join_create` and `join_info`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::header;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use gp_auth::users::User;
use serde_json::{json, Map, Value};

use super::{create_account, password_text, random_bytes, Accounts};
use crate::identity::{issue_session, now_ms};
use crate::panel::PanelHost;
use crate::routes::{
    error_response, finish_admin, js_string, json_body, json_response, require_admin, truthy,
    with_cookie, with_header, Caller,
};

/// Wrong codes are counted over this window, in milliseconds.
const WINDOW_MS: i64 = 10 * 60_000;
/// Wrong codes from one address before it has to wait.
const MAX_PER_ADDRESS: u32 = 8;
/// Wrong codes from all addresses together before everyone waits.
const MAX_ALL: u32 = 40;
/// Once this many addresses are counted, the ones that have stopped guessing are dropped.
const MAX_TRACKED: usize = 500;
const DAY_MS: f64 = 86_400_000.0;
/// No 0/O, 1/I/L: a code read out loud or typed from a screenshot must survive being misread.
const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// The community code as saved, and the wrong-guess counts that slow guessing down.
pub(super) struct Invites {
    file: PathBuf,
    /// Serialises the changes and the joins, as Node's queue does.
    serial: tokio::sync::Mutex<()>,
    state: Mutex<Map<String, Value>>,
    misses: Mutex<HashMap<String, (u32, i64)>>,
}

/// A join the panel refused: the status, Node's `code` when it sends one, and the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinFailure {
    pub status: u16,
    pub code: Option<&'static str>,
    pub message: String,
}

impl JoinFailure {
    fn new(status: u16, code: Option<&'static str>, message: impl Into<String>) -> JoinFailure {
        JoinFailure {
            status,
            code,
            message: message.into(),
        }
    }
}

/// What someone sends to join: the code, and the account they want.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinInput {
    pub code: String,
    pub username: String,
    pub password: String,
}

/// The invite store, made once per panel and shared through the host.
pub(super) fn invites(host: &PanelHost) -> Arc<Invites> {
    if let Some(found) = host.get::<Invites>() {
        return found;
    }
    let file = host
        .state
        .dirs
        .data_dir
        .join("state")
        .join("community-invite.json");
    let invites = Arc::new(Invites::open(file));
    host.provide(invites.clone());
    invites
}

pub(super) fn routes() -> Router<Arc<Accounts>> {
    Router::new()
        .route("/api/users/invite", get(owner_status).put(owner_update))
        .route("/api/auth/join", get(join_open_route).post(join_route))
}

/// Whether someone who isn't signed in may learn that a code can be used. Node's `joiningIsOpen` with the setup check.
pub fn join_info(host: &PanelHost) -> bool {
    !host.state.users_read().needs_setup() && invites(host).open_now()
}

/// Makes a guest account for someone who knows the code (Node's `joinWithCode`). The community listener calls this too.
pub async fn join_create(
    host: &PanelHost,
    input: JoinInput,
    address: &str,
) -> Result<User, JoinFailure> {
    join(&Accounts::of(host), input, address).await
}

impl Invites {
    pub(super) fn open(file: PathBuf) -> Invites {
        let mut state = defaults();
        if let Some(Value::Object(stored)) = gp_store::atomic::read_json(&file).ok().flatten() {
            for (key, value) in stored {
                state.insert(key, value);
            }
        }
        Invites {
            file,
            serial: tokio::sync::Mutex::new(()),
            state: Mutex::new(state),
            misses: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Map<String, Value>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_misses(&self) -> MutexGuard<'_, HashMap<String, (u32, i64)>> {
        self.misses.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a code is being accepted right now.
    fn open_now(&self) -> bool {
        closed_because(&self.lock(), now_ms()).is_none()
    }

    fn status(&self, now: i64) -> Value {
        status_of(&self.lock(), now)
    }

    fn persist(&self, state: &Map<String, Value>) -> Result<(), String> {
        gp_store::atomic::write_json_atomic(&self.file, &Value::Object(state.clone()))
            .map_err(|err| err.to_string())
    }

    /// Node's `updateInvite`: the switch, a new code, the expiry and the sign-up limit. A rejected value stops the change before
    /// anything is saved, as Node does (the in-memory copy keeps any part already applied).
    async fn update(&self, body: &Map<String, Value>) -> Result<Value, String> {
        let _serial = self.serial.lock().await;
        let mut state = self.lock();
        let now = now_ms();
        if let Some(enabled) = body.get("enabled") {
            state.insert("enabled".into(), Value::Bool(truthy(Some(enabled))));
        }
        let regenerate = body.get("regenerate") == Some(&Value::Bool(true));
        let enabled_now = truthy(state.get("enabled"));
        let code_missing = state
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty();
        if regenerate || (enabled_now && code_missing) {
            state.insert("code".into(), json!(new_code()));
            state.insert("createdAt".into(), json!(now));
            state.insert("joins".into(), json!(0));
        }
        if let Some(days) = body.get("expiresInDays") {
            if days.is_null() || days.as_f64() == Some(0.0) {
                state.insert("expiresAt".into(), Value::Null);
            } else {
                let Some(days) = days
                    .as_f64()
                    .filter(|d| d.is_finite() && *d > 0.0 && *d <= 365.0)
                else {
                    return Err("Choose between 1 and 365 days, or no limit.".into());
                };
                state.insert("expiresAt".into(), number(now as f64 + days * DAY_MS));
            }
        }
        if let Some(max) = body.get("maxJoins") {
            if max.is_null() || max.as_f64() == Some(0.0) {
                state.insert("maxJoins".into(), Value::Null);
            } else {
                let Some(max) = whole(max).filter(|n| (1..=1000).contains(n)) else {
                    return Err(
                        "The number of sign-ups must be a whole number from 1 to 1000, or no limit."
                            .into(),
                    );
                };
                state.insert("maxJoins".into(), json!(max));
            }
        }
        self.persist(&state)?;
        Ok(status_of(&state, now_ms()))
    }

    /// Counts a wrong code from this address and from everyone.
    fn bump(&self, key: &str, now: i64) {
        let mut misses = self.lock_misses();
        let fresh = misses
            .get(key)
            .is_none_or(|(_, since)| now - since > WINDOW_MS);
        if fresh {
            misses.insert(key.to_string(), (1, now));
        } else if let Some(entry) = misses.get_mut(key) {
            entry.0 += 1;
        }
        if misses.len() > MAX_TRACKED {
            misses.retain(|_, entry| now - entry.1 <= WINDOW_MS);
        }
    }

    /// Seconds to wait before another try under one key, 0 when allowed.
    fn wait_for(&self, key: &str, max: u32, now: i64) -> u64 {
        let misses = self.lock_misses();
        match misses.get(key) {
            Some(&(count, since)) if count >= max => {
                let left = WINDOW_MS - (now - since);
                if left > 0 {
                    ((left + 999) / 1000) as u64
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    /// Node's `joinWait`: the longer of the address's wait and the total wait.
    fn join_wait(&self, address: &str, now: i64) -> u64 {
        let by_address = self.wait_for(&format!("ip:{address}"), MAX_PER_ADDRESS, now);
        let total = self.wait_for("all", MAX_ALL, now);
        by_address.max(total)
    }
}

/// The saved fields, with Node's defaults for any that are missing.
fn defaults() -> Map<String, Value> {
    let mut state = Map::new();
    state.insert("enabled".into(), Value::Bool(false));
    state.insert("code".into(), json!(""));
    state.insert("createdAt".into(), Value::Null);
    state.insert("expiresAt".into(), Value::Null);
    state.insert("maxJoins".into(), Value::Null);
    state.insert("joins".into(), json!(0));
    state
}

fn field(state: &Map<String, Value>, key: &str) -> Value {
    state.get(key).cloned().unwrap_or(Value::Null)
}

/// Node's `closedBecause`: `off`, `expired` or `full`, or `None` while the code is accepted.
fn closed_because(state: &Map<String, Value>, now: i64) -> Option<&'static str> {
    let code = state.get("code").and_then(Value::as_str).unwrap_or("");
    if !truthy(state.get("enabled")) || code.is_empty() {
        return Some("off");
    }
    if state
        .get("expiresAt")
        .and_then(Value::as_f64)
        .is_some_and(|at| now as f64 >= at)
    {
        return Some("expired");
    }
    let joins = state.get("joins").and_then(Value::as_f64).unwrap_or(0.0);
    if state
        .get("maxJoins")
        .and_then(Value::as_f64)
        .is_some_and(|max| joins >= max)
    {
        return Some("full");
    }
    None
}

/// Node's `inviteStatus`: what the owner sees.
fn status_of(state: &Map<String, Value>, now: i64) -> Value {
    let closed = closed_because(state, now);
    json!({
        "enabled": field(state, "enabled"),
        "code": field(state, "code"),
        "createdAt": field(state, "createdAt"),
        "expiresAt": field(state, "expiresAt"),
        "maxJoins": field(state, "maxJoins"),
        "joins": field(state, "joins"),
        "open": closed.is_none(),
        "closedBecause": closed,
    })
}

/// Node's `normaliseCode`: case, spaces and dashes don't matter.
fn normalise_code(value: &str) -> String {
    value
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        .collect()
}

/// Compares two codes in constant time, after normalising them. Empty codes never match.
fn same_code(given: &str, stored: &str) -> bool {
    let a = normalise_code(given);
    let b = normalise_code(stored);
    a.len() == b.len()
        && !a.is_empty()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// A new code: two groups of four characters, as Node makes them.
fn new_code() -> String {
    let group = || {
        random_bytes(4)
            .iter()
            .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
            .collect::<String>()
    };
    format!("{}-{}", group(), group())
}

/// A whole number, as JavaScript's `Number.isInteger` sees it.
fn whole(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.fract() == 0.0)
            .map(|f| f as i64)
    })
}

/// A number as JavaScript writes it: a whole one without a fraction.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn code_of(state: &Map<String, Value>) -> &str {
    state.get("code").and_then(Value::as_str).unwrap_or("")
}

/// Node's `joinWithCode`, under the same queue as the owner's changes.
async fn join(acc: &Accounts, input: JoinInput, address: &str) -> Result<User, JoinFailure> {
    let invites = &acc.invites;
    let _serial = invites.serial.lock().await;
    let now = now_ms();
    let wait = invites.join_wait(address, now);
    if wait > 0 {
        return Err(JoinFailure::new(
            429,
            Some("rate_limited"),
            format!(
                "Too many wrong codes. Try again in {} minute(s).",
                wait.div_ceil(60)
            ),
        ));
    }

    // A wrong code and a switched-off invite read the same, so someone without the code learns nothing about whether one exists.
    let (closed, matches) = {
        let state = invites.lock();
        (
            closed_because(&state, now),
            same_code(&input.code, code_of(&state)),
        )
    };
    if closed == Some("off") || !matches {
        invites.bump(&format!("ip:{address}"), now);
        invites.bump("all", now);
        return Err(JoinFailure::new(
            403,
            Some("bad_code"),
            "That code isn't right. Check it for typos (a code looks like ABCD-EFGH), or ask the owner for it again.",
        ));
    }
    if closed.is_some() {
        return Err(JoinFailure::new(
            403,
            Some("closed"),
            "That code isn't accepting new people any more. Ask the owner for a new one.",
        ));
    }

    let user = create_account(
        &acc.state,
        &input.username,
        &input.password,
        "guest",
        Value::Null,
    )
    .await
    .map_err(|message| JoinFailure::new(400, None, message))?;
    {
        let mut state = invites.lock();
        let joins = state.get("joins").and_then(Value::as_i64).unwrap_or(0) + 1;
        state.insert("joins".into(), json!(joins));
        invites
            .persist(&state)
            .map_err(|message| JoinFailure::new(400, None, message))?;
    }
    acc.state.audit.record(
        now_ms(),
        "users.joined",
        "info",
        &format!("{} joined with the community code.", user.username),
        Some(crate::audit::data(&[("username", user.username.as_str())])),
    );
    Ok(user)
}

async fn owner_status(State(acc): State<Arc<Accounts>>, caller: Caller) -> Response {
    match require_admin(&caller) {
        Ok(_) => json_response(200, &acc.invites.status(now_ms())),
        Err(refused) => refused,
    }
}

async fn owner_update(State(acc): State<Arc<Accounts>>, caller: Caller, body: Bytes) -> Response {
    let body = json_body(&body);
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => match acc.invites.update(&body).await {
            Ok(status) => json_response(200, &status),
            Err(message) => error_response(400, &message, None),
        },
    };
    finish_admin(
        &acc.state,
        &caller,
        "PUT",
        "/users/invite",
        "changed the community access code",
        res,
    )
}

async fn join_open_route(State(acc): State<Arc<Accounts>>) -> Response {
    let open = !acc.state.users_read().needs_setup() && acc.invites.open_now();
    json_response(200, &json!({ "open": open }))
}

async fn join_route(State(acc): State<Arc<Accounts>>, caller: Caller, body: Bytes) -> Response {
    if acc.state.users_read().needs_setup() {
        return error_response(409, "Setup has not been completed.", Some("setup_required"));
    }
    let body = json_body(&body);
    if !truthy(body.get("code")) || !truthy(body.get("username")) || !truthy(body.get("password")) {
        return error_response(
            400,
            "A code, a username and a password are all needed.",
            None,
        );
    }
    let input = JoinInput {
        code: js_string(body.get("code")),
        username: js_string(body.get("username")),
        password: password_text(&body),
    };
    match join(&acc, input, &caller.ip).await {
        Ok(user) => match issue_session(&acc.state, &user, &caller.facts(), "panel", now_ms()) {
            Ok((cookie, _)) => with_cookie(
                json_response(
                    200,
                    &json!({ "user": { "username": user.username, "role": user.role } }),
                ),
                &cookie,
            ),
            Err(err) => error_response(400, &err.to_string(), None),
        },
        Err(failure) => {
            let res = error_response(failure.status, &failure.message, failure.code);
            if failure.status == 429 {
                with_header(res, header::RETRY_AFTER, "60")
            } else {
                res
            }
        }
    }
}
