#![allow(clippy::unwrap_used, clippy::expect_used)]
//! GitHub releases: the latest and tagged releases, the asset choice, checksums from the digest or a sibling file, the token rule,
//! and the refusals.

mod common;

use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use common::*;
use gp_mods::sources::github::GitHub;
use gp_mods::{ModError, ModSource};
use serde_json::{json, Value};

const TOKEN: &str = "gh-test-token";

/// One release asset. `digest` is the listing's own SHA-256 when given.
fn asset(base: &str, name: &str, size: usize, digest: Option<&str>) -> Value {
    let mut a = json!({
        "name": name,
        "browser_download_url": format!("{base}/dl/{name}"),
        "size": size,
    });
    if let Some(d) = digest {
        a["digest"] = json!(format!("sha256:{d}"));
    }
    a
}

fn release(tag: &str, draft: bool, prerelease: bool, assets: Vec<Value>) -> Value {
    json!({"tag_name": tag, "draft": draft, "prerelease": prerelease, "assets": assets})
}

#[derive(Clone)]
struct Gh {
    latest: Value,
    tagged: Value,
}

async fn latest(
    State(s): State<Gh>,
    headers: HeaderMap,
    AxPath((_owner, repo)): AxPath<(String, String)>,
) -> Response {
    let expected = format!("Bearer {TOKEN}");
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
        return status_only(401);
    }
    if repo == "nothing" {
        return status_only(404);
    }
    json_response(&s.latest)
}

async fn tagged(
    State(s): State<Gh>,
    AxPath((_owner, _repo, tag)): AxPath<(String, String, String)>,
) -> Response {
    if tag == "v1.0+build" || tag == "v1.0" {
        return json_response(&s.tagged);
    }
    status_only(404)
}

/// Serves a file by name: a checksum file for a `.sha256` name, the mod bytes otherwise.
async fn download(AxPath(name): AxPath<String>) -> Response {
    if name.ends_with(".sha256") {
        return (
            StatusCode::OK,
            format!("{}  mod.jar\n", sha256_hex(b"mod bytes")),
        )
            .into_response();
    }
    bytes_response(b"mod bytes".to_vec())
}

/// Starts a stand-in with a latest release and a tagged one. `build_release` gets the base address.
async fn gh_start(build_release: impl FnOnce(&str) -> (Value, Value) + Send + 'static) -> String {
    start(move |base| {
        let (latest_release, tagged_release) = build_release(&base);
        Router::new()
            .route("/repos/{owner}/{repo}/releases/latest", get(latest))
            .route("/repos/{owner}/{repo}/releases/tags/{tag}", get(tagged))
            .route("/dl/{name}", get(download))
            .with_state(Gh {
                latest: latest_release,
                tagged: tagged_release,
            })
    })
    .await
}

fn gh_ctx(base: &str, accepts: &[&str]) -> gp_mods::Ctx {
    let mut c = ctx(base);
    c.github_token = Some(TOKEN.to_owned());
    c.accepts = accepts.iter().map(|a| (*a).to_owned()).collect();
    c
}

fn digest_release(base: &str) -> (Value, Value) {
    let digest = sha256_hex(b"mod bytes");
    let latest_release = release(
        "v1.2.0",
        false,
        false,
        vec![
            asset(base, "mod-1.2.0.jar", 9, Some(&digest)),
            asset(base, "mod-1.2.0-sources.jar", 9, Some(&digest)),
            asset(base, "notes.txt", 3, None),
        ],
    );
    (latest_release.clone(), latest_release)
}

#[tokio::test]
async fn the_latest_release_gives_the_one_jar_with_the_digest_checksum() {
    let base = gh_start(digest_release).await;
    let resolved = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap();
    assert_eq!(resolved.source, "github");
    assert_eq!(resolved.reference, "owner/repo");
    assert_eq!(resolved.name, "owner/repo");
    assert_eq!(resolved.version, "v1.2.0");
    let file = &resolved.files[0];
    assert_eq!(file.name, "mod-1.2.0.jar");
    assert_eq!(file.size, Some(9));
    assert_eq!(
        file.sha256.as_deref(),
        Some(sha256_hex(b"mod bytes").as_str())
    );
    assert_eq!(file.url, format!("{base}/dl/mod-1.2.0.jar"));
}

#[tokio::test]
async fn a_pinned_tag_is_fetched_and_kept_in_the_reference() {
    let base = gh_start(|b| {
        let latest_release = release("v9.9.9", false, false, vec![asset(b, "mod.jar", 9, None)]);
        let tagged_release = release(
            "v1.0+build",
            false,
            true,
            vec![asset(b, "mod.jar", 9, None)],
        );
        (latest_release, tagged_release)
    })
    .await;
    let resolved = GitHub
        .resolve("owner/repo@v1.0+build", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap();
    assert_eq!(resolved.reference, "owner/repo@v1.0+build");
    assert_eq!(resolved.version, "v1.0+build");
}

#[tokio::test]
async fn a_missing_tag_is_not_found() {
    let base = gh_start(digest_release).await;
    let err = GitHub
        .resolve("owner/repo@v7.7", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_found");
    assert_eq!(
        err.message(),
        "GitHub has no release of owner/repo tagged v7.7."
    );
}

#[tokio::test]
async fn an_unknown_repository_is_not_found() {
    let base = gh_start(|b| {
        let r = release("v1", false, false, vec![asset(b, "mod.jar", 9, None)]);
        (r.clone(), r)
    })
    .await;
    let err = GitHub
        .resolve("owner/nothing", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_found");
    assert_eq!(err.message(), "GitHub has no release of owner/nothing.");
}

#[tokio::test]
async fn a_draft_or_prerelease_is_not_the_latest() {
    let base = gh_start(|b| {
        let r = release("v2", true, false, vec![asset(b, "mod.jar", 9, None)]);
        (r.clone(), r)
    })
    .await;
    let err = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "no_matching_version");
}

#[tokio::test]
async fn a_checksum_comes_from_the_sibling_sha256_file_when_there_is_no_digest() {
    let base = gh_start(|b| {
        let r = release(
            "v1",
            false,
            false,
            vec![
                asset(b, "mod.jar", 9, None),
                asset(b, "mod.jar.sha256", 80, None),
            ],
        );
        (r.clone(), r)
    })
    .await;
    let resolved = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap();
    assert_eq!(
        resolved.files[0].sha256.as_deref(),
        Some(sha256_hex(b"mod bytes").as_str())
    );
}

#[tokio::test]
async fn several_files_that_fit_need_the_person_to_choose_one() {
    let base = gh_start(|b| {
        let r = release(
            "v1",
            false,
            false,
            vec![asset(b, "a.jar", 9, None), asset(b, "b.jar", 9, None)],
        );
        (r.clone(), r)
    })
    .await;
    let err: ModError = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "choose_asset");
    assert_eq!(err.status(), 409);
    assert_eq!(err.details().unwrap()["assets"], json!(["a.jar", "b.jar"]));

    let mut chosen = gh_ctx(&base, &[".jar"]);
    chosen.asset_name = Some("b.jar".to_owned());
    let resolved = GitHub.resolve("owner/repo", &chosen).await.unwrap();
    assert_eq!(resolved.files[0].name, "b.jar");
}

#[tokio::test]
async fn sources_and_sibling_files_are_never_the_mod() {
    let base = gh_start(|b| {
        let r = release(
            "v1",
            false,
            false,
            vec![
                asset(b, "mod-sources.jar", 9, None),
                asset(b, "mod-dev.jar", 9, None),
                asset(b, "readme.md", 9, None),
            ],
        );
        (r.clone(), r)
    })
    .await;
    let err = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "no_matching_asset");
}

#[tokio::test]
async fn the_archive_type_means_zip() {
    let base = gh_start(|b| {
        let r = release("v1", false, false, vec![asset(b, "pack.zip", 9, None)]);
        (r.clone(), r)
    })
    .await;
    let resolved = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &["archive"]))
        .await
        .unwrap();
    assert_eq!(resolved.files[0].name, "pack.zip");
}

#[tokio::test]
async fn assets_lists_what_fits_for_a_person_to_pick_from() {
    let base = gh_start(|b| {
        let r = release(
            "v1",
            false,
            false,
            vec![
                asset(b, "a.jar", 9, None),
                asset(b, "b.zip", 4, None),
                asset(b, "c.txt", 1, None),
            ],
        );
        (r.clone(), r)
    })
    .await;
    let list = GitHub
        .assets("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap();
    let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, vec!["a.jar"]);
    assert_eq!(list[0].size, Some(9));
}

#[tokio::test]
async fn the_token_is_needed_for_the_api_when_it_is_set() {
    let base = gh_start(digest_release).await;
    let mut without = gh_ctx(&base, &[".jar"]);
    without.github_token = None;
    let err = GitHub.resolve("owner/repo", &without).await.unwrap_err();
    assert_eq!(err.code(), "github_failed");
    // With the token the same request succeeds.
    GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_bad_reference_is_refused() {
    let base = gh_start(digest_release).await;
    for bad in ["owner", "a/b/c", "owner/..", "owner/repo@.."] {
        let err = GitHub
            .resolve(bad, &gh_ctx(&base, &[".jar"]))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "bad_ref", "{bad}");
    }
}

#[tokio::test]
async fn malformed_json_is_a_github_failure() {
    let base = start(|_| {
        Router::new().route(
            "/repos/{owner}/{repo}/releases/latest",
            get(|| async { "not json" }),
        )
    })
    .await;
    let err = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "github_failed");
}

#[tokio::test]
async fn an_answer_without_a_tag_is_a_release_this_panel_cannot_read() {
    let base = start(|_| {
        Router::new().route(
            "/repos/{owner}/{repo}/releases/latest",
            get(|| async { json_response(&json!({"assets": []})) }),
        )
    })
    .await;
    let err = GitHub.resolve("owner/repo", &ctx(&base)).await.unwrap_err();
    assert_eq!(err.code(), "github_failed");
    assert_eq!(
        err.message(),
        "GitHub sent a release this panel can't read."
    );
}

#[tokio::test]
async fn an_oversized_answer_is_refused_by_the_size_cap() {
    let big = vec![b' '; 5 * 1024 * 1024 + 16];
    let base = start(|_| {
        Router::new().route(
            "/repos/{owner}/{repo}/releases/latest",
            get(move || {
                let body = big.clone();
                async move { bytes_response(body) }
            }),
        )
    })
    .await;
    let err = GitHub.resolve("owner/repo", &ctx(&base)).await.unwrap_err();
    assert_eq!(err.code(), "github_failed");
    assert!(err.message().contains("bigger than the panel reads"));
}

#[tokio::test]
async fn a_redirect_of_the_api_to_a_private_address_is_refused() {
    let base = start(|_| {
        Router::new().route(
            "/repos/{owner}/{repo}/releases/latest",
            get(|| async { redirect("http://172.16.0.5/latest") }),
        )
    })
    .await;
    let err = GitHub.resolve("owner/repo", &ctx(&base)).await.unwrap_err();
    assert_eq!(err.code(), "refused");
}

#[tokio::test]
async fn a_checksum_file_that_redirects_to_a_private_address_is_refused() {
    let base = start(|b| {
        let r = release(
            "v1",
            false,
            false,
            vec![
                asset(&b, "mod.jar", 9, None),
                asset(&b, "mod.jar.sha256", 80, None),
            ],
        );
        let body = r.clone();
        Router::new()
            .route(
                "/repos/{owner}/{repo}/releases/latest",
                get(move || {
                    let body = body.clone();
                    async move { json_response(&body) }
                }),
            )
            .route(
                "/dl/mod.jar.sha256",
                get(|| async { redirect("http://10.9.8.7/checksum") }),
            )
    })
    .await;
    let err = GitHub
        .resolve("owner/repo", &gh_ctx(&base, &[".jar"]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "refused");
}
