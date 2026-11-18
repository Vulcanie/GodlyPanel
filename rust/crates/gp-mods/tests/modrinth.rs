#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Modrinth: resolve (newest release, pins, loader and game filters, sides, dependencies), search, and the refusals.

mod common;

use std::collections::HashMap;

use axum::routing::get;
use axum::Router;
use common::*;
use gp_mods::sources::modrinth::Modrinth;
use gp_mods::{ModSource, Side};

fn sodium(versions: Vec<common::VersionDef>) -> HashMap<String, ProjectDef> {
    HashMap::from([("sodium".to_owned(), ProjectDef::both("Sodium", versions))])
}

fn fabric_ctx(base: &str) -> gp_mods::Ctx {
    let mut c = ctx(base);
    c.loader = Some("fabric".to_owned());
    c.game_version = Some("1.20.1".to_owned());
    c
}

#[tokio::test]
async fn resolve_success_names_the_file_checksum_and_dependencies() {
    let bytes = b"sodium jar bytes";
    let base = start(|base| {
        modrinth_routes(
            base,
            sodium(vec![version(
                "1.0.0",
                "2024-01-01T00:00:00.000Z",
                FileDef::good("sodium-1.0.0.jar", bytes),
                &["fabric-api"],
            )]),
        )
    })
    .await;

    let resolved = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap();
    assert_eq!(resolved.source, "modrinth");
    assert_eq!(resolved.reference, "sodium");
    assert_eq!(resolved.name, "Sodium");
    assert_eq!(resolved.version, "1.0.0");
    assert_eq!(resolved.side, Side::Both);
    assert_eq!(resolved.files.len(), 1);
    let file = &resolved.files[0];
    assert_eq!(file.name, "sodium-1.0.0.jar");
    assert_eq!(file.size, Some(bytes.len() as u64));
    assert_eq!(file.sha512.as_deref(), Some(sha512_hex(bytes).as_str()));
    assert_eq!(resolved.dependencies.len(), 1);
    assert_eq!(resolved.dependencies[0].source, "modrinth");
    assert_eq!(resolved.dependencies[0].reference, "fabric-api");
}

#[tokio::test]
async fn the_newest_release_is_chosen_by_publish_date() {
    let base = start(|base| {
        modrinth_routes(
            base,
            sodium(vec![
                version(
                    "1.0.0",
                    "2024-01-01T00:00:00Z",
                    FileDef::good("a.jar", b"a"),
                    &[],
                ),
                version(
                    "1.1.0",
                    "2024-03-01T00:00:00Z",
                    FileDef::good("b.jar", b"b"),
                    &[],
                ),
                // A beta newer than both is not a release, so it is not the one chosen.
                VersionDef {
                    version_type: "beta".to_owned(),
                    ..version(
                        "2.0.0-beta",
                        "2024-06-01T00:00:00Z",
                        FileDef::good("c.jar", b"c"),
                        &[],
                    )
                },
            ]),
        )
    })
    .await;
    let resolved = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap();
    assert_eq!(resolved.version, "1.1.0");
}

#[tokio::test]
async fn a_pinned_version_is_the_one_installed_and_a_missing_pin_is_refused() {
    let base = start(|base| {
        modrinth_routes(
            base,
            sodium(vec![
                version(
                    "1.0.0",
                    "2024-01-01T00:00:00Z",
                    FileDef::good("a.jar", b"a"),
                    &[],
                ),
                version(
                    "1.1.0",
                    "2024-03-01T00:00:00Z",
                    FileDef::good("b.jar", b"b"),
                    &[],
                ),
            ]),
        )
    })
    .await;
    let pinned = Modrinth
        .resolve("sodium@1.0.0", &fabric_ctx(&base))
        .await
        .unwrap();
    assert_eq!(pinned.version, "1.0.0");
    assert_eq!(pinned.reference, "sodium@1.0.0");

    let err = Modrinth
        .resolve("sodium@9.9.9", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_found");
    assert_eq!(err.status(), 404);
}

#[tokio::test]
async fn a_version_for_another_loader_is_never_picked() {
    let forge_only = VersionDef {
        loaders: vec!["forge".to_owned()],
        ..version(
            "9.0.0",
            "2025-01-01T00:00:00Z",
            FileDef::good("forge.jar", b"f"),
            &[],
        )
    };
    let base = start(|base| {
        modrinth_routes(
            base,
            sodium(vec![
                version(
                    "1.0.0",
                    "2024-01-01T00:00:00Z",
                    FileDef::good("fabric.jar", b"x"),
                    &[],
                ),
                forge_only,
            ]),
        )
    })
    .await;
    let resolved = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap();
    assert_eq!(resolved.version, "1.0.0");

    let pinned_forge = Modrinth
        .resolve("sodium@9.0.0", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(pinned_forge.code(), "not_found");
}

#[tokio::test]
async fn nothing_that_fits_is_no_matching_version() {
    let forge_only = VersionDef {
        loaders: vec!["forge".to_owned()],
        ..version(
            "1.0.0",
            "2024-01-01T00:00:00Z",
            FileDef::good("f.jar", b"f"),
            &[],
        )
    };
    let base = start(|base| modrinth_routes(base, sodium(vec![forge_only]))).await;
    let err = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "no_matching_version");
}

#[tokio::test]
async fn a_server_unsupported_project_is_for_players_only() {
    let mut project = ProjectDef::both(
        "Client Thing",
        vec![version(
            "1.0.0",
            "2024-01-01T00:00:00Z",
            FileDef::good("c.jar", b"c"),
            &[],
        )],
    );
    project.server_side = "unsupported".to_owned();
    let base =
        start(|base| modrinth_routes(base, HashMap::from([("clientthing".to_owned(), project)])))
            .await;
    let resolved = Modrinth
        .resolve("clientthing", &fabric_ctx(&base))
        .await
        .unwrap();
    assert_eq!(resolved.side, Side::Client);
}

#[tokio::test]
async fn an_unknown_project_is_not_found() {
    let base = start(|base| modrinth_routes(base, HashMap::new())).await;
    let err = Modrinth
        .resolve("nobody", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_found");
    assert_eq!(err.status(), 404);
    assert_eq!(err.message(), "Modrinth has no project nobody.");
}

#[tokio::test]
async fn a_bad_reference_is_refused_before_anything_is_requested() {
    let base = start(|base| modrinth_routes(base, HashMap::new())).await;
    let err = Modrinth
        .resolve("../etc", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_ref");
    let empty_pin = Modrinth
        .resolve("sodium@", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(empty_pin.code(), "bad_ref");
}

#[tokio::test]
async fn a_listing_without_a_sha512_is_an_incomplete_answer() {
    let bad = FileDef {
        served_sha512: "not-a-hash".to_owned(),
        ..FileDef::good("x.jar", b"x")
    };
    let base = start(|base| {
        modrinth_routes(
            base,
            sodium(vec![version("1.0.0", "2024-01-01T00:00:00Z", bad, &[])]),
        )
    })
    .await;
    let err = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_answer");
}

#[tokio::test]
async fn malformed_json_is_a_modrinth_failure() {
    let base =
        start(|_| Router::new().route("/v2/project/{slug}", get(|| async { "{not json" }))).await;
    let err = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "modrinth_failed");
    assert_eq!(err.message(), "Modrinth sent a reply that isn't JSON.");
}

#[tokio::test]
async fn an_oversized_answer_is_refused_by_the_size_cap() {
    let big = vec![b' '; 5 * 1024 * 1024 + 16];
    let base = start(|_| {
        Router::new().route(
            "/v2/project/{slug}",
            get(move || {
                let body = big.clone();
                async move { bytes_response(body) }
            }),
        )
    })
    .await;
    let err = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "modrinth_failed");
    assert!(err.message().contains("bigger than the panel reads"));
}

#[tokio::test]
async fn a_redirect_to_a_private_address_is_refused() {
    let base = start(|_| {
        Router::new().route(
            "/v2/project/{slug}",
            get(|| async { redirect("http://10.0.0.1:81/project") }),
        )
    })
    .await;
    let err = Modrinth
        .resolve("sodium", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "refused");
}

#[tokio::test]
async fn search_returns_the_hits_with_their_slugs() {
    let base = start(|base| {
        modrinth_routes(base, sodium(vec![])).route(
            "/v2/search",
            get(|| async {
                json_response(&serde_json::json!({
                    "hits": [
                        {"slug": "sodium", "title": "Sodium", "description": "Renderer"},
                        {"slug": "bad slug!", "title": "Skipped"},
                        {"title": "No slug"}
                    ]
                }))
            }),
        )
    })
    .await;
    let hits = Modrinth.search("sodium", &fabric_ctx(&base)).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].reference, "sodium");
    assert_eq!(hits[0].name, "Sodium");
    assert_eq!(hits[0].description, "Renderer");

    let empty = Modrinth
        .search("   ", &fabric_ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(empty.code(), "bad_query");
}
