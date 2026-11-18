#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_arguments)]
//! CurseForge: key handling, slug and id lookup, file choice, sides, dependencies, blocked downloads, and the refusals.

mod common;

use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use common::*;
use gp_mods::sources::curseforge::CurseForge;
use gp_mods::{ModSource, Side};
use serde_json::{json, Value};

const KEY: &str = "cf-test-key-123";
const JEI_ID: u64 = 238222;

#[derive(Clone)]
struct Cf {
    files: std::sync::Arc<Vec<Value>>,
}

/// One file as the listing gives it. A blocked file has no download address.
fn file_json(
    base: &str,
    id: u64,
    name: &str,
    release: u64,
    date: &str,
    game_versions: &[&str],
    blocked: bool,
    deps: Value,
) -> Value {
    json!({
        "id": id,
        "fileName": name,
        "displayName": format!("JEI {id}"),
        "releaseType": release,
        "fileDate": date,
        "fileLength": 4,
        "downloadUrl": if blocked { Value::Null } else { json!(format!("{base}/dl/{name}")) },
        "isAvailable": true,
        "gameVersions": game_versions,
        "hashes": [{"value": sha1_hex(b"abcd"), "algo": 1}, {"value": "x", "algo": 2}],
        "dependencies": deps,
    })
}

/// The files of the test project: an old release, a newer release with two dependencies, and a newer beta.
fn jei_files(base: &str) -> Vec<Value> {
    vec![
        file_json(
            base,
            1001,
            "jei-old.jar",
            1,
            "2023-01-01T00:00:00.000+00:00",
            &["1.20.1", "Fabric", "Server"],
            false,
            json!([]),
        ),
        file_json(
            base,
            1002,
            "jei-1.0.jar",
            1,
            "2024-01-01T00:00:00.000+00:00",
            &["1.20.1", "Fabric", "Server"],
            false,
            json!([{"modId": 2222, "relationType": 3}, {"modId": 3333, "relationType": 2}]),
        ),
        file_json(
            base,
            1003,
            "jei-beta.jar",
            3,
            "2024-06-01T00:00:00.000+00:00",
            &["1.20.1", "Fabric", "Server"],
            false,
            json!([]),
        ),
    ]
}

/// The stand-in: project search and lookup, the file list and downloads. Every API call must carry the right key.
async fn cf_start(make_files: impl FnOnce(&str) -> Vec<Value> + Send + 'static) -> String {
    start(move |base| {
        let files = make_files(&base);
        Router::new()
            .route("/v1/mods/search", get(cf_search))
            .route("/v1/mods/{id}", get(cf_project))
            .route("/v1/mods/{id}/files", get(cf_files))
            .route("/dl/{name}", get(cf_download))
            .with_state(Cf {
                files: std::sync::Arc::new(files),
            })
    })
    .await
}

fn has_key(headers: &HeaderMap) -> bool {
    headers.get("x-api-key").and_then(|v| v.to_str().ok()) == Some(KEY)
}

async fn cf_search(State(_s): State<Cf>, headers: HeaderMap, uri: Uri) -> Response {
    if !has_key(&headers) {
        return status_only(403);
    }
    if uri.query().unwrap_or("").contains("slug=jei") {
        return json_response(
            &json!({"data": [{"id": JEI_ID, "name": "Just Enough Items", "slug": "jei"}]}),
        );
    }
    json_response(&json!({"data": []}))
}

async fn cf_project(
    State(_s): State<Cf>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
) -> Response {
    if !has_key(&headers) {
        return status_only(403);
    }
    if id == JEI_ID.to_string() {
        return json_response(
            &json!({"data": {"id": JEI_ID, "name": "Just Enough Items", "slug": "jei"}}),
        );
    }
    status_only(404)
}

async fn cf_files(State(s): State<Cf>, headers: HeaderMap, AxPath(id): AxPath<String>) -> Response {
    if !has_key(&headers) {
        return status_only(403);
    }
    if id != JEI_ID.to_string() {
        return status_only(404);
    }
    json_response(&json!({"data": s.files.as_ref()}))
}

async fn cf_download(AxPath(_name): AxPath<String>) -> Response {
    bytes_response(b"abcd".to_vec())
}

fn cf_ctx(base: &str) -> gp_mods::Ctx {
    let mut c = ctx(base);
    c.curseforge_api_key = Some(KEY.to_owned());
    c.loader = Some("fabric".to_owned());
    c.game_version = Some("1.20.1".to_owned());
    c
}

#[tokio::test]
async fn resolve_by_slug_picks_the_newest_release_with_its_sha1_and_required_dependencies() {
    let base = cf_start(jei_files).await;
    let resolved = CurseForge.resolve("jei", &cf_ctx(&base)).await.unwrap();
    assert_eq!(resolved.source, "curseforge");
    assert_eq!(resolved.reference, "jei");
    assert_eq!(resolved.name, "Just Enough Items");
    assert_eq!(resolved.version, "JEI 1002");
    assert_eq!(resolved.side, Side::Both);
    let file = &resolved.files[0];
    assert_eq!(file.name, "jei-1.0.jar");
    assert_eq!(file.size, Some(4));
    assert_eq!(file.sha1.as_deref(), Some(sha1_hex(b"abcd").as_str()));
    assert_eq!(file.url, format!("{base}/dl/jei-1.0.jar"));
    assert_eq!(
        resolved.dependencies.len(),
        1,
        "only the required dependency is kept"
    );
    assert_eq!(resolved.dependencies[0].source, "curseforge");
    assert_eq!(resolved.dependencies[0].reference, "2222");
}

#[tokio::test]
async fn a_pinned_file_is_the_one_installed_and_a_missing_one_is_refused() {
    let base = cf_start(jei_files).await;
    let pinned = CurseForge
        .resolve("jei@1001", &cf_ctx(&base))
        .await
        .unwrap();
    assert_eq!(pinned.files[0].name, "jei-old.jar");
    assert_eq!(pinned.reference, "jei@1001");

    let missing = CurseForge
        .resolve("jei@4444", &cf_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(missing.code(), "not_found");
}

#[tokio::test]
async fn a_numeric_id_is_looked_up_directly() {
    let base = cf_start(jei_files).await;
    let resolved = CurseForge.resolve("238222", &cf_ctx(&base)).await.unwrap();
    assert_eq!(resolved.name, "Just Enough Items");
    assert_eq!(resolved.reference, "238222");
}

#[tokio::test]
async fn no_key_means_nothing_is_asked_for() {
    let base = cf_start(jei_files).await;
    let mut c = cf_ctx(&base);
    c.curseforge_api_key = None;
    let err = CurseForge.resolve("jei", &c).await.unwrap_err();
    assert_eq!(err.code(), "needs_api_key");
    assert_eq!(err.status(), 400);
}

#[tokio::test]
async fn a_key_the_api_refuses_is_reported_without_echoing_the_key() {
    let base = cf_start(jei_files).await;
    let mut c = cf_ctx(&base);
    c.curseforge_api_key = Some("wrong-key-value".to_owned());
    let err = CurseForge.resolve("jei", &c).await.unwrap_err();
    assert_eq!(err.code(), "needs_api_key");
    assert!(!err.message().contains("wrong-key-value"));
}

#[tokio::test]
async fn a_file_blocked_from_outside_downloads_is_refused_and_no_other_file_is_taken() {
    let base = cf_start(|b| {
        vec![file_json(
            b,
            1,
            "x.jar",
            1,
            "2024-01-01T00:00:00.000Z",
            &["Server"],
            true,
            json!([]),
        )]
    })
    .await;
    let err = CurseForge.resolve("jei", &cf_ctx(&base)).await.unwrap_err();
    assert_eq!(err.code(), "third_party_blocked");
    assert_eq!(err.status(), 409);
}

#[tokio::test]
async fn a_file_tagged_client_only_gives_the_client_side() {
    let base = cf_start(|b| {
        vec![file_json(
            b,
            7,
            "shader.jar",
            1,
            "2024-01-01T00:00:00.000Z",
            &["1.20.1", "Client"],
            false,
            json!([]),
        )]
    })
    .await;
    let resolved = CurseForge.resolve("jei", &cf_ctx(&base)).await.unwrap();
    assert_eq!(resolved.side, Side::Client);
}

#[tokio::test]
async fn an_unknown_slug_is_not_found() {
    let base = cf_start(jei_files).await;
    let err = CurseForge
        .resolve("nothing-here", &cf_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_found");
}

#[tokio::test]
async fn a_bad_reference_is_refused() {
    let base = cf_start(jei_files).await;
    let err = CurseForge
        .resolve("Not A Slug", &cf_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_ref");
}

#[tokio::test]
async fn malformed_json_is_a_curseforge_failure() {
    let base = start(|_| {
        Router::new().route(
            "/v1/mods/search",
            get(|| async { (StatusCode::OK, "<html>not json</html>").into_response() }),
        )
    })
    .await;
    let err = CurseForge.resolve("jei", &cf_ctx(&base)).await.unwrap_err();
    assert_eq!(err.code(), "curseforge_failed");
}

#[tokio::test]
async fn an_oversized_answer_is_refused_by_the_size_cap() {
    let big = vec![b' '; 5 * 1024 * 1024 + 16];
    let base = start(|_| {
        Router::new().route(
            "/v1/mods/search",
            get(move || {
                let body = big.clone();
                async move { bytes_response(body) }
            }),
        )
    })
    .await;
    let err = CurseForge.resolve("jei", &cf_ctx(&base)).await.unwrap_err();
    assert_eq!(err.code(), "curseforge_failed");
    assert!(err.message().contains("bigger than the panel reads"));
}

#[tokio::test]
async fn a_redirect_to_a_private_address_is_refused() {
    let base = start(|_| {
        Router::new().route(
            "/v1/mods/search",
            get(|| async { redirect("http://192.168.1.10/search") }),
        )
    })
    .await;
    let err = CurseForge.resolve("jei", &cf_ctx(&base)).await.unwrap_err();
    assert_eq!(err.code(), "refused");
}
