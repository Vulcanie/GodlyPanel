#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Archives made by the Windows `tar.exe` (bsdtar) are read by this crate, and archives written here are read by
//! `tar.exe`. The fixtures under `tests/fixtures/bsdtar` were made with the exact arguments Node uses (ADR-014).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gp_backup::archive::{
    create_archive, extract_entry, list_names, read_manifest, verify, ArchiveSpec,
};
use gp_backup::types::{Format, Level};

const TAR_EXE: &str = r"C:\Windows\System32\tar.exe";

/// Entries of every fixture, as stored.
const EXPECTED: [&str; 7] = [
    "gp-backup.json",
    "Saved/",
    "Saved/café.txt",
    "Saved/Nested/",
    "Saved/Nested/deeper/",
    "Saved/Nested/deeper/data.bin",
    "Saved/Nested/deeper/leaf.txt",
];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("bsdtar")
        .join(name)
}

fn check_tar_made(name: &str) {
    let path = fixture(name);
    let names = list_names(&path).unwrap();
    assert_eq!(names.len(), EXPECTED.len(), "{name}: {names:?}");
    for expected in EXPECTED {
        assert!(
            names.iter().any(|n| n == expected),
            "{name} lacks {expected}: {names:?}"
        );
    }
    verify(&path).unwrap();

    let manifest: serde_json::Value =
        serde_json::from_slice(&read_manifest(&path).unwrap()).unwrap();
    assert_eq!(manifest["format"], 1);
    assert_eq!(manifest["id"], "fixture");

    let dest = tempfile::tempdir().unwrap();
    let report = extract_entry(&path, "Saved", dest.path()).unwrap();
    assert_eq!(report.files, 3);
    let saved = dest.path().join("Saved");
    assert_eq!(
        fs::read_to_string(saved.join("café.txt")).unwrap(),
        "café saved game\n"
    );
    assert_eq!(
        fs::read_to_string(saved.join("Nested").join("deeper").join("leaf.txt")).unwrap(),
        "deep\n"
    );
    assert_eq!(
        fs::metadata(saved.join("Nested").join("deeper").join("data.bin"))
            .unwrap()
            .len(),
        3000
    );
}

#[test]
fn zip_made_by_tar_exe_is_read() {
    check_tar_made("compat.zip");
}

#[cfg(feature = "native-compression")]
#[test]
fn tar_zst_made_by_tar_exe_is_read() {
    check_tar_made("compat.tar.zst");
}

#[cfg(feature = "native-compression")]
#[test]
fn tar_xz_made_by_tar_exe_is_read() {
    check_tar_made("compat.tar.xz");
}

/// A small tree with an excluded folder and a name that is not ASCII.
fn sample_source(root: &Path) -> Vec<ArchiveSpec> {
    let saved = root.join("Saved");
    fs::create_dir_all(saved.join("Config")).unwrap();
    fs::create_dir_all(saved.join("Logs")).unwrap();
    fs::create_dir_all(saved.join("Nested").join("deeper")).unwrap();
    fs::write(saved.join("café.txt"), "café saved game\n").unwrap();
    fs::write(saved.join("Config").join("settings.ini"), "[a]\nb=1\n").unwrap();
    fs::write(saved.join("Logs").join("game.log"), "not in the archive\n").unwrap();
    fs::write(
        saved.join("Nested").join("deeper").join("leaf.txt"),
        "deep\n",
    )
    .unwrap();
    fs::write(
        saved.join("Nested").join("deeper").join("data.bin"),
        vec![7u8; 3000],
    )
    .unwrap();
    vec![ArchiveSpec {
        leaf: "Saved".to_owned(),
        path: saved,
        is_dir: true,
        exclude: vec!["Logs".to_owned()],
    }]
}

/// Output of `tar.exe` as text: UTF-8 when valid, windows-1252 otherwise.
fn text_of(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => gp_archive::decode_legacy_name(bytes),
    }
}

fn run_tar(args: &[&str]) -> Vec<u8> {
    let output = Command::new(TAR_EXE).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "tar {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn archives_written_here_are_listed_and_extracted_by_tar_exe() {
    if !Path::new(TAR_EXE).exists() {
        eprintln!("skipped: {TAR_EXE} is not on this machine");
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let specs = sample_source(&work.path().join("source"));
    let manifest = br#"{"format":1,"id":"written-here"}"#;

    for format in Format::ALL {
        if format != Format::Zip && !cfg!(feature = "native-compression") {
            continue;
        }
        for level in [Level::Fast, Level::Balanced, Level::Max] {
            let partial = work.path().join(format!(
                "{}-{}{}.partial",
                format.as_str(),
                level.as_str(),
                format.extension()
            ));
            create_archive(&partial, format, level, manifest, &specs).unwrap();
            let archive = partial.with_extension("");
            fs::rename(&partial, &archive).unwrap();

            let listing = text_of(&run_tar(&["-tf", archive.to_str().unwrap()]));
            let names: Vec<&str> = listing.lines().map(str::trim).collect();
            for expected in [
                "gp-backup.json",
                "Saved/",
                "Saved/café.txt",
                "Saved/Config/settings.ini",
                "Saved/Nested/deeper/data.bin",
            ] {
                assert!(
                    names.contains(&expected),
                    "{format:?} {level:?}: {expected} missing from {names:?}"
                );
            }
            assert!(
                !names.iter().any(|n| n.contains("Logs")),
                "{format:?}: excluded names listed: {names:?}"
            );

            let dest = work
                .path()
                .join(format!("out-{}-{}", format.as_str(), level.as_str()));
            fs::create_dir_all(&dest).unwrap();
            run_tar(&[
                "-xf",
                archive.to_str().unwrap(),
                "-C",
                dest.to_str().unwrap(),
            ]);
            assert_eq!(
                fs::read_to_string(dest.join("Saved").join("café.txt")).unwrap(),
                "café saved game\n"
            );
            assert_eq!(
                fs::metadata(
                    dest.join("Saved")
                        .join("Nested")
                        .join("deeper")
                        .join("data.bin")
                )
                .unwrap()
                .len(),
                3000
            );
            assert!(!dest.join("Saved").join("Logs").exists());
        }
    }
}
