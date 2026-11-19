//! Names on disk: the server folder, the backup id and the archive file name. Same results as the Node app's
//! `slug`, `stamp`, `serverBackupDir`, `isBackupId` and `backupArchivePath` (backupService.js) and `splitArchiveName`
//! (util/archiveFormats.js).

use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDateTime, Timelike};
use sha1::{Digest, Sha1};

use crate::types::{BackupError, Format, Kind};

/// The longest slug used in folder and id names.
const SLUG_MAX_CHARS: usize = 40;

/// Lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// SHA-1 of the UTF-8 bytes of `text`, lower-case hex (40 characters).
pub fn sha1_hex(text: &str) -> String {
    hex(&Sha1::digest(text.as_bytes()))
}

/// Every run of characters outside `[A-Za-z0-9]` becomes one `-`; leading and trailing `-` are dropped; at most 40
/// characters are kept. An empty result is `server`. The cut happens after the trim, as in Node, so it can end in `-`.
pub fn slug(name: &str) -> String {
    let mut collapsed = String::new();
    let mut in_gap = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            collapsed.push(ch);
            in_gap = false;
        } else if !in_gap {
            collapsed.push('-');
            in_gap = true;
        }
    }
    let cut: String = collapsed
        .trim_matches('-')
        .chars()
        .take(SLUG_MAX_CHARS)
        .collect();
    if cut.is_empty() {
        "server".to_string()
    } else {
        cut
    }
}

/// The folder name of a server's backups: `<slug>-<first 6 hex of sha1(name)>`. The hash keeps "A B" and "A-B" apart.
pub fn server_dir_name(name: &str) -> String {
    let hash = sha1_hex(name);
    format!("{}-{}", slug(name), &hash[..6])
}

/// `YYYYMMDD-HHMMSS` of a local date and time.
pub fn stamp(local: &NaiveDateTime) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        local.year(),
        local.month(),
        local.day(),
        local.hour(),
        local.minute(),
        local.second()
    )
}

/// `<slug>_<stamp>_<kind>`.
pub fn backup_id(slug: &str, stamp: &str, kind: Kind) -> String {
    format!("{slug}_{stamp}_{}", kind.as_str())
}

/// True for a non-empty id made of letters, digits, `.`, `_` and `-` only. Anything with a slash or `..` is refused.
pub fn is_backup_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The kind written after the last `_` of an id: `manual`, `scheduled`, `pre-restore` or `pre-update`. Anything
/// else is `Unknown`. Destinations use this, because they hold no record.
pub fn kind_from_id_suffix(id: &str) -> Kind {
    match id.rsplit_once('_') {
        Some((_, suffix)) => Kind::parse(suffix),
        None => Kind::Unknown,
    }
}

fn ends_with_ignore_case(name: &str, ext: &str) -> bool {
    name.len() >= ext.len()
        && name.as_bytes()[name.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
}

/// The format a file name is written in, by its ending (case-insensitive). `None` for anything else, such as a `.partial`.
pub fn format_for_file(name: &str) -> Option<Format> {
    Format::ALL
        .into_iter()
        .find(|format| ends_with_ignore_case(name, format.extension()))
}

/// `(stem, format)` for a file name ending in a known archive extension. The stem keeps its case.
pub fn split_archive_name(name: &str) -> Option<(&str, Format)> {
    let format = format_for_file(name)?;
    // The extension is ASCII, so the cut lands on a character boundary.
    let stem_len = name.len() - format.extension().len();
    Some((&name[..stem_len], format))
}

/// The archive of a backup id, whichever format it was written in, or `None` when there is none. The id is checked
/// first, so a name with a slash or `..` can never point outside `dir`. Formats are tried in [`Format::ALL`] order.
pub fn archive_path(dir: &Path, id: &str) -> Result<Option<PathBuf>, BackupError> {
    if !is_backup_id(id) {
        return Err(BackupError::bad("bad_id", "That isn't a valid backup id."));
    }
    for format in Format::ALL {
        let file = dir.join(format!("{id}{}", format.extension()));
        if std::fs::metadata(&file).is_ok() {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn slug_matches_node() {
        assert_eq!(slug("Fake Backup"), "Fake-Backup");
        assert_eq!(slug("A B"), "A-B");
        assert_eq!(slug("A-B"), "A-B");
        assert_eq!(slug("  --Name!!  "), "Name");
        assert_eq!(slug(""), "server");
        assert_eq!(slug("!!!"), "server");
        assert_eq!(slug("Ünïcode Server"), "n-code-Server");
    }

    #[test]
    fn slug_is_cut_to_forty_and_may_end_in_a_dash() {
        let long = "abcdefghij".repeat(4);
        assert_eq!(slug(&long).len(), 40);
        // 39 letters, a space, more letters: the cut at 40 keeps the dash, as Node does.
        let name = format!("{} tail", "a".repeat(39));
        assert_eq!(slug(&name), format!("{}-", "a".repeat(39)));
    }

    #[test]
    fn server_dir_name_is_slug_and_six_hex_of_sha1() {
        let dir = server_dir_name("Fake Backup");
        let hash = sha1_hex("Fake Backup");
        assert_eq!(dir, format!("Fake-Backup-{}", &hash[..6]));
        assert_eq!(hash.len(), 40);
        assert_ne!(server_dir_name("A B"), server_dir_name("A-B"));
    }

    #[test]
    fn stamp_is_local_and_padded() {
        let when = NaiveDate::from_ymd_opt(2026, 1, 2)
            .expect("date")
            .and_hms_opt(3, 4, 5)
            .expect("time");
        assert_eq!(stamp(&when), "20260102-030405");
    }

    #[test]
    fn backup_id_joins_slug_stamp_and_kind() {
        assert_eq!(
            backup_id("Fake-Backup", "20260102-030405", Kind::PreRestore),
            "Fake-Backup_20260102-030405_pre-restore"
        );
    }

    #[test]
    fn id_check_refuses_paths() {
        assert!(is_backup_id("a.b_c-1"));
        assert!(!is_backup_id(""));
        assert!(!is_backup_id("../x"));
        assert!(!is_backup_id("a\\b"));
        assert!(!is_backup_id("a b"));
        assert!(!is_backup_id("a\n"));
    }

    #[test]
    fn kind_comes_from_the_suffix() {
        assert_eq!(
            kind_from_id_suffix("x_20260101-000000_manual"),
            Kind::Manual
        );
        assert_eq!(
            kind_from_id_suffix("x_20260101-000000_pre-update"),
            Kind::PreUpdate
        );
        assert_eq!(
            kind_from_id_suffix("x_20260101-000000_weird"),
            Kind::Unknown
        );
        assert_eq!(kind_from_id_suffix("nounderscore"), Kind::Unknown);
    }

    #[test]
    fn file_names_split_into_stem_and_format() {
        assert_eq!(split_archive_name("a.tar.zst"), Some(("a", Format::Zstd)));
        assert_eq!(split_archive_name("a.TAR.XZ"), Some(("a", Format::Xz)));
        assert_eq!(split_archive_name("a.ZIP"), Some(("a", Format::Zip)));
        assert_eq!(split_archive_name("a.zip.partial"), None);
        assert_eq!(split_archive_name("a.json"), None);
        assert_eq!(split_archive_name(".zip"), Some(("", Format::Zip)));
    }

    #[test]
    fn archive_path_tries_zip_then_zstd_then_xz() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "a_1_manual";
        assert_eq!(archive_path(dir.path(), id).expect("id"), None);
        std::fs::write(dir.path().join("a_1_manual.tar.xz"), b"x").expect("write");
        assert_eq!(
            archive_path(dir.path(), id).expect("id"),
            Some(dir.path().join("a_1_manual.tar.xz"))
        );
        std::fs::write(dir.path().join("a_1_manual.tar.zst"), b"x").expect("write");
        assert_eq!(
            archive_path(dir.path(), id).expect("id"),
            Some(dir.path().join("a_1_manual.tar.zst"))
        );
        std::fs::write(dir.path().join("a_1_manual.zip"), b"x").expect("write");
        assert_eq!(
            archive_path(dir.path(), id).expect("id"),
            Some(dir.path().join("a_1_manual.zip"))
        );
        let err = archive_path(dir.path(), "../x").expect_err("bad id");
        assert_eq!(err.code, "bad_id");
        assert_eq!(err.status, 400);
    }
}
