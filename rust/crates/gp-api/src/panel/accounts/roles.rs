//! `/api/roles`: the role list and the making, changing and removing of roles, as Node's `routes/roles.js` and
//! `data/roleStore.js` do. Every route needs `roles.manage` after the operator gate. The three built-in roles can't be changed or
//! removed. The saved roles are kept in `roles.json` with Node's schema, and each write is checked against what the actor holds.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use axum::routing::{get, put};
use axum::Router;
use serde_json::{json, Map, Value};

use super::{random_hex, Accounts};
use crate::access::{RoleBook, PERMISSIONS};
use crate::identity::{now_ms, Identity};
use crate::routes::{error_response, finish_admin, json_body, json_response, Caller};
use crate::state::AppState;

/// How many of the first permissions the built-in moderator holds.
const MODERATOR_COUNT: usize = 11;
/// The most patterns one command scope can hold.
const MAX_PATTERNS: usize = 50;
/// The most a role can be given per pattern, in UTF-16 units, as Node counts them.
const MAX_PATTERN_LEN: usize = 64;
/// The largest id the store makes before it gives up on finding a free one.
const ID_TRIES: usize = 100;

/// Serialises the writes to `roles.json` (Node's write queue).
static WRITES: Mutex<()> = Mutex::new(());

pub(super) fn routes() -> Router<Arc<Accounts>> {
    Router::new()
        .route("/api/roles", get(list).post(create))
        .route("/api/roles/{id}", put(update).delete(remove))
}

/// A command scope: `all` (no restriction), `allow` or `deny`, with its patterns.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    mode: String,
    patterns: Vec<String>,
}

impl Scope {
    fn all() -> Scope {
        Scope {
            mode: "all".into(),
            patterns: Vec::new(),
        }
    }

    fn json(&self) -> Value {
        json!({ "mode": self.mode, "patterns": self.patterns })
    }
}

/// One role, built-in or saved.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Role {
    id: String,
    name: String,
    locked: bool,
    permissions: Vec<String>,
    scope: Scope,
}

/// A refusal: the status, Node's `code` when it sends one, and the message.
#[derive(Debug)]
struct RoleError {
    status: u16,
    code: Option<&'static str>,
    message: String,
}

impl RoleError {
    fn new(status: u16, code: Option<&'static str>, message: impl Into<String>) -> RoleError {
        RoleError {
            status,
            code,
            message: message.into(),
        }
    }

    fn bad(message: &str) -> RoleError {
        RoleError::new(400, Some("bad_role"), message)
    }

    fn plain(message: impl Into<String>) -> RoleError {
        RoleError::new(400, None, message)
    }

    fn respond(self) -> Response {
        error_response(self.status, &self.message, self.code)
    }
}

fn no_role() -> RoleError {
    RoleError::new(404, Some("no_role"), "That role doesn't exist.")
}

fn escalation() -> RoleError {
    RoleError::new(
        403,
        Some("role_escalation"),
        "You can't give a role permissions you don't have yourself.",
    )
}

fn roles_path(acc: &Accounts) -> PathBuf {
    acc.state.dirs.data_dir.join("roles.json")
}

fn lock_writes() -> MutexGuard<'static, ()> {
    WRITES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The three built-in roles, as Node's `BUILT_IN` lists them.
fn built_ins() -> Vec<Role> {
    let every: Vec<String> = PERMISSIONS.iter().map(|p| (*p).to_string()).collect();
    vec![
        Role {
            id: "admin".into(),
            name: "Administrator".into(),
            locked: true,
            permissions: every.clone(),
            scope: Scope::all(),
        },
        Role {
            id: "moderator".into(),
            name: "Moderator".into(),
            locked: true,
            permissions: every[..MODERATOR_COUNT].to_vec(),
            scope: Scope::all(),
        },
        Role {
            id: "guest".into(),
            name: "Viewer".into(),
            locked: true,
            permissions: Vec::new(),
            scope: Scope::all(),
        },
    ]
}

/// Every role: the built-ins, then the saved ones. A saved role that is not valid is left out, as Node's store does.
fn load_all(path: &Path) -> Result<Vec<Role>, RoleError> {
    let stored = gp_store::atomic::read_json_strict(path)
        .map_err(|_| RoleError::new(500, None, "roles.json could not be read"))?;
    let entries = stored
        .as_ref()
        .and_then(|doc| doc.get("roles"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut all = built_ins();
    for raw in &entries {
        match read_saved(raw, &all) {
            Ok(role) => all.push(role),
            Err(err) => tracing::warn!("a saved role was skipped: {}", err.message),
        }
    }
    Ok(all)
}

/// Node's `readCustomRole`: one saved role, checked the same way a new one is.
fn read_saved(raw: &Value, all: &[Role]) -> Result<Role, RoleError> {
    let id = raw
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| custom_id_ok(id))
        .ok_or_else(|| RoleError::bad("Saved role has a bad id."))?;
    if all.iter().any(|r| r.id == id) {
        return Err(RoleError::bad("Saved role id appears twice."));
    }
    let fields = clean_fields(raw, all)?;
    Ok(Role {
        id: id.to_string(),
        name: fields.name,
        locked: false,
        permissions: fields.permissions,
        scope: fields.scope,
    })
}

/// Writes the saved roles (not the built-ins) with Node's schema.
fn save(path: &Path, all: &[Role]) -> Result<(), RoleError> {
    let roles: Vec<Value> = all
        .iter()
        .filter(|r| !r.locked)
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "permissions": r.permissions,
                "commandScope": r.scope.json(),
            })
        })
        .collect();
    gp_store::atomic::write_json_atomic(path, &json!({ "schemaVersion": 1, "roles": roles }))
        .map_err(|err| RoleError::plain(err.to_string()))
}

fn custom_id_ok(id: &str) -> bool {
    id.strip_prefix("r-").is_some_and(|hex| {
        hex.len() == 8 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn has_control(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
}

/// The checked name, permissions and scope of a role.
struct Fields {
    name: String,
    permissions: Vec<String>,
    scope: Scope,
}

/// Node's `cleanFields`: the three editable fields, each checked in turn, with Node's messages.
fn clean_fields(input: &Value, others: &[Role]) -> Result<Fields, RoleError> {
    let Some(obj) = input.as_object() else {
        return Err(RoleError::bad(
            "A role needs a name and a list of permissions.",
        ));
    };
    Ok(Fields {
        name: clean_name(obj.get("name"), others)?,
        permissions: clean_permissions(obj.get("permissions"))?,
        scope: clean_scope(obj.get("commandScope"))?,
    })
}

fn clean_name(value: Option<&Value>, others: &[Role]) -> Result<String, RoleError> {
    let Some(text) = value.and_then(Value::as_str) else {
        return Err(RoleError::bad("A role needs a name."));
    };
    let trimmed = text.trim();
    if !(1..=40).contains(&trimmed.encode_utf16().count()) {
        return Err(RoleError::bad("A role name is 1 to 40 characters."));
    }
    if has_control(trimmed) {
        return Err(RoleError::bad(
            "A role name can't contain control characters.",
        ));
    }
    let lowered = trimmed.to_lowercase();
    if others.iter().any(|r| r.name.to_lowercase() == lowered) {
        return Err(RoleError::bad(&format!(
            "There is already a role called \"{trimmed}\"."
        )));
    }
    Ok(trimmed.to_string())
}

fn clean_permissions(value: Option<&Value>) -> Result<Vec<String>, RoleError> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Err(RoleError::bad("Permissions must be a list."));
    };
    let mut out: Vec<String> = Vec::new();
    for item in list {
        match item.as_str().filter(|p| PERMISSIONS.contains(p)) {
            Some(name) => {
                if !out.iter().any(|kept| kept == name) {
                    out.push(name.to_string());
                }
            }
            None => {
                let shown = match item.as_str() {
                    Some(text) => format!("\"{}\"", text.chars().take(64).collect::<String>()),
                    None => "(not a name)".to_string(),
                };
                return Err(RoleError::bad(&format!("Unknown permission: {shown}.")));
            }
        }
    }
    Ok(out)
}

/// Node's `cleanScope`. An absent scope is no restriction; a present one must be a well-formed object.
fn clean_scope(value: Option<&Value>) -> Result<Scope, RoleError> {
    let Some(value) = value else {
        return Ok(Scope::all());
    };
    let Some(obj) = value.as_object() else {
        return Err(RoleError::bad("The command scope must be an object."));
    };
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "all" | "allow" | "deny"));
    let Some(mode) = mode else {
        return Err(RoleError::bad(
            "The command scope mode must be \"all\", \"allow\" or \"deny\".",
        ));
    };
    let Some(list) = obj
        .get("patterns")
        .and_then(Value::as_array)
        .filter(|l| l.len() <= MAX_PATTERNS)
    else {
        return Err(RoleError::bad(&format!(
            "A command scope can have at most {MAX_PATTERNS} patterns."
        )));
    };
    let mut patterns = Vec::with_capacity(list.len());
    for item in list {
        match item.as_str() {
            Some(text)
                if (1..=MAX_PATTERN_LEN).contains(&text.encode_utf16().count())
                    && !has_control(text) =>
            {
                patterns.push(text.to_string());
            }
            _ => {
                return Err(RoleError::bad(
                    "Each command pattern is 1 to 64 characters with no control characters.",
                ))
            }
        }
    }
    Ok(Scope {
        mode: mode.to_string(),
        patterns,
    })
}

/// Node's `sameScope`: a sent scope matches when its mode and patterns are the same.
fn same_scope(sent: &Value, current: &Scope) -> bool {
    let Some(obj) = sent.as_object() else {
        return false;
    };
    if obj.get("mode").and_then(Value::as_str) != Some(current.mode.as_str()) {
        return false;
    }
    let Some(list) = obj.get("patterns").and_then(Value::as_array) else {
        return false;
    };
    list.len() == current.patterns.len()
        && list
            .iter()
            .zip(&current.patterns)
            .all(|(sent, mine)| sent.as_str() == Some(mine.as_str()))
}

/// Node's `actorHolds`: a role may only be given, changed or removed by someone who holds all of it. Admin holds everything.
fn holds(all: &[Role], actor: &Identity, names: &[Option<&str>]) -> bool {
    if actor.role == "admin" {
        return true;
    }
    let held: &[String] = find(all, &actor.role).map_or(&[], |r| r.permissions.as_slice());
    names
        .iter()
        .all(|name| name.is_some_and(|n| held.iter().any(|h| h == n)))
}

/// Node's `scopeChangeAllowed`: only admin may move a scope away from where it is.
fn scope_change_allowed(actor: &Identity, sent: Option<&Value>, current: &Scope) -> bool {
    match sent {
        None => true,
        Some(_) if actor.role == "admin" => true,
        Some(sent) => same_scope(sent, current),
    }
}

fn strs(list: &[Value]) -> Vec<Option<&str>> {
    list.iter().map(Value::as_str).collect()
}

fn strs_of(list: &[String]) -> Vec<Option<&str>> {
    list.iter().map(|s| Some(s.as_str())).collect()
}

fn find<'a>(all: &'a [Role], id: &str) -> Option<&'a Role> {
    all.iter().find(|r| r.id == id)
}

/// A fresh `r-` id that no role has.
fn fresh_id(all: &[Role]) -> Result<String, RoleError> {
    for _ in 0..ID_TRIES {
        let id = format!("r-{}", random_hex(4));
        if !all.iter().any(|r| r.id == id) {
            return Ok(id);
        }
    }
    Err(RoleError::new(500, None, "couldn't make a new role id"))
}

/// The role as the panel sends it (Node's `copy`).
fn role_json(role: &Role) -> Value {
    json!({
        "id": role.id,
        "name": role.name,
        "locked": role.locked,
        "permissions": role.permissions,
        "commandScope": role.scope.json(),
    })
}

/// Node's `PERMISSION_GROUPS`.
fn groups() -> Value {
    json!({
        "control": ["server.control", "server.console", "server.update", "server.options", "schedules.manage"],
        "backups": ["server.backup", "backup.restore", "backup.delete", "backup.settings"],
        "monitoring": ["server.logs", "server.players", "activity.view", "schedules.view", "metrics.view"],
        "players": ["players.kick", "players.ban"],
        "files": ["files.view", "files.edit", "files.delete"],
        "mods": ["mods.manage"],
        "admin": ["servers.migrate", "roles.manage"],
    })
}

/// Node's `PRESETS` in `commandScope.js`: the starting scopes an admin can pick.
fn presets() -> Value {
    let read_only = [
        "list",
        "status",
        "help",
        "players",
        "info",
        "listplayers",
        "say",
    ];
    let moderation: Vec<&str> = read_only
        .iter()
        .copied()
        .chain([
            "kick*",
            "ban*",
            "unban*",
            "mute*",
            "broadcast",
            "tell",
            "whisper",
        ])
        .collect();
    json!([
        { "id": "read-only", "label": "Read only", "mode": "allow", "patterns": read_only },
        { "id": "moderation", "label": "Moderation", "mode": "allow", "patterns": moderation },
        {
            "id": "no-destructive",
            "label": "No destructive commands",
            "mode": "deny",
            "patterns": ["stop", "shutdown", "quit", "exit", "saveandexit", "op", "deop", "whitelist", "wipe*", "destroy*"],
        },
    ])
}

/// Node's `operatesSomewhere`: the role grants something, or a per-server role does (never the `admin` entry).
fn operates_somewhere(book: &RoleBook, identity: &Identity) -> bool {
    if !book.permission_names(&identity.role).is_empty() {
        return true;
    }
    identity
        .server_roles
        .iter()
        .flatten()
        .any(|(_, role)| role != "admin" && !book.permission_names(role).is_empty())
}

/// Node's `requireOperator` and `requirePermission("roles.manage")`, with no server in the way.
fn gate(state: &AppState, caller: &Caller) -> Result<Identity, Response> {
    let identity = caller
        .identity
        .clone()
        .ok_or_else(|| error_response(401, "Sign in required.", Some("unauthenticated")))?;
    let book = state.roles();
    if !operates_somewhere(&book, &identity) || !book.can(&identity.role, "roles.manage") {
        return Err(error_response(
            403,
            "You don't have access to that.",
            Some("forbidden"),
        ));
    }
    Ok(identity)
}

fn audit(acc: &Accounts, kind: &str, message: &str) {
    acc.state
        .audit
        .record(now_ms(), kind, "info", message, None);
}

async fn list(State(acc): State<Arc<Accounts>>, caller: Caller) -> Response {
    if let Err(refused) = gate(&acc.state, &caller) {
        return refused;
    }
    let all = match load_all(&roles_path(&acc)) {
        Ok(all) => all,
        Err(err) => return err.respond(),
    };
    let users = acc.state.users_read();
    let roles: Vec<Value> = all
        .iter()
        .map(|role| {
            let mut row = role_json(role);
            row["users"] = json!(users.count_with_role(&role.id));
            row
        })
        .collect();
    json_response(
        200,
        &json!({
            "roles": roles,
            "permissions": PERMISSIONS,
            "groups": groups(),
            "commandPresets": presets(),
        }),
    )
}

async fn create(State(acc): State<Arc<Accounts>>, caller: Caller, body: Bytes) -> Response {
    let body = json_body(&body);
    let res = match gate(&acc.state, &caller) {
        Err(refused) => refused,
        Ok(identity) => match create_role(&acc, &identity, &body) {
            Ok(role) => json_response(200, &role_json(&role)),
            Err(err) => err.respond(),
        },
    };
    finish_admin(&acc.state, &caller, "POST", "/roles", "POST /roles", res)
}

fn create_role(
    acc: &Accounts,
    identity: &Identity,
    body: &Map<String, Value>,
) -> Result<Role, RoleError> {
    let path = roles_path(acc);
    let _writes = lock_writes();
    let mut all = load_all(&path)?;
    let permissions = body.get("permissions");
    if let Some(list) = permissions.and_then(Value::as_array) {
        if !holds(&all, identity, &strs(list)) {
            return Err(escalation());
        }
    }
    if !scope_change_allowed(identity, body.get("commandScope"), &Scope::all()) {
        return Err(escalation());
    }
    let mut input = Map::new();
    input.insert(
        "name".into(),
        body.get("name").cloned().unwrap_or(Value::Null),
    );
    input.insert(
        "permissions".into(),
        permissions.cloned().unwrap_or(Value::Null),
    );
    if let Some(scope) = body.get("commandScope") {
        input.insert("commandScope".into(), scope.clone());
    }
    let fields = clean_fields(&Value::Object(input), &all)?;
    let role = Role {
        id: fresh_id(&all)?,
        name: fields.name,
        locked: false,
        permissions: fields.permissions,
        scope: fields.scope,
    };
    all.push(role.clone());
    save(&path, &all)?;
    audit(
        acc,
        "role.created",
        &format!("{} created the role \"{}\".", identity.username, role.name),
    );
    Ok(role)
}

async fn update(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    UrlPath(id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let body = json_body(&body);
    let res = match gate(&acc.state, &caller) {
        Err(refused) => refused,
        Ok(identity) => match update_role(&acc, &identity, &id, &body) {
            Ok(role) => json_response(200, &role_json(&role)),
            Err(err) => err.respond(),
        },
    };
    finish_admin(
        &acc.state,
        &caller,
        "PUT",
        "/roles/:id",
        "PUT /roles/:id",
        res,
    )
}

fn update_role(
    acc: &Accounts,
    identity: &Identity,
    id: &str,
    body: &Map<String, Value>,
) -> Result<Role, RoleError> {
    let path = roles_path(acc);
    let _writes = lock_writes();
    let mut all = load_all(&path)?;
    let current = find(&all, id).cloned().ok_or_else(no_role)?;

    // Only the three editable fields are passed on, so nothing else in the body reaches the store.
    let mut patch = Map::new();
    for key in ["name", "permissions", "commandScope"] {
        if let Some(value) = body.get(key) {
            patch.insert(key.to_string(), value.clone());
        }
    }
    if !holds(&all, identity, &strs_of(&current.permissions)) {
        return Err(escalation());
    }
    if let Some(list) = patch.get("permissions").and_then(Value::as_array) {
        if !holds(&all, identity, &strs(list)) {
            return Err(escalation());
        }
    }
    if !scope_change_allowed(identity, patch.get("commandScope"), &current.scope) {
        return Err(escalation());
    }
    if current.locked {
        return Err(RoleError::new(
            409,
            Some("role_locked"),
            "The built-in roles can't be changed.",
        ));
    }

    let others: Vec<Role> = all.iter().filter(|r| r.id != id).cloned().collect();
    let input = json!({
        "name": patch.get("name").cloned().unwrap_or_else(|| json!(current.name)),
        "permissions": patch.get("permissions").cloned().unwrap_or_else(|| json!(current.permissions)),
        "commandScope": patch.get("commandScope").cloned().unwrap_or_else(|| current.scope.json()),
    });
    let fields = clean_fields(&input, &others)?;
    let updated = Role {
        id: id.to_string(),
        name: fields.name,
        locked: false,
        permissions: fields.permissions,
        scope: fields.scope,
    };
    let index = all.iter().position(|r| r.id == id).ok_or_else(no_role)?;
    all[index] = updated.clone();
    save(&path, &all)?;
    audit(
        acc,
        "role.updated",
        &format!(
            "{} changed the role \"{}\".",
            identity.username, updated.name
        ),
    );
    Ok(updated)
}

async fn remove(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let res = match gate(&acc.state, &caller) {
        Err(refused) => refused,
        Ok(identity) => match remove_role(&acc, &identity, &id) {
            Ok(()) => json_response(200, &json!({ "success": true })),
            Err(err) => err.respond(),
        },
    };
    finish_admin(
        &acc.state,
        &caller,
        "DELETE",
        "/roles/:id",
        "DELETE /roles/:id",
        res,
    )
}

fn remove_role(acc: &Accounts, identity: &Identity, id: &str) -> Result<(), RoleError> {
    let path = roles_path(acc);
    let _writes = lock_writes();
    let mut all = load_all(&path)?;
    let current = find(&all, id).cloned().ok_or_else(no_role)?;
    // Removing a role takes away what it gives, so the actor must hold all of it.
    if !holds(&all, identity, &strs_of(&current.permissions)) {
        return Err(escalation());
    }
    if current.locked {
        return Err(RoleError::new(
            409,
            Some("role_locked"),
            "The built-in roles can't be removed.",
        ));
    }
    let holders = acc.state.users_read().count_with_role(id);
    if holders != 0 {
        return Err(RoleError::new(
            409,
            Some("role_in_use"),
            "Users still hold this role. Move them to another role first.",
        ));
    }
    all.retain(|r| r.id != id);
    save(&path, &all)?;
    audit(
        acc,
        "role.deleted",
        &format!(
            "{} deleted the role \"{}\".",
            identity.username, current.name
        ),
    );
    Ok(())
}
