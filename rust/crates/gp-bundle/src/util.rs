//! Small helpers shared by export and import: time, passwords, neighbouring text files and wording for messages.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::TEXT_LIMIT;

/// Free bytes on the drive that holds a path, or `None` when the caller cannot tell. Supplied by the caller, so that
/// this crate needs no platform code.
pub type FreeSpace = Box<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// The current time as an ISO 8601 UTC string with milliseconds, as JavaScript's `toISOString` writes it.
pub(crate) fn iso_now() -> String {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    let millis = since.subsec_millis();
    let days = secs.div_euclid(86_400);
    let within = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        within / 3600,
        (within % 3600) / 60,
        within % 60
    )
}

/// The calendar date of a count of days since 1970-01-01 (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let month = u32::try_from(month).unwrap_or(1);
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A new random password: 12 bytes from the operating system, base64url without padding (16 characters). Same
/// shape as the Node panel's `randomPassword`.
pub(crate) fn random_password() -> Result<String, getrandom::Error> {
    let mut buf = [0u8; 12];
    getrandom::getrandom(&mut buf)?;
    Ok(base64url(&buf))
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for chunk in bytes.chunks(3) {
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(chunk[0]) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        for i in 0..=chunk.len() {
            let index = ((n >> (18 - 6 * i)) & 63) as usize;
            out.push(char::from(ALPHABET[index]));
        }
    }
    out
}

const TEXT_ENDINGS: [&str; 11] = [
    ".ini",
    ".json",
    ".xml",
    ".properties",
    ".cfg",
    ".conf",
    ".txt",
    ".bat",
    ".cmd",
    ".yml",
    ".yaml",
];

/// The given files, then the small text files that sit in the same folders (not in subfolders), each path once.
pub(crate) fn with_neighbours(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for file in files {
        if !found.contains(file) {
            found.push(file.clone());
        }
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for file in files {
        if let Some(dir) = file.parent() {
            if !dirs.iter().any(|d| d == dir) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !TEXT_ENDINGS.iter().any(|ending| name.ends_with(ending)) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() || meta.len() >= TEXT_LIMIT {
                continue;
            }
            let path = entry.path();
            if !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found
}

/// The last part of a path, as text.
pub(crate) fn basename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The first `max` characters of a text.
pub(crate) fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// A list of names for a message: at most 20 of them, each cut to 80 characters, then "and N more".
pub(crate) fn list_of(items: &[String]) -> String {
    let shown: Vec<String> = items.iter().take(20).map(|s| clip(s, 80)).collect();
    let mut out = shown.join(", ");
    if items.len() > 20 {
        out.push_str(&format!(" and {} more", items.len() - 20));
    }
    out
}

/// True when `free` is less than 1.2 times `needed`, the headroom the Node panel asks for.
pub(crate) fn short_of_headroom(free: u64, needed: u64) -> bool {
    u128::from(free) * 10 < u128::from(needed) * 12
}
