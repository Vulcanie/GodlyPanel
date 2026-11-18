#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Steam Workshop source: the item number, the refusals, and (on Windows) the SteamCMD run through a stand-in batch file.

mod common;

#[cfg(windows)]
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};

use gp_mods::sources::workshop::Workshop;
use gp_mods::{install_from_source, Ctx, ModSource, Side};

#[tokio::test]
async fn a_workshop_item_is_resolved_from_its_digits_alone() {
    let resolved = Workshop
        .resolve("1234567890", &Ctx::default())
        .await
        .unwrap();
    assert_eq!(resolved.source, "workshop");
    assert_eq!(resolved.reference, "1234567890");
    assert_eq!(resolved.name, "Workshop item 1234567890");
    assert_eq!(resolved.version, "");
    assert_eq!(resolved.side, Side::Both);
    assert!(resolved.files.is_empty() && resolved.dependencies.is_empty());
}

#[tokio::test]
async fn an_item_number_that_is_not_digits_is_refused() {
    for bad in ["12", "12a", "1234567890123", "https://steamcommunity.com/x"] {
        let err = Workshop.resolve(bad, &Ctx::default()).await.unwrap_err();
        assert_eq!(err.code(), "bad_id", "{bad}");
    }
}

#[tokio::test]
async fn a_game_without_workshop_support_refuses_the_install() {
    let root = tempfile::tempdir().unwrap();
    let install = root.path().join("install");
    let working = root.path().join("working");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&working).unwrap();
    let target = common::target_for("minecraft-modpack", &install, &working);
    let err = install_from_source(&target, "workshop", "1234567", &Ctx::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unsupported");
}

#[tokio::test]
async fn without_steamcmd_the_install_says_so() {
    let root = tempfile::tempdir().unwrap();
    let install = root.path().join("install");
    let working = root.path().join("working");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&working).unwrap();
    let target = common::target_for("conan", &install, &working);
    let err = install_from_source(&target, "workshop", "1234567", &Ctx::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "no_steamcmd");

    let missing = gp_mods::ServerTarget::new(
        "srv",
        gp_mods::template("conan").unwrap(),
        Some(&install),
        Some(&working),
        Some(root.path().join("no-such-steamcmd.bat")),
    )
    .unwrap();
    let err = install_from_source(&missing, "workshop", "1234567", &Ctx::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "no_steamcmd");
}

/// A stand-in for SteamCMD: a batch file that writes one .pak into the install folder it is given and prints what SteamCMD prints.
#[cfg(windows)]
fn fake_steamcmd(dir: &Path, name: &str, output: &str) -> PathBuf {
    let path = dir.join(name);
    let script = format!(
        "@echo off\r\nif not exist \"%~2\" mkdir \"%~2\"\r\necho pak> \"%~2\\mod_fake.pak\"\r\necho {output}\r\n"
    );
    fs::write(&path, script).unwrap();
    path
}

#[cfg(windows)]
#[tokio::test]
async fn a_finished_steamcmd_download_has_its_paks_copied_and_listed() {
    let root = tempfile::tempdir().unwrap();
    let install = root.path().join("install");
    let working = root.path().join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let steamcmd = fake_steamcmd(
        root.path(),
        "steamcmd.bat",
        "Success. Downloaded item 1234567 to somewhere",
    );
    let target = gp_mods::ServerTarget::new(
        "srv",
        gp_mods::template("conan").unwrap(),
        Some(&install),
        Some(&working),
        Some(steamcmd),
    )
    .unwrap();

    let report = install_from_source(&target, "workshop", "1234567", &Ctx::default())
        .await
        .unwrap();
    assert_eq!(report.installed, vec!["mod_fake.pak"]);
    assert!(target.mods_dir.join("mod_fake.pak").is_file());
    assert_eq!(
        fs::read_to_string(target.mods_dir.join("modlist.txt")).unwrap(),
        "*mod_fake.pak\r\n"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_steamcmd_run_that_did_not_finish_is_a_download_failure() {
    let root = tempfile::tempdir().unwrap();
    let install = root.path().join("install");
    let working = root.path().join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let steamcmd = fake_steamcmd(
        root.path(),
        "failing.bat",
        "ERROR! Download item 1234567 failed (Access Denied)",
    );
    let target = gp_mods::ServerTarget::new(
        "srv",
        gp_mods::template("conan").unwrap(),
        Some(&install),
        Some(&working),
        Some(steamcmd),
    )
    .unwrap();

    let err = install_from_source(&target, "workshop", "1234567", &Ctx::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "download_failed");
    assert!(err
        .message()
        .starts_with("Steam wouldn't download item 1234567: ERROR! Download item 1234567 failed"));
    assert!(
        !target.mods_dir.join("mod_fake.pak").exists(),
        "nothing is copied when the download did not finish"
    );
}
