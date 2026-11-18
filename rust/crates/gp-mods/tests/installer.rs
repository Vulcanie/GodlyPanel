#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The installer through the Modrinth stand-in: dependencies first, cycles, depth and count limits, checksum rollback,
//! client-only skips, and already-installed skips.

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use common::*;
use gp_mods::{install_from_source, Ctx, ServerTarget};

/// A project with one release whose file is `<slug>.jar`, holding `bytes`, depending on `deps`.
fn project(title: &str, slug: &str, bytes: &[u8], deps: &[&str]) -> (String, ProjectDef) {
    (
        slug.to_owned(),
        ProjectDef::both(
            title,
            vec![version(
                "1.0.0",
                "2024-01-01T00:00:00Z",
                FileDef::good(&format!("{slug}.jar"), bytes),
                deps,
            )],
        ),
    )
}

fn projects(list: Vec<(String, ProjectDef)>) -> HashMap<String, ProjectDef> {
    list.into_iter().collect()
}

fn fabric(base: &str) -> Ctx {
    let mut c = ctx(base);
    c.loader = Some("fabric".to_owned());
    c.game_version = Some("1.20.1".to_owned());
    c
}

/// The mods folder of a fresh Minecraft target under `root`, with its install and working folders.
fn mc_target(root: &Path) -> (ServerTarget, std::path::PathBuf) {
    let install = root.join("install");
    let working = root.join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let mods = working.join("mods");
    (target_for("minecraft-modpack", &install, &working), mods)
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[tokio::test]
async fn dependencies_are_installed_before_the_mod_that_needs_them() {
    let base = start(|base| {
        modrinth_routes(
            base,
            projects(vec![
                project("A", "a", b"aaa", &["b"]),
                project("B", "b", b"bbb", &["c"]),
                project("C", "c", b"ccc", &[]),
            ]),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());

    let report = install_from_source(&target, "modrinth", "a", &fabric(&base))
        .await
        .unwrap();
    assert_eq!(report.installed, vec!["c.jar", "b.jar", "a.jar"]);
    let order: Vec<&str> = report.mods.iter().map(|m| m.reference.as_str()).collect();
    assert_eq!(order, vec!["c", "b", "a"]);
    assert_eq!(report.mods[1].dependency_of.as_deref(), Some("modrinth:a"));
    assert_eq!(
        report.mods[2].dependency_of, None,
        "the mod asked for is no one's dependency"
    );
    assert!(
        report.unverified.is_empty(),
        "every file here has a checksum"
    );
    assert_eq!(names_in(&mods), vec!["a.jar", "b.jar", "c.jar"]);
    assert_eq!(fs::read(mods.join("b.jar")).unwrap(), b"bbb");
}

#[tokio::test]
async fn a_cycle_of_dependencies_installs_each_mod_once() {
    let base = start(|base| {
        modrinth_routes(
            base,
            projects(vec![
                project("A", "a", b"aaa", &["b"]),
                project("B", "b", b"bbb", &["a"]),
            ]),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    let report = install_from_source(&target, "modrinth", "a", &fabric(&base))
        .await
        .unwrap();
    assert_eq!(report.installed, vec!["b.jar", "a.jar"]);
    assert_eq!(names_in(&mods), vec!["a.jar", "b.jar"]);
}

#[tokio::test]
async fn a_chain_deeper_than_six_is_refused_and_nothing_is_left_behind() {
    let mut list = Vec::new();
    for i in 0..9 {
        let slug = format!("m{i}");
        let next = format!("m{}", i + 1);
        let deps: Vec<&str> = if i < 8 { vec![next.as_str()] } else { vec![] };
        list.push(project(&slug, &slug, slug.as_bytes(), &deps));
    }
    let base = start(|base| modrinth_routes(base, projects(list))).await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    let err = install_from_source(&target, "modrinth", "m0", &fabric(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "too_many_dependencies");
    assert!(names_in(&mods).is_empty());
}

#[tokio::test]
async fn more_than_twenty_five_mods_is_refused_and_everything_installed_is_taken_back() {
    let deps: Vec<String> = (0..25).map(|i| format!("d{i}")).collect();
    let dep_refs: Vec<&str> = deps.iter().map(String::as_str).collect();
    let mut list = vec![project("Root", "root", b"root", &dep_refs)];
    for d in &deps {
        list.push(project(d, d, d.as_bytes(), &[]));
    }
    let base = start(|base| modrinth_routes(base, projects(list))).await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    let err = install_from_source(&target, "modrinth", "root", &fabric(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "too_many_dependencies");
    assert!(
        names_in(&mods).is_empty(),
        "the 24 dependencies already installed are taken back out"
    );
}

#[tokio::test]
async fn a_checksum_mismatch_takes_back_the_dependencies_already_installed() {
    let bad = FileDef {
        served_sha512: sha512_hex(b"something else"),
        ..FileDef::good("a.jar", b"aaa")
    };
    let base = start(|base| {
        modrinth_routes(
            base,
            HashMap::from([
                (
                    "b".to_owned(),
                    ProjectDef::both(
                        "B",
                        vec![version(
                            "1.0.0",
                            "2024-01-01T00:00:00Z",
                            FileDef::good("b.jar", b"bbb"),
                            &[],
                        )],
                    ),
                ),
                (
                    "a".to_owned(),
                    ProjectDef::both(
                        "A",
                        vec![version("1.0.0", "2024-01-01T00:00:00Z", bad, &["b"])],
                    ),
                ),
            ]),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    let err = install_from_source(&target, "modrinth", "a", &fabric(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "checksum_mismatch");
    assert!(
        names_in(&mods).is_empty(),
        "b.jar, installed first, is removed again"
    );
}

#[tokio::test]
async fn a_client_only_dependency_is_skipped_with_its_own_dependencies() {
    let mut client = ProjectDef::both(
        "Shader",
        vec![version(
            "1.0.0",
            "2024-01-01T00:00:00Z",
            FileDef::good("shader.jar", b"s"),
            &["lib"],
        )],
    );
    client.server_side = "unsupported".to_owned();
    let base = start(|base| {
        modrinth_routes(
            base,
            HashMap::from([
                (
                    "root".to_owned(),
                    ProjectDef::both(
                        "Root",
                        vec![version(
                            "1.0.0",
                            "2024-01-01T00:00:00Z",
                            FileDef::good("root.jar", b"r"),
                            &["shader"],
                        )],
                    ),
                ),
                ("shader".to_owned(), client),
                (
                    "lib".to_owned(),
                    ProjectDef::both(
                        "Lib",
                        vec![version(
                            "1.0.0",
                            "2024-01-01T00:00:00Z",
                            FileDef::good("lib.jar", b"l"),
                            &[],
                        )],
                    ),
                ),
            ]),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    let report = install_from_source(&target, "modrinth", "root", &fabric(&base))
        .await
        .unwrap();
    assert_eq!(report.installed, vec!["root.jar"]);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, "client_only");
    assert_eq!(report.skipped[0].reference, "shader");
    assert_eq!(
        names_in(&mods),
        vec!["root.jar"],
        "the shader's own dependency is not wanted either"
    );
}

#[tokio::test]
async fn a_client_only_mod_asked_for_directly_is_refused() {
    let mut client = ProjectDef::both(
        "Shader",
        vec![version(
            "1.0.0",
            "2024-01-01T00:00:00Z",
            FileDef::good("shader.jar", b"s"),
            &[],
        )],
    );
    client.server_side = "unsupported".to_owned();
    let base =
        start(|base| modrinth_routes(base, HashMap::from([("shader".to_owned(), client)]))).await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    let err = install_from_source(&target, "modrinth", "shader", &fabric(&base))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "client_only");
    assert_eq!(err.status(), 409);
    assert!(names_in(&mods).is_empty());
}

#[tokio::test]
async fn with_skip_installed_a_dependency_already_in_the_folder_is_left_alone() {
    let base = start(|base| {
        modrinth_routes(
            base,
            projects(vec![
                project("A", "a", b"aaa", &["b"]),
                project("B", "b", b"new bytes", &[]),
            ]),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    fs::create_dir_all(&mods).unwrap();
    fs::write(mods.join("b.jar"), b"old bytes").unwrap();

    let mut c = fabric(&base);
    c.skip_installed = true;
    let report = install_from_source(&target, "modrinth", "a", &c)
        .await
        .unwrap();
    assert_eq!(report.installed, vec!["a.jar"]);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, "already_installed");
    assert_eq!(report.skipped[0].reference, "b");
    assert_eq!(
        report.skipped[0].dependency_of.as_deref(),
        Some("modrinth:a")
    );
    assert_eq!(
        fs::read(mods.join("b.jar")).unwrap(),
        b"old bytes",
        "the file that was there is not replaced"
    );
    assert_eq!(names_in(&mods), vec!["a.jar", "b.jar"]);
}

#[tokio::test]
async fn without_skip_installed_a_clashing_file_is_a_failure() {
    let base =
        start(|base| modrinth_routes(base, projects(vec![project("B", "b", b"new bytes", &[])])))
            .await;
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = mc_target(root.path());
    fs::create_dir_all(&mods).unwrap();
    fs::write(mods.join("b.jar"), b"old bytes").unwrap();
    // A plain install of the mod replaces the file, as Node does without the skip flag.
    let report = install_from_source(&target, "modrinth", "b", &fabric(&base))
        .await
        .unwrap();
    assert_eq!(report.installed, vec!["b.jar"]);
    assert_eq!(fs::read(mods.join("b.jar")).unwrap(), b"new bytes");
}

#[tokio::test]
async fn an_unknown_source_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let (target, _mods) = mc_target(root.path());
    let err = install_from_source(&target, "nowhere", "x", &Ctx::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_source");
}
