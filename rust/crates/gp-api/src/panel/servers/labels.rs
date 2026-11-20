//! `PUT /api/server/:serverName/tags` and `.../session`: the free labels the dashboard groups by, and the Session name it shows
//! (Node's `routes/api.js`). A label changes the stored record only; it does not rename the server inside the game.

use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use serde_json::{json, Value};

use super::{admin_and_server, poll_soon, ServersHost};
use crate::routes::{error_response, json_body, json_response, Caller};

const MAX_TAGS: usize = 10;
const MAX_TAG_CHARS: usize = 24;
const MAX_SESSION_CHARS: usize = 100;

/// A tag as Node's `TAG` pattern takes it: 1 to 24 letters, numbers, spaces, dots, dashes or underscores.
/// The letter and number tests are Unicode's general categories as Rust reads them, close to `\p{L}` and `\p{N}`.
pub fn valid_tag(tag: &str) -> bool {
    let len = tag.chars().count();
    (1..=MAX_TAG_CHARS).contains(&len)
        && tag
            .chars()
            .all(|c| c.is_alphabetic() || c.is_numeric() || matches!(c, ' ' | '.' | '_' | '-'))
}

/// The text trimmed, with each run of whitespace made one space (how Node writes a tag and a session label).
pub fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Node's tag rules: each item is text and valid, a repeat (ignoring case) is dropped, and at most ten are kept.
#[allow(clippy::result_large_err)]
pub fn tags_of(raw: &[Value]) -> Result<Vec<String>, Response> {
    let mut tags: Vec<String> = Vec::new();
    for item in raw {
        let Value::String(text) = item else {
            return Err(error_response(
                400,
                "Each tag must be text.",
                Some("bad_tag"),
            ));
        };
        let tag = collapse(text);
        if !valid_tag(&tag) {
            let shown: String = tag.chars().take(30).collect();
            let message = format!(
                "\"{shown}\" isn't a valid tag: use up to 24 letters, numbers, spaces, dots, dashes or underscores."
            );
            return Err(error_response(400, &message, Some("bad_tag")));
        }
        let seen: HashSet<String> = tags.iter().map(|t| t.to_lowercase()).collect();
        if !seen.contains(&tag.to_lowercase()) {
            tags.push(tag);
        }
    }
    if tags.len() > MAX_TAGS {
        return Err(error_response(
            400,
            "A server can have up to 10 tags.",
            Some("too_many_tags"),
        ));
    }
    Ok(tags)
}

/// `PUT /api/server/:serverName/tags`.
pub async fn set_tags(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(Value::Array(raw)) = json_body(&body).get("tags").cloned() else {
        return error_response(400, "tags must be a list.", None);
    };
    let tags = match tags_of(&raw) {
        Ok(tags) => tags,
        Err(refused) => return refused,
    };
    let stored = match host
        .panel
        .content
        .servers
        .update(&stored_name(&server, &name), json!({ "tags": tags }))
        .await
    {
        Ok(record) => record,
        Err(err) => return error_response(500, &err.to_string(), None),
    };
    poll_soon(&host);
    json_response(
        200,
        &json!({ "tags": stored.get("tags").cloned().unwrap_or(Value::Null) }),
    )
}

/// `PUT /api/server/:serverName/session`.
pub async fn set_session(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(Value::String(raw)) = json_body(&body).get("sessionLabel").cloned() else {
        return error_response(
            400,
            "sessionLabel must be text (blank for automatic).",
            Some("bad_session"),
        );
    };
    let label = collapse(&raw);
    if label.chars().count() > MAX_SESSION_CHARS {
        return error_response(
            400,
            "Keep it to 100 characters or fewer.",
            Some("bad_session"),
        );
    }
    let saved = host
        .panel
        .content
        .servers
        .update(
            &stored_name(&server, &name),
            json!({ "sessionLabel": label }),
        )
        .await;
    match saved {
        Ok(_) => {
            poll_soon(&host);
            json_response(200, &json!({ "sessionLabel": label }))
        }
        Err(err) => error_response(500, &err.to_string(), None),
    }
}

/// The name the record is stored under.
fn stored_name(server: &Value, fallback: &str) -> String {
    server
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(fallback)
        .to_string()
}
