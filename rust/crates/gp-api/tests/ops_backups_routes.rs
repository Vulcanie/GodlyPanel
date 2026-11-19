//! The backup routes and the internal ops routes over the HTTP layer: the gate, the checks that run before any work, a manual
//! backup that lands on disk, the busy answer, and the proxy key on the loopback routes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use gp_api::content::ContentHost;
use gp_api::host::ProcessHost;
use gp_api::identity::{Auth, Identity};
use gp_api::ops_routes::{backups, internal, OpsHost};
use gp_api::state::AppState;
use gp_core::paths::DataDirs;
use gp_games::Profiles;
use gp_install::servers_store::ServerStore;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    game: PathBuf,
    host: Arc<OpsHost>,
    app: Router,
    proxy_key: String,
}

/// A server named "Alpha" whose folder holds a `Saved` folder with one file, and the backup routes plus the internal routes
/// over it. The server's game type has no built-in backup folders, so the folders are set by the settings route.
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let game = dir.path().join("game");
    let saved = game.join("Saved");
    std::fs::create_dir_all(&saved).unwrap();
    std::fs::write(saved.join("world.sav"), b"world bytes").unwrap();
    let dirs = DataDirs {
        data_dir: data.clone(),
        secrets_dir: dir.path().join("secrets"),
        ui_dir: None,
    };
    let state = Arc::new(AppState::open(dirs.clone()).unwrap());
    let servers = ServerStore::open(data.join("servers.json")).await.unwrap();
    servers
        .add(json!({"name": "Alpha", "type": "fake", "installDir": game.to_string_lossy()}))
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
    let app = backups::routes(host.clone()).merge(internal::router(host.clone()));
    let proxy_key = state.secrets.proxy_key.clone();
    Fixture {
        _dir: dir,
        game,
        host,
        app,
        proxy_key,
    }
}

fn who(role: &str) -> Identity {
    Identity {
        id: "u-test".into(),
        username: "tester".into(),
        role: role.into(),
        servers: None,
        server_roles: None,
        sid: "s-test".into(),
    }
}

/// One request through the router, as the given account (or no one), with an optional JSON body and extra headers.
async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    who: Option<Identity>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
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

/// Sets the Alpha server's backup folders to its `Saved` folder.
async fn use_saved_folder(f: &Fixture) {
    let saved = f.game.join("Saved").to_string_lossy().into_owned();
    let (status, body) = call(
        &f.app,
        "PUT",
        "/api/server/Alpha/backups/settings",
        Some(who("admin")),
        Some(json!({ "paths": [{ "path": saved, "label": "Saved" }] })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "custom");
}

#[tokio::test]
async fn callers_must_sign_in_and_servers_must_exist() {
    let f = fixture().await;
    let (status, body) = call(&f.app, "GET", "/api/server/Alpha/backups", None, None, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthenticated");
    let (status, _) = call(
        &f.app,
        "GET",
        "/api/server/Nope/backups",
        Some(who("admin")),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_guest_cannot_back_up() {
    let f = fixture().await;
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/server/Alpha/backups",
        Some(who("guest")),
        Some(json!({})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
}

#[tokio::test]
async fn settings_refuse_bad_values_and_take_custom_folders() {
    let f = fixture().await;
    let (status, body) = call(
        &f.app,
        "PUT",
        "/api/server/Alpha/backups/settings",
        Some(who("admin")),
        Some(json!({ "mode": "sometimes" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_mode");
    let (status, body) = call(
        &f.app,
        "PUT",
        "/api/server/Alpha/backups/settings",
        Some(who("admin")),
        Some(json!({ "keepManual": 501 })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_number");
    use_saved_folder(&f).await;
    let options = std::fs::read_to_string(f.host.config.options_path()).unwrap();
    assert!(options.contains("\"Alpha\""), "{options}");
}

#[tokio::test]
async fn a_manual_backup_starts_and_lands_on_disk() {
    let f = fixture().await;
    use_saved_folder(&f).await;
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/server/Alpha/backups",
        Some(who("admin")),
        Some(json!({ "reason": "test" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body, json!({ "started": true }));

    // The copy runs in the background; wait for its record to show up in the overview.
    let mut found = Value::Null;
    for _ in 0..100 {
        let (_, overview) = call(
            &f.app,
            "GET",
            "/api/server/Alpha/backups",
            Some(who("admin")),
            None,
            &[],
        )
        .await;
        if overview["backups"]
            .as_array()
            .is_some_and(|b| !b.is_empty())
        {
            found = overview;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let backup = &found["backups"][0];
    assert_eq!(backup["kind"], "manual", "{found}");
    assert_eq!(backup["hasRecord"], true);
    assert!(found["replication"].is_object());
    assert!(found["destinations"].is_array());
    let id = backup["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("alpha_") || id.contains("_manual"), "{id}");
}

#[tokio::test]
async fn a_second_job_on_a_busy_server_is_refused() {
    let f = fixture().await;
    use_saved_folder(&f).await;
    let guard = f.host.locks.try_acquire("Alpha", "restoring").unwrap();
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/server/Alpha/backups",
        Some(who("admin")),
        Some(json!({})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "server_busy");
    drop(guard);
}

#[tokio::test]
async fn delete_and_restore_check_the_id_and_the_confirm_first() {
    let f = fixture().await;
    let (status, body) = call(
        &f.app,
        "DELETE",
        "/api/server/Alpha/backups/alpha_20260101-000000_manual",
        Some(who("admin")),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    let (status, body) = call(
        &f.app,
        "DELETE",
        "/api/server/Alpha/backups/a%5Cb",
        Some(who("admin")),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_id");
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/server/Alpha/backups/alpha_20260101-000000_manual/restore",
        Some(who("admin")),
        Some(json!({})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "confirm_mismatch");
}

#[tokio::test]
async fn recompress_refuses_bad_input_before_any_work() {
    let f = fixture().await;
    for (body, code) in [
        (json!({ "format": "rar", "level": "fast" }), "bad_format"),
        (json!({ "format": "zip", "level": "ultra" }), "bad_level"),
        (
            json!({ "format": "zip", "level": "fast", "ids": ["../x"] }),
            "bad_id",
        ),
        (
            json!({ "format": "zip", "level": "fast", "ids": "x" }),
            "bad_ids",
        ),
    ] {
        let (status, reply) = call(
            &f.app,
            "POST",
            "/api/server/Alpha/backups/recompress",
            Some(who("admin")),
            Some(body),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert_eq!(reply["code"], code);
    }
}

#[tokio::test]
async fn the_loopback_backup_needs_the_proxy_key_and_waits_for_the_record() {
    let f = fixture().await;
    use_saved_folder(&f).await;
    let (status, _) = call(
        &f.app,
        "POST",
        "/internal/ops/backups/Alpha",
        None,
        Some(json!({ "kind": "manual" })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &f.app,
        "POST",
        "/internal/ops/backups/Alpha",
        None,
        Some(json!({ "kind": "manual", "reason": null, "mode": null })),
        &[("x-gp-proxy-key", &f.proxy_key)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "manual");
    assert_eq!(body["hasRecord"], true);

    let (status, body) = call(
        &f.app,
        "POST",
        "/internal/ops/forget/Alpha",
        None,
        Some(json!({})),
        &[("x-gp-proxy-key", &f.proxy_key)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
}
