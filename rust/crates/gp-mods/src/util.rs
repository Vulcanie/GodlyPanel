//! Small helpers shared by the sources, the installer and the lock: scratch folders, plain names, time, encoding, moves.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::ModError;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A fresh folder under the system temp folder, removed (with everything in it) when dropped.
#[derive(Debug)]
pub(crate) struct Scratch {
    path: PathBuf,
}

impl Scratch {
    pub(crate) fn new(prefix: &str) -> Result<Scratch, ModError> {
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("{prefix}{}-{nanos:x}-{n}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Scratch { path }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => break,
            }
        }
        Err(ModError::new(
            "io",
            500,
            "The panel couldn't make a folder to work in.",
        ))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// True when something (file, folder or link) is at `path`. A dangling link counts as there, as in Node's lstat checks.
pub(crate) fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Length in UTF-16 units, which is what JavaScript's `string.length` counts.
pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// One plain name in a mods folder: 1 to 260 units, not starting with a dot, no slash, backslash or NUL.
pub fn is_safe_name(name: &str) -> bool {
    let len = utf16_len(name);
    (1..=260).contains(&len) && !name.starts_with('.') && !name.contains(['/', '\\', '\0'])
}

/// The current time as ISO 8601 with milliseconds, as Node writes `installedAt`.
pub(crate) fn now_iso() -> String {
    gp_fs::time::iso_millis(SystemTime::now())
}

/// Lower-case hex of a byte slice.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An application/x-www-form-urlencoded query, as `URLSearchParams` writes it. Built in one step so no builder is held across an await.
pub(crate) fn query_string(pairs: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        query.append_pair(key, value);
    }
    query.finish()
}

/// Percent-encodes like JavaScript's `encodeURIComponent`: unreserved characters and `!*()` stay as they are.
pub(crate) fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decodes percent-escapes like `decodeURIComponent`. None when an escape is malformed or the bytes are not UTF-8.
pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes.get(i + 1).copied().and_then(hex_value)?;
            let lo = bytes.get(i + 2).copied().and_then(hex_value)?;
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses an ISO 8601 date (with an optional time, fraction and offset) into milliseconds since the epoch.
/// None when it does not read as one. A time with no offset is taken as UTC.
pub(crate) fn parse_iso_millis(text: &str) -> Option<i64> {
    let (date, rest) = match text.find('T') {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut millis = days_from_civil(year, month, day) * 86_400_000;
    if let Some(time) = rest {
        let (clock, offset_minutes) = split_offset(time)?;
        let (hms, fraction) = match clock.find('.') {
            Some(dot) => (&clock[..dot], Some(&clock[dot + 1..])),
            None => (clock, None),
        };
        let fields: Vec<&str> = hms.split(':').collect();
        if fields.len() < 2 || fields.len() > 3 {
            return None;
        }
        let hour: i64 = fields[0].parse().ok()?;
        let minute: i64 = fields[1].parse().ok()?;
        let second: i64 = match fields.get(2) {
            Some(s) => s.parse().ok()?,
            None => 0,
        };
        if hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        let ms_frac = match fraction {
            Some(f) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
                let three: String = f.chars().take(3).collect();
                format!("{three:0<3}").parse::<i64>().ok()?
            }
            Some(_) => return None,
            None => 0,
        };
        millis += hour * 3_600_000 + minute * 60_000 + second * 1000 + ms_frac;
        millis -= offset_minutes * 60_000;
    }
    Some(millis)
}

/// Splits a time from its offset: `Z`, `+HH:MM` or `-HHMM`. Returns the clock and the offset in minutes.
fn split_offset(time: &str) -> Option<(&str, i64)> {
    if let Some(clock) = time.strip_suffix('Z').or_else(|| time.strip_suffix('z')) {
        return Some((clock, 0));
    }
    let sign_at = match time.rfind(['+', '-']) {
        Some(at) if at > 0 => at,
        _ => return Some((time, 0)),
    };
    let (clock, offset) = time.split_at(sign_at);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let digits: String = offset[1..].chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some((clock, sign * (hours * 60 + minutes)))
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Moves a folder. A plain rename when the disk allows it, else a copy and a removal.
pub(crate) fn move_tree(from: &Path, to: &Path) -> Result<(), ModError> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(io_failure)?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_tree(from, to)?;
    remove_path(from);
    Ok(())
}

/// Copies a folder's regular files and folders into `to`, overwriting files that are there. Links are not copied.
pub(crate) fn copy_tree(from: &Path, to: &Path) -> Result<(), ModError> {
    fs::create_dir_all(to).map_err(io_failure)?;
    for entry in fs::read_dir(from).map_err(io_failure)? {
        let entry = entry.map_err(io_failure)?;
        let meta = fs::symlink_metadata(entry.path()).map_err(io_failure)?;
        let target = to.join(entry.file_name());
        if meta.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if meta.is_file() {
            fs::copy(entry.path(), &target).map_err(io_failure)?;
        }
    }
    Ok(())
}

/// Removes a file, link or folder tree. A missing path is not an error.
pub(crate) fn remove_path(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// The error for a failed file operation. The OS text (which holds local paths) is not passed on.
pub(crate) fn io_failure(_err: io::Error) -> ModError {
    ModError::new("io", 500, "That file operation failed.")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_as_milliseconds_with_or_without_an_offset() {
        assert_eq!(parse_iso_millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso_millis("2024-01-01T00:00:00.000Z"),
            Some(1_704_067_200_000)
        );
        assert_eq!(
            parse_iso_millis("2024-01-01T01:00:00+01:00"),
            Some(1_704_067_200_000)
        );
        assert_eq!(
            parse_iso_millis("2024-01-01T00:00:00.000+00:00"),
            Some(1_704_067_200_000)
        );
        assert_eq!(parse_iso_millis("2024-01-01"), Some(1_704_067_200_000));
        assert_eq!(parse_iso_millis("nonsense"), None);
        assert_eq!(parse_iso_millis("2024-13-01T00:00:00Z"), None);
    }

    #[test]
    fn percent_escapes_decode_like_the_browser_and_refuse_what_they_cannot() {
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode("%C3%A9").as_deref(), Some("é"));
        assert_eq!(percent_decode("%ZZ"), None);
        assert_eq!(percent_decode("%C3"), None, "not complete UTF-8");
        assert_eq!(encode_component("v1.0+build"), "v1.0%2Bbuild");
    }

    #[test]
    fn plain_names_are_one_part_of_a_mods_folder() {
        assert!(is_safe_name("mod.jar"));
        assert!(!is_safe_name(".hidden"));
        assert!(!is_safe_name("a/b"));
        assert!(!is_safe_name("a\\b"));
        assert!(!is_safe_name(""));
    }
}
