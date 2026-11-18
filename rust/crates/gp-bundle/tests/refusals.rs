#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use gp_bundle::{import, inspect, ImportLimits, MANIFEST_NAME};
use serde_json::{json, Value};

use common::*;

/// The code an import refuses a bundle with (the file is checked before anything is written).
fn refused(
    bundle: &std::path::Path,
    plan: &gp_bundle::ImportPlan,
    limits: &ImportLimits,
) -> (String, u16) {
    let err = import(bundle, plan, limits, |_| {}).unwrap_err();
    (err.code().to_string(), err.status())
}

fn assert_refused_with(
    bundle_dir: &std::path::Path,
    name: &str,
    manifest_value: &Value,
    extra: &[(&str, &[u8])],
    code: &str,
) {
    let bundle = bundle_with(bundle_dir, name, manifest_value, extra);
    let parent = tempdir();
    let (got, _) = refused(&bundle, &plan(parent.path(), "Refused"), &lax_limits());
    assert_eq!(got, code, "{name}");
    assert!(
        fs::read_dir(parent.path()).unwrap().next().is_none(),
        "nothing is written for a refused bundle"
    );
}

#[test]
fn a_name_that_climbs_out_of_the_folder_is_refused() {
    let dir = tempdir();
    let outside = dir.path().join("evil.txt");
    let parent = dir.path().join("servers");
    fs::create_dir_all(&parent).unwrap();
    let bundle = bundle_with(
        dir.path(),
        "slip.gpserver",
        &manifest(json!({})),
        &[("../evil.txt", b"x")],
    );
    let (code, _) = refused(&bundle, &plan(&parent, "Slip"), &lax_limits());
    assert_eq!(code, "unsafe_bundle");
    assert!(!outside.exists());
    assert!(fs::read_dir(&parent).unwrap().next().is_none());
    assert!(inspect(&bundle, &catalog()).is_err());
}

#[test]
fn absolute_and_drive_names_are_refused() {
    let dir = tempdir();
    for (i, name) in ["/etc/passwd", "C:/Windows/evil.txt", "a/../../b.txt"]
        .iter()
        .enumerate()
    {
        assert_refused_with(
            dir.path(),
            &format!("abs{i}.gpserver"),
            &manifest(json!({})),
            &[(name, b"x")],
            "unsafe_bundle",
        );
    }
}

#[test]
fn a_symbolic_link_entry_is_refused() {
    let dir = tempdir();
    let bundle = dir.path().join("link.gpserver");
    let manifest_text = serde_json::to_string(&manifest(json!({}))).unwrap();
    fs::write(
        &bundle,
        make_zip(
            &[(MANIFEST_NAME, manifest_text.as_bytes())],
            &[("config/link.ini", "../../../Windows/win.ini")],
        ),
    )
    .unwrap();
    let parent = tempdir();
    let (code, _) = refused(&bundle, &plan(parent.path(), "Link"), &lax_limits());
    assert_eq!(code, "unsafe_bundle");
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn windows_reserved_and_forbidden_names_are_refused() {
    let dir = tempdir();
    for (i, name) in [
        "CON.txt",
        "saves/aux.ini",
        "a:b.txt",
        "trailing./x",
        "bad?.txt",
    ]
    .iter()
    .enumerate()
    {
        assert_refused_with(
            dir.path(),
            &format!("name{i}.gpserver"),
            &manifest(json!({})),
            &[(name, b"x")],
            "unsafe_bundle",
        );
    }
}

#[test]
fn two_names_that_differ_only_by_case_are_refused() {
    let dir = tempdir();
    assert_refused_with(
        dir.path(),
        "case.gpserver",
        &manifest(json!({})),
        &[("Data.txt", b"a"), ("data.TXT", b"b")],
        "unsafe_bundle",
    );
}

#[test]
fn a_declared_size_over_the_file_limit_is_refused_before_writing() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "big.gpserver",
        &manifest(json!({})),
        &[("big.bin", &vec![0u8; 4096])],
    );
    let limits = ImportLimits {
        max_file_bytes: 1024,
        ..lax_limits()
    };
    let parent = tempdir();
    let (code, _) = refused(&bundle, &plan(parent.path(), "Big"), &limits);
    assert_eq!(code, "bundle_too_large");
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn a_file_that_compresses_too_well_is_refused_by_measured_size() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "zeros.gpserver",
        &manifest(json!({})),
        &[("zeros.bin", &vec![0u8; 2 * 1024 * 1024])],
    );
    let limits = ImportLimits {
        max_ratio: 2,
        ..lax_limits()
    };
    let parent = tempdir();
    let (code, _) = refused(&bundle, &plan(parent.path(), "Zeros"), &limits);
    assert_eq!(code, "bundle_too_large");
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn too_many_entries_is_refused() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "many.gpserver",
        &manifest(json!({})),
        &[("a.txt", b"a"), ("b.txt", b"b")],
    );
    let limits = ImportLimits {
        max_entries: 2,
        ..lax_limits()
    };
    let parent = tempdir();
    let (code, _) = refused(&bundle, &plan(parent.path(), "Many"), &limits);
    assert_eq!(code, "too_many_entries");
}

#[test]
fn a_manifest_that_is_not_json_is_not_a_bundle() {
    let dir = tempdir();
    let bundle = dir.path().join("junk.gpserver");
    fs::write(&bundle, make_zip(&[(MANIFEST_NAME, b"{ not json")], &[])).unwrap();
    let parent = tempdir();
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "Junk"), &lax_limits()).0,
        "not_a_bundle"
    );
}

#[test]
fn a_file_that_is_not_an_archive_is_not_a_bundle() {
    let dir = tempdir();
    let bundle = dir.path().join("text.gpserver");
    fs::write(&bundle, b"just some text, not a zip").unwrap();
    let parent = tempdir();
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "Text"), &lax_limits()).0,
        "not_a_bundle"
    );
}

#[test]
fn a_bundle_without_a_manifest_is_not_a_bundle() {
    let dir = tempdir();
    let bundle = dir.path().join("nomanifest.gpserver");
    fs::write(&bundle, make_zip(&[("saves/world.sav", b"x")], &[])).unwrap();
    let parent = tempdir();
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "Nomanifest"), &lax_limits()).0,
        "not_a_bundle"
    );
}

#[test]
fn a_file_that_is_not_a_gpserver_is_a_bad_file() {
    let dir = tempdir();
    let bundle = bundle_with(dir.path(), "wrong.zip", &manifest(json!({})), &[]);
    let parent = tempdir();
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "Wrong"), &lax_limits()).0,
        "bad_file"
    );
    let missing = dir.path().join("missing.gpserver");
    assert_eq!(
        refused(&missing, &plan(parent.path(), "Missing"), &lax_limits()).0,
        "bad_file"
    );
}

#[test]
fn a_bad_version_is_refused_with_its_own_code() {
    let dir = tempdir();
    let mut newer = manifest(json!({}));
    newer["version"] = json!(2);
    let bundle = bundle_with(dir.path(), "newer.gpserver", &newer, &[]);
    let parent = tempdir();
    let err = import(
        &bundle,
        &plan(parent.path(), "Newer"),
        &lax_limits(),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(err.code(), "newer_bundle");

    let mut none = manifest(json!({}));
    none["version"] = json!(0);
    let bundle = bundle_with(dir.path(), "zero.gpserver", &none, &[]);
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "Zero"), &lax_limits()).0,
        "bad_manifest"
    );
}

#[test]
fn bad_manifest_fields_are_refused() {
    let dir = tempdir();
    let parent = tempdir();
    let cases: Vec<(&str, Value)> = vec![
        ("nogame.gpserver", {
            let mut m = manifest(json!({}));
            m.as_object_mut().unwrap().remove("game");
            m
        }),
        ("unknown.gpserver", manifest(json!({"game": "nope"}))),
        (
            "disagree.gpserver",
            manifest(json!({"server": {"type": "shared"}})),
        ),
        ("badinclude.gpserver", manifest(json!({"include": "some"}))),
        ("badports.gpserver", manifest(json!({"ports": {"port": 0}}))),
        ("badoptions.gpserver", manifest(json!({"options": []}))),
        ("badsched.gpserver", manifest(json!({"schedules": [1]}))),
        ("badmods.gpserver", manifest(json!({"modLock": "x"}))),
        (
            "badsecrets.gpserver",
            manifest(json!({"secretFields": [3]})),
        ),
        (
            "longvalue.gpserver",
            manifest(json!({"sourceName": "x".repeat(4097)})),
        ),
    ];
    for (name, value) in cases {
        let bundle = bundle_with(dir.path(), name, &value, &[]);
        let (code, _) = refused(&bundle, &plan(parent.path(), "Fields"), &lax_limits());
        let expected = if name.starts_with("unknown") {
            "unknown_game"
        } else {
            "bad_manifest"
        };
        assert_eq!(code, expected, "{name}");
    }
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn a_manifest_over_its_size_limit_is_refused() {
    let dir = tempdir();
    let bundle = bundle_with(dir.path(), "fat.gpserver", &manifest(json!({})), &[]);
    let limits = ImportLimits {
        manifest_bytes: 50,
        ..lax_limits()
    };
    let parent = tempdir();
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "Fat"), &limits).0,
        "bad_manifest"
    );
}

#[test]
fn a_game_that_shares_its_install_cannot_be_imported() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "shared.gpserver",
        &manifest(json!({"game": "shared", "server": {"type": "shared"}})),
        &[],
    );
    let parent = tempdir();
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "Shared"), &lax_limits()).0,
        "shared_install"
    );
}

#[test]
fn a_missing_or_taken_name_is_refused() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "ok.gpserver",
        &manifest(json!({})),
        &[("saves/world.sav", b"x")],
    );
    let parent = tempdir();
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "   "), &lax_limits()).0,
        "no_name"
    );
    assert_eq!(
        refused(&bundle, &plan(parent.path(), "!!!"), &lax_limits()).0,
        "bad_name"
    );

    let mut taken = plan(parent.path(), "bundle TEST");
    taken.existing_names = vec!["Bundle Test".to_string()];
    let err = import(&bundle, &taken, &lax_limits(), |_| {}).unwrap_err();
    assert_eq!(err.code(), "name_taken");
    assert_eq!(err.status(), 409);
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn an_existing_folder_is_never_touched() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "ok.gpserver",
        &manifest(json!({})),
        &[("saves/world.sav", b"new")],
    );
    let parent = tempdir();
    let existing = parent.path().join("taken-name");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("keep.txt"), b"mine").unwrap();
    let err = import(
        &bundle,
        &plan(parent.path(), "Taken Name"),
        &lax_limits(),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(err.code(), "folder_exists");
    assert_eq!(fs::read(existing.join("keep.txt")).unwrap(), b"mine");
    assert!(!existing.join("saves").exists());
}

#[test]
fn ports_the_panel_refuses_are_a_bad_ports_error() {
    let dir = tempdir();
    let bundle = bundle_with(dir.path(), "ports.gpserver", &manifest(json!({})), &[]);
    let parent = tempdir();
    let mut p = plan(parent.path(), "Ports");
    p.ports.validate = Box::new(|_| Err("Port 7777 is in use.".to_string()));
    let err = import(&bundle, &p, &lax_limits(), |_| {}).unwrap_err();
    assert_eq!(err.code(), "bad_ports");
    assert_eq!(err.message(), "Port 7777 is in use.");
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn the_room_check_refuses_before_anything_is_written() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "room.gpserver",
        &manifest(json!({})),
        &[("saves/world.sav", &vec![1u8; 4096])],
    );
    let parent = tempdir();
    let mut p = plan(parent.path(), "Room");
    p.free_bytes = Some(Box::new(|_: &std::path::Path| Some(100u64)));
    let err = import(&bundle, &p, &lax_limits(), |_| {}).unwrap_err();
    assert_eq!(err.code(), "disk_full");
    assert_eq!(err.status(), 507);
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn a_failure_after_the_folder_is_made_takes_everything_back() {
    let dir = tempdir();
    // The record's config file points outside the new folder. The check that catches it runs after the zip is extracted,
    // so the folder and the parent folder this call made must both be taken back.
    let bad = manifest(json!({
        "server": {
            "name": "{{serverName}}",
            "type": "conan",
            "installDir": "{{serverRoot}}",
            "configPath": "C:\\Outside\\ServerSettings.ini",
            "updateAppId": "2465200"
        }
    }));
    let bundle = bundle_with(
        dir.path(),
        "escape.gpserver",
        &bad,
        &[("saves/world.sav", b"x"), ("start.bat", b"echo")],
    );
    let base = tempdir();
    let parent = base.path().join("made-by-import");
    let err = import(&bundle, &plan(&parent, "Escape"), &lax_limits(), |_| {}).unwrap_err();
    assert_eq!(err.code(), "unsafe_bundle");
    assert!(
        !parent.exists(),
        "the parent folder the import made is gone"
    );
    assert!(fs::read_dir(base.path()).unwrap().next().is_none());
}

#[test]
fn a_scrub_list_that_leaves_the_folder_is_refused() {
    let dir = tempdir();
    let bundle = bundle_with(
        dir.path(),
        "scrub.gpserver",
        &manifest(json!({"scrubbed": ["../x.txt"]})),
        &[],
    );
    let parent = tempdir();
    let err = import(
        &bundle,
        &plan(parent.path(), "Scrub"),
        &lax_limits(),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(err.code(), "unsafe_bundle");
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}
