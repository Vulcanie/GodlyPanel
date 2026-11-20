//! The server console: `rcon` on `POST /api/control/:serverName/rcon`, and the command scope a role's console commands are checked
//! against (Node's `services/commandScope.js`, used by `routes/control.js`). Everything here fails closed: a missing account,
//! an unknown role, or anything that is not clearly a command is refused.

use gp_process::activity::{Activity, ActivityEvent, Level};
use serde_json::{json, Map, Value};

use super::control::entry_of;
use super::ServersHost;
use crate::identity::Identity;
use crate::ops_routes::adapters::activity_listener;
use crate::panel::players::role_for;
use crate::routes::{error_response, json_response};

const REFUSED_REQUIRED: &str = "A command is required.";
const REFUSED_CHAINED: &str =
    "That command can't be sent here: one command at a time, no chaining.";
const REFUSED_SCOPE: &str = "Your role isn't allowed to run that command.";

/// A first word longer than this can't match a sensible pattern.
const MAX_TOKEN: usize = 256;

/// The first word of a command, lower-cased: trimmed, one leading "/" taken off, cut at the first whitespace.
pub fn first_token(command: &str) -> String {
    let text = command.trim();
    let text = text.strip_prefix('/').unwrap_or(text);
    text.split_whitespace().next().unwrap_or("").to_lowercase()
}

/// Glob match, ignoring case. Only `*` is special; a plain walk, so no pattern can make it slow.
pub fn matches_pattern(pattern: &str, token: &str) -> bool {
    if token.chars().count() > MAX_TOKEN {
        return false;
    }
    let mut p: Vec<char> = Vec::new();
    for c in pattern.to_lowercase().chars() {
        if c == '*' && p.last() == Some(&'*') {
            continue;
        }
        p.push(c);
    }
    let t: Vec<char> = token.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(at) = star {
            pi = at + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A role's command scope: `all`, `allow` (only the named commands) or `deny` (all but the named ones).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub mode: String,
    pub patterns: Vec<String>,
}

impl Scope {
    fn all() -> Scope {
        Scope {
            mode: "all".into(),
            patterns: Vec::new(),
        }
    }
}

/// The scope of a role. The built-in roles are `all`; a custom role takes its scope from `roles.json`, and one that is not
/// there, or has a scope that is not clearly valid, is refused (`None`).
fn scope_of(host: &ServersHost, role: &str) -> Option<Scope> {
    if matches!(role, "admin" | "moderator" | "guest") {
        return Some(Scope::all());
    }
    let file = gp_store::atomic::read_json(&host.panel.state.dirs.data_dir.join("roles.json"))
        .ok()
        .flatten()?;
    let list = file
        .get("roles")
        .and_then(Value::as_array)
        .or_else(|| file.as_array())?;
    let entry = list
        .iter()
        .find(|r| r.get("id").and_then(Value::as_str) == Some(role))?;
    let scope = entry.get("commandScope")?;
    let mode = scope.get("mode").and_then(Value::as_str)?;
    if !matches!(mode, "all" | "allow" | "deny") {
        return None;
    }
    let patterns = scope
        .get("patterns")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|p| p.as_str().map(str::to_string))
        .collect();
    Some(Scope {
        mode: mode.to_string(),
        patterns,
    })
}

/// Node's `checkCommand`: `Ok(())` when the account may send the command to the server's console, else the reason to show.
pub fn check_command(
    host: &ServersHost,
    identity: &Identity,
    server: &str,
    command: &str,
) -> Result<(), &'static str> {
    if command.trim().is_empty() {
        return Err(REFUSED_REQUIRED);
    }
    let role = role_for(identity, server);
    let scope = scope_of(host, role).ok_or(REFUSED_SCOPE)?;
    if scope.mode == "all" {
        return Ok(());
    }
    if scope.mode != "allow" && scope.mode != "deny" {
        return Err(REFUSED_SCOPE);
    }
    let chained = command
        .chars()
        .any(|c| (c as u32) <= 0x1f || c == '\u{7f}' || c == ';' || c == '|')
        || command.contains("&&");
    if chained {
        return Err(REFUSED_CHAINED);
    }
    let token = first_token(command);
    if token.is_empty() {
        return Err(REFUSED_REQUIRED);
    }
    if token.starts_with('/') {
        return Err(REFUSED_SCOPE);
    }
    let named = scope.patterns.iter().any(|p| matches_pattern(p, &token));
    match (scope.mode.as_str(), named) {
        ("allow", true) | ("deny", false) => Ok(()),
        _ => Err(REFUSED_SCOPE),
    }
}

/// Writes one event to the activity log (Node's `logActivity`).
fn log(host: &ServersHost, kind: &str, server: &str, message: String, data: Option<Value>) {
    let path = host
        .panel
        .state
        .dirs
        .data_dir
        .join("state")
        .join("activity.jsonl");
    Activity::new(path, Some(activity_listener(host.panel.process.clone()))).log(ActivityEvent {
        kind: kind.to_string(),
        server: Some(server.to_string()),
        level: Level::Info,
        message,
        data,
    });
}

/// `POST /api/control/:serverName/rcon`: one console command, answered with the server's reply. A command the role's scope
/// does not allow is refused and logged, without the command itself (only its first word, cleaned of quotes).
pub async fn rcon(
    host: &ServersHost,
    identity: &Identity,
    name: &str,
    body: &Map<String, Value>,
) -> axum::response::Response {
    let command = match body.get("command") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
        _ => return error_response(400, REFUSED_REQUIRED, None),
    };
    if let Err(reason) = check_command(host, identity, name, &command) {
        let word: String = first_token(&command)
            .chars()
            .filter(|c| *c != '"' && (*c as u32) > 0x1f && *c as u32 != 0x7f)
            .take(32)
            .collect();
        log(
            host,
            "console.denied",
            name,
            format!(
                "{} was blocked from running \"{word}\" on {name}.",
                identity.username
            ),
            Some(json!({ "user": identity.username })),
        );
        return error_response(403, reason, Some("command_denied"));
    }
    let engine = host.panel.process.engine.clone();
    let entry = match entry_of(&engine, name) {
        Ok(entry) => entry,
        Err(refused) => return refused,
    };
    match engine.send_rcon_command(&entry, &command).await {
        Ok(response) => json_response(200, &json!({ "success": true, "response": response })),
        Err(err) => error_response(500, &err.message, None),
    }
}
