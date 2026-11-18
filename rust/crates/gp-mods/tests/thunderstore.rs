#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Thunderstore: package lookup, pins, dependencies, the refusals, and the Valheim install (framework first, dependencies, then
//! the mod, each unpacked into the plugins folder).

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Path as AxPath, State};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use common::*;
use gp_mods::sources::thunderstore::Thunderstore;
use gp_mods::{install_from_source, ModSource, Side};
use serde_json::{json, Value};

#[derive(Clone)]
struct Ts {
    packages: Arc<HashMap<String, Value>>,
    downloads: Arc<HashMap<String, Vec<u8>>>,
}

/// A package answer. The first entry is the latest version; each entry is (version, download address, dependencies).
fn package(full_name: &str, versions: &[(&str, String, &[&str])]) -> Value {
    let to_json = |(number, url, deps): &(&str, String, &[&str])| {
        json!({
            "version_number": number,
            "download_url": url,
            "dependencies": deps,
        })
    };
    let all: Vec<Value> = versions.iter().map(to_json).collect();
    json!({
        "full_name": full_name,
        "latest": all[0],
        "versions": all,
    })
}

async fn ts_package(
    State(s): State<Ts>,
    AxPath((owner, name)): AxPath<(String, String)>,
) -> Response {
    match s.packages.get(&format!("{owner}/{name}")) {
        Some(p) => json_response(p),
        None => status_only(404),
    }
}

async fn ts_download(State(s): State<Ts>, AxPath(file): AxPath<String>) -> Response {
    match s.downloads.get(&file) {
        Some(bytes) => bytes_response(bytes.clone()),
        None => status_only(404),
    }
}

/// Starts a stand-in. `build` gets the base and returns the packages and the downloads it serves.
async fn ts_start(
    build: impl FnOnce(&str) -> (HashMap<String, Value>, HashMap<String, Vec<u8>>) + Send + 'static,
) -> String {
    start(move |base| {
        let (packages, downloads) = build(&base);
        Router::new()
            .route("/api/experimental/package/{owner}/{name}/", get(ts_package))
            .route("/dl/{file}", get(ts_download))
            .with_state(Ts {
                packages: Arc::new(packages),
                downloads: Arc::new(downloads),
            })
    })
    .await
}

fn owner_name_package(base: &str) -> HashMap<String, Value> {
    HashMap::from([(
        "Owner/Name".to_owned(),
        package(
            "Owner-Name",
            &[
                (
                    "1.2.0",
                    format!("{base}/dl/Owner-Name-1.2.0.zip"),
                    &["Dep-Lib-1.0.0"],
                ),
                ("1.1.0", format!("{base}/dl/Owner-Name-1.1.0.zip"), &[]),
            ],
        ),
    )])
}

#[tokio::test]
async fn resolve_gives_the_latest_version_with_its_zip_and_its_dependencies() {
    let base = ts_start(|b| (owner_name_package(b), HashMap::new())).await;
    let resolved = Thunderstore
        .resolve("Owner-Name", &ctx(&base))
        .await
        .unwrap();
    assert_eq!(resolved.source, "thunderstore");
    assert_eq!(resolved.reference, "Owner-Name");
    assert_eq!(resolved.name, "Owner-Name");
    assert_eq!(resolved.version, "1.2.0");
    assert_eq!(resolved.side, Side::Both);
    assert_eq!(resolved.files[0].name, "Owner-Name.zip");
    assert_eq!(
        resolved.files[0].url,
        format!("{base}/dl/Owner-Name-1.2.0.zip")
    );
    assert_eq!(resolved.dependencies.len(), 1);
    assert_eq!(resolved.dependencies[0].source, "thunderstore");
    assert_eq!(resolved.dependencies[0].reference, "Dep-Lib-1.0.0");
}

#[tokio::test]
async fn a_pinned_version_must_be_one_the_package_has() {
    let base = ts_start(|b| (owner_name_package(b), HashMap::new())).await;
    let pinned = Thunderstore
        .resolve("Owner-Name-1.1.0", &ctx(&base))
        .await
        .unwrap();
    assert_eq!(pinned.version, "1.1.0");
    assert_eq!(pinned.reference, "Owner-Name-1.1.0");

    let missing = Thunderstore
        .resolve("Owner-Name-9.9.9", &ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(missing.code(), "not_found");
    assert_eq!(
        missing.message(),
        "Thunderstore has no version 9.9.9 of Owner-Name."
    );
}

#[tokio::test]
async fn an_unknown_package_is_not_found() {
    let base = ts_start(|b| (owner_name_package(b), HashMap::new())).await;
    let err = Thunderstore
        .resolve("Nobody-Nothing", &ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_found");
    assert_eq!(err.status(), 404);
    assert_eq!(err.message(), "Thunderstore has no package Nobody-Nothing.");
}

#[tokio::test]
async fn a_page_address_is_not_a_package_name() {
    let base = ts_start(|b| (owner_name_package(b), HashMap::new())).await;
    let err = Thunderstore
        .resolve(
            "https://thunderstore.io/c/valheim/p/Owner/Name/",
            &ctx(&base),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_package");
}

#[tokio::test]
async fn malformed_json_is_a_thunderstore_failure() {
    let base = start(|_| {
        Router::new().route(
            "/api/experimental/package/{owner}/{name}/",
            get(|| async { "{oops" }),
        )
    })
    .await;
    let err = Thunderstore
        .resolve("Owner-Name", &ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "thunderstore_failed");
    assert_eq!(err.message(), "Thunderstore sent a reply that isn't JSON.");
}

#[tokio::test]
async fn an_oversized_answer_is_refused_by_the_size_cap() {
    let big = vec![b' '; 5 * 1024 * 1024 + 16];
    let base = start(|_| {
        Router::new().route(
            "/api/experimental/package/{owner}/{name}/",
            get(move || {
                let body = big.clone();
                async move { bytes_response(body) }
            }),
        )
    })
    .await;
    let err = Thunderstore
        .resolve("Owner-Name", &ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "thunderstore_failed");
    assert!(err.message().contains("bigger than the panel reads"));
}

#[tokio::test]
async fn a_redirect_to_a_private_address_is_refused() {
    let base = start(|_| {
        Router::new().route(
            "/api/experimental/package/{owner}/{name}/",
            get(|| async { redirect("http://127.0.0.2:9/api") }),
        )
    })
    .await;
    // 127.0.0.2 is not the loopback address the test allows, so the hop is refused.
    let err = Thunderstore
        .resolve("Owner-Name", &ctx(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "refused");
}

/// The zip a Thunderstore package ships: one folder with the given files in it.
fn package_zip(dir: &Path, name: &str, folder: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let entries: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(rel, bytes)| (format!("{folder}/{rel}"), bytes.to_vec()))
        .collect();
    let borrowed: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let zip = make_zip(dir, name, &borrowed);
    fs::read(zip).unwrap()
}

#[tokio::test]
async fn valheim_install_puts_bepinex_in_first_then_dependencies_then_the_mod() {
    let work = tempfile::tempdir().unwrap();
    let framework_zip = package_zip(
        work.path(),
        "framework.zip",
        "BepInExPack_Valheim",
        &[
            ("BepInEx/core/BepInEx.dll", b"core"),
            ("manifest.json", b"{}"),
            ("README.md", b"read me"),
        ],
    );
    let dep_zip = package_zip(work.path(), "dep.zip", "Dep-Lib", &[("Dep.dll", b"dep")]);
    let mod_zip = package_zip(
        work.path(),
        "mod.zip",
        "Owner-Name",
        &[("Owner.dll", b"mod")],
    );

    let base = ts_start(move |b| {
        let packages = HashMap::from([
            (
                "denikson/BepInExPack_Valheim".to_owned(),
                package(
                    "denikson-BepInExPack_Valheim",
                    &[("5.4.2", format!("{b}/dl/framework.zip"), &[])],
                ),
            ),
            (
                "Dep/Lib".to_owned(),
                package("Dep-Lib", &[("1.0.0", format!("{b}/dl/dep.zip"), &[])]),
            ),
            (
                "Owner/Name".to_owned(),
                package(
                    "Owner-Name",
                    &[("1.2.0", format!("{b}/dl/mod.zip"), &["Dep-Lib-1.0.0"])],
                ),
            ),
        ]);
        let downloads = HashMap::from([
            ("framework.zip".to_owned(), framework_zip),
            ("dep.zip".to_owned(), dep_zip),
            ("mod.zip".to_owned(), mod_zip),
        ]);
        (packages, downloads)
    })
    .await;

    let install = work.path().join("install");
    let working = work.path().join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let target = target_for("valheim", &install, &working);
    let report = install_from_source(&target, "thunderstore", "Owner-Name", &ctx(&base))
        .await
        .unwrap();

    assert_eq!(
        report.installed,
        vec![
            "denikson-BepInExPack_Valheim 5.4.2",
            "Dep-Lib 1.0.0",
            "Owner-Name 1.2.0"
        ]
    );
    assert!(
        working.join("BepInEx/core/BepInEx.dll").is_file(),
        "the framework's game files are next to the server"
    );
    assert!(
        !working.join("manifest.json").exists(),
        "the framework's manifest is left out"
    );
    assert!(
        !working.join("README.md").exists(),
        "the framework's readme is left out"
    );
    assert!(working
        .join("BepInEx/plugins/Dep-Lib/Dep-Lib/Dep.dll")
        .is_file());
    assert!(working
        .join("BepInEx/plugins/Owner-Name/Owner-Name/Owner.dll")
        .is_file());
    assert_eq!(
        report.mods.len(),
        1,
        "a self-installing source reports one entry"
    );
}

#[tokio::test]
async fn a_second_install_leaves_the_framework_alone_and_skips_repeat_dependencies() {
    let work = tempfile::tempdir().unwrap();
    let mod_zip = package_zip(
        work.path(),
        "mod.zip",
        "Owner-Name",
        &[("Owner.dll", b"mod")],
    );
    let base = ts_start(move |b| {
        let packages = HashMap::from([(
            "Owner/Name".to_owned(),
            package("Owner-Name", &[("1.2.0", format!("{b}/dl/mod.zip"), &[])]),
        )]);
        (packages, HashMap::from([("mod.zip".to_owned(), mod_zip)]))
    })
    .await;
    let install = work.path().join("install");
    let working = work.path().join("working");
    fs::create_dir_all(working.join("BepInEx").join("core")).unwrap();
    fs::create_dir_all(&install).unwrap();
    let target = target_for("valheim", &install, &working);
    let report = install_from_source(&target, "thunderstore", "Owner-Name", &ctx(&base))
        .await
        .unwrap();
    assert_eq!(report.installed, vec!["Owner-Name 1.2.0"]);
}
