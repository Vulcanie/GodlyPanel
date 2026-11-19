#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Round trips through every archive format this build supports, and the refusals that protect a restore.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use gp_backup::archive::{
    create_archive, extract_entry, list_names, read_manifest, recompress, unsafe_entries, verify,
    ArchiveSpec,
};
use gp_backup::types::{Format, Level};

const MANIFEST: &[u8] =
    br#"{"format":1,"id":"round-trip","archiveFormat":"zip","archiveLevel":"balanced"}"#;

/// Bytes that are not the same in every block, so a misplaced copy shows.
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

/// A world folder with a large file, a settings file, a non-ASCII name, a long name, a folder that is excluded and a
/// single file spec.
fn make_source(root: &Path) -> Vec<ArchiveSpec> {
    let saved = root.join("Saved");
    fs::create_dir_all(saved.join("Config")).unwrap();
    fs::create_dir_all(saved.join("Logs")).unwrap();
    fs::create_dir_all(saved.join("deep").join("er").join("still")).unwrap();
    fs::write(saved.join("world.sav"), pattern(3 * 1024 * 1024 + 123, 9)).unwrap();
    fs::write(
        saved.join("Config").join("settings.ini"),
        "[a]\nkey=value\n",
    )
    .unwrap();
    fs::write(saved.join("Logs").join("game.log"), "excluded\n").unwrap();
    fs::write(saved.join("café ñ.txt"), "unicode name\n").unwrap();
    let long_name = format!("{}.txt", "long".repeat(40));
    fs::write(
        saved.join("deep").join("er").join("still").join(long_name),
        "long name\n",
    )
    .unwrap();
    let single = root.join("single.dat");
    fs::write(&single, pattern(70_000, 3)).unwrap();
    vec![
        ArchiveSpec {
            leaf: "Saved".to_owned(),
            path: saved,
            is_dir: true,
            exclude: vec!["Logs".to_owned()],
        },
        ArchiveSpec {
            leaf: "single.dat".to_owned(),
            path: single,
            is_dir: false,
            exclude: Vec::new(),
        },
    ]
}

fn available_formats() -> Vec<Format> {
    Format::ALL
        .into_iter()
        .filter(|format| *format == Format::Zip || cfg!(feature = "native-compression"))
        .collect()
}

fn write_archive(dir: &Path, format: Format, level: Level, specs: &[ArchiveSpec]) -> PathBuf {
    let archive = dir.join(format!(
        "backup-{}-{}{}",
        format.as_str(),
        level.as_str(),
        format.extension()
    ));
    let partial = PathBuf::from(format!("{}.partial", archive.display()));
    create_archive(&partial, format, level, MANIFEST, specs).unwrap();
    fs::rename(&partial, &archive).unwrap();
    archive
}

/// Every file under `root`, as a relative path with `/` and its bytes.
fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn every_format_and_level_round_trips() {
    let work = tempfile::tempdir().unwrap();
    let specs = make_source(&work.path().join("source"));
    for format in available_formats() {
        for level in [Level::Fast, Level::Balanced, Level::Max] {
            let archive = write_archive(work.path(), format, level, &specs);
            let names = list_names(&archive).unwrap();
            assert!(names.iter().any(|n| n == "gp-backup.json"), "{names:?}");
            assert!(names.iter().any(|n| n == "Saved/café ñ.txt"), "{names:?}");
            assert!(names.iter().any(|n| n == "single.dat"), "{names:?}");
            assert!(
                !names.iter().any(|n| n.contains("Logs")),
                "excluded folder stored: {names:?}"
            );
            verify(&archive).unwrap();
            assert_eq!(read_manifest(&archive).unwrap(), MANIFEST);

            let dest = work
                .path()
                .join(format!("restore-{}-{}", format.as_str(), level.as_str()));
            fs::create_dir_all(&dest).unwrap();
            extract_entry(&archive, "Saved", &dest).unwrap();
            let report = extract_entry(&archive, "single.dat", &dest).unwrap();
            assert_eq!(report.files, 1);
            assert_eq!(
                fs::read(dest.join("single.dat")).unwrap(),
                pattern(70_000, 3)
            );
            assert_eq!(
                fs::read(dest.join("Saved").join("world.sav")).unwrap(),
                pattern(3 * 1024 * 1024 + 123, 9)
            );
            assert!(!dest.join("Saved").join("Logs").exists());
            assert_eq!(
                fs::read_to_string(dest.join("Saved").join("Config").join("settings.ini")).unwrap(),
                "[a]\nkey=value\n"
            );
        }
    }
}

#[test]
fn extract_entry_refuses_to_overwrite_an_existing_folder() {
    let work = tempfile::tempdir().unwrap();
    let specs = make_source(&work.path().join("source"));
    let archive = write_archive(work.path(), Format::Zip, Level::Fast, &specs);
    let dest = work.path().join("restore");
    fs::create_dir_all(dest.join("Saved")).unwrap();
    let error = extract_entry(&archive, "Saved", &dest).unwrap_err();
    assert_eq!(error.code, "archive_failed");
}

#[test]
fn a_missing_source_removes_the_partial() {
    let work = tempfile::tempdir().unwrap();
    let partial = work.path().join("x.zip.partial");
    let specs = vec![ArchiveSpec {
        leaf: "Saved".to_owned(),
        path: work.path().join("does-not-exist"),
        is_dir: true,
        exclude: Vec::new(),
    }];
    assert!(create_archive(&partial, Format::Zip, Level::Balanced, MANIFEST, &specs).is_err());
    assert!(!partial.exists());
}

#[test]
fn a_name_absent_in_the_archive_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let specs = make_source(&work.path().join("source"));
    let archive = write_archive(work.path(), Format::Zip, Level::Fast, &specs);
    let dest = work.path().join("restore");
    fs::create_dir_all(&dest).unwrap();
    let error = extract_entry(&archive, "Missing", &dest).unwrap_err();
    assert_eq!(error.code, "archive_failed");
    assert!(!dest.join("Missing").exists());
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_never_followed_or_stored() {
    let work = tempfile::tempdir().unwrap();
    let outside = work.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "not ours\n").unwrap();
    let saved = work.path().join("Saved");
    fs::create_dir_all(&saved).unwrap();
    fs::write(saved.join("world.sav"), "data\n").unwrap();
    std::os::unix::fs::symlink(&outside, saved.join("link")).unwrap();
    let specs = vec![ArchiveSpec {
        leaf: "Saved".to_owned(),
        path: saved,
        is_dir: true,
        exclude: Vec::new(),
    }];
    let archive = write_archive(work.path(), Format::Zip, Level::Fast, &specs);
    let names = list_names(&archive).unwrap();
    assert!(
        !names
            .iter()
            .any(|n| n.contains("link") || n.contains("secret")),
        "{names:?}"
    );
}

#[test]
fn a_zip_with_an_escaping_name_is_refused_before_anything_is_written() {
    let work = tempfile::tempdir().unwrap();
    let archive = work.path().join("evil.zip");
    {
        let file = fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("gp-backup.json", options).unwrap();
        zip.write_all(MANIFEST).unwrap();
        zip.start_file("Saved/../../escape.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.start_file("Saved/inside.txt", options).unwrap();
        zip.write_all(b"y").unwrap();
        zip.finish().unwrap();
    }
    let names = list_names(&archive).unwrap();
    assert_eq!(
        unsafe_entries(&names),
        vec!["Saved/../../escape.txt".to_owned()]
    );
    let dest = work.path().join("restore");
    fs::create_dir_all(&dest).unwrap();
    let error = extract_entry(&archive, "Saved", &dest).unwrap_err();
    assert_eq!(error.code, "unsafe_archive");
    assert!(!dest.join("Saved").exists());
    assert!(!work.path().join("escape.txt").exists());
}

#[test]
fn a_zip_with_a_symbolic_link_entry_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let archive = work.path().join("link.zip");
    {
        let file = fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("gp-backup.json", options).unwrap();
        zip.write_all(MANIFEST).unwrap();
        zip.add_symlink("Saved/link", "/etc/passwd", options)
            .unwrap();
        zip.finish().unwrap();
    }
    let dest = work.path().join("restore");
    fs::create_dir_all(&dest).unwrap();
    let error = extract_entry(&archive, "Saved", &dest).unwrap_err();
    assert_eq!(error.code, "unsafe_archive");
}

#[test]
fn a_corrupt_file_fails_verify_and_listing() {
    let work = tempfile::tempdir().unwrap();
    let garbage = work.path().join("broken.zip");
    fs::write(&garbage, b"this is not an archive at all").unwrap();
    assert_eq!(verify(&garbage).unwrap_err().code, "verify_failed");
    assert_eq!(list_names(&garbage).unwrap_err().code, "unreadable");
    assert_eq!(read_manifest(&garbage).unwrap_err().code, "no_manifest");
}

#[test]
fn an_archive_with_only_the_manifest_fails_verify() {
    let work = tempfile::tempdir().unwrap();
    let partial = work.path().join("one.zip.partial");
    let archive = work.path().join("one.zip");
    create_archive(&partial, Format::Zip, Level::Fast, MANIFEST, &[]).unwrap();
    fs::rename(&partial, &archive).unwrap();
    assert_eq!(verify(&archive).unwrap_err().code, "verify_failed");
}

#[test]
fn a_manifest_stored_with_a_dot_slash_is_found() {
    let work = tempfile::tempdir().unwrap();
    let archive = work.path().join("dot.zip");
    {
        let file = fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("./gp-backup.json", options).unwrap();
        zip.write_all(MANIFEST).unwrap();
        zip.start_file("Saved/a.txt", options).unwrap();
        zip.write_all(b"a").unwrap();
        zip.finish().unwrap();
    }
    verify(&archive).unwrap();
    assert_eq!(read_manifest(&archive).unwrap(), MANIFEST);
}

#[test]
fn recompress_moves_every_entry_and_updates_the_manifest() {
    let work = tempfile::tempdir().unwrap();
    let specs = make_source(&work.path().join("source"));
    let zip = write_archive(work.path(), Format::Zip, Level::Balanced, &specs);
    let before = tree(&work.path().join("source"));
    for format in available_formats()
        .into_iter()
        .filter(|f| *f != Format::Zip)
    {
        let partial = work.path().join(format!("re-{}.partial", format.as_str()));
        let report = recompress(&zip, &partial, format, Level::Fast).unwrap();
        // The manifest and the five files outside the excluded folder.
        assert_eq!(report.files, 6);
        let target = work
            .path()
            .join(format!("re-{}{}", format.as_str(), format.extension()));
        fs::rename(&partial, &target).unwrap();
        verify(&target).unwrap();

        let manifest: serde_json::Value =
            serde_json::from_slice(&read_manifest(&target).unwrap()).unwrap();
        assert_eq!(manifest["archiveFormat"], format.as_str());
        assert_eq!(manifest["archiveLevel"], "fast");
        assert_eq!(manifest["id"], "round-trip");

        let dest = work.path().join(format!("re-restore-{}", format.as_str()));
        fs::create_dir_all(&dest).unwrap();
        extract_entry(&target, "Saved", &dest).unwrap();
        extract_entry(&target, "single.dat", &dest).unwrap();
        let after = tree(&dest);
        let expected: Vec<_> = before
            .iter()
            .filter(|(p, _)| !p.starts_with("Saved/Logs/"))
            .cloned()
            .collect();
        assert_eq!(after.len(), expected.len(), "{format:?}: {after:?}");
        assert_eq!(after, expected, "{format:?}");
    }
}

#[test]
fn recompress_of_a_corrupt_archive_leaves_no_partial() {
    let work = tempfile::tempdir().unwrap();
    let garbage = work.path().join("broken.zip");
    fs::write(&garbage, b"broken").unwrap();
    let partial = work.path().join("broken.partial");
    assert!(recompress(&garbage, &partial, Format::Zip, Level::Max).is_err());
    assert!(!partial.exists());
    assert_eq!(fs::read(&garbage).unwrap(), b"broken");
}

#[cfg(not(feature = "native-compression"))]
#[test]
fn zstd_and_xz_are_refused_when_the_build_lacks_native_compression() {
    let work = tempfile::tempdir().unwrap();
    let partial = work.path().join("x.partial");
    for format in [Format::Zstd, Format::Xz] {
        let error = create_archive(&partial, format, Level::Fast, MANIFEST, &[]).unwrap_err();
        assert_eq!(error.code, "format_unavailable");
        assert_eq!(error.status, 400);
        assert!(!partial.exists());
    }
}
