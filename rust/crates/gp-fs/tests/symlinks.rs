//! Links under the root: a symlink, a junction or a reparse point is refused wherever it points, and the file
//! operations built on `SafePath` never follow one. Each test is skipped with a message when this host will not
//! create the link (for example a Windows account without symlink privilege and no `mklink` junction).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

use gp_fs::{FileManager, FsError, SafePath};

/// Makes a directory link. Unix uses a symlink. Windows tries a symlink, then a junction.
#[cfg(unix)]
fn make_dir_link(link: &Path, target: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

/// Makes a directory link. Windows tries a symlink (which may need privilege), then a junction.
#[cfg(windows)]
fn make_dir_link(link: &Path, target: &Path) -> bool {
    std::os::windows::fs::symlink_dir(target, link).is_ok() || make_junction(link, target)
}

/// Makes a file link. Unix uses a symlink.
#[cfg(unix)]
fn make_file_link(link: &Path, target: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

/// Makes a file link. Windows needs symlink privilege, so it may be refused.
#[cfg(windows)]
fn make_file_link(link: &Path, target: &Path) -> bool {
    std::os::windows::fs::symlink_file(target, link).is_ok()
}

#[cfg(windows)]
fn make_junction(link: &Path, target: &Path) -> bool {
    std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|out| out.status.success())
}

fn skip(what: &str) {
    eprintln!("SKIPPED ({what}): this host will not create a link here");
}

#[test]
fn a_folder_link_pointing_outside_the_root_is_refused() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    fs::write(outside.path().join("secret.txt"), b"secret").expect("write");
    let link = root.path().join("out");
    if !make_dir_link(&link, outside.path()) {
        return skip("outside folder link");
    }

    assert!(matches!(
        SafePath::resolve(root.path(), "out"),
        Err(FsError::Outside)
    ));
    assert!(matches!(
        SafePath::resolve(root.path(), "out/secret.txt"),
        Err(FsError::Outside)
    ));
    // Writing a new name through the link is refused too, since the walk sees the link first.
    assert!(matches!(
        SafePath::resolve(root.path(), "out/new.txt"),
        Err(FsError::Outside)
    ));

    let manager = FileManager::new(root.path()).expect("manager");
    assert!(matches!(
        manager.read_text("out/secret.txt"),
        Err(FsError::Outside)
    ));
    assert!(matches!(
        manager.write_text("out/planted.txt", "x"),
        Err(FsError::Outside)
    ));
    assert!(matches!(manager.list("out"), Err(FsError::Outside)));
    assert!(matches!(manager.mkdir("out/made"), Err(FsError::Outside)));
    assert!(!outside.path().join("planted.txt").exists());
    assert!(!outside.path().join("made").exists());
}

#[test]
fn a_link_pointing_inside_the_root_is_refused_too() {
    // Node refuses every link under the folder, not only the ones that escape it.
    let root = tempfile::tempdir().expect("root");
    fs::create_dir(root.path().join("real")).expect("mkdir");
    fs::write(root.path().join("real").join("f.txt"), b"f").expect("write");
    if !make_dir_link(&root.path().join("alias"), &root.path().join("real")) {
        return skip("inside folder link");
    }
    assert!(matches!(
        SafePath::resolve(root.path(), "alias"),
        Err(FsError::Outside)
    ));
    assert!(matches!(
        SafePath::resolve(root.path(), "alias/f.txt"),
        Err(FsError::Outside)
    ));
    // The real folder is still fine by its own name.
    assert!(SafePath::resolve(root.path(), "real/f.txt").is_ok());
}

#[test]
fn a_dangling_link_is_refused() {
    let root = tempfile::tempdir().expect("root");
    let nowhere = root.path().join("nowhere");
    if !make_dir_link(&root.path().join("dangling"), &nowhere) {
        return skip("dangling link");
    }
    assert!(matches!(
        SafePath::resolve(root.path(), "dangling"),
        Err(FsError::Outside)
    ));
    assert!(matches!(
        SafePath::resolve(root.path(), "dangling/x"),
        Err(FsError::Outside)
    ));
}

#[test]
fn a_link_deeper_in_the_path_is_found() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    fs::create_dir_all(root.path().join("a")).expect("mkdir");
    if !make_dir_link(&root.path().join("a").join("b"), outside.path()) {
        return skip("deep folder link");
    }
    assert!(matches!(
        SafePath::resolve(root.path(), "a/b/c/d"),
        Err(FsError::Outside)
    ));
    assert!(SafePath::resolve(root.path(), "a/other").is_ok());
}

#[test]
fn a_file_link_is_refused_and_never_read_or_overwritten() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    let target = outside.path().join("target.cfg");
    fs::write(&target, b"original").expect("write");
    if !make_file_link(&root.path().join("cfg.txt"), &target) {
        return skip("file link");
    }
    let manager = FileManager::new(root.path()).expect("manager");
    assert!(matches!(
        manager.read_text("cfg.txt"),
        Err(FsError::Outside)
    ));
    assert!(matches!(
        manager.write_text("cfg.txt", "changed"),
        Err(FsError::Outside)
    ));
    assert_eq!(fs::read(&target).expect("target"), b"original");
}

#[test]
fn a_rename_or_trash_of_a_link_never_touches_its_target() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    fs::write(outside.path().join("keep.txt"), b"keep").expect("write");
    if !make_dir_link(&root.path().join("link"), outside.path()) {
        return skip("link for trash");
    }
    let manager = FileManager::new(root.path()).expect("manager");
    assert!(matches!(
        manager.move_to_trash("link"),
        Err(FsError::Outside)
    ));
    assert!(matches!(
        manager.rename("link", "moved"),
        Err(FsError::Outside)
    ));
    assert_eq!(
        fs::read(outside.path().join("keep.txt")).expect("target"),
        b"keep"
    );
}
