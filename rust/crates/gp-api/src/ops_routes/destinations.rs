//! The off-machine backup destination routes under `/api/settings/backup-destinations` (ADR-014, note section 7), ported from
//! `src/server/routes/settings.js`. Admin only, as the `/api/settings` mount is in Node. The saves and removals are audited as
//! Node's audit trail words them; the test, retry and check routes are not audited (Node leaves them out).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::Router;
use chrono::Utc;
use gp_backup::destinations::{DestinationDraft, S3Draft, TestTarget};
use gp_backup::types::BackupError;
use serde_json::{json, Map, Value};

use super::backups::backup_error;
use super::host::OpsHost;
use crate::routes::{
    finish_admin, js_string, json_body, json_response, require_admin, truthy, Caller,
};

const BASE: &str = "/settings/backup-destinations";

/// The destination routes, merged in when the daemon owns ops.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route("/api/settings/backup-destinations", get(list).post(create))
        .route("/api/settings/backup-destinations/test", post(test))
        .route("/api/settings/backup-destinations/retry", post(retry))
        .route("/api/settings/backup-destinations/check", post(check))
        .route(
            "/api/settings/backup-destinations/{id}",
            put(save_one).delete(remove),
        )
        .with_state(host)
}

/// A JSON body as an object; anything else is an empty one, as Node's `req.body ?? {}` reads it.
fn body_of(bytes: &Bytes) -> Value {
    Value::Object(json_body(bytes))
}

/// A string field the way Node reads `input.x ?? fallback`: a missing or null field is `None`.
fn text_of(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(v) => Some(js_string(Some(v))),
    }
}

/// A whole number as JavaScript's `Number.isInteger` sees it.
fn whole(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() < 1e15)
            .map(|f| f as i64)
    })
}

/// A keep-count style field: missing keeps the saved value, null clears it, anything else must be a whole number.
fn number_field(input: &Value, key: &str, min: i64) -> Result<Option<Option<i64>>, BackupError> {
    match input.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(value) => match whole(value) {
            Some(n) => Ok(Some(Some(n))),
            None => {
                let at_least = if min > 0 {
                    format!(" of at least {min}")
                } else {
                    String::new()
                };
                Err(BackupError::bad(
                    "bad_number",
                    format!("{key} must be a whole number{at_least} or blank."),
                ))
            }
        },
    }
}

/// The draft a form or API body describes. Missing fields keep what is saved (the build step decides); the number and
/// type checks Node makes on the same values are made here.
pub fn draft_from(input: &Value) -> Result<DestinationDraft, BackupError> {
    let folder = input.get("folder").filter(|v| v.is_object());
    let s3 = input.get("s3").filter(|v| v.is_object()).map(|s| S3Draft {
        endpoint: text_of(s.get("endpoint")),
        region: text_of(s.get("region")),
        bucket: text_of(s.get("bucket")),
        prefix: text_of(s.get("prefix")),
        path_style: s.get("pathStyle").and_then(Value::as_bool),
        access_key_id: text_of(s.get("accessKeyId")),
        secret_access_key: text_of(s.get("secretAccessKey")),
    });
    Ok(DestinationDraft {
        id: text_of(input.get("id")),
        kind: text_of(input.get("type")),
        name: text_of(input.get("name")),
        enabled: input.get("enabled").and_then(Value::as_bool),
        keep_count: number_field(input, "keepCount", 1)?,
        keep_days: number_field(input, "keepDays", 0)?,
        include_existing: truthy(input.get("includeExisting")),
        folder_path: text_of(folder.and_then(|f| f.get("path"))),
        s3,
    })
}

/// What a test checks: a saved destination when the body is only its `id`, otherwise the draft the body describes.
fn test_target(input: &Value) -> Result<TestTarget, BackupError> {
    let saved_id = input
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    match saved_id {
        Some(id) if input.as_object().is_some_and(|o| o.len() == 1) => {
            Ok(TestTarget::Saved(id.to_string()))
        }
        _ => Ok(TestTarget::Draft(draft_from(input)?)),
    }
}

/// Node's audit wording for a name: control characters become spaces, the ends are trimmed, and it is cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.trim().chars().take(max).collect()
}

/// Runs an admin change: the refusal for a non-admin, or the change, then the audit line for it (Node's `auditActions`).
fn admin_change(
    host: &OpsHost,
    caller: &Caller,
    method: &str,
    route: &str,
    what: &str,
    change: impl FnOnce() -> Response,
) -> Response {
    let res = match require_admin(caller) {
        Ok(_) => change(),
        Err(refused) => refused,
    };
    finish_admin(&host.content.state, caller, method, route, what, res)
}

async fn list(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &json!({ "destinations": host.destinations.list() }))
}

async fn create(State(host): State<Arc<OpsHost>>, caller: Caller, body: Bytes) -> Response {
    let input = body_of(&body);
    let what = match input.get("name").filter(|v| truthy(Some(*v))) {
        Some(name) => format!(
            "added a backup destination ({})",
            one_line(&js_string(Some(name)), 60)
        ),
        None => "added a backup destination".to_string(),
    };
    admin_change(&host, &caller, "POST", BASE, &what, || {
        match draft_from(&input).and_then(|draft| host.destinations.save(&draft, None)) {
            Ok(saved) => json_response(201, &serde_json::to_value(saved).unwrap_or(Value::Null)),
            Err(err) => backup_error(err),
        }
    })
}

async fn save_one(
    State(host): State<Arc<OpsHost>>,
    Path(id): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let input = body_of(&body);
    admin_change(
        &host,
        &caller,
        "PUT",
        &format!("{BASE}/:id"),
        "changed a backup destination",
        || match draft_from(&input).and_then(|draft| host.destinations.save(&draft, Some(&id))) {
            Ok(saved) => json_response(200, &serde_json::to_value(saved).unwrap_or(Value::Null)),
            Err(err) => backup_error(err),
        },
    )
}

async fn remove(
    State(host): State<Arc<OpsHost>>,
    Path(id): Path<String>,
    caller: Caller,
) -> Response {
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => match host.replicator.remove_destination(&id) {
            Ok(()) => json_response(200, &json!({ "success": true })),
            Err(err) => backup_error(err),
        },
    };
    finish_admin(
        &host.content.state,
        &caller,
        "DELETE",
        &format!("{BASE}/:id"),
        "removed a backup destination",
        res,
    )
}

/// Checks a place without saving it. Not audited (Node leaves the route out of the audit trail).
async fn test(State(host): State<Arc<OpsHost>>, caller: Caller, body: Bytes) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let input = body_of(&body);
    let target = match test_target(&input) {
        Ok(target) => target,
        Err(err) => return backup_error(err),
    };
    match host.destinations.test(target).await {
        Ok(report) => {
            let mut out = Map::new();
            out.insert("ok".into(), Value::Bool(true));
            out.insert("where".into(), Value::String(report.where_));
            if let Some(free) = report.free_bytes {
                out.insert("freeBytes".into(), Value::from(free));
            }
            json_response(200, &Value::Object(out))
        }
        Err(err) => backup_error(err),
    }
}

async fn retry(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let report = host.replicator.retry_replication().await;
    json_response(
        200,
        &json!({ "tried": report.tried, "copied": report.copied }),
    )
}

/// Which destinations are behind right now (and warns, if it has not yet). Not audited.
async fn check(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let now = Utc::now().timestamp_millis();
    let behind = host
        .replicator
        .check_destinations(now, host.config.stale_hours())
        .await;
    let rows: Vec<Value> = behind
        .iter()
        .map(|b| {
            json!({
                "destination": b.destination,
                "behind": b.behind,
                "oldestHours": b.oldest_hours,
                "error": b.error,
            })
        })
        .collect();
    json_response(200, &json!({ "behind": rows }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_missing_field_keeps_what_is_saved_and_a_null_clears_a_number() {
        let draft = draft_from(&json!({ "name": "Shelf" })).unwrap();
        assert_eq!(draft.keep_count, None);
        assert_eq!(draft.name.as_deref(), Some("Shelf"));
        let cleared = draft_from(&json!({ "keepCount": null })).unwrap();
        assert_eq!(cleared.keep_count, Some(None));
    }

    #[test]
    fn a_number_must_be_whole_as_node_checks_it() {
        let draft = draft_from(&json!({ "keepCount": 3.0, "keepDays": 0 })).unwrap();
        assert_eq!(draft.keep_count, Some(Some(3)));
        assert_eq!(draft.keep_days, Some(Some(0)));
        let text = draft_from(&json!({ "keepCount": "3" })).unwrap_err();
        assert_eq!(text.code, "bad_number");
        assert_eq!(
            text.message,
            "keepCount must be a whole number of at least 1 or blank."
        );
        let fraction = draft_from(&json!({ "keepDays": 1.5 })).unwrap_err();
        assert_eq!(
            fraction.message,
            "keepDays must be a whole number or blank."
        );
    }

    #[test]
    fn the_s3_block_and_folder_path_are_read_as_sent() {
        let draft = draft_from(&json!({
            "type": "s3",
            "s3": { "endpoint": "https://s3.example", "pathStyle": false, "secretAccessKey": "k" },
            "folder": { "path": "D:\\Copies" },
            "includeExisting": 1
        }))
        .unwrap();
        let s3 = draft.s3.unwrap();
        assert_eq!(s3.endpoint.as_deref(), Some("https://s3.example"));
        assert_eq!(s3.path_style, Some(false));
        assert_eq!(s3.secret_access_key.as_deref(), Some("k"));
        assert_eq!(draft.folder_path.as_deref(), Some("D:\\Copies"));
        assert!(draft.include_existing);
    }

    #[test]
    fn a_test_of_a_saved_destination_is_by_id_alone() {
        match test_target(&json!({ "id": "dest-1" })).unwrap() {
            TestTarget::Saved(id) => assert_eq!(id, "dest-1"),
            other => panic!("expected a saved target, got {other:?}"),
        }
        match test_target(&json!({ "id": "dest-1", "name": "x" })).unwrap() {
            TestTarget::Draft(draft) => assert_eq!(draft.id.as_deref(), Some("dest-1")),
            other => panic!("expected a draft, got {other:?}"),
        }
    }

    #[test]
    fn the_audit_name_is_one_line_and_short() {
        assert_eq!(one_line("  a\tb\nc  ", 60), "a b c");
        assert_eq!(one_line(&"x".repeat(80), 60).chars().count(), 60);
    }
}
