//! The mod routes against a stand-in process engine (leases and the stop check) and a stand-in Node app (what is forwarded).
//! The provider sources are covered by gp-mods' own stub-server tests; the Node suite covers the GitHub and Modrinth paths.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{any, get, post};
use axum::Router;
use gp_core::paths::DataDirs;
use gp_mods::ModLocks;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{build, Mods};
use crate::content::ContentHost;
use crate::host::Feed;
use crate::identity::{Auth, Identity};
use crate::proxy::ProxyState;
use crate::routes::json_response;
use crate::state::AppState;

use super::engine::Engine;

/// The engine's answers this test sets: whether the server has really stopped, and whether it is busy.
#[derive(Clone)]
struct FakeEngine {
    stopped: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
}

async fn fake_engine(state: FakeEngine) -> SocketAddr {
    let app = Router::new()
        .route(
            "/internal/ops/acquire",
            post(|State(f): State<FakeEngine>| async move {
                if f.busy.load(Ordering::SeqCst) {
                    json_response(409, &json!({ "error": "Mods is busy (x). Try again when it has finished.", "code": "server_busy", "op": "x" }))
                } else {
                    json_response(200, &json!({ "token": "lease-1" }))
                }
            }),
        )
        .route("/internal/ops/release", post(|| async { json_response(200, &json!({})) }))
        .route("/internal/ops/renew", post(|| async { json_response(200, &json!({ "cancelled": false })) }))
        .route(
            "/internal/process/{name}/state",
            get(|State(f): State<FakeEngine>| async move {
                json_response(200, &json!({ "fullyStopped": f.stopped.load(Ordering::SeqCst) }))
            }),
        )
        .with_state(state);
    serve(app).await
}

/// A stand-in Node app: it answers every path with the path it was given, so a test can see what was forwarded.
async fn fake_node() -> SocketAddr {
    let app = Router::new().fallback(any(|uri: Uri| async move {
        json_response(200, &json!({ "proxied": uri.path() }))
    }));
    serve(app).await
}

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    host: Arc<ContentHost>,
    engine: FakeEngine,
    app: Router,
}

/// A daemon folder with a Minecraft server (folder mods), a server of a game with no mod support, and a fake engine and Node.
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let dirs = DataDirs::new(root.join("data"), root.join("secrets"), None);
    let state = Arc::new(AppState::open(dirs).unwrap());
    let key = state.secrets.proxy_key.clone();
    let host = ContentHost::open(state, Arc::new(Feed::default()))
        .await
        .unwrap();
    host.spawn_background();
    let install = root.join("mc");
    std::fs::create_dir_all(install.join("mods")).unwrap();
    host.servers
        .add(json!({
            "name": "Minecraft", "type": "minecraft", "port": 25565,
            "installDir": install.display().to_string(),
            "workingDir": install.display().to_string(),
        }))
        .await
        .unwrap();
    host.servers
        .add(json!({ "name": "Shooter", "type": "enshrouded", "port": 15637, "installDir": root.join("ens").display().to_string() }))
        .await
        .unwrap();
    let engine = FakeEngine {
        stopped: Arc::new(AtomicBool::new(true)),
        busy: Arc::new(AtomicBool::new(false)),
    };
    let engine_addr = fake_engine(engine.clone()).await;
    let node_addr = fake_node().await;
    let mods = Arc::new(Mods {
        locks: Arc::new(ModLocks::new(host.dirs.data_dir.clone())),
        engine: Engine::new(engine_addr.port(), &key),
        proxy: ProxyState::with_identity(node_addr, &key),
        host: host.clone(),
    });
    Fixture {
        _dir: dir,
        root: install,
        host,
        engine,
        app: build(mods),
    }
}

fn admin() -> Identity {
    Identity {
        id: "a1".into(),
        username: "owner".into(),
        role: "admin".into(),
        servers: None,
        server_roles: None,
        sid: "s1".into(),
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    who: Option<Identity>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    if let Some(ct) = content_type {
        builder = builder.header("content-type", ct);
    }
    let mut req: Request = builder.body(Body::from(body)).unwrap();
    req.extensions_mut().insert(Auth(who));
    let res: Response = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn get_json(app: &Router, uri: &str) -> (StatusCode, Value) {
    send(app, Method::GET, uri, Some(admin()), None, Vec::new()).await
}

async fn post_json(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
    send(
        app,
        Method::POST,
        uri,
        Some(admin()),
        Some("application/json"),
        body.to_string().into_bytes(),
    )
    .await
}

async fn put_json(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
    send(
        app,
        Method::PUT,
        uri,
        Some(admin()),
        Some("application/json"),
        body.to_string().into_bytes(),
    )
    .await
}

/// A multipart body with one file on `field`.
fn multipart(field: &str, file_name: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let boundary = "GPTESTBOUNDARY";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

const BASE: &str = "/api/server/Minecraft/mods";

#[tokio::test]
async fn only_admins_get_past_the_gate() {
    let fx = fixture().await;
    let (status, body) = send(&fx.app, Method::GET, BASE, None, None, Vec::new()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthenticated");
    let moderator = Identity {
        role: "moderator".into(),
        ..admin()
    };
    let (status, body) = send(
        &fx.app,
        Method::GET,
        BASE,
        Some(moderator),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
}

#[tokio::test]
async fn an_unknown_server_is_404_before_anything_else() {
    let fx = fixture().await;
    let (status, body) = get_json(&fx.app, "/api/server/Nobody/mods").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "Server not found" }));
}

#[tokio::test]
async fn a_folder_game_lists_its_mods() {
    let fx = fixture().await;
    std::fs::write(fx.root.join("mods").join("a.jar"), b"12345").unwrap();
    let (status, body) = get_json(&fx.app, BASE).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["supported"], true);
    assert_eq!(body["adapter"], "folder");
    assert_eq!(body["accepts"], json!([".jar"]));
    assert_eq!(body["mods"][0]["name"], "a.jar");
    assert_eq!(body["mods"][0]["sizeBytes"], 5);
}

#[tokio::test]
async fn a_game_without_rust_support_is_forwarded_to_node() {
    let fx = fixture().await;
    let (status, body) = get_json(&fx.app, "/api/server/Shooter/mods").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "proxied": "/api/server/Shooter/mods" }));
}

#[tokio::test]
async fn an_upload_can_be_turned_off_and_removed_while_the_game_is_stopped() {
    let fx = fixture().await;
    let (content_type, body) = multipart("mod", "cool.jar", b"jar bytes");
    let (status, json) = send(
        &fx.app,
        Method::POST,
        &format!("{BASE}/upload"),
        Some(admin()),
        Some(&content_type),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json, json!({ "success": true, "installed": ["cool.jar"] }));
    assert!(fx.root.join("mods").join("cool.jar").exists());

    let (status, _) = put_json(
        &fx.app,
        &format!("{BASE}/enabled"),
        json!({ "id": "cool.jar", "enabled": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(fx.root.join("mods").join("cool.jar.disabled").exists());

    let (status, _) = post_json(
        &fx.app,
        &format!("{BASE}/remove"),
        json!({ "id": "cool.jar.disabled" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!fx.root.join("mods").join("cool.jar.disabled").exists());
}

#[tokio::test]
async fn a_change_is_refused_while_the_game_runs() {
    let fx = fixture().await;
    fx.engine.stopped.store(false, Ordering::SeqCst);
    let (status, body) =
        post_json(&fx.app, &format!("{BASE}/remove"), json!({ "id": "x.jar" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "server_running");
}

#[tokio::test]
async fn a_busy_server_answers_as_node_does() {
    let fx = fixture().await;
    fx.engine.busy.store(true, Ordering::SeqCst);
    let (status, body) = put_json(
        &fx.app,
        &format!("{BASE}/enabled"),
        json!({ "id": "x.jar", "enabled": true }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({ "error": "Mods is busy (x). Try again when it has finished.", "code": "server_busy" })
    );
}

#[tokio::test]
async fn an_upload_must_arrive_on_the_mod_field_and_be_a_file() {
    let fx = fixture().await;
    let (content_type, body) = multipart("wrongfield", "a.jar", b"x");
    let (status, json) = send(
        &fx.app,
        Method::POST,
        &format!("{BASE}/upload"),
        Some(admin()),
        Some(&content_type),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json, json!({ "error": "Send the file as \"mod\"." }));
    let (status, json) = post_json(&fx.app, &format!("{BASE}/upload"), json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json, json!({ "error": "Choose a file to add." }));
}

#[tokio::test]
async fn the_bodies_are_checked_as_node_checks_them() {
    let fx = fixture().await;
    let (status, json) = post_json(
        &fx.app,
        &format!("{BASE}/install"),
        json!({ "input": "   " }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["code"], "bad_input");
    let (status, json) = put_json(&fx.app, &format!("{BASE}/enabled"), json!({ "id": "x" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        json,
        json!({ "error": "id and enabled (true or false) are required." })
    );
    let (status, json) = post_json(&fx.app, &format!("{BASE}/remove"), json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json, json!({ "error": "id is required." }));
    let (status, json) = post_json(&fx.app, &format!("{BASE}/update"), json!({ "id": "" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["code"], "bad_input");
}

#[tokio::test]
async fn the_lock_of_an_empty_folder_is_empty() {
    let fx = fixture().await;
    let (status, json) = get_json(&fx.app, &format!("{BASE}/lock")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json,
        json!({ "entries": [], "drift": { "changed": [], "missing": [], "untracked": [] }, "orphans": [] })
    );
    assert!(fx.host.servers.has("Minecraft").await);
}
