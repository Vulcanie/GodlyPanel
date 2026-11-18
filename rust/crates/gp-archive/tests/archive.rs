#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use gp_archive::{
    create_zip, detect, extract, inspect, ArchiveError, EntryKind, Format, Limits, ZipOptions,
};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

// ---------- fixture builders (in code, nothing committed) ----------

fn zip_opts() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
}

/// `(name, bytes, optional unix mode)`. A name ending in '/' is a directory.
fn build_zip_modes(entries: &[(&str, &[u8], Option<u32>)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data, mode) in entries {
        let mut options = zip_opts();
        if let Some(mode) = mode {
            options = options.unix_permissions(*mode);
        }
        if name.ends_with('/') {
            writer.add_directory(*name, options).unwrap();
        } else {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let with_modes: Vec<(&str, &[u8], Option<u32>)> =
        entries.iter().map(|(n, d)| (*n, *d, None)).collect();
    build_zip_modes(&with_modes)
}

/// Stored (uncompressed) entry, so that its bytes sit verbatim in the archive.
fn build_zip_stored(name: &str, data: &[u8]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(
            name,
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    writer.write_all(data).unwrap();
    writer.finish().unwrap().into_inner()
}

/// One tar entry. The name is written raw, so names like "../evil" reach the reader unchanged.
struct TarEntry<'a> {
    name: &'a str,
    kind: tar::EntryType,
    data: &'a [u8],
    link: Option<&'a str>,
}

fn build_tar(entries: &[TarEntry<'_>]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for e in entries {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..e.name.len()].copy_from_slice(e.name.as_bytes());
        header.set_entry_type(e.kind);
        header.set_mode(0o644);
        header.set_size(e.data.len() as u64);
        if let Some(target) = e.link {
            header.set_link_name(target).unwrap();
        }
        header.set_cksum();
        builder.append(&header, e.data).unwrap();
    }
    builder.into_inner().unwrap()
}

fn plain_tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let entries: Vec<TarEntry<'_>> = files
        .iter()
        .map(|(name, data)| TarEntry {
            name,
            kind: tar::EntryType::Regular,
            data,
            link: None,
        })
        .collect();
    build_tar(&entries)
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// A zstd frame made of one raw block, which is enough to exercise the streaming decoder without a zstd encoder.
fn zstd_raw_frame(data: &[u8]) -> Vec<u8> {
    assert!((256..=65_791).contains(&data.len()), "fixture size");
    let mut out = vec![0x28, 0xb5, 0x2f, 0xfd];
    out.push(0x60); // single segment, 2-byte content size field
    out.extend_from_slice(&((data.len() - 256) as u16).to_le_bytes());
    let block_header = ((data.len() as u32) << 3) | 1; // last block, raw
    out.extend_from_slice(&block_header.to_le_bytes()[..3]);
    out.extend_from_slice(data);
    out
}

/// Overwrites the declared uncompressed size of one entry in both its central and local headers.
fn lie_about_size(bytes: &mut [u8], name: &str, declared: u32) {
    let mut i = 0;
    while i + 46 <= bytes.len() {
        if bytes[i..i + 4] == *b"PK\x01\x02" {
            let name_len = u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]) as usize;
            if bytes.get(i + 46..i + 46 + name_len) == Some(name.as_bytes()) {
                let local = u32::from_le_bytes([
                    bytes[i + 42],
                    bytes[i + 43],
                    bytes[i + 44],
                    bytes[i + 45],
                ]) as usize;
                bytes[i + 24..i + 28].copy_from_slice(&declared.to_le_bytes());
                bytes[local + 22..local + 26].copy_from_slice(&declared.to_le_bytes());
                return;
            }
        }
        i += 1;
    }
    panic!("entry {name} not found");
}

fn replace_all(bytes: &mut [u8], from: &[u8], to: &[u8]) -> usize {
    assert_eq!(from.len(), to.len());
    let mut count = 0;
    let mut i = 0;
    while i + from.len() <= bytes.len() {
        if &bytes[i..i + from.len()] == from {
            bytes[i..i + from.len()].copy_from_slice(to);
            count += 1;
            i += from.len();
        } else {
            i += 1;
        }
    }
    count
}

fn write_source(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn code_of(result: Result<gp_archive::ExtractReport, ArchiveError>) -> &'static str {
    match result {
        Ok(report) => panic!("expected a refusal, got {report:?}"),
        Err(e) => e.code(),
    }
}

fn make_dir_link(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

fn make_file_link(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

/// Relative file paths (with '/') under `root`, sorted. Folders are listed with a trailing '/'.
fn tree(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(read) = fs::read_dir(dir) else {
            return;
        };
        for entry in read {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if entry.file_type().unwrap().is_dir() {
                out.push(format!("{rel}/"));
                walk(root, &path, out);
            } else {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn assert_empty_or_absent(dest: &Path) {
    if dest.exists() {
        assert!(
            tree(dest).is_empty(),
            "destination should be empty, found {:?}",
            tree(dest)
        );
    }
}

// ---------- detection ----------

#[test]
fn detect_uses_magic_bytes_not_extensions() {
    let dir = TempDir::new().unwrap();
    let zipped = build_zip(&[("a.txt", b"a")]);
    assert_eq!(
        detect(&write_source(dir.path(), "looks-like.tar", &zipped)).unwrap(),
        Format::Zip
    );
    let tarred = plain_tar(&[("a.txt", b"a")]);
    assert_eq!(
        detect(&write_source(dir.path(), "looks-like.zip", &tarred)).unwrap(),
        Format::Tar
    );
    assert_eq!(
        detect(&write_source(dir.path(), "x.bin", &gzip(&tarred))).unwrap(),
        Format::TarGz
    );
    let frame = zstd_raw_frame(&vec![0u8; 2048]);
    assert_eq!(
        detect(&write_source(dir.path(), "x.zip", &frame)).unwrap(),
        Format::TarZstd
    );
    let xz = [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0, 0, 0, 0];
    assert_eq!(
        detect(&write_source(dir.path(), "x.tar", &xz)).unwrap(),
        Format::TarXz
    );
    let err = detect(&write_source(dir.path(), "notes.zip", b"just some text")).unwrap_err();
    assert_eq!(err.code(), "unknown_format");
}

#[test]
fn xz_is_detected_but_refused_as_unsupported() {
    let dir = TempDir::new().unwrap();
    let xz = [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0, 0, 0, 0];
    let src = write_source(dir.path(), "a.tar.xz", &xz);
    let dest = dir.path().join("out");
    let err = extract(&src, &dest, &Limits::default(), |_, _, _| {}).unwrap_err();
    assert_eq!(err.code(), "unsupported");
    assert!(!dest.exists());
}

// ---------- round trips ----------

#[test]
fn zip_round_trip_with_progress() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[
        ("world/", b""),
        ("world/level.dat", b"hello level"),
        ("world/region/r.0.0.mca", &[7u8; 5000]),
    ]);
    let src = write_source(dir.path(), "w.zip", &archive);

    let listed = inspect(&src).unwrap();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[1].name, "world/level.dat");
    assert_eq!(listed[1].kind, EntryKind::File);
    assert_eq!(listed[1].size, 11);
    assert!(listed[1].compressed_size.is_some());

    let dest = dir.path().join("out");
    let mut calls = 0u32;
    let mut last_done = 0u64;
    let report = extract(&src, &dest, &Limits::default(), |done, total, _name| {
        calls += 1;
        assert!(done >= last_done);
        assert_eq!(total, 11 + 5000);
        last_done = done;
    })
    .unwrap();
    assert!(calls > 0);
    assert_eq!(report.format, Format::Zip);
    assert_eq!(report.files, 2);
    assert_eq!(report.directories, 1);
    assert_eq!(report.bytes_written, 5011);
    assert_eq!(
        fs::read(dest.join("world/level.dat")).unwrap(),
        b"hello level"
    );
    assert_eq!(
        fs::read(dest.join("world/region/r.0.0.mca")).unwrap(),
        vec![7u8; 5000]
    );
}

#[test]
fn tar_round_trip() {
    let dir = TempDir::new().unwrap();
    let src = write_source(dir.path(), "t.tar", &plain_tar(&[("a/b.txt", b"tar body")]));
    let dest = dir.path().join("out");
    let report = extract(&src, &dest, &Limits::default(), |_, _, _| {}).unwrap();
    assert_eq!(report.format, Format::Tar);
    assert_eq!(fs::read(dest.join("a/b.txt")).unwrap(), b"tar body");
}

#[test]
fn tar_gz_round_trip() {
    let dir = TempDir::new().unwrap();
    let src = write_source(
        dir.path(),
        "t.tgz",
        &gzip(&plain_tar(&[("x.txt", b"gzipped")])),
    );
    let dest = dir.path().join("out");
    let report = extract(&src, &dest, &Limits::default(), |_, _, _| {}).unwrap();
    assert_eq!(report.format, Format::TarGz);
    assert_eq!(fs::read(dest.join("x.txt")).unwrap(), b"gzipped");
}

#[test]
fn tar_zst_round_trip_with_hand_made_frame() {
    let dir = TempDir::new().unwrap();
    let tarred = plain_tar(&[("z.txt", b"zstd body")]);
    let src = write_source(dir.path(), "t.tar.zst", &zstd_raw_frame(&tarred));
    let dest = dir.path().join("out");
    let report = extract(&src, &dest, &Limits::default(), |_, _, _| {}).unwrap();
    assert_eq!(report.format, Format::TarZstd);
    assert_eq!(fs::read(dest.join("z.txt")).unwrap(), b"zstd body");
}

// ---------- refusals: nothing written ----------

#[test]
fn zip_slip_names_are_refused_before_anything_is_written() {
    let bad_names = [
        "../evil.txt",
        "..\\evil.txt",
        "/abs.txt",
        "C:\\x.txt",
        "a/../../evil.txt",
        "\\\\server\\share\\x",
    ];
    for bad in bad_names {
        let dir = TempDir::new().unwrap();
        let archive = build_zip(&[("fine.txt", b"ok"), (bad, b"nope")]);
        let src = write_source(dir.path(), "slip.zip", &archive);
        let dest = dir.path().join("out");
        let err = code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {}));
        assert_eq!(err, "unsafe_name", "name {bad}");
        assert!(
            !dest.exists(),
            "name {bad}: destination must not be created"
        );
        assert!(
            !dir.path().join("evil.txt").exists(),
            "name {bad}: nothing outside dest"
        );
    }
}

#[test]
fn tar_zip_slip_is_refused() {
    let dir = TempDir::new().unwrap();
    let tarred = build_tar(&[TarEntry {
        name: "../evil.txt",
        kind: tar::EntryType::Regular,
        data: b"x",
        link: None,
    }]);
    let src = write_source(dir.path(), "slip.tar", &tarred);
    let dest = dir.path().join("out");
    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "unsafe_name"
    );
    assert!(!dir.path().join("evil.txt").exists());
    assert!(!dest.exists());
}

#[test]
fn tar_symlink_and_hardlink_refused_nothing_written() {
    let dir = TempDir::new().unwrap();
    let plain = build_tar(&[
        TarEntry {
            name: "ok.txt",
            kind: tar::EntryType::Regular,
            data: b"fine",
            link: None,
        },
        TarEntry {
            name: "link",
            kind: tar::EntryType::Symlink,
            data: b"",
            link: Some("/etc/passwd"),
        },
    ]);
    let src = write_source(dir.path(), "sym.tar", &plain);
    let dest = dir.path().join("out");
    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "special_entry"
    );
    assert!(!dest.exists());

    let hard = build_tar(&[
        TarEntry {
            name: "ok.txt",
            kind: tar::EntryType::Regular,
            data: b"fine",
            link: None,
        },
        TarEntry {
            name: "hard",
            kind: tar::EntryType::Link,
            data: b"",
            link: Some("ok.txt"),
        },
    ]);
    let src = write_source(dir.path(), "hard.tar", &hard);
    let dest = dir.path().join("out2");
    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "special_entry"
    );
    assert!(!dest.exists());
}

#[test]
fn zip_symlink_entry_refused() {
    let dir = TempDir::new().unwrap();
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer.start_file("ok.txt", zip_opts()).unwrap();
    writer.write_all(b"fine").unwrap();
    writer
        .add_symlink("link", "/etc/passwd", zip_opts())
        .unwrap();
    let archive = writer.finish().unwrap().into_inner();
    let src = write_source(dir.path(), "sym.zip", &archive);
    let dest = dir.path().join("out");
    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "special_entry"
    );
    assert!(!dest.exists());
}

#[test]
fn zip_bomb_refused_up_front_when_declared_ratio_is_too_high() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[("bomb.bin", &vec![0u8; 16 * 1024 * 1024])]);
    let src = write_source(dir.path(), "bomb.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        max_ratio: 100,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "ratio_exceeded"
    );
    assert_empty_or_absent(&dest);
}

#[test]
fn declared_size_lie_is_caught_while_streaming_and_folder_removed() {
    let dir = TempDir::new().unwrap();
    let mut archive = build_zip_stored("b.txt", &[b'b'; 1000]);
    lie_about_size(&mut archive, "b.txt", 10);
    let src = write_source(dir.path(), "lie.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        max_file_bytes: 500,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "file_too_large"
    );
    assert!(
        !dest.exists(),
        "the destination folder this run created is removed"
    );
}

#[test]
fn declared_size_lie_with_earlier_file_cleans_up_both() {
    let dir = TempDir::new().unwrap();
    let mut archive = build_zip_stored_pair(("a.txt", &[b'a'; 100]), ("b.txt", &[b'b'; 1000]));
    lie_about_size(&mut archive, "b.txt", 10);
    let src = write_source(dir.path(), "pair.zip", &archive);
    let dest = dir.path().join("pre");
    fs::create_dir(&dest).unwrap();
    let limits = Limits {
        max_file_bytes: 500,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "file_too_large"
    );
    assert!(!dest.join("a.txt").exists(), "earlier file removed");
    assert!(!dest.join("b.txt").exists(), "partial file removed");
    assert!(
        dest.exists(),
        "a folder that existed before the run is kept"
    );
}

fn build_zip_stored_pair(a: (&str, &[u8]), b: (&str, &[u8])) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in [a, b] {
        writer.start_file(name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn ratio_lie_is_caught_while_streaming() {
    let dir = TempDir::new().unwrap();
    let mut archive = build_zip(&[("bomb.bin", &vec![0u8; 16 * 1024 * 1024])]);
    lie_about_size(&mut archive, "bomb.bin", 10);
    let src = write_source(dir.path(), "bomb-lie.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        max_ratio: 100,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "ratio_exceeded"
    );
    assert!(!dest.exists());
}

#[test]
fn total_limit_trips_while_streaming_and_cleans_up() {
    let dir = TempDir::new().unwrap();
    let mut archive = build_zip_stored_pair(("a.txt", &[b'a'; 600]), ("b.txt", &[b'b'; 1000]));
    lie_about_size(&mut archive, "b.txt", 10);
    let src = write_source(dir.path(), "total.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        max_total_bytes: 1000,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "total_too_large"
    );
    assert_empty_or_absent(&dest);
}

#[test]
fn total_limit_refused_up_front_from_declared_sizes() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[("a.txt", &[b'a'; 600]), ("b.txt", &[b'b'; 600])]);
    let src = write_source(dir.path(), "big.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        max_total_bytes: 1000,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "total_too_large"
    );
    assert!(!dest.exists());
}

#[test]
fn entry_count_limit_refuses_the_archive() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[("1.txt", b"1"), ("2.txt", b"2"), ("3.txt", b"3")]);
    let src = write_source(dir.path(), "many.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        max_entries: 2,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "too_many_entries"
    );
    assert!(!dest.exists());
}

#[test]
fn file_size_limit_refused_from_declared_size() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[("big.txt", &[b'x'; 2000])]);
    let src = write_source(dir.path(), "big.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        max_file_bytes: 1000,
        ..Limits::default()
    };
    assert_eq!(
        code_of(extract(&src, &dest, &limits, |_, _, _| {})),
        "file_too_large"
    );
    assert!(!dest.exists());
}

#[test]
fn duplicate_names_are_refused() {
    let dir = TempDir::new().unwrap();
    let archive = build_tar(&[
        TarEntry {
            name: "same.txt",
            kind: tar::EntryType::Regular,
            data: b"one",
            link: None,
        },
        TarEntry {
            name: "same.txt",
            kind: tar::EntryType::Regular,
            data: b"two",
            link: None,
        },
    ]);
    let src = write_source(dir.path(), "dup.tar", &archive);
    let dest = dir.path().join("out");
    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "duplicate_entry"
    );
    assert!(!dest.exists());
}

#[test]
fn file_and_folder_with_the_same_path_conflict() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[("pack", b"file"), ("pack/inside.txt", b"x")]);
    let src = write_source(dir.path(), "clash.zip", &archive);
    let dest = dir.path().join("out");
    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "name_conflict"
    );
    assert!(!dest.exists());
}

#[test]
fn existing_files_are_not_overwritten_unless_asked() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[("a.txt", b"new"), ("b.txt", b"b")]);
    let src = write_source(dir.path(), "over.zip", &archive);
    let dest = dir.path().join("out");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("a.txt"), b"keep").unwrap();

    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "already_exists"
    );
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"keep");
    assert!(!dest.join("b.txt").exists());

    let limits = Limits {
        overwrite: true,
        ..Limits::default()
    };
    extract(&src, &dest, &limits, |_, _, _| {}).unwrap();
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"new");
}

#[test]
fn link_in_destination_path_is_refused_before_writing() {
    let dir = TempDir::new().unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    if !make_dir_link(&outside, &dest.join("link")) {
        eprintln!("skipped: this host cannot create directory symlinks");
        return;
    }
    let archive = build_zip(&[("ok.txt", b"ok"), ("link/evil.txt", b"evil")]);
    let src = write_source(dir.path(), "link.zip", &archive);
    assert_eq!(
        code_of(extract(&src, &dest, &Limits::default(), |_, _, _| {})),
        "link_in_path"
    );
    assert!(!outside.join("evil.txt").exists());
    assert!(
        !dest.join("ok.txt").exists(),
        "nothing written when refused"
    );
}

// ---------- names, strip, legacy ----------

#[test]
fn legacy_names_decode_as_windows_1252() {
    let dir = TempDir::new().unwrap();
    let mut archive = build_zip(&[("cafX.txt", b"legacy")]);
    assert_eq!(replace_all(&mut archive, b"cafX.txt", b"caf\xe9.txt"), 2);
    let src = write_source(dir.path(), "legacy.zip", &archive);
    let dest = dir.path().join("out");
    let listed = inspect(&src).unwrap();
    assert_eq!(listed[0].name, "caf\u{e9}.txt");
    extract(&src, &dest, &Limits::default(), |_, _, _| {}).unwrap();
    assert_eq!(fs::read(dest.join("caf\u{e9}.txt")).unwrap(), b"legacy");
}

#[test]
fn strip_single_root_flattens_one_folder() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[
        ("pack/", b""),
        ("pack/a.txt", b"a"),
        ("pack/sub/b.txt", b"b"),
    ]);
    let src = write_source(dir.path(), "pack.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        strip_single_root: true,
        ..Limits::default()
    };
    let report = extract(&src, &dest, &limits, |_, _, _| {}).unwrap();
    assert_eq!(report.stripped_root.as_deref(), Some("pack"));
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"a");
    assert_eq!(fs::read(dest.join("sub/b.txt")).unwrap(), b"b");
    assert!(!dest.join("pack").exists());
}

#[test]
fn strip_single_root_does_not_apply_to_two_roots() {
    let dir = TempDir::new().unwrap();
    let archive = build_zip(&[("one/a.txt", b"a"), ("two/b.txt", b"b")]);
    let src = write_source(dir.path(), "two.zip", &archive);
    let dest = dir.path().join("out");
    let limits = Limits {
        strip_single_root: true,
        ..Limits::default()
    };
    let report = extract(&src, &dest, &limits, |_, _, _| {}).unwrap();
    assert_eq!(report.stripped_root, None);
    assert_eq!(fs::read(dest.join("one/a.txt")).unwrap(), b"a");
    assert_eq!(fs::read(dest.join("two/b.txt")).unwrap(), b"b");
}

#[cfg(unix)]
#[test]
fn only_marked_executables_get_the_execute_bit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let archive = build_zip_modes(&[
        ("run.sh", b"#!/bin/sh", Some(0o755)),
        ("data.txt", b"plain", Some(0o644)),
    ]);
    let src = write_source(dir.path(), "modes.zip", &archive);
    let dest = dir.path().join("out");
    extract(&src, &dest, &Limits::default(), |_, _, _| {}).unwrap();
    let run = fs::metadata(dest.join("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    let data = fs::metadata(dest.join("data.txt"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(run & 0o777, 0o755);
    assert_eq!(data & 0o111, 0);
}

// ---------- creating ----------

#[test]
fn create_zip_round_trip_with_unicode_names() {
    let dir = TempDir::new().unwrap();
    let src_dir = dir.path().join("src");
    fs::create_dir_all(src_dir.join("h\u{e9}llo")).unwrap();
    fs::create_dir_all(src_dir.join("empty")).unwrap();
    fs::create_dir_all(src_dir.join("dir")).unwrap();
    fs::write(src_dir.join("h\u{e9}llo/\u{4e16}\u{754c}.txt"), b"world").unwrap();
    fs::write(src_dir.join("dir/\u{fc}mlaut.txt"), b"umlaut").unwrap();

    let out = dir.path().join("out.zip");
    let report = create_zip(&src_dir, &out, &ZipOptions::default()).unwrap();
    assert_eq!(report.files, 2);
    assert!(report.skipped_links.is_empty());

    let names: Vec<String> = inspect(&out).unwrap().into_iter().map(|e| e.name).collect();
    assert!(
        names.contains(&"h\u{e9}llo/\u{4e16}\u{754c}.txt".to_owned()),
        "{names:?}"
    );
    assert!(
        names.contains(&"dir/\u{fc}mlaut.txt".to_owned()),
        "{names:?}"
    );
    assert!(names.contains(&"empty/".to_owned()), "{names:?}");

    let back = dir.path().join("back");
    extract(&out, &back, &Limits::default(), |_, _, _| {}).unwrap();
    assert_eq!(
        fs::read(back.join("h\u{e9}llo/\u{4e16}\u{754c}.txt")).unwrap(),
        b"world"
    );
    assert_eq!(
        fs::read(back.join("dir/\u{fc}mlaut.txt")).unwrap(),
        b"umlaut"
    );
    assert!(back.join("empty").is_dir());
}

#[test]
fn create_zip_reports_excluded_and_refuses_existing_output() {
    let dir = TempDir::new().unwrap();
    let src_dir = dir.path().join("src");
    fs::create_dir_all(src_dir.join("Saved/Logs")).unwrap();
    fs::write(src_dir.join("Saved/Logs/log.txt"), b"log").unwrap();
    fs::write(src_dir.join("keep.txt"), b"keep").unwrap();
    let out = dir.path().join("out.zip");
    let opts = ZipOptions {
        exclude: vec!["Saved/Logs".to_owned()],
    };
    let report = create_zip(&src_dir, &out, &opts).unwrap();
    assert_eq!(report.excluded, vec!["Saved/Logs".to_owned()]);
    let names: Vec<String> = inspect(&out).unwrap().into_iter().map(|e| e.name).collect();
    assert!(names.contains(&"keep.txt".to_owned()));
    assert!(!names.iter().any(|n| n.contains("log.txt")));

    let err = create_zip(&src_dir, &out, &opts).unwrap_err();
    assert_eq!(err.code(), "already_exists");
}

#[test]
fn create_zip_does_not_follow_symlinks() {
    let dir = TempDir::new().unwrap();
    let src_dir = dir.path().join("src");
    fs::create_dir(&src_dir).unwrap();
    fs::write(src_dir.join("real.txt"), b"real").unwrap();
    if !make_file_link(&src_dir.join("real.txt"), &src_dir.join("link.txt")) {
        eprintln!("skipped: this host cannot create file symlinks");
        return;
    }
    let out = dir.path().join("out.zip");
    let report = create_zip(&src_dir, &out, &ZipOptions::default()).unwrap();
    assert_eq!(report.skipped_links, vec!["link.txt".to_owned()]);
    let names: Vec<String> = inspect(&out).unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, vec!["real.txt".to_owned()]);
}

#[test]
fn error_codes_are_stable() {
    assert_eq!(ArchiveError::UnknownFormat.code(), "unknown_format");
    assert_eq!(ArchiveError::Corrupt(String::new()).code(), "corrupt");
    assert_eq!(
        ArchiveError::Unsupported(String::new()).code(),
        "unsupported"
    );
    assert_eq!(
        ArchiveError::UnsafeName {
            name: String::new(),
            reason: "x"
        }
        .code(),
        "unsafe_name"
    );
    assert_eq!(
        ArchiveError::SpecialEntry {
            name: String::new(),
            kind: "x"
        }
        .code(),
        "special_entry"
    );
    assert_eq!(
        ArchiveError::RatioExceeded {
            name: String::new()
        }
        .code(),
        "ratio_exceeded"
    );
    assert_eq!(
        ArchiveError::LinkInPath {
            name: String::new()
        }
        .code(),
        "link_in_path"
    );
    assert_eq!(
        ArchiveError::Duplicate {
            name: String::new()
        }
        .code(),
        "duplicate_entry"
    );
    assert!(ArchiveError::TooManyEntries { limit: 5 }
        .to_string()
        .contains('5'));
}
