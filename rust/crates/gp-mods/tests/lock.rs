#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The mod lock: the file location and JSON shape Node uses, a lock file Node wrote, round trips, the rules an entry must meet,
//! names forgotten, the disk comparison, orphans, and the parents a shared dependency keeps.

mod common;

use std::fs;

use common::*;
use gp_mods::lock::{id_of, id_of_key, LockEntry, LockFile, ModLocks};
use gp_mods::{install_from_source, record_installed};
use sha2::{Digest, Sha256};

const NODE_LOCK: &str = include_str!("fixtures/node-modlock.json");

fn entry(id: &str, names: &[&str], dependency_of: &[&str]) -> LockEntry {
    LockEntry {
        id: id.to_owned(),
        source: id.split(':').next().unwrap().to_owned(),
        reference: id.split(':').nth(1).unwrap().to_owned(),
        version: "1.0.0".to_owned(),
        side: "both".to_owned(),
        names: names.iter().map(|n| (*n).to_owned()).collect(),
        files: names
            .iter()
            .map(|n| LockFile {
                path: (*n).to_owned(),
                sha256: sha256_hex(n.as_bytes()),
            })
            .collect(),
        dependency_of: dependency_of.iter().map(|d| (*d).to_owned()).collect(),
        installed_at: "2024-01-01T00:00:00.000Z".to_owned(),
    }
}

#[test]
fn the_lock_file_is_named_by_the_hash_of_the_server_name_like_node() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    let key: String = Sha256::digest(b"My Server")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        locks.file_of("My Server"),
        data.path()
            .join("modlocks")
            .join(format!("{}.json", &key[..24]))
    );

    // A name that looks like a path never becomes one.
    let hostile = locks.file_of("../../outside");
    assert!(hostile.starts_with(data.path().join("modlocks")));
}

#[test]
fn a_lock_file_written_by_node_is_read_and_its_mods_are_checked_against_the_disk() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    let file = locks.file_of("node-server");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, NODE_LOCK).unwrap();

    let mods = data.path().join("mods");
    fs::create_dir_all(&mods).unwrap();
    fs::write(mods.join("sodium-0.5.8.jar"), b"sodium bytes").unwrap();
    // fabric-api is missing from the folder and sodium's own file is unchanged.
    let read = locks.read("node-server");
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].id, "modrinth:sodium");
    assert_eq!(read[0].reference, "sodium");
    assert_eq!(read[1].dependency_of, vec!["modrinth:sodium"]);

    let drift = locks.diff_against_disk("node-server", &mods).unwrap();
    assert!(drift.changed.is_empty());
    assert_eq!(drift.missing.len(), 1);
    assert_eq!(drift.missing[0].id, "modrinth:fabric-api");
    assert!(drift.untracked.is_empty());
    assert!(
        locks.orphans("node-server").is_empty(),
        "fabric-api's parent is still recorded"
    );
}

#[test]
fn a_lock_written_here_has_the_shape_node_reads() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    locks
        .add("shape", entry("modrinth:x", &["x.jar"], &[]))
        .unwrap();
    let text = fs::read_to_string(locks.file_of("shape")).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["schema"], 1);
    let mod_entry = &doc["mods"][0];
    let mut keys: Vec<&str> = mod_entry
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "dependencyOf",
            "files",
            "id",
            "installedAt",
            "names",
            "ref",
            "side",
            "source",
            "version"
        ]
    );
    assert_eq!(mod_entry["ref"], "x");
    assert_eq!(
        mod_entry["files"][0]["sha256"],
        sha256_hex(b"x.jar").as_str()
    );
}

#[test]
fn a_recorded_entry_reads_back_the_same() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    let original = entry(
        "github:owner/repo",
        &["repo.jar", "repo.cfg"],
        &["modrinth:parent"],
    );
    locks.add("round", original.clone()).unwrap();
    locks
        .add(
            "round",
            entry("url:https://x.example/a.jar", &["a.jar"], &[]),
        )
        .unwrap();
    let read = locks.read("round");
    assert_eq!(read.len(), 2);
    assert_eq!(read[0], original);
    // Adding the same id again replaces it, not a second copy.
    locks
        .add(
            "round",
            LockEntry {
                version: "2.0.0".to_owned(),
                ..original.clone()
            },
        )
        .unwrap();
    let again = locks.read("round");
    assert_eq!(again.len(), 2);
    assert_eq!(
        again
            .iter()
            .find(|m| m.id == "github:owner/repo")
            .unwrap()
            .version,
        "2.0.0"
    );
}

#[test]
fn an_entry_that_breaks_the_rules_is_refused_before_it_is_written() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    let escapes = entry("modrinth:bad", &["../escape.jar"], &[]);
    assert_eq!(
        locks.add("rules", escapes).unwrap_err().code(),
        "lock_invalid"
    );

    let mut bad_hash = entry("modrinth:hash", &["h.jar"], &[]);
    bad_hash.files[0].sha256 = "NOT A HASH".to_owned();
    assert_eq!(
        locks.add("rules", bad_hash).unwrap_err().code(),
        "lock_invalid"
    );

    let too_many: Vec<String> = (0..51).map(|i| format!("n{i}.jar")).collect();
    let refs: Vec<&str> = too_many.iter().map(String::as_str).collect();
    assert_eq!(
        locks
            .add("rules", entry("modrinth:many", &refs, &[]))
            .unwrap_err()
            .code(),
        "lock_invalid"
    );

    assert!(locks.read("rules").is_empty(), "nothing was written");
}

#[test]
fn a_damaged_file_reads_as_no_mods_and_an_entry_without_an_id_is_skipped() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    let file = locks.file_of("damaged");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "{not json").unwrap();
    assert!(locks.read("damaged").is_empty());

    fs::write(&file, r#"{"schema":1,"mods":[{"source":"x","ref":"y"},{"id":"modrinth:ok","source":"modrinth","ref":"ok"}]}"#).unwrap();
    let read = locks.read("damaged");
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].id, "modrinth:ok");
}

#[test]
fn forgetting_a_name_drops_the_entry_once_its_last_name_goes() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    locks
        .add(
            "forget",
            entry("modrinth:two", &["two-a.jar", "two-b.jar"], &[]),
        )
        .unwrap();
    locks
        .add("forget", entry("modrinth:one", &["one.jar"], &[]))
        .unwrap();

    locks.forget_name("forget", "two-a.jar").unwrap();
    let after = locks.read("forget");
    let two = after.iter().find(|m| m.id == "modrinth:two").unwrap();
    assert_eq!(two.names, vec!["two-b.jar"]);
    assert_eq!(
        two.files.len(),
        1,
        "the file under the forgotten name is dropped too"
    );

    // A turned-off name is the same mod as the enabled one.
    locks.forget_name("forget", "one.jar.disabled").unwrap();
    assert!(locks.read("forget").iter().all(|m| m.id != "modrinth:one"));
}

#[test]
fn remove_and_restore_put_the_record_back_exactly() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    locks
        .add("rr", entry("modrinth:a", &["a.jar"], &[]))
        .unwrap();
    locks
        .add("rr", entry("modrinth:b", &["b.jar"], &[]))
        .unwrap();
    let before = locks.read("rr");
    locks.remove("rr", "modrinth:a").unwrap();
    assert_eq!(locks.read("rr").len(), 1);
    locks.restore("rr", &before).unwrap();
    assert_eq!(locks.read("rr"), before);
}

#[test]
fn the_disk_comparison_finds_changed_missing_and_untracked_files() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    let mods = data.path().join("mods");
    fs::create_dir_all(&mods).unwrap();
    fs::write(mods.join("kept.jar"), b"kept").unwrap();
    fs::write(mods.join("edited.jar"), b"edited by hand").unwrap();
    fs::write(mods.join("extra.jar"), b"not ours").unwrap();
    fs::write(mods.join("off.jar.disabled"), b"off").unwrap();

    let mut kept = entry("modrinth:kept", &["kept.jar"], &[]);
    kept.files = vec![LockFile {
        path: "kept.jar".to_owned(),
        sha256: sha256_hex(b"kept"),
    }];
    let mut edited = entry("modrinth:edited", &["edited.jar"], &[]);
    edited.files = vec![LockFile {
        path: "edited.jar".to_owned(),
        sha256: sha256_hex(b"original"),
    }];
    let mut off = entry("modrinth:off", &["off.jar"], &[]);
    off.files = vec![LockFile {
        path: "off.jar".to_owned(),
        sha256: sha256_hex(b"off"),
    }];
    let mut gone = entry("modrinth:gone", &["gone.jar"], &[]);
    gone.files = vec![LockFile {
        path: "gone.jar".to_owned(),
        sha256: sha256_hex(b"x"),
    }];
    for e in [kept, edited, off, gone] {
        locks.add("drift", e).unwrap();
    }

    let drift = locks.diff_against_disk("drift", &mods).unwrap();
    assert_eq!(drift.changed.len(), 1);
    assert_eq!(drift.changed[0].id, "modrinth:edited");
    assert_eq!(drift.missing.len(), 1);
    assert_eq!(drift.missing[0].id, "modrinth:gone");
    assert_eq!(drift.untracked, vec!["extra.jar"]);
}

#[test]
fn a_dependency_whose_parents_are_all_gone_is_an_orphan_and_nothing_is_removed() {
    let data = tempfile::tempdir().unwrap();
    let locks = ModLocks::new(data.path());
    locks
        .add("orph", entry("modrinth:parent", &["p.jar"], &[]))
        .unwrap();
    locks
        .add(
            "orph",
            entry("modrinth:child", &["c.jar"], &["modrinth:parent"]),
        )
        .unwrap();
    locks
        .add(
            "orph",
            entry("modrinth:lonely", &["l.jar"], &["modrinth:nobody"]),
        )
        .unwrap();
    assert_eq!(locks.orphans("orph"), vec!["modrinth:lonely"]);

    locks.remove("orph", "modrinth:parent").unwrap();
    let mut orphans = locks.orphans("orph");
    orphans.sort();
    assert_eq!(orphans, vec!["modrinth:child", "modrinth:lonely"]);
}

#[test]
fn ids_drop_the_version_pin_except_for_a_direct_link() {
    assert_eq!(id_of("modrinth", "sodium@0.5.8"), "modrinth:sodium");
    assert_eq!(id_of("github", "owner/repo@v1.0"), "github:owner/repo");
    assert_eq!(
        id_of("url", "https://x.example/a@b.jar"),
        "url:https://x.example/a@b.jar"
    );
    assert_eq!(id_of_key("github:owner/repo@v1"), "github:owner/repo");
    assert_eq!(id_of_key("nokey"), "nokey");
}

#[tokio::test]
async fn a_shared_dependency_keeps_every_parent_it_was_installed_for() {
    let base = start(|base| {
        modrinth_routes(
            base,
            std::collections::HashMap::from([
                (
                    "p1".to_owned(),
                    ProjectDef::both(
                        "P1",
                        vec![version(
                            "1.0.0",
                            "2024-01-01T00:00:00Z",
                            FileDef::good("p1.jar", b"1"),
                            &["lib"],
                        )],
                    ),
                ),
                (
                    "p2".to_owned(),
                    ProjectDef::both(
                        "P2",
                        vec![version(
                            "1.0.0",
                            "2024-01-01T00:00:00Z",
                            FileDef::good("p2.jar", b"2"),
                            &["lib"],
                        )],
                    ),
                ),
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
    let install = root.path().join("install");
    let working = root.path().join("working");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&working).unwrap();
    let target = target_for("minecraft-modpack", &install, &working);
    let locks = ModLocks::new(root.path().join("data"));
    let mut c = ctx(&base);
    c.loader = Some("fabric".to_owned());
    c.game_version = Some("1.20.1".to_owned());

    let first = install_from_source(&target, "modrinth", "p1", &c)
        .await
        .unwrap();
    record_installed(&locks, &target, &first).unwrap();
    c.skip_installed = true;
    let second = install_from_source(&target, "modrinth", "p2", &c)
        .await
        .unwrap();
    record_installed(&locks, &target, &second).unwrap();

    let lib = locks
        .read("srv")
        .into_iter()
        .find(|m| m.id == "modrinth:lib")
        .unwrap();
    assert_eq!(
        lib.dependency_of,
        vec!["modrinth:p1", "modrinth:p2"],
        "the second install adds p2 as a parent of the file it kept"
    );
    assert!(locks.orphans("srv").is_empty());
}
