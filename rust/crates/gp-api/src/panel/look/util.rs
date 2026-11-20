//! Helpers the look area shares: the text JavaScript makes of a JSON value, the game type key, ids and passwords, and the
//! activity and audit lines a change writes.

use std::path::{Path, PathBuf};

use axum::response::Response;
use gp_process::activity::{ActivityEvent, Level};
use serde_json::{json, Value};

use super::LookHost;
use crate::audit::one_line;
use crate::identity::now_ms;
use crate::routes::{error_response, Caller};

/// `String(value)` as JavaScript makes it: a missing value is `"undefined"`, null is `"null"`, an array joins its items.
pub fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(v) => js_text_of(v),
    }
}

/// `String(value ?? "")`: a missing value or null is the empty text.
pub fn js_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_text_of(v),
    }
}

fn js_text_of(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_text_of(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// A game type as it is used in file names and URLs (`safeTypeKey`): lower case, trimmed, narrowed hard. None when unusable.
pub fn safe_type_key(raw: &str) -> Option<String> {
    let key = raw.to_lowercase().trim().to_string();
    let mut chars = key.chars();
    let first = chars.next()?;
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return None;
    }
    let rest: Vec<char> = chars.collect();
    if rest.len() > 39 {
        return None;
    }
    let ok = rest
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    ok.then_some(key)
}

/// Between `min` and `max` ASCII digits, nothing else.
pub fn is_digits(text: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

/// A random version 4 UUID, as `crypto.randomUUID` gives.
pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    // A failed system random source leaves zeros; the id is then still unique per run only by the clock, which is no worse
    // than a missing file.
    if getrandom::getrandom(&mut b).is_err() {
        b[..8].copy_from_slice(&now_ms().to_be_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_be_bytes([b[4], b[5]]),
        u16::from_be_bytes([b[6], b[7]]),
        u16::from_be_bytes([b[8], b[9]]),
        u64::from_be_bytes([0, 0, b[10], b[11], b[12], b[13], b[14], b[15]]),
    )
}

/// A per-server RCON password: 12 random bytes in base64url, no padding (Node's `randomBytes(12).toString("base64url")`).
pub fn random_password() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut b = [0u8; 12];
    if getrandom::getrandom(&mut b).is_err() {
        b = [0x5a; 12];
    }
    let mut out = String::with_capacity(16);
    for chunk in b.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..=chunk.len() {
            let index = ((n >> (18 - 6 * i)) & 0x3f) as usize;
            out.push(char::from(ALPHABET[index]));
        }
    }
    out
}

/// Node's `path.resolve` for a folder: absolute, with `.` and `..` worked out and no trailing separator. A relative text is
/// returned as it was, as the Node folder check does.
pub fn resolve_path(raw: &str) -> String {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return raw.to_string();
    }
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// Strips the `/api` prefix from a request path, as the audit line names a route.
pub fn without_api(path: &str) -> String {
    match path.strip_prefix("/api") {
        Some(rest) if rest.starts_with('/') => rest.to_string(),
        _ => path.to_string(),
    }
}

/// Writes one event to the activity log (Node's `logActivity`). Failures are logged by the log, never raised.
pub fn log_activity(
    look: &LookHost,
    kind: &str,
    server: Option<&str>,
    message: String,
    data: Option<Value>,
) {
    look.activity.log(ActivityEvent {
        kind: kind.to_string(),
        server: server.map(str::to_string),
        level: Level::Info,
        message,
        data,
    });
}

/// Records a change made by a signed-in person, once the answer is known (Node's `auditActions` for the look routes).
///
/// A refusal by the role gate of a route group (`group`) is named by the request path, as Node does when no route matched;
/// any other answer is named by the route pattern, with the server's name in place of `:serverName`.
pub fn audited(
    look: &LookHost,
    caller: &Caller,
    method: &str,
    pattern: &str,
    server: Option<&str>,
    group: bool,
    res: Response,
) -> Response {
    let Some(who) = caller.identity.as_ref() else {
        return res;
    };
    let status = res.status().as_u16();
    if (400..500).contains(&status) && status != 403 {
        return res;
    }
    let refused = status == 403;
    let failed = status >= 500;
    let named_server = if refused {
        None
    } else {
        server.map(|s| one_line(s, 60))
    };
    let route = if refused && group {
        one_line(&without_api(&caller.path), 80)
    } else {
        pattern.to_string()
    };
    let what_route = match named_server.as_deref() {
        Some(name) => route.replace(":serverName", name),
        None => route.replace(":serverName", "?"),
    };
    let suffix = if refused {
        " (refused)".to_string()
    } else if failed {
        format!(" (failed, {status})")
    } else {
        String::new()
    };
    let level = if failed {
        Level::Error
    } else if refused {
        Level::Warn
    } else {
        Level::Info
    };
    let message = format!(
        "{} ({}): {method} {what_route}{suffix}",
        who.username, who.role
    );
    let data = json!({
        "user": who.username,
        "role": who.role,
        "method": method,
        "route": route,
        "status": status,
        "ip": caller.ip,
    });
    look.activity.log(ActivityEvent {
        kind: "admin.action".into(),
        server: named_server,
        level,
        message,
        data: Some(data),
    });
    res
}

/// A plain error answer, for the look routes' error bodies.
pub fn fail(status: u16, message: &str) -> Response {
    error_response(status, message, None)
}
