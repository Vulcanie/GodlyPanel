//! A server's log files: which exist, the tail of one, the lines added since an offset, and a search
//! (Node's logService.js).
//!
//! Callers never pass a path. They pass the same sources each time, and a log is named by the id that
//! `list_logs` gave it (first 12 hex digits of SHA-1 of the lower-cased path). Reads go from the end of
//! the file in small pieces. Output is redacted unless the caller says otherwise.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::{Captures, Regex};
use serde::Serialize;
use sha1::{Digest, Sha1};

use crate::util::{iso_from_ms, ms_of};

pub const DEFAULT_LINES: usize = 300;
pub const MAX_LINES: usize = 2000;
const MAX_CHUNK: u64 = 512 * 1024;
const MAX_SEARCH_BYTES: u64 = 64 * 1024 * 1024;
const SEARCH_CHUNK: usize = 4 * 1024 * 1024;
const RECENT_FILES: usize = 8;
const MASK: &str = "********";

/// Where a server's logs are. The caller resolves templates and install paths into these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogSource {
    /// A single file, such as the output the panel captures.
    File { label: String, path: PathBuf },
    /// The newest eight `.log` and `.txt` files in a folder.
    Folder { label: String, dir: PathBuf },
}

/// One log file. The path stays inside: only `id`, `label`, `name`, `size` and `modified` are answered.
#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub id: String,
    pub label: String,
    pub name: String,
    #[serde(skip)]
    pub path: PathBuf,
    pub size: u64,
    pub modified: String,
    #[serde(skip)]
    pub modified_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOptions {
    pub lines: usize,
    /// A byte offset from an earlier read: only whole lines added since it.
    pub since: Option<u64>,
    pub redact: bool,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            lines: DEFAULT_LINES,
            since: None,
            redact: true,
        }
    }
}

/// Answer to a read. Key order as in Node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogRead {
    pub lines: Vec<String>,
    pub offset: u64,
    pub size: u64,
    pub reset: bool,
    pub name: String,
    pub label: String,
}

/// Answer to a search. Key order as in Node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogSearch {
    pub lines: Vec<String>,
    pub searched_bytes: u64,
    pub partial: bool,
    pub name: String,
}

fn id_of(path: &Path) -> String {
    let lower = path.to_string_lossy().to_lowercase();
    Sha1::digest(lower.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn is_log_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".log") || lower.ends_with(".txt")
}

fn push_file(found: &mut Vec<LogEntry>, label: &str, path: &Path) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let modified_ms = meta.modified().map(ms_of).unwrap_or(0);
    found.push(LogEntry {
        id: id_of(path),
        label: label.to_string(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: path.to_path_buf(),
        size: meta.len(),
        modified: iso_from_ms(modified_ms),
        modified_ms,
    });
}

/// Every log the sources name, newest first. Missing or unreadable sources are skipped.
pub fn list_logs(sources: &[LogSource]) -> Vec<LogEntry> {
    let mut found: Vec<LogEntry> = Vec::new();
    for source in sources {
        match source {
            LogSource::File { label, path } => push_file(&mut found, label, path),
            LogSource::Folder { label, dir } => {
                let Ok(read) = fs::read_dir(dir) else {
                    continue;
                };
                let mut files: Vec<(String, i64)> = Vec::new();
                for entry in read.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !is_log_name(&name) {
                        continue;
                    }
                    let Ok(meta) = fs::metadata(entry.path()) else {
                        continue;
                    };
                    if !meta.is_file() {
                        continue;
                    }
                    files.push((name, meta.modified().map(ms_of).unwrap_or(0)));
                }
                files.sort_by_key(|file| std::cmp::Reverse(file.1));
                for (name, _) in files.into_iter().take(RECENT_FILES) {
                    push_file(&mut found, label, &dir.join(name));
                }
            }
        }
    }
    found.sort_by_key(|log| std::cmp::Reverse(log.modified_ms));
    found
}

fn find_log(sources: &[LogSource], id: &str) -> Option<LogEntry> {
    list_logs(sources).into_iter().find(|log| log.id == id)
}

fn read_range(path: &Path, start: u64, length: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = Vec::new();
    file.take(length).read_to_end(&mut buffer)?;
    Ok(buffer)
}

/// Splits on `\n`, and drops a `\r` in front of each `\n` (what JS `/\r?\n/` does).
fn split_lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text.split('\n').map(str::to_string).collect();
    let last = out.len() - 1;
    for line in out.iter_mut().take(last) {
        if line.ends_with('\r') {
            line.pop();
        }
    }
    out
}

fn finish(log: &LogEntry, size: u64, raw: &str, offset: u64, reset: bool, redact: bool) -> LogRead {
    let mut lines = split_lines(raw);
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    if redact {
        for line in &mut lines {
            *line = redact_secrets(line);
        }
    }
    LogRead {
        lines,
        offset,
        size,
        reset,
        name: log.name.clone(),
        label: log.label.clone(),
    }
}

/// The last `lines` lines of a file (at most 2000, from the last 512 KB).
fn read_tail(log: &LogEntry, lines: usize, redact: bool, size: u64) -> io::Result<LogRead> {
    let wanted = lines.clamp(1, MAX_LINES);
    let length = size.min(MAX_CHUNK);
    let start = size - length;
    let mut bytes = read_range(&log.path, start, length)?;
    if start > 0 {
        // The first line may begin mid-way; drop it. With no newline at all, keep what there is.
        if let Some(newline) = bytes.iter().position(|&b| b == b'\n') {
            bytes.drain(..=newline);
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let mut all = split_lines(&text);
    if all.last().is_some_and(String::is_empty) {
        all.pop();
    }
    let skip = all.len().saturating_sub(wanted);
    let mut tail = all.split_off(skip);
    let mut offset = size;
    if !bytes.is_empty() && bytes.last() != Some(&b'\n') {
        // The last line is still being written: leave it out and point the offset at its start.
        tail.pop();
        let line_start = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        offset = size - (bytes.len() - line_start) as u64;
    }
    Ok(finish(log, size, &tail.join("\n"), offset, true, redact))
}

/// The whole lines added after `since`, up to 512 KB.
fn read_since(log: &LogEntry, since: u64, size: u64, redact: bool) -> io::Result<LogRead> {
    let length = (size - since).min(MAX_CHUNK);
    if length == 0 {
        return Ok(finish(log, size, "", since, false, redact));
    }
    let bytes = read_range(&log.path, since, length)?;
    match bytes.iter().rposition(|&b| b == b'\n') {
        None => Ok(finish(log, size, "", since, false, redact)),
        Some(cut) => {
            let piece = &bytes[..=cut];
            let offset = since + piece.len() as u64;
            let text = String::from_utf8_lossy(piece).into_owned();
            Ok(finish(log, size, &text, offset, false, redact))
        }
    }
}

/// Reads a log by id. `None` when no such log exists for the sources.
pub fn read_log(
    sources: &[LogSource],
    id: &str,
    options: &ReadOptions,
) -> io::Result<Option<LogRead>> {
    let Some(log) = find_log(sources, id) else {
        return Ok(None);
    };
    let size = fs::metadata(&log.path)?.len();
    let read = match options.since {
        // The file was replaced or rotated since: start again from its end.
        Some(since) if since > size => read_tail(&log, options.lines, options.redact, size),
        Some(since) => read_since(&log, since, size, options.redact),
        None => read_tail(&log, options.lines, options.redact, size),
    };
    read.map(Some)
}

/// Lines containing `term` (case-insensitive) from the last 64 MB of a log, at most `max`, newest last.
/// A line is a hit only if it still matches once masked, so a non-admin cannot guess a hidden password
/// one attempt at a time.
pub fn search_log(
    sources: &[LogSource],
    id: &str,
    term: &str,
    max: usize,
    redact: bool,
) -> io::Result<Option<LogSearch>> {
    let Some(log) = find_log(sources, id) else {
        return Ok(None);
    };
    let needle = term.to_lowercase();
    let hit = |line: &str| -> bool {
        if !line.to_lowercase().contains(&needle) {
            return false;
        }
        !redact || redact_secrets(line).to_lowercase().contains(&needle)
    };

    let size = fs::metadata(&log.path)?.len();
    let start = size.saturating_sub(MAX_SEARCH_BYTES);
    let mut file = File::open(&log.path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut remaining = size - start;
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; SEARCH_CHUNK];
    let mut matches: Vec<String> = Vec::new();
    while remaining > 0 {
        let want = remaining.min(SEARCH_CHUNK as u64) as usize;
        let read = file.read(&mut chunk[..want])?;
        if read == 0 {
            break;
        }
        remaining -= read as u64;
        carry.extend_from_slice(&chunk[..read]);
        let mut begin = 0;
        while let Some(offset) = carry[begin..].iter().position(|&b| b == b'\n') {
            let end = begin + offset;
            let mut line = &carry[begin..end];
            if let Some((&b'\r', rest)) = line.split_last() {
                line = rest;
            }
            let text = String::from_utf8_lossy(line).into_owned();
            if hit(text.as_str()) {
                matches.push(text);
            }
            begin = end + 1;
        }
        carry.drain(..begin);
        // Keep the newest only, so a long log does not fill memory with old hits.
        if matches.len() > max.saturating_mul(4) {
            let excess = matches.len() - max;
            matches.drain(..excess);
        }
    }
    let rest = String::from_utf8_lossy(&carry).into_owned();
    if hit(rest.as_str()) {
        matches.push(rest);
    }
    let skip = matches.len().saturating_sub(max);
    let lines: Vec<String> = matches
        .split_off(skip)
        .into_iter()
        .map(|line| if redact { redact_secrets(&line) } else { line })
        .collect();
    Ok(Some(LogSearch {
        lines,
        searched_bytes: size - start,
        partial: start > 0,
        name: log.name,
    }))
}

const VALUE: &str = r#"(?:"((?:[^"\\]|\\.)*)"?|'([^']*)'?|(\S+))"#;
const OPTIONAL_VALUE: &str = r#"(?:"((?:[^"\\]|\\.)*)"?|'([^']*)'?|(\S*))"#;

/// The redaction patterns, in Node's order. Each has the key as group 1, and the value as a double-quoted
/// (group 2), single-quoted (group 3) or bare (group 4) string.
fn patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let sources = [
            format!(
                r#"(?i)(-(?:ServerPassword|RCONPassword|AdminPassword|Password|ServerAdminPassword|PalworldAdminPassword)(?:=|\s+)){VALUE}"#
            ),
            format!(r#"(?i)((?:password|passwd|pwd|secret|token|api[_-]?key)["']?\s*[:=]\s*){VALUE}"#),
            format!(r#"(?i)(rcon\.password=){OPTIONAL_VALUE}"#),
            format!(r#"(?i)(\+password\s+){VALUE}"#),
        ];
        // The patterns are constants, and a test checks that all of them compile.
        sources
            .iter()
            .filter_map(|source| Regex::new(source).ok())
            .collect()
    })
}

fn mask(caps: &Captures) -> String {
    let prefix = caps.get(1).map_or("", |m| m.as_str());
    let value = if caps.get(2).is_some() {
        "\"********\""
    } else if caps.get(3).is_some() {
        "'********'"
    } else {
        MASK
    };
    format!("{prefix}{value}")
}

/// Hides the values of password-like keys. Keeps the key and any quotes.
pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for pattern in patterns() {
        out = pattern.replace_all(&out, mask).into_owned();
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn every_redaction_pattern_compiles() {
        assert_eq!(patterns().len(), 4);
    }

    #[test]
    fn redaction_table() {
        let cases = [
            (
                "LogInit: Command Line: -ServerPassword=hunter2 -Port=8892",
                "LogInit: Command Line: -ServerPassword=******** -Port=8892",
            ),
            (
                "-RCONPassword=swordfish -RCONPort=8895",
                "-RCONPassword=******** -RCONPort=8895",
            ),
            ("AdminPassword = letmein", "AdminPassword = ********"),
            (r#""password": "s3cret!""#, r#""password": "********""#),
            ("rcon.password=abc123", "rcon.password=********"),
            ("api_key: abcdef123456", "api_key: ********"),
            (
                "start valheim_server.exe -name x -password bob",
                "start valheim_server.exe -name x -password ********",
            ),
            (
                r#"valheim_server.exe -password "two words" -port 2456"#,
                r#"valheim_server.exe -password "********" -port 2456"#,
            ),
            (
                "valheim_server.exe -passwordless on -name x",
                "valheim_server.exe -passwordless on -name x",
            ),
            ("Player joined: Alice", "Player joined: Alice"),
            (
                "No secrets here, only a port 8892 and a path C:\\Games",
                "No secrets here, only a port 8892 and a path C:\\Games",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(redact_secrets(input), expected, "input: {input}");
        }
    }

    #[test]
    fn a_single_quoted_and_an_unclosed_quoted_value_are_masked_with_their_quotes() {
        assert_eq!(
            redact_secrets("-password 'a b' x"),
            "-password '********' x"
        );
        assert_eq!(
            redact_secrets(r#"-password "unclosed to end of line"#),
            r#"-password "********""#
        );
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        sources: Vec<LogSource>,
        path: PathBuf,
    }

    fn fixture(content: &[u8]) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Server.log");
        fs::write(&path, content).unwrap();
        let sources = vec![LogSource::File {
            label: "Output".into(),
            path: path.clone(),
        }];
        Fixture {
            _dir: dir,
            sources,
            path,
        }
    }

    fn id_for(f: &Fixture) -> String {
        list_logs(&f.sources).remove(0).id
    }

    #[test]
    fn list_logs_takes_ids_from_the_lowercased_path_and_hides_paths() {
        let f = fixture(b"x");
        let listed = list_logs(&f.sources);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id.len(), 12);
        assert_eq!(listed[0].id, id_of(&f.path));
        assert_eq!(listed[0].name, "Server.log");
        let json = serde_json::to_string(&listed[0]).unwrap();
        assert!(!json.contains("path"), "{json}");
        assert!(json.starts_with(r#"{"id":"#));
    }

    #[test]
    fn a_folder_source_lists_only_log_and_txt_files_newest_eight() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..10 {
            fs::write(dir.path().join(format!("old{i}.log")), b"x").unwrap();
        }
        fs::write(dir.path().join("notes.TXT"), b"x").unwrap();
        fs::write(dir.path().join("image.png"), b"x").unwrap();
        let sources = vec![LogSource::Folder {
            label: "Crash reports".into(),
            dir: dir.path().to_path_buf(),
        }];
        let listed = list_logs(&sources);
        assert_eq!(listed.len(), 8);
        assert!(listed.iter().all(|l| l.label == "Crash reports"));
        assert!(listed.iter().all(|l| is_log_name(&l.name)));
    }

    #[test]
    fn a_missing_source_is_skipped() {
        let sources = vec![LogSource::File {
            label: "Gone".into(),
            path: PathBuf::from("does-not-exist.log"),
        }];
        assert!(list_logs(&sources).is_empty());
        assert!(read_log(&sources, "000000000000", &ReadOptions::default())
            .unwrap()
            .is_none());
    }

    #[test]
    fn the_tail_is_the_last_lines_and_an_unfinished_line_waits() {
        let f = fixture(b"a\nb\nc\n");
        let read = read_log(
            &f.sources,
            &id_for(&f),
            &ReadOptions {
                lines: 2,
                ..ReadOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(read.lines, vec!["b", "c"]);
        assert_eq!(read.size, 6);
        assert!(read.reset);

        let f = fixture(b"a\nb");
        let read = read_log(&f.sources, &id_for(&f), &ReadOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(
            read.lines,
            vec!["a"],
            "the unfinished line is left for the next read"
        );
        assert_eq!(read.offset, 2);
    }

    #[test]
    fn the_tail_is_capped_at_the_line_limit() {
        let content: String = (0..2500).map(|i| format!("line {i}\n")).collect();
        let f = fixture(content.as_bytes());
        let read = read_log(
            &f.sources,
            &id_for(&f),
            &ReadOptions {
                lines: 99_999,
                ..ReadOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(read.lines.len(), MAX_LINES);
        assert_eq!(read.lines.last().map(String::as_str), Some("line 2499"));
    }

    #[test]
    fn a_tail_read_starts_on_a_whole_line_for_big_files() {
        let mut content = String::new();
        for i in 0..40_000 {
            content.push_str(&format!("entry number {i:06}\n"));
        }
        let f = fixture(content.as_bytes());
        let read = read_log(
            &f.sources,
            &id_for(&f),
            &ReadOptions {
                lines: 2000,
                ..ReadOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert!(
            read.lines.iter().all(|l| l.starts_with("entry number ")),
            "no partial first line"
        );
        assert_eq!(
            read.lines.last().map(String::as_str),
            Some("entry number 039999")
        );
    }

    #[test]
    fn since_returns_only_whole_new_lines() {
        let f = fixture(b"a\nb\n");
        let id = id_for(&f);
        let first = read_log(&f.sources, &id, &ReadOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(first.offset, 4);
        let quiet = read_log(
            &f.sources,
            &id,
            &ReadOptions {
                since: Some(4),
                ..ReadOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert!(quiet.lines.is_empty());
        assert!(!quiet.reset);

        fs::write(&f.path, b"a\nb\nc\nd").unwrap();
        let next = read_log(
            &f.sources,
            &id,
            &ReadOptions {
                since: Some(4),
                ..ReadOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(next.lines, vec!["c"]);
        assert_eq!(next.offset, 6, "the unfinished d is not handed out yet");
    }

    #[test]
    fn an_offset_past_the_end_restarts_from_the_tail_with_reset() {
        let f = fixture(b"one\ntwo\n");
        let read = read_log(
            &f.sources,
            &id_for(&f),
            &ReadOptions {
                since: Some(999),
                ..ReadOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert!(read.reset);
        assert_eq!(read.lines, vec!["one", "two"]);
    }

    #[test]
    fn reads_are_redacted_unless_asked_not_to_be_and_ids_must_match() {
        let f = fixture(b"-ServerPassword=hunter2 ok\n");
        let id = id_for(&f);
        let masked = read_log(&f.sources, &id, &ReadOptions::default())
            .unwrap()
            .unwrap();
        assert_eq!(masked.lines, vec!["-ServerPassword=******** ok"]);
        let raw = read_log(
            &f.sources,
            &id,
            &ReadOptions {
                redact: false,
                ..ReadOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(raw.lines, vec!["-ServerPassword=hunter2 ok"]);
        assert!(
            read_log(&f.sources, "abcdefabcdef", &ReadOptions::default())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn search_finds_lines_and_does_not_match_hidden_values() {
        let f = fixture(b"Player joined: Alice\n-ServerPassword=hunter2\nPlayer left: Bob\n");
        let id = id_for(&f);
        let hits = search_log(&f.sources, &id, "player", 300, true)
            .unwrap()
            .unwrap();
        assert_eq!(hits.lines, vec!["Player joined: Alice", "Player left: Bob"]);
        assert!(!hits.partial);
        assert_eq!(hits.searched_bytes, 62);

        let guess = search_log(&f.sources, &id, "hunter2", 300, true)
            .unwrap()
            .unwrap();
        assert!(guess.lines.is_empty(), "a masked value is not found");
        let admin = search_log(&f.sources, &id, "hunter2", 300, false)
            .unwrap()
            .unwrap();
        assert_eq!(admin.lines, vec!["-ServerPassword=hunter2"]);
    }

    #[test]
    fn search_keeps_the_newest_hits_up_to_the_limit_and_handles_crlf() {
        let mut content = String::new();
        for i in 0..50 {
            content.push_str(&format!("hit {i}\r\n"));
        }
        let f = fixture(content.as_bytes());
        let found = search_log(&f.sources, &id_for(&f), "hit", 3, true)
            .unwrap()
            .unwrap();
        assert_eq!(found.lines, vec!["hit 47", "hit 48", "hit 49"]);
        assert!(found.lines.iter().all(|l| !l.ends_with('\r')));
    }
}
