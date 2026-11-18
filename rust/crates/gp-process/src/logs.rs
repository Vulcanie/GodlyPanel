//! The log file of a server started without a window: where its output goes, how it is rotated, and how the
//! panel reads it back. Port of the log part of `windowlessLauncher.js`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

/// Once a log is larger than this when a server starts, it is moved to `<name>.log.1` first.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
/// The first read (no offset) starts this far from the end of the file.
const FIRST_READ_BYTES: u64 = 64 * 1024;
/// One read never returns more than this.
const MAX_READ_BYTES: u64 = 256 * 1024;
/// How much of the log is shown when a program exits straight away.
pub const EXIT_TAIL_BYTES: u64 = 1500;

/// Colour and cursor codes that a console program writes. Same pattern as the Node `ANSI`.
const ANSI_PATTERN: &str = r"\x1b\[[0-9;?]*[ -/]*[@-~]";

/// The file a server's output is written to: `<logs_dir>/<safe name>.log`.
pub fn server_log_path(logs_dir: &Path, name: &str) -> PathBuf {
    logs_dir.join(format!("{}.log", safe_name(name)))
}

/// The Node `safeName` rule: each run of characters outside `a-z 0-9 . _ -` (any case) becomes one `_`, the
/// result is cut to 80 characters, and an empty result becomes `server`.
fn safe_name(name: &str) -> String {
    let mut out = String::new();
    let mut in_gap = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            in_gap = false;
        } else if !in_gap {
            out.push('_');
            in_gap = true;
        }
    }
    let cut: String = out.chars().take(80).collect();
    if cut.is_empty() {
        "server".to_string()
    } else {
        cut
    }
}

/// Opens a server's log for a new run, ready to be the program's stdout and stderr.
///
/// Creates the folder, moves a large log to `.1`, opens the file for appending and writes a line with the start
/// time so runs can be told apart. The returned file is at the end of the log.
pub fn open_for_start(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    rotate_if_large(path);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let banner = format!("\n--- started {} ---\n", iso_utc_ms(crate::now_ms()));
    file.write_all(banner.as_bytes())?;
    Ok(file)
}

/// Moves a log over the size limit to `<name>.1`, replacing any earlier one. A missing log, or one that cannot
/// be moved, is not an error: the new run still starts and writes to the same file.
fn rotate_if_large(path: &Path) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() <= MAX_LOG_BYTES {
        return;
    }
    let mut backup = path.as_os_str().to_owned();
    backup.push(".1");
    let _ = fs::rename(path, PathBuf::from(backup));
}

/// The last `bytes` bytes of a file, as text with the ends trimmed. Empty when the file cannot be read.
pub fn tail_of(path: &Path, bytes: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    let wanted = bytes.min(size);
    if file.seek(SeekFrom::Start(size - wanted)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if (&mut file).take(wanted).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).trim().to_string()
}

/// One read of a server's log, as the panel's log view needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRead {
    /// Whether the log file exists.
    pub exists: bool,
    /// The file's size when it was read.
    pub size: u64,
    /// Where the next read should start.
    pub next: u64,
    /// True when the caller gave no offset, or one past the end, so the text starts again from the tail.
    pub reset: bool,
    /// The new text, with colour codes removed.
    pub text: String,
}

/// Reads the new output of a server's log since `offset`, or the tail of it when no offset is given.
///
/// The first read covers the last 64 KiB. A read never returns more than 256 KiB. An offset past the end
/// (the file was rotated or truncated) starts again from the tail, and `reset` says so.
pub fn read_log(path: &Path, offset: Option<u64>) -> io::Result<LogRead> {
    let size = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        // Not there (or not inspectable): the same answer as a file that does not exist yet.
        Err(_) => {
            return Ok(LogRead {
                exists: false,
                size: 0,
                next: 0,
                reset: false,
                text: String::new(),
            })
        }
    };

    let start = match offset {
        Some(at) if at <= size => at,
        _ => size.saturating_sub(FIRST_READ_BYTES),
    };
    let length = (size - start).min(MAX_READ_BYTES);

    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    (&mut file).take(length).read_to_end(&mut buf)?;

    let raw = String::from_utf8_lossy(&buf);
    let text = match ansi_pattern() {
        Some(pattern) => pattern.replace_all(&raw, "").into_owned(),
        // The pattern is a constant that compiles; if it ever did not, the text is shown with its codes.
        None => raw.into_owned(),
    };

    Ok(LogRead {
        exists: true,
        size,
        next: start + buf.len() as u64,
        reset: offset.is_none_or(|at| at > size),
        text,
    })
}

fn ansi_pattern() -> Option<&'static Regex> {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(ANSI_PATTERN).ok())
        .as_ref()
}

/// Formats milliseconds since the epoch as an ISO-8601 UTC time with milliseconds, the same as JavaScript's
/// `Date.prototype.toISOString`, for example `2026-11-17T08:30:00.123Z`.
pub fn iso_utc_ms(ms: u64) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let second_of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        second_of_day / 3600,
        (second_of_day % 3600) / 60,
        second_of_day % 60,
    )
}

/// The calendar date of a day count from 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn log_path_uses_the_safe_name() {
        let dir = Path::new("logs");
        assert_eq!(
            server_log_path(dir, "My Server!"),
            dir.join("My_Server_.log")
        );
        assert_eq!(server_log_path(dir, "a..b-c_D"), dir.join("a..b-c_D.log"));
        assert_eq!(server_log_path(dir, "!!!"), dir.join("_.log"));
        assert_eq!(server_log_path(dir, ""), dir.join("server.log"));
        assert_eq!(server_log_path(dir, "héllo"), dir.join("h_llo.log"));
        let long = "x".repeat(200);
        let file = server_log_path(dir, &long);
        assert_eq!(file.file_name().unwrap().len(), 80 + ".log".len());
    }

    #[test]
    fn iso_time_matches_javascript() {
        assert_eq!(iso_utc_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc_ms(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        // Leap days.
        assert_eq!(iso_utc_ms(1_709_164_800_000), "2024-02-29T00:00:00.000Z");
        assert_eq!(iso_utc_ms(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn open_for_start_creates_the_folder_and_writes_a_banner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs").join("alpha.log");
        {
            let mut file = open_for_start(&path).unwrap();
            file.write_all(b"program output\n").unwrap();
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("\n--- started "), "{text:?}");
        assert!(text.ends_with(" ---\nprogram output\n"), "{text:?}");

        // A second start appends, it does not replace.
        drop(open_for_start(&path).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("--- started ").count(), 2);
    }

    #[test]
    fn a_large_log_is_rotated_to_dot_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        let big = vec![b'x'; (MAX_LOG_BYTES + 1) as usize];
        fs::write(&path, &big).unwrap();
        drop(open_for_start(&path).unwrap());

        let rotated = dir.path().join("big.log.1");
        assert_eq!(fs::metadata(&rotated).unwrap().len(), MAX_LOG_BYTES + 1);
        let fresh = fs::metadata(&path).unwrap().len();
        assert!(fresh < 200, "new log holds only the banner, was {fresh}");
    }

    #[test]
    fn a_log_at_the_limit_is_not_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edge.log");
        fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize]).unwrap();
        drop(open_for_start(&path).unwrap());
        assert!(!dir.path().join("edge.log.1").exists());
    }

    #[test]
    fn a_small_log_is_not_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("small.log");
        fs::write(&path, b"keep me\n").unwrap();
        drop(open_for_start(&path).unwrap());
        assert!(!dir.path().join("small.log.1").exists());
        assert!(fs::read_to_string(&path).unwrap().starts_with("keep me\n"));
    }

    #[test]
    fn tail_reads_the_end_and_trims() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.log");
        let mut text = "a".repeat(3000);
        text.push_str("\nlast line\n");
        fs::write(&path, &text).unwrap();

        let tail = tail_of(&path, EXIT_TAIL_BYTES);
        // The last 1500 bytes are 1489 'a's and "\nlast line\n"; trimming drops the final newline.
        assert_eq!(tail.len(), 1489 + "\nlast line".len());
        assert!(tail.ends_with("\nlast line"));
        assert!(tail.starts_with('a'));

        // A file shorter than the request is read whole.
        fs::write(&path, "  short  \n").unwrap();
        assert_eq!(tail_of(&path, EXIT_TAIL_BYTES), "short");
        assert_eq!(tail_of(&dir.path().join("missing.log"), 10), "");
    }

    #[test]
    fn first_read_is_the_tail_and_resets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.log");
        let body: Vec<u8> = (0..100 * 1024).map(|i| b'a' + (i % 26) as u8).collect();
        fs::write(&path, &body).unwrap();

        let read = read_log(&path, None).unwrap();
        assert!(read.exists);
        assert_eq!(read.size, body.len() as u64);
        assert_eq!(read.next, body.len() as u64);
        assert!(read.reset);
        assert_eq!(read.text.len(), FIRST_READ_BYTES as usize);
        assert_eq!(
            read.text.as_bytes(),
            &body[body.len() - FIRST_READ_BYTES as usize..]
        );
    }

    #[test]
    fn a_small_first_read_covers_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.log");
        fs::write(&path, "hello\n").unwrap();
        let read = read_log(&path, None).unwrap();
        assert_eq!(read.text, "hello\n");
        assert_eq!(read.next, 6);
    }

    #[test]
    fn an_offset_reads_on_from_where_it_left_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("o.log");
        fs::write(&path, "first\n").unwrap();
        let first = read_log(&path, None).unwrap();
        assert!(first.reset, "a read with no offset is a reset");
        assert_eq!(first.next, 6);

        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"second\n").unwrap();
        drop(file);

        let more = read_log(&path, Some(first.next)).unwrap();
        assert_eq!(more.text, "second\n");
        assert!(!more.reset);
        assert_eq!(more.next, 13);
    }

    #[test]
    fn an_offset_past_the_end_restarts_from_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.log");
        fs::write(&path, "fresh after rotation\n").unwrap();
        let read = read_log(&path, Some(10_000)).unwrap();
        assert!(read.reset);
        assert_eq!(read.text, "fresh after rotation\n");
        assert_eq!(read.next, read.size);
    }

    #[test]
    fn one_read_is_capped_at_the_chunk_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.log");
        fs::write(&path, vec![b'z'; (MAX_READ_BYTES + 1000) as usize]).unwrap();
        let read = read_log(&path, Some(0)).unwrap();
        assert!(!read.reset);
        assert_eq!(read.text.len(), MAX_READ_BYTES as usize);
        assert_eq!(read.next, MAX_READ_BYTES);
    }

    #[test]
    fn a_missing_log_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let read = read_log(&dir.path().join("none.log"), None).unwrap();
        assert_eq!(
            read,
            LogRead {
                exists: false,
                size: 0,
                next: 0,
                reset: false,
                text: String::new(),
            }
        );
    }

    #[test]
    fn colour_codes_are_stripped_and_bad_utf8_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.log");
        let mut bytes = b"\x1b[31mred\x1b[0m and \x1b[1;32mgreen\x1b[K!".to_vec();
        bytes.extend_from_slice(&[0xff, b'x']);
        fs::write(&path, &bytes).unwrap();
        let read = read_log(&path, None).unwrap();
        assert_eq!(read.text, "red and green!\u{fffd}x");
    }
}
