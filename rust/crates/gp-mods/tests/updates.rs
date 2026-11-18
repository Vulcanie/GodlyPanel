#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Update checks (the statuses and the 50-entry and three-at-a-time limits) and applying an update, which restores the old
//! files when the new version can't be installed.

mod common;

use std::collections::HashMap;
use std::fs;

use common::*;
use gp_mods::lock::{LockEntry, ModLocks};
use gp_mods::{
    apply_update, check_updates, install_from_source, record_installed, set_mod_enabled,
    ServerTarget, Status,
};

fn stub_projects() -> HashMap<String, ProjectDef> {
    let bad_new = FileDef {
        served_sha512: sha512_hex(b"not what was served"),
        ..FileDef::good("broken-2.0.0.jar", b"broken 2.0.0")
    };
    HashMap::from([
        (
            "sodium".to_owned(),
            ProjectDef::both(
                "Sodium",
                vec![
                    version(
                        "0.5.8",
                        "2024-01-01T00:00:00Z",
                        FileDef::good("sodium-0.5.8.jar", b"sodium 0.5.8"),
                        &[],
                    ),
                    version(
                        "0.6.0",
                        "2024-06-01T00:00:00Z",
                        FileDef::good("sodium-0.6.0.jar", b"sodium 0.6.0"),
                        &[],
                    ),
                ],
            ),
        ),
        (
            "lithium".to_owned(),
            ProjectDef::both(
                "Lithium",
                vec![version(
                    "0.1.0",
                    "2024-01-01T00:00:00Z",
                    FileDef::good("lithium-0.1.0.jar", b"lithium"),
                    &[],
                )],
            ),
        ),
        (
            "broken".to_owned(),
            ProjectDef::both(
                "Broken",
                vec![
                    version(
                        "1.0.0",
                        "2024-01-01T00:00:00Z",
                        FileDef::good("broken-1.0.0.jar", b"broken 1.0.0"),
                        &[],
                    ),
                    version("2.0.0", "2024-06-01T00:00:00Z", bad_new, &[]),
                ],
            ),
        ),
    ])
}

fn fabric(base: &str) -> gp_mods::Ctx {
    let mut c = ctx(base);
    c.loader = Some("fabric".to_owned());
    c.game_version = Some("1.20.1".to_owned());
    c
}

/// Installs a reference the way the routes do, then records it in the lock under the target's server name.
async fn install_and_record(
    locks: &ModLocks,
    target: &ServerTarget,
    c: &gp_mods::Ctx,
    reference: &str,
) {
    let report = install_from_source(target, "modrinth", reference, c)
        .await
        .unwrap();
    record_installed(locks, target, &report).unwrap();
}

struct World {
    _root: tempfile::TempDir,
    target: ServerTarget,
    mods: std::path::PathBuf,
    locks: ModLocks,
}

fn world() -> World {
    let root = tempfile::tempdir().unwrap();
    let install = root.path().join("install");
    let working = root.path().join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let target = target_for("minecraft-modpack", &install, &working);
    let mods = target.mods_dir.clone();
    let locks = ModLocks::new(root.path().join("data"));
    World {
        _root: root,
        target,
        mods,
        locks,
    }
}

fn manual_entry() -> LockEntry {
    LockEntry {
        id: "url:https://files.example.org/a.jar".to_owned(),
        source: "url".to_owned(),
        reference: "https://files.example.org/a.jar".to_owned(),
        version: String::new(),
        side: "both".to_owned(),
        names: vec!["a.jar".to_owned()],
        files: Vec::new(),
        dependency_of: Vec::new(),
        installed_at: "2024-01-01T00:00:00.000Z".to_owned(),
    }
}

#[tokio::test]
async fn a_check_reports_update_current_manual_and_error_rows() {
    let base = start(|base| modrinth_routes(base, stub_projects())).await;
    let w = world();
    let c = fabric(&base);
    install_and_record(&w.locks, &w.target, &c, "sodium@0.5.8").await;
    install_and_record(&w.locks, &w.target, &c, "lithium").await;
    w.locks.add("srv", manual_entry()).unwrap();
    let mut gone = manual_entry();
    gone.id = "modrinth:gone".to_owned();
    gone.source = "modrinth".to_owned();
    gone.reference = "gone".to_owned();
    gone.version = "1.0.0".to_owned();
    gone.names = vec!["gone.jar".to_owned()];
    w.locks.add("srv", gone).unwrap();

    let rows = check_updates(&w.locks, "srv", &c).await;
    assert_eq!(rows.len(), 4);
    let by_id = |id: &str| rows.iter().find(|r| r.id == id).unwrap();

    let sodium = by_id("modrinth:sodium");
    assert_eq!(sodium.status, Status::Update);
    assert_eq!(sodium.current, "0.5.8");
    assert_eq!(sodium.latest.as_deref(), Some("0.6.0"));
    assert_eq!(sodium.status.as_str(), "update");

    let lithium = by_id("modrinth:lithium");
    assert_eq!(lithium.status, Status::Current);
    assert_eq!(lithium.latest.as_deref(), Some("0.1.0"));

    let url = by_id("url:https://files.example.org/a.jar");
    assert_eq!(url.status, Status::Manual);
    assert!(url.latest.is_none());

    let gone_row = by_id("modrinth:gone");
    assert_eq!(gone_row.status, Status::Error);
    assert_eq!(gone_row.error.as_ref().unwrap().code, "not_found");
    assert_eq!(
        gone_row.name, "gone.jar",
        "the name is the first file's name"
    );
}

#[tokio::test]
async fn a_check_reads_at_most_fifty_entries_in_lock_order() {
    let base = start(|base| modrinth_routes(base, stub_projects())).await;
    let w = world();
    for i in 0..55 {
        let mut e = manual_entry();
        e.id = format!("url:https://files.example.org/{i}.jar");
        e.reference = e.id.trim_start_matches("url:").to_owned();
        e.names = vec![format!("{i}.jar")];
        w.locks.add("many", e).unwrap();
    }
    let rows = check_updates(&w.locks, "many", &fabric(&base)).await;
    assert_eq!(rows.len(), 50);
    assert_eq!(rows[0].id, "url:https://files.example.org/0.jar");
    assert_eq!(rows[49].id, "url:https://files.example.org/49.jar");
}

#[tokio::test]
async fn applying_an_update_moves_to_the_newest_version_and_records_it() {
    let base = start(|base| modrinth_routes(base, stub_projects())).await;
    let w = world();
    let c = fabric(&base);
    install_and_record(&w.locks, &w.target, &c, "sodium@0.5.8").await;
    assert!(w.mods.join("sodium-0.5.8.jar").is_file());

    let outcome = apply_update(&w.locks, &w.target, "modrinth:sodium", &c)
        .await
        .unwrap();
    assert_eq!(outcome.id, "modrinth:sodium");
    assert_eq!(outcome.from, "0.5.8");
    assert_eq!(outcome.to, "0.6.0");
    assert_eq!(outcome.installed, vec!["sodium-0.6.0.jar"]);

    assert!(
        !w.mods.join("sodium-0.5.8.jar").exists(),
        "the old file is removed"
    );
    assert_eq!(
        fs::read(w.mods.join("sodium-0.6.0.jar")).unwrap(),
        b"sodium 0.6.0"
    );
    let recorded = w
        .locks
        .read("srv")
        .into_iter()
        .find(|m| m.id == "modrinth:sodium")
        .unwrap();
    assert_eq!(recorded.version, "0.6.0");
    assert_eq!(recorded.names, vec!["sodium-0.6.0.jar"]);
}

#[tokio::test]
async fn a_failed_update_puts_the_old_files_back_exactly_and_leaves_the_lock_alone() {
    let base = start(|base| modrinth_routes(base, stub_projects())).await;
    let w = world();
    let c = fabric(&base);
    install_and_record(&w.locks, &w.target, &c, "broken@1.0.0").await;
    let before_lock = w.locks.read("srv");

    let err = apply_update(&w.locks, &w.target, "modrinth:broken", &c)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "checksum_mismatch");

    assert_eq!(
        fs::read(w.mods.join("broken-1.0.0.jar")).unwrap(),
        b"broken 1.0.0",
        "the old bytes are back"
    );
    assert!(
        !w.mods.join("broken-2.0.0.jar").exists(),
        "nothing of the new version is left behind"
    );
    assert_eq!(
        w.locks.read("srv"),
        before_lock,
        "the lock is exactly as it was"
    );
}

#[tokio::test]
async fn an_update_is_refused_when_it_is_not_needed_or_not_possible() {
    let base = start(|base| modrinth_routes(base, stub_projects())).await;
    let w = world();
    let c = fabric(&base);
    install_and_record(&w.locks, &w.target, &c, "lithium").await;
    w.locks.add("srv", manual_entry()).unwrap();

    let current = apply_update(&w.locks, &w.target, "modrinth:lithium", &c)
        .await
        .unwrap_err();
    assert_eq!(current.code(), "up_to_date");
    assert_eq!(current.status(), 409);

    let manual = apply_update(
        &w.locks,
        &w.target,
        "url:https://files.example.org/a.jar",
        &c,
    )
    .await
    .unwrap_err();
    assert_eq!(manual.code(), "manual_update");

    let unknown = apply_update(&w.locks, &w.target, "modrinth:nothing", &c)
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), "not_found");
    assert_eq!(unknown.status(), 404);
}

#[tokio::test]
async fn a_disabled_mod_is_still_disabled_after_it_is_updated() {
    let base = start(|base| modrinth_routes(base, stub_projects())).await;
    let w = world();
    let c = fabric(&base);
    install_and_record(&w.locks, &w.target, &c, "sodium@0.5.8").await;
    set_mod_enabled(&w.target, "sodium-0.5.8.jar", false).unwrap();

    apply_update(&w.locks, &w.target, "modrinth:sodium", &c)
        .await
        .unwrap();
    assert!(!w.mods.join("sodium-0.6.0.jar").exists());
    assert!(w.mods.join("sodium-0.6.0.jar.disabled").is_file());
}
