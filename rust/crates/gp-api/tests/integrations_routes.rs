//! The loopback integrations routes (ADR-015): the proxy key gate, an event Node forwarded reaching the alert webhook and the
//! audit feed, an event the daemon wrote reaching the alert webhook through the live feed, and the test send.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use axum::Router;
use gp_api::content::ContentHost;
use gp_api::host::ProcessHost;
use gp_api::integrations::{internal, IntegrationsHost};
use gp_api::ops_routes::OpsHost;
use gp_api::state::AppState;
use gp_core::paths::DataDirs;
use gp_games::Profiles;
use gp_install::servers_store::ServerStore;
use serde_json::{json, Value};
use tower::ServiceExt;

type Bodies = Arc<Mutex<Vec<(String, String)>>>;

/// A local server that records every POST (path, body) and answers 204.
async fn sink() -> (String, Bodies) {
    let seen: Bodies = Arc::new(Mutex::new(Vec::new()));
    let app = {
        let seen = seen.clone();
        Router::new().fallback(move |uri: axum::http::Uri, body: Bytes| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push((
                    uri.path().to_string(),
                    String::from_utf8_lossy(&body).into_owned(),
                ));
                StatusCode::NO_CONTENT
            }
        })
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

struct Fixture {
    _dir: tempfile::TempDir,
    host: Arc<IntegrationsHost>,
    app: Router,
    key: String,
}

async fn fixture(base: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let secrets_dir = dir.path().join("secrets");
    std::fs::create_dir_all(&secrets_dir).unwrap();
    std::fs::write(
        data.join("config.json"),
        json!({ "notifications": { "events": ["server.crashed", "disk.low"] } }).to_string(),
    )
    .unwrap();
    std::fs::write(
        secrets_dir.join("secrets.json"),
        json!({
            "alertWebhookUrl": format!("{base}/alert"),
            "auditWebhookUrl": format!("{base}/audit"),
        })
        .to_string(),
    )
    .unwrap();
    let dirs = DataDirs {
        data_dir: data.clone(),
        secrets_dir,
        ui_dir: None,
    };
    let state = Arc::new(AppState::open(dirs.clone()).unwrap());
    let key = state.secrets.proxy_key.clone();
    let servers = ServerStore::open(data.join("servers.json")).await.unwrap();
    let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("games")
        .join("runtime")
        .join("profiles.toml");
    let profiles = Arc::new(Profiles::load(&shipped).unwrap());
    let process = ProcessHost::new(state.clone(), profiles);
    let content = ContentHost::new(state, dirs, servers, process.feed.clone());
    let ops = OpsHost::open(content, process, &dir.path().join("games"))
        .await
        .unwrap();
    let host = IntegrationsHost::open(ops).unwrap();
    host.spawn_background();
    let app = internal::router(host.clone());
    Fixture {
        _dir: dir,
        host,
        app,
        key,
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    key: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("x-gp-proxy-key", key);
    }
    let res = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn wait_for(seen: &Bodies, path: &str) -> Vec<String> {
    for _ in 0..100 {
        let got: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, b)| b.clone())
            .collect();
        if !got.is_empty() {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Vec::new()
}

fn count(seen: &Bodies, path: &str) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(p, _)| p == path)
        .count()
}

#[tokio::test]
async fn the_routes_need_the_proxy_key() {
    let (base, _) = sink().await;
    let f = fixture(&base).await;
    for (method, uri) in [
        ("POST", "/internal/integrations/event"),
        ("POST", "/internal/integrations/apply"),
        ("GET", "/internal/integrations/bot"),
        ("POST", "/internal/integrations/test"),
    ] {
        let (status, _) = call(&f.app, method, uri, None, json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        let (status, _) = call(&f.app, method, uri, Some("wrong"), json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_node_forwards_reaches_the_alert_webhook_and_the_audit_feed() {
    let (base, seen) = sink().await;
    let f = fixture(&base).await;
    let (status, body) = call(
        &f.app,
        "POST",
        "/internal/integrations/event",
        Some(&f.key),
        json!({ "t": "2026-01-01T00:00:00.000Z", "type": "server.crashed", "server": "Alpha", "level": "error", "message": "Alpha crashed" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true }));
    let alerts = wait_for(&seen, "/alert").await;
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    let alert: Value = serde_json::from_str(&alerts[0]).unwrap();
    assert_eq!(alert["event"], "server.crashed");
    assert_eq!(alert["server"], "Alpha");

    // A sign-in is not an alert event, but it is an audit line.
    call(
        &f.app,
        "POST",
        "/internal/integrations/event",
        Some(&f.key),
        json!({ "t": "2026-01-01T00:00:01.000Z", "type": "auth.login_failed", "level": "warn", "message": "Failed sign-in for bob" }),
    )
    .await;
    assert_eq!(f.host.audit.queued(), 1);
    assert_eq!(f.host.audit.flush().await, 1);
    let audits = wait_for(&seen, "/audit").await;
    assert_eq!(audits.len(), 1);
    assert!(audits[0].contains("Failed sign-in"), "{}", audits[0]);
    assert_eq!(count(&seen, "/alert"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_the_daemon_wrote_reaches_the_alert_webhook_through_the_live_feed() {
    let (base, seen) = sink().await;
    let f = fixture(&base).await;
    f.host.ops.process.feed.push(json!({
        "t": "2026-01-01T00:00:00.000Z", "type": "disk.low", "level": "warn", "message": "Disk low on C:"
    }));
    let alerts = wait_for(&seen, "/alert").await;
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0].contains("disk.low"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_test_send_reports_each_channel() {
    let (base, seen) = sink().await;
    let f = fixture(&base).await;
    let (status, body) = call(
        &f.app,
        "POST",
        "/internal/integrations/test",
        Some(&f.key),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["webhook"]["ok"], true, "{body}");
    assert_eq!(count(&seen, "/alert"), 1);
}
