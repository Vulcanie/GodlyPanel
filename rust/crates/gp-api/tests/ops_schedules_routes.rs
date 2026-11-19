//! The schedule and backup-destination routes over the HTTP layer: the sign-in and permission gates, the validation answers,
//! the server limit on create (ADR-014 fix), and the destination admin checks. The scheduler runs for real (its tick is 15 s
//! away, so nothing runs by itself during these tests).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use gp_api::content::ContentHost;
use gp_api::host::ProcessHost;
use gp_api::identity::{Auth, Identity};
use gp_api::ops_routes::{destinations, schedules, OpsHost};
use gp_api::state::AppState;
use gp_core::paths::DataDirs;
use gp_games::Profiles;
use gp_install::servers_store::ServerStore;
use serde_json::{json, Value};
use tower::ServiceExt;

const SCHEDULER_ROLE: &str = "r-0123abcd";

struct Fixture {
    _dir: tempfile::TempDir,
    app: Router,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let game = dir.path().join("game");
    std::fs::create_dir_all(&game).unwrap();
    let dirs = DataDirs {
        data_dir: data.clone(),
        secrets_dir: dir.path().join("secrets"),
        ui_dir: None,
    };
    // A custom role that may manage schedules. Admins reach every server, so the server limit needs a role like this.
    std::fs::write(
        data.join("roles.json"),
        json!({ "roles": [{ "id": SCHEDULER_ROLE, "name": "Scheduler", "permissions": ["schedules.view", "schedules.manage"] }] })
            .to_string(),
    )
    .unwrap();
    let state = Arc::new(AppState::open(dirs.clone()).unwrap());
    let servers = ServerStore::open(data.join("servers.json")).await.unwrap();
    servers
        .add(json!({"name": "Alpha", "type": "fake", "installDir": game.to_string_lossy()}))
        .await
        .unwrap();
    servers
        .add(json!({"name": "Beta", "type": "fake", "installDir": game.to_string_lossy()}))
        .await
        .unwrap();
    let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("games")
        .join("runtime")
        .join("profiles.toml");
    let profiles = Arc::new(Profiles::load(&shipped).unwrap());
    let process = ProcessHost::new(state.clone(), profiles);
    let content = ContentHost::new(state.clone(), dirs, servers, process.feed.clone());
    let host = OpsHost::open(content, process, &dir.path().join("games"))
        .await
        .unwrap();
    host.spawn_background();
    let app = schedules::routes(host.clone()).merge(destinations::routes(host));
    Fixture { _dir: dir, app }
}

fn who(role: &str, servers: Option<Vec<&str>>) -> Identity {
    Identity {
        id: "u-test".into(),
        username: "tester".into(),
        role: role.into(),
        servers: servers.map(|list| list.into_iter().map(String::from).collect()),
        server_roles: None,
        sid: "s-test".into(),
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    who: Option<Identity>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req_body = match body {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let mut req = builder.body(req_body).unwrap();
    req.extensions_mut().insert(Auth(who));
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn daily() -> Value {
    json!({ "type": "daily", "time": "04:00" })
}

#[tokio::test]
async fn schedules_need_a_signed_in_operator() {
    let f = fixture().await;
    let (status, body) = call(&f.app, "GET", "/api/schedules", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let guest = who("guest", None);
    let (status, body) = call(&f.app, "GET", "/api/schedules", Some(guest), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");
}

#[tokio::test]
async fn a_moderator_looks_but_cannot_change() {
    let f = fixture().await;
    let moderator = who("moderator", None);
    let (status, body) = call(
        &f.app,
        "GET",
        "/api/schedules",
        Some(moderator.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));
    let body_in = json!({ "kind": "backup", "servers": ["Alpha"], "when": daily() });
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/schedules",
        Some(moderator.clone()),
        Some(body_in),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &f.app,
        "DELETE",
        "/api/schedules/nope",
        Some(moderator.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/schedules/nope/run",
        Some(moderator),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_bad_schedule_is_a_400_with_the_reason_and_nothing_is_kept() {
    let f = fixture().await;
    let admin = Some(who("admin", None));
    for bad in [
        json!({ "kind": "backup", "servers": [], "when": daily() }),
        json!({ "kind": "backup", "servers": ["Nobody"], "when": daily() }),
        json!({ "kind": "backup", "servers": ["Alpha"], "when": { "type": "daily", "time": "4am" } }),
        json!({ "kind": "explode", "servers": ["Alpha"], "when": daily() }),
        json!({ "kind": "command", "servers": ["Alpha"], "when": daily(), "options": {} }),
    ] {
        let (status, body) = call(
            &f.app,
            "POST",
            "/api/schedules",
            admin.clone(),
            Some(bad.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(body["error"].is_string(), "{body}");
    }
    let (_, list) = call(&f.app, "GET", "/api/schedules", admin, None).await;
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn a_new_schedule_says_when_it_runs_and_can_be_changed_and_removed() {
    let f = fixture().await;
    let admin = Some(who("admin", None));
    let made =
        json!({ "kind": "backup", "name": "Nightly", "servers": ["Alpha"], "when": daily() });
    let (status, body) = call(&f.app, "POST", "/api/schedules", admin.clone(), Some(made)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    assert!(body["nextRunAt"].is_string());
    assert_eq!(body["running"], false);

    let (status, off) = call(
        &f.app,
        "PUT",
        &format!("/api/schedules/{id}"),
        admin.clone(),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["enabled"], false);
    assert!(off["nextRunAt"].is_null());

    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/schedules/{id}"),
        admin.clone(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &f.app,
        "DELETE",
        &format!("/api/schedules/{id}"),
        admin.clone(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "No such schedule.");
    let (status, _) = call(
        &f.app,
        "PUT",
        "/api/schedules/nope",
        admin.clone(),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&f.app, "POST", "/api/schedules/nope/run", admin, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_limited_caller_cannot_schedule_a_server_they_cannot_reach() {
    // ADR-014 fix: Node let a caller with schedules.manage name any server.
    let f = fixture().await;
    let limited = who(SCHEDULER_ROLE, Some(vec!["Alpha"]));
    let outside = json!({ "kind": "backup", "servers": ["Beta"], "when": daily() });
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/schedules",
        Some(limited.clone()),
        Some(outside),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden_server");
    let inside = json!({ "kind": "backup", "servers": ["Alpha"], "when": daily() });
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/schedules",
        Some(limited),
        Some(inside),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_run_is_accepted_at_once() {
    let f = fixture().await;
    let admin = Some(who("admin", None));
    let made = json!({ "kind": "command", "servers": ["Alpha"], "when": daily(), "options": { "command": "saveworld" } });
    let (_, body) = call(&f.app, "POST", "/api/schedules", admin.clone(), Some(made)).await;
    let id = body["id"].as_str().unwrap().to_string();
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/schedules/{id}/run"),
        admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body, json!({ "started": true }));
}

#[tokio::test]
async fn destinations_are_for_administrators_only() {
    let f = fixture().await;
    let guest = who("guest", None);
    let moderator = who("moderator", None);
    for who_is in [guest, moderator] {
        let (status, body) = call(
            &f.app,
            "GET",
            "/api/settings/backup-destinations",
            Some(who_is.clone()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let folder = json!({ "type": "folder", "name": "x", "folder": { "path": "C:\\Copies" } });
        let (status, _) = call(
            &f.app,
            "POST",
            "/api/settings/backup-destinations",
            Some(who_is),
            Some(folder),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _) = call(
        &f.app,
        "GET",
        "/api/settings/backup-destinations",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_destination_is_checked_before_it_is_saved() {
    let f = fixture().await;
    let admin = Some(who("admin", None));
    let (status, list) = call(
        &f.app,
        "GET",
        "/api/settings/backup-destinations",
        admin.clone(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!({ "destinations": [] }));

    let relative = json!({ "type": "folder", "name": "X", "folder": { "path": "relative\\dir" } });
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/settings/backup-destinations",
        admin.clone(),
        Some(relative),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_path");

    let blank = json!({ "type": "folder", "name": "", "folder": { "path": "C:\\Copies" } });
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/settings/backup-destinations",
        admin.clone(),
        Some(blank),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_name");

    let bad_number = json!({ "type": "folder", "name": "X", "folder": { "path": "C:\\Copies" }, "keepCount": "3" });
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/settings/backup-destinations",
        admin.clone(),
        Some(bad_number),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_number");

    let (_, list) = call(
        &f.app,
        "GET",
        "/api/settings/backup-destinations",
        admin,
        None,
    )
    .await;
    assert_eq!(list, json!({ "destinations": [] }));
}

#[tokio::test]
async fn a_destination_can_be_removed_and_the_answer_is_success() {
    let f = fixture().await;
    let admin = Some(who("admin", None));
    let (status, body) = call(
        &f.app,
        "DELETE",
        "/api/settings/backup-destinations/dest-none",
        admin.clone(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/settings/backup-destinations/retry",
        admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "tried": 0, "copied": 0 }));
}
