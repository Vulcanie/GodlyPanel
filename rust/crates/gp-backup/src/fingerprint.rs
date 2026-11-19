//! What a backup would hold, as a number: each folder's path, bytes, newest file time and file count. A scheduled run
//! with the same fingerprint as the newest backup is skipped. Same arithmetic as `scanSpec` and `fingerprintOf` in
//! backupService.js, so the digests match Node's.

use std::fs::{self, Metadata};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::layout::sha1_hex;

/// The scan of one folder (or file) of a backup.
#[derive(Debug, Clone, PartialEq)]
pub struct SpecScan {
    pub path: String,
    /// Total size of the files counted.
    pub bytes: u64,
    /// The newest modification time among the files, in milliseconds since 1970 (fractional, as Node's `mtimeMs`).
    /// Zero when there are no files.
    pub newest_mtime_ms: f64,
    pub file_count: u64,
    /// The names left out of the walk, as written in the spec.
    pub exclude: Vec<String>,
}

/// JS-style number text for the digest. Rust's shortest round-trip form matches JavaScript's for these values.
fn number_text(value: f64) -> String {
    format!("{value}")
}

/// Milliseconds since 1970 of a file time, computed as libuv and Node do: whole seconds times 1000, plus the
/// nanoseconds divided by one million.
fn mtime_ms(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as f64 * 1000.0 + after.subsec_nanos() as f64 / 1_000_000.0,
        Err(before) => {
            let back = before.duration();
            let secs = back.as_secs() as f64;
            let nanos = back.subsec_nanos();
            if nanos == 0 {
                -secs * 1000.0
            } else {
                // Whole seconds round toward minus infinity, so the fraction is taken from the next second down.
                -(secs + 1.0) * 1000.0 + (1_000_000_000 - nanos) as f64 / 1_000_000.0
            }
        }
    }
}

fn file_mtime_ms(meta: &Metadata) -> f64 {
    meta.modified().map(mtime_ms).unwrap_or(0.0)
}

/// On Windows, a folder or file that is a reparse point (a symlink or a junction) is not followed.
#[cfg(windows)]
fn is_reparse_point(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &Metadata) -> bool {
    false
}

/// Walks `path` the way `scanSpec` does. A file is its own scan. A folder is walked without following links; names in
/// `exclude` are left out, matched exactly and without case (as Node does; the `*` patterns of the archive are not
/// applied here). An unreadable folder is skipped. An unreadable file counts as one file of zero bytes.
pub fn scan_spec(path: &Path, exclude: &[String]) -> SpecScan {
    let path_text = path.to_string_lossy().into_owned();
    let mut scan = SpecScan {
        path: path_text,
        bytes: 0,
        newest_mtime_ms: 0.0,
        file_count: 0,
        exclude: exclude.to_vec(),
    };
    let Ok(root) = fs::metadata(path) else {
        return scan;
    };
    if root.is_file() {
        scan.bytes = root.len();
        scan.newest_mtime_ms = file_mtime_ms(&root);
        scan.file_count = 1;
        return scan;
    }

    let skip: Vec<String> = exclude.iter().map(|name| name.to_lowercase()).collect();
    let mut folders = vec![path.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if skip.contains(&name.to_lowercase()) {
                continue;
            }
            // DirEntry::metadata does not follow links, so a symlink or junction shows here as itself.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                continue;
            }
            if meta.is_dir() {
                folders.push(entry.path());
            } else if meta.is_file() {
                // Node stats the file again; a failure there leaves its size at zero but still counts the file.
                let stat = fs::metadata(entry.path()).ok();
                scan.bytes += stat.as_ref().map_or(0, Metadata::len);
                let newest = stat.as_ref().map_or(0.0, file_mtime_ms);
                scan.newest_mtime_ms = scan.newest_mtime_ms.max(newest);
                scan.file_count += 1;
            }
        }
    }
    scan
}

/// SHA-1 hex over the sorted lines `path|bytes|newestMtimeMs|fileCount|excludes` (path lower-cased, excludes lower-cased
/// and sorted, joined with `,`). The lines are sorted before they are joined, so the order of `specs` does not matter.
pub fn fingerprint_of(specs: &[SpecScan]) -> String {
    let mut parts: Vec<String> = specs
        .iter()
        .map(|spec| {
            let mut excluded: Vec<String> = spec
                .exclude
                .iter()
                .map(|name| name.to_lowercase())
                .collect();
            excluded.sort();
            format!(
                "{}|{}|{}|{}|{}",
                spec.path.to_lowercase(),
                spec.bytes,
                number_text(spec.newest_mtime_ms),
                spec.file_count,
                excluded.join(",")
            )
        })
        .collect();
    parts.sort();
    sha1_hex(&parts.join("\n"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn spec(path: &str, bytes: u64, newest: f64, files: u64, exclude: &[&str]) -> SpecScan {
        SpecScan {
            path: path.into(),
            bytes,
            newest_mtime_ms: newest,
            file_count: files,
            exclude: exclude.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn digest_is_forty_hex_and_order_free() {
        let a = spec("C:\\Servers\\A", 10, 1000.5, 2, &["Logs"]);
        let b = spec("C:\\Servers\\B", 20, 2000.0, 3, &[]);
        let one = fingerprint_of(&[a.clone(), b.clone()]);
        let two = fingerprint_of(&[b, a]);
        assert_eq!(one.len(), 40);
        assert!(one
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(one, two);
    }

    #[test]
    fn any_change_in_a_field_changes_the_digest() {
        let base = fingerprint_of(&[spec("C:\\X", 10, 1000.0, 2, &[])]);
        assert_ne!(base, fingerprint_of(&[spec("C:\\X", 11, 1000.0, 2, &[])]));
        assert_ne!(base, fingerprint_of(&[spec("C:\\X", 10, 1000.5, 2, &[])]));
        assert_ne!(base, fingerprint_of(&[spec("C:\\X", 10, 1000.0, 3, &[])]));
        assert_ne!(
            base,
            fingerprint_of(&[spec("C:\\X", 10, 1000.0, 2, &["Logs"])])
        );
        assert_eq!(
            base,
            fingerprint_of(&[spec("c:\\x", 10, 1000.0, 2, &[])]),
            "the path is lower-cased"
        );
        assert_eq!(
            fingerprint_of(&[spec("C:\\X", 1, 1.0, 1, &["b", "A"])]),
            fingerprint_of(&[spec("C:\\X", 1, 1.0, 1, &["a", "B"])]),
            "excludes are lower-cased and sorted"
        );
    }

    #[test]
    fn mtime_text_is_js_style() {
        assert_eq!(number_text(0.0), "0");
        assert_eq!(number_text(1_700_000_000_123.0), "1700000000123");
        assert_eq!(number_text(1700000000123.4565), "1700000000123.4565");
    }

    #[test]
    fn walk_skips_excluded_names_links_and_counts_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("Saved");
        fs::create_dir_all(root.join("Config")).expect("mkdir");
        fs::create_dir_all(root.join("Logs")).expect("mkdir");
        fs::write(root.join("world.sav"), vec![0u8; 10]).expect("write");
        fs::write(root.join("Config").join("settings.ini"), vec![0u8; 5]).expect("write");
        fs::write(root.join("Logs").join("game.log"), vec![0u8; 999]).expect("write");
        fs::write(root.join("Logs.txt"), b"xyz").expect("write");

        let scan = scan_spec(&root, &["Logs".to_string()]);
        assert_eq!(
            scan.file_count, 3,
            "world.sav, settings.ini and Logs.txt: the exclude is an exact name, not a prefix"
        );
        assert_eq!(scan.bytes, 10 + 5 + 3);
        assert!(scan.newest_mtime_ms > 0.0);
        assert_eq!(scan.exclude, vec!["Logs".to_string()]);
    }

    #[test]
    fn walk_of_a_file_and_a_missing_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("settings.ini");
        fs::write(&file, b"abc").expect("write");
        let scan = scan_spec(&file, &[]);
        assert_eq!((scan.bytes, scan.file_count), (3, 1));
        let missing = scan_spec(&dir.path().join("nope"), &[]);
        assert_eq!(
            (missing.bytes, missing.file_count, missing.newest_mtime_ms),
            (0, 0, 0.0)
        );
    }

    #[cfg(unix)]
    #[test]
    fn walk_does_not_follow_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&root).expect("mkdir");
        fs::create_dir_all(&outside).expect("mkdir");
        fs::write(outside.join("big.bin"), vec![0u8; 500]).expect("write");
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink");
        fs::write(root.join("small.txt"), b"ab").expect("write");
        let scan = scan_spec(&root, &[]);
        assert_eq!((scan.bytes, scan.file_count), (2, 1));
    }

    #[test]
    fn mtime_before_1970_is_negative_as_in_node() {
        assert_eq!(mtime_ms(UNIX_EPOCH - Duration::from_millis(1500)), -1500.0);
        assert_eq!(mtime_ms(UNIX_EPOCH + Duration::from_millis(1500)), 1500.0);
    }
}
