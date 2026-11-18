#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Folder placement: which file types a game takes, zips with one top folder and without, replacement and keep rules, enable and
//! disable, removal by name, and the Workshop modlist.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::*;
use gp_mods::{install_upload, remove_mod, set_mod_enabled, ServerTarget};

/// A target for a template with its install and working folders under `root`, and the mods folder it reads.
fn setup(root: &Path, template_id: &str) -> (ServerTarget, PathBuf) {
    let install = root.join("install");
    let working = root.join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let target = target_for(template_id, &install, &working);
    let mods = target.mods_dir.clone();
    (target, mods)
}

fn file_in(root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn a_zip_with_one_top_folder_keeps_that_folder() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "7days");
    let zip = make_zip(
        root.path(),
        "pack.zip",
        &[
            ("ModFolder/ModInfo.xml", b"<xml/>"),
            ("ModFolder/sub/data.txt", b"d"),
        ],
    );
    let names = install_upload(&target, "pack.zip", &zip, false).unwrap();
    assert_eq!(names, vec!["ModFolder"]);
    assert_eq!(
        fs::read(mods.join("ModFolder").join("ModInfo.xml")).unwrap(),
        b"<xml/>"
    );
    assert_eq!(
        fs::read(mods.join("ModFolder").join("sub").join("data.txt")).unwrap(),
        b"d"
    );
}

#[test]
fn a_zip_without_one_top_folder_gets_a_folder_named_after_the_zip() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "7days");
    let zip = make_zip(
        root.path(),
        "loose.zip",
        &[("ModInfo.xml", b"<xml/>"), ("readme.txt", b"hi")],
    );
    let names = install_upload(&target, "loose.zip", &zip, false).unwrap();
    assert_eq!(names, vec!["loose"]);
    assert_eq!(
        fs::read(mods.join("loose").join("ModInfo.xml")).unwrap(),
        b"<xml/>"
    );
    assert_eq!(
        fs::read(mods.join("loose").join("readme.txt")).unwrap(),
        b"hi"
    );
}

#[test]
fn a_zip_whose_folder_is_already_there_is_already_installed() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "7days");
    let zip = make_zip(
        root.path(),
        "pack.zip",
        &[("ModFolder/ModInfo.xml", b"<xml/>")],
    );
    install_upload(&target, "pack.zip", &zip, false).unwrap();
    let err = install_upload(&target, "pack.zip", &zip, false).unwrap_err();
    assert_eq!(err.code(), "already_installed");
    assert_eq!(err.status(), 409);
    assert_eq!(
        err.message(),
        "ModFolder is already installed. Remove it first to replace it."
    );
    assert!(mods.join("ModFolder").is_dir());
}

#[test]
fn a_zip_that_is_not_a_zip_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let (target, _mods) = setup(root.path(), "7days");
    let fake = file_in(
        root.path(),
        "fake.zip",
        b"this is plainly not a zip archive at all",
    );
    let err = install_upload(&target, "fake.zip", &fake, false).unwrap_err();
    assert_eq!(err.code(), "bad_archive");
}

#[test]
fn a_plain_file_is_copied_and_replaced_unless_it_is_to_be_kept() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "minecraft-modpack");
    let first = file_in(root.path(), "first.jar", b"one");
    assert_eq!(
        install_upload(&target, "x.jar", &first, false).unwrap(),
        vec!["x.jar"]
    );
    assert_eq!(fs::read(mods.join("x.jar")).unwrap(), b"one");

    let second = file_in(root.path(), "second.jar", b"two");
    let kept = install_upload(&target, "x.jar", &second, true).unwrap_err();
    assert_eq!(kept.code(), "already_installed");
    assert_eq!(
        fs::read(mods.join("x.jar")).unwrap(),
        b"one",
        "a kept file is not touched"
    );

    install_upload(&target, "x.jar", &second, false).unwrap();
    assert_eq!(
        fs::read(mods.join("x.jar")).unwrap(),
        b"two",
        "an upload replaces the file"
    );
}

#[test]
fn a_file_type_the_game_does_not_take_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let (target, _mods) = setup(root.path(), "minecraft-modpack");
    let txt = file_in(root.path(), "notes.txt", b"x");
    let err = install_upload(&target, "notes.txt", &txt, false).unwrap_err();
    assert_eq!(err.code(), "wrong_type");
    assert_eq!(err.message(), "This game takes .jar files, not .txt.");
}

#[test]
fn a_name_the_panel_will_not_use_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "minecraft-modpack");
    let file = file_in(root.path(), "src.jar", b"x");
    let err = install_upload(&target, "bad<name>.jar", &file, false).unwrap_err();
    assert_eq!(err.code(), "bad_name");
    assert!(!mods.join("bad<name>.jar").exists());
    // A path is reduced to its last part, as Node does.
    install_upload(&target, "../sneaky/ok.jar", &file, false).unwrap();
    assert!(mods.join("ok.jar").is_file());
}

#[test]
fn a_mod_can_be_turned_off_and_back_on_by_its_name() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "minecraft-modpack");
    let file = file_in(root.path(), "src.jar", b"x");
    install_upload(&target, "m.jar", &file, false).unwrap();

    set_mod_enabled(&target, "m.jar", false).unwrap();
    assert!(!mods.join("m.jar").exists());
    assert!(mods.join("m.jar.disabled").is_file());

    // Turning off what is already off is fine; so is turning on what is on.
    set_mod_enabled(&target, "m.jar", false).unwrap();
    set_mod_enabled(&target, "m.jar.disabled", false).unwrap();
    set_mod_enabled(&target, "m.jar", true).unwrap();
    assert!(mods.join("m.jar").is_file());

    let missing = set_mod_enabled(&target, "nothing.jar", false).unwrap_err();
    assert_eq!(missing.code(), "not_found");
    assert_eq!(missing.status(), 404);
}

#[test]
fn a_mod_is_removed_by_its_name_only() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "minecraft-modpack");
    let file = file_in(root.path(), "src.jar", b"x");
    install_upload(&target, "gone.jar", &file, false).unwrap();

    for bad in ["../x", "a/b.jar", "a\\b.jar", ".hidden", ""] {
        let err = remove_mod(&target, bad).unwrap_err();
        assert!(
            matches!(
                err.code(),
                "bad_name" | "bad_path" | "outside" | "not_found"
            ),
            "{bad}: {}",
            err.code()
        );
    }
    assert!(mods.join("gone.jar").is_file());

    remove_mod(&target, "gone.jar").unwrap();
    assert!(!mods.join("gone.jar").exists());
    assert_eq!(
        remove_mod(&target, "gone.jar").unwrap_err().code(),
        "not_found"
    );
}

#[test]
fn a_script_id_game_takes_no_uploads_and_no_toggles() {
    let root = tempfile::tempdir().unwrap();
    let (target, _mods) = setup(root.path(), "ark-ase");
    let file = file_in(root.path(), "src.jar", b"x");
    assert_eq!(
        install_upload(&target, "x.jar", &file, false)
            .unwrap_err()
            .code(),
        "unsupported"
    );
    assert_eq!(
        set_mod_enabled(&target, "x", false).unwrap_err().code(),
        "unsupported"
    );
}

#[test]
fn a_workshop_pak_is_listed_in_modlist_and_unlisted_again() {
    let root = tempfile::tempdir().unwrap();
    let (target, mods) = setup(root.path(), "conan");
    let pak = file_in(root.path(), "src.pak", b"pak bytes");
    install_upload(&target, "Mod_One.pak", &pak, false).unwrap();
    install_upload(&target, "Mod_Two.pak", &pak, false).unwrap();

    let list = fs::read_to_string(mods.join("modlist.txt")).unwrap();
    assert_eq!(
        list, "*Mod_One.pak\r\n*Mod_Two.pak\r\n",
        "one line per pak, CRLF ends, asterisk first"
    );

    set_mod_enabled(&target, "mod_one.pak", false).unwrap();
    assert_eq!(
        fs::read_to_string(mods.join("modlist.txt")).unwrap(),
        "*Mod_Two.pak\r\n"
    );
    set_mod_enabled(&target, "Mod_One.pak", true).unwrap();
    assert_eq!(
        fs::read_to_string(mods.join("modlist.txt")).unwrap(),
        "*Mod_Two.pak\r\n*Mod_One.pak\r\n"
    );

    remove_mod(&target, "Mod_Two.pak").unwrap();
    assert!(!mods.join("Mod_Two.pak").exists());
    assert_eq!(
        fs::read_to_string(mods.join("modlist.txt")).unwrap(),
        "*Mod_One.pak\r\n"
    );
}

#[test]
fn the_mod_folder_is_built_under_the_template_base_only() {
    let root = tempfile::tempdir().unwrap();
    let install = root.path().join("install");
    let working = root.path().join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let template = gp_mods::template("minecraft-modpack").unwrap();
    let target = ServerTarget::new("srv", template, Some(&install), Some(&working), None).unwrap();
    assert_eq!(target.mods_dir, working.join("mods"));
    assert_eq!(target.root, working);

    let without_working = ServerTarget::new("srv", template, Some(&install), None, None).unwrap();
    assert_eq!(
        without_working.mods_dir,
        install.join("mods"),
        "with no working folder the install folder is used"
    );

    let none = ServerTarget::new("srv", template, None, None, None).unwrap_err();
    assert_eq!(none.code(), "no_folder");
}
