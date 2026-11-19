//! `POST /api/uploads/bundle` through the router: admins only, the file streamed to the staging folder Node reads, and the
//! refusals Node gives.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Extension;
use gp_api::content::ContentHost;
use gp_api::host::Feed;
use gp_api::identity::{Auth, Identity};
use gp_api::state::AppState;
use gp_core::paths::DataDirs;
use serde_json::Value;
use tower::ServiceExt;

const BOUNDARY: &str = "----gpTestBoundary";
const FIXTURE: &str = "tests/fixtures/node-export.gpserver";

fn fixture_bytes() -> Vec<u8> {
    // The Node exporter's own file lives with gp-bundle's tests; this crate reuses it.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../gp-bundle")
        .join(FIXTURE);
    std::fs::read(path).unwrap()
}

fn form(field: &str, file_name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
    out.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{field}\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(bytes);
    out.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    out
}

struct Fixture {
    _root: tempfile::TempDir,
    data: PathBuf,
    host: Arc<ContentHost>,
}

async fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let dirs = DataDirs::new(root.path().join("data"), root.path().join("secrets"), None);
    std::fs::create_dir_all(&dirs.data_dir).unwrap();
    let data = dirs.data_dir.clone();
    let state = Arc::new(AppState::open(dirs).unwrap());
    let host = ContentHost::open(state, Arc::new(Feed::default()))
        .await
        .unwrap();
    Fixture {
        _root: root,
        data,
        host,
    }
}

fn identity(role: &str) -> Identity {
    Identity {
        id: "u1".into(),
        username: "tester".into(),
        role: role.into(),
        servers: None,
        server_roles: None,
        sid: "s1".into(),
    }
}

/// The bundles router as the daemon mounts it, with the given caller (or none, for an anonymous one).
fn app(host: Arc<ContentHost>, who: Option<Identity>) -> axum::Router {
    gp_api::content_routes::bundles::routes(host).layer(Extension(Auth(who)))
}

async fn upload(
    app: axum::Router,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method("POST").uri("/api/uploads/bundle");
    if let Some(ct) = content_type {
        req = req.header("content-type", ct);
    }
    let res = app
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn multipart_type() -> String {
    format!("multipart/form-data; boundary={BOUNDARY}")
}

#[tokio::test]
async fn an_admin_upload_is_staged_where_node_reads_it() {
    let f = fixture().await;
    let bytes = fixture_bytes();
    let (status, json) = upload(
        app(f.host.clone(), Some(identity("admin"))),
        Some(&multipart_type()),
        form("bundleFile", "bundle.gpserver", &bytes),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = json["uploadId"].as_str().unwrap().to_string();
    assert_eq!(json.as_object().unwrap().len(), 1);

    let staged = f
        .data
        .join("uploads")
        .join("bundles")
        .join(format!("{id}.gpserver"));
    assert_eq!(std::fs::read(&staged).unwrap(), bytes);
    // Nothing is left in the incoming folder.
    let incoming = f.data.join("uploads").join("incoming-bundles");
    assert_eq!(std::fs::read_dir(&incoming).unwrap().count(), 0);
}

#[tokio::test]
async fn only_an_administrator_may_upload() {
    let f = fixture().await;
    let body = form("bundleFile", "a.gpserver", b"x");
    let (status, _) = upload(
        app(f.host.clone(), Some(identity("viewer"))),
        Some(&multipart_type()),
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = upload(app(f.host.clone(), None), Some(&multipart_type()), body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Nothing was staged for either.
    let staged = f.data.join("uploads").join("bundles");
    assert!(!staged.exists() || std::fs::read_dir(&staged).unwrap().count() == 0);
}

#[tokio::test]
async fn a_request_that_is_not_a_form_has_no_bundle() {
    let f = fixture().await;
    let (status, json) = upload(
        app(f.host.clone(), Some(identity("admin"))),
        Some("application/json"),
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["code"], "bad_input");
    assert_eq!(json["error"], "A bundleFile is required.");
}

#[tokio::test]
async fn a_file_under_another_name_is_refused_with_nodes_message() {
    let f = fixture().await;
    let (status, json) = upload(
        app(f.host.clone(), Some(identity("admin"))),
        Some(&multipart_type()),
        form("upload", "a.gpserver", b"data"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"], "Send the file as \"bundleFile\".");
    let staged = f.data.join("uploads").join("bundles");
    assert!(!staged.exists() || std::fs::read_dir(&staged).unwrap().count() == 0);
}

#[tokio::test]
async fn a_staged_upload_is_found_by_its_id_and_a_stale_one_is_swept() {
    use gp_api::content_routes::bundles::upload::{discard, staged_file, sweep_stale};
    use std::time::Duration;

    let f = fixture().await;
    let (_, json) = upload(
        app(f.host.clone(), Some(identity("admin"))),
        Some(&multipart_type()),
        form("bundleFile", "a.gpserver", b"keep me"),
    )
    .await;
    let id = json["uploadId"].as_str().unwrap().to_string();
    assert!(staged_file(&f.data, &id).await.is_some());
    assert!(staged_file(&f.data, "../../secrets").await.is_none());

    // Nothing is older than an hour, so nothing goes; once the file is older than the age given, it does.
    sweep_stale(&f.data, Duration::from_secs(3600)).await;
    assert!(staged_file(&f.data, &id).await.is_some());
    tokio::time::sleep(Duration::from_millis(50)).await;
    sweep_stale(&f.data, Duration::from_millis(10)).await;
    assert!(staged_file(&f.data, &id).await.is_none());

    let (_, json) = upload(
        app(f.host.clone(), Some(identity("admin"))),
        Some(&multipart_type()),
        form("bundleFile", "b.gpserver", b"again"),
    )
    .await;
    let id = json["uploadId"].as_str().unwrap().to_string();
    discard(&f.data, &id).await;
    assert!(staged_file(&f.data, &id).await.is_none());
}

#[tokio::test]
async fn a_refusal_over_a_real_connection_arrives_whole() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = fixture().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app(f.host.clone(), Some(identity("viewer")));
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let body = form("bundleFile", "copy.gpserver", &vec![7u8; 300_000]);
    let head = format!(
        "POST /api/uploads/bundle HTTP/1.1\r\nHost: localhost\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        multipart_type(),
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut out = Vec::new();
    let read = stream.read_to_end(&mut out).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(read.is_ok(), "read failed: {read:?}, got {text:?}");
    assert!(text.starts_with("HTTP/1.1 403"), "got {text:?}");
}
