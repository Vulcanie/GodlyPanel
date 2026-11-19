//! Bundle uploads (`POST /api/uploads/bundle`): the one `bundleFile` part of a multipart form, streamed to disk.
//!
//! The file is only put aside here, never read: planning and importing read it later. It lands in the same folder Node
//! uses (`<data>/uploads/bundles/<uuid>.gpserver`), so an id made here is planned and imported by either side. Stale
//! uploads (older than an hour) are swept when a new one arrives, as Node's `bundleUploads.js` does.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::{header, HeaderMap};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

/// The form field the bundle arrives on.
pub const FIELD: &str = "bundleFile";
/// The largest upload accepted (20 GB, as Node's multer limit).
pub const UPLOAD_LIMIT: u64 = 20 * 1024 * 1024 * 1024;
/// The largest header block of one part that is read before it is refused.
const MAX_HEADERS: usize = 64 * 1024;
/// Staged uploads older than this are removed.
pub const STALE_AFTER: Duration = Duration::from_secs(60 * 60);
const EXTENSION: &str = ".gpserver";

/// Why an upload was refused. The messages are Node's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadError {
    /// No `bundleFile` was sent (or the form had none). Answered with the code `bad_input`.
    Missing,
    /// A file was sent under another field name, or a second file was sent.
    UnexpectedField,
    /// The file is over [`UPLOAD_LIMIT`].
    TooLarge,
    /// The form could not be read (cut short, or malformed).
    Unreadable,
    /// The file could not be written.
    Io(String),
}

impl UploadError {
    /// The HTTP status and body Node sends for this refusal.
    pub fn response(&self) -> (u16, Value) {
        match self {
            Self::Missing => (
                400,
                json!({ "error": "A bundleFile is required.", "code": "bad_input" }),
            ),
            Self::UnexpectedField => (
                400,
                json!({ "error": format!("Send the file as \"{FIELD}\".") }),
            ),
            Self::TooLarge => (
                413,
                json!({ "error": "That file is too large — the limit is 20 GB." }),
            ),
            Self::Unreadable => (400, json!({ "error": "That upload could not be read." })),
            Self::Io(_) => (
                500,
                json!({ "error": "The request failed. The panel's log has the details." }),
            ),
        }
    }
}

/// One thing the parser found in the bytes it has been given.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The `bundleFile` part has begun.
    Start,
    /// Bytes of the `bundleFile` part.
    Data(Vec<u8>),
    /// The `bundleFile` part has ended.
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Preamble,
    Headers,
    Body { file: bool },
    Epilogue,
}

/// A streaming reader for a multipart form that looks for one `bundleFile` part. Feed it the body in pieces with
/// [`Multipart::push`]; call [`Multipart::finish`] when the body has ended.
pub struct Multipart {
    dash_boundary: Vec<u8>,
    delimiter: Vec<u8>,
    buf: Vec<u8>,
    phase: Phase,
    seen_file: bool,
    total: u64,
    limit: u64,
}

impl Multipart {
    /// A reader for the given boundary (without its leading `--`), refusing a file over `limit` bytes.
    pub fn new(boundary: &str, limit: u64) -> Multipart {
        Multipart {
            dash_boundary: format!("--{boundary}").into_bytes(),
            delimiter: format!("\r\n--{boundary}").into_bytes(),
            buf: Vec::new(),
            phase: Phase::Preamble,
            seen_file: false,
            total: 0,
            limit,
        }
    }

    /// Reads the next piece of the body.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Event>, UploadError> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            let progressed = match self.phase {
                Phase::Preamble => self.preamble()?,
                Phase::Headers => self.headers(&mut out)?,
                Phase::Body { file } => self.body(file, &mut out)?,
                Phase::Epilogue => {
                    self.buf.clear();
                    false
                }
            };
            if !progressed {
                break;
            }
        }
        Ok(out)
    }

    /// Ends the body. Fails when a file part was cut short; `Ok(())` when a file was read through to its end, or no file
    /// part came at all (the caller decides that with [`Multipart::saw_file`]).
    pub fn finish(&mut self) -> Result<(), UploadError> {
        match self.phase {
            Phase::Body { file: true } => Err(UploadError::Unreadable),
            _ => Ok(()),
        }
    }

    /// Whether a `bundleFile` part was seen.
    pub fn saw_file(&self) -> bool {
        self.seen_file
    }

    fn preamble(&mut self) -> Result<bool, UploadError> {
        let Some(at) = find(&self.buf, &self.dash_boundary) else {
            let keep = self.dash_boundary.len().saturating_sub(1);
            let cut = self.buf.len().saturating_sub(keep);
            self.buf.drain(..cut);
            return Ok(false);
        };
        let after = at + self.dash_boundary.len();
        if self.buf.len() < after + 2 {
            return Ok(false);
        }
        let two = [self.buf[after], self.buf[after + 1]];
        self.buf.drain(..after + 2);
        match &two {
            b"--" => self.phase = Phase::Epilogue,
            b"\r\n" => self.phase = Phase::Headers,
            _ => return Err(UploadError::Unreadable),
        }
        Ok(true)
    }

    fn headers(&mut self, out: &mut Vec<Event>) -> Result<bool, UploadError> {
        // A part with no headers at all starts with its own CRLF.
        let end = if self.buf.starts_with(b"\r\n") {
            Some((0, 2))
        } else {
            find(&self.buf, b"\r\n\r\n").map(|at| (at, 4))
        };
        let Some((at, skip)) = end else {
            if self.buf.len() > MAX_HEADERS {
                return Err(UploadError::Unreadable);
            }
            return Ok(false);
        };
        let head = String::from_utf8_lossy(&self.buf[..at]).into_owned();
        self.buf.drain(..at + skip);
        let (name, has_file_name) = disposition(&head);
        let file = match name.as_deref() {
            Some(n) if has_file_name => {
                if n != FIELD || self.seen_file {
                    return Err(UploadError::UnexpectedField);
                }
                self.seen_file = true;
                out.push(Event::Start);
                true
            }
            _ => false,
        };
        self.phase = Phase::Body { file };
        Ok(true)
    }

    fn body(&mut self, file: bool, out: &mut Vec<Event>) -> Result<bool, UploadError> {
        if let Some(at) = find(&self.buf, &self.delimiter) {
            let len = self.delimiter.len();
            if self.buf.len() < at + len + 2 {
                // The delimiter is here, but the two bytes after it come with a later piece. The data before it is
                // handed over now; the delimiter stays at the front of the buffer until then.
                if file {
                    self.take_data(at, out)?;
                } else {
                    self.buf.drain(..at);
                }
                return Ok(false);
            }
            if file {
                self.take_data(at, out)?;
                out.push(Event::End);
            } else {
                self.buf.drain(..at);
            }
            let two = [self.buf[len], self.buf[len + 1]];
            self.buf.drain(..len + 2);
            match &two {
                b"--" => {
                    self.buf.clear();
                    self.phase = Phase::Epilogue;
                }
                b"\r\n" => self.phase = Phase::Headers,
                _ => return Err(UploadError::Unreadable),
            }
            return Ok(true);
        }
        // No delimiter yet: everything except a tail that might start one is part of the body.
        let keep = self.delimiter.len().saturating_sub(1);
        if self.buf.len() > keep {
            let safe = self.buf.len() - keep;
            if file {
                self.take_data(safe, out)?;
            } else {
                self.buf.drain(..safe);
            }
        }
        Ok(false)
    }

    /// Moves the first `len` buffered bytes out as file data, refusing once the total passes the limit.
    fn take_data(&mut self, len: usize, out: &mut Vec<Event>) -> Result<(), UploadError> {
        if len == 0 {
            return Ok(());
        }
        self.total = self.total.saturating_add(len as u64);
        if self.total > self.limit {
            return Err(UploadError::TooLarge);
        }
        let bytes: Vec<u8> = self.buf.drain(..len).collect();
        out.push(Event::Data(bytes));
        Ok(())
    }
}

/// The first place `needle` occurs in `hay`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The `name` of a part's `Content-Disposition`, and whether it names a file.
fn disposition(head: &str) -> (Option<String>, bool) {
    for line in head.split("\r\n") {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        let name = param(value, "name");
        let has_file_name = param(value, "filename").is_some();
        return (name, has_file_name);
    }
    (None, false)
}

/// A `key="value"` (or `key=value`) parameter of a header value. The key must be a whole word.
fn param(value: &str, key: &str) -> Option<String> {
    for part in value.split(';') {
        let part = part.trim();
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(key) {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// The boundary of a `multipart/form-data` request, or `None` for any other content.
pub fn boundary_of(headers: &HeaderMap) -> Option<String> {
    let kind = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    if !kind
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        return None;
    }
    let boundary = param(kind, "boundary")?;
    (!boundary.is_empty()).then_some(boundary)
}

/// Where uploads wait: `<data>/uploads/bundles`, the folder Node reads.
pub fn staging_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("uploads").join("bundles")
}

/// Where a form is written while it arrives: `<data>/uploads/incoming-bundles`, as Node's multer writes it.
pub fn incoming_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("uploads").join("incoming-bundles")
}

/// Whether a string is a staged upload id (a UUID, in any letter case).
pub fn is_upload_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// A new random UUID (version 4), as `crypto.randomUUID` makes.
pub fn new_upload_id() -> Result<String, getrandom::Error> {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

/// The full path of a staged upload, or `None` when the id is not one or the file is gone.
pub async fn staged_file(data_dir: &Path, upload_id: &str) -> Option<PathBuf> {
    if !is_upload_id(upload_id) {
        return None;
    }
    let file = staging_dir(data_dir).join(format!("{upload_id}{EXTENSION}"));
    let meta = tokio::fs::metadata(&file).await.ok()?;
    meta.is_file().then_some(file)
}

/// Removes staged uploads older than `max_age` (by when they were last written). Only `.gpserver` files are touched.
pub async fn sweep_stale(data_dir: &Path, max_age: Duration) {
    let dir = staging_dir(data_dir);
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return;
    };
    let now = SystemTime::now();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.ends_with(EXTENSION) {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > max_age);
        if meta.is_file() && old {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// Removes a staged upload. Safe for an id that is gone or is not an id at all.
pub async fn discard(data_dir: &Path, upload_id: &str) {
    if let Some(file) = staged_file(data_dir, upload_id).await {
        let _ = tokio::fs::remove_file(file).await;
    }
}

/// Reads a request body as a `bundleFile` upload and stages it. Returns the new upload id.
pub async fn receive(
    data_dir: &Path,
    boundary: &str,
    body: Body,
    limit: u64,
) -> Result<String, UploadError> {
    sweep_stale(data_dir, STALE_AFTER).await;
    let incoming = incoming_dir(data_dir);
    tokio::fs::create_dir_all(&incoming)
        .await
        .map_err(|e| UploadError::Io(e.to_string()))?;
    let temp = incoming.join(format!(
        "{}-{}.part",
        now_millis(),
        new_upload_id().map_err(|e| UploadError::Io(e.to_string()))?
    ));
    let outcome = write_part(&temp, boundary, body, limit).await;
    match outcome {
        Ok(true) => {}
        other => {
            let _ = tokio::fs::remove_file(&temp).await;
            other?;
            return Err(UploadError::Missing);
        }
    }
    let id = new_upload_id().map_err(|e| UploadError::Io(e.to_string()))?;
    let staging = staging_dir(data_dir);
    let staged = async {
        tokio::fs::create_dir_all(&staging).await?;
        tokio::fs::rename(&temp, staging.join(format!("{id}{EXTENSION}"))).await
    };
    if let Err(e) = staged.await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(UploadError::Io(e.to_string()));
    }
    Ok(id)
}

/// Reads the rest of a request body in the background and throws it away. A refusal is sent before the body is all read;
/// closing the connection with bytes still unread would reset it before the client gets the answer, so the rest is read
/// out instead (as Node does after it has answered).
pub fn discard_rest(body: Body) {
    tokio::spawn(async move {
        let mut body = body;
        while let Some(frame) = body.frame().await {
            if frame.is_err() {
                break;
            }
        }
    });
}

/// Streams the body into `temp`. `Ok(true)` when a file part was written, `Ok(false)` when there was none.
async fn write_part(
    temp: &Path,
    boundary: &str,
    mut body: Body,
    limit: u64,
) -> Result<bool, UploadError> {
    let outcome = copy_part(temp, boundary, &mut body, limit).await;
    if outcome.is_err() {
        discard_rest(body);
    }
    outcome
}

async fn copy_part(
    temp: &Path,
    boundary: &str,
    body: &mut Body,
    limit: u64,
) -> Result<bool, UploadError> {
    let mut parser = Multipart::new(boundary, limit);
    let mut file: Option<tokio::fs::File> = None;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| UploadError::Unreadable)?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        for event in parser.push(&data)? {
            match event {
                Event::Start => {
                    file = Some(
                        tokio::fs::File::create(temp)
                            .await
                            .map_err(|e| UploadError::Io(e.to_string()))?,
                    );
                }
                Event::Data(bytes) => {
                    if let Some(f) = file.as_mut() {
                        f.write_all(&bytes)
                            .await
                            .map_err(|e| UploadError::Io(e.to_string()))?;
                    }
                }
                Event::End => {}
            }
        }
    }
    parser.finish()?;
    if let Some(mut f) = file {
        f.flush()
            .await
            .map_err(|e| UploadError::Io(e.to_string()))?;
        return Ok(true);
    }
    Ok(false)
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn form(parts: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for p in parts {
            out.extend_from_slice(p.as_bytes());
        }
        out
    }

    /// Feeds `data` in pieces of `step` bytes and collects the file bytes and the events.
    fn run(
        data: &[u8],
        step: usize,
        limit: u64,
    ) -> Result<(Vec<u8>, Vec<Event>, bool), UploadError> {
        let mut p = Multipart::new("XX", limit);
        let mut events = Vec::new();
        for piece in data.chunks(step.max(1)) {
            events.extend(p.push(piece)?);
        }
        p.finish()?;
        let mut file = Vec::new();
        for e in &events {
            if let Event::Data(d) = e {
                file.extend_from_slice(d);
            }
        }
        Ok((file, events, p.saw_file()))
    }

    const FILE_PART: &str = "--XX\r\nContent-Disposition: form-data; name=\"bundleFile\"; filename=\"a.gpserver\"\r\nContent-Type: application/octet-stream\r\n\r\n";

    #[test]
    fn a_file_part_is_read_whole_however_it_is_split() {
        let body = form(&[FILE_PART, "PK\r\n--not-the-end\r\nbytes", "\r\n--XX--\r\n"]);
        for step in [1, 2, 3, 7, 64, 4096] {
            let (file, events, saw) = run(&body, step, u64::MAX).unwrap();
            assert_eq!(file, b"PK\r\n--not-the-end\r\nbytes", "step {step}");
            assert!(saw);
            assert_eq!(events.first(), Some(&Event::Start));
            assert_eq!(events.last(), Some(&Event::End));
        }
    }

    #[test]
    fn a_text_field_is_skipped_and_the_file_after_it_is_kept() {
        let body = form(&[
            "--XX\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhello there\r\n",
            FILE_PART,
            "data\r\n--XX--\r\n",
        ]);
        let (file, _, saw) = run(&body, 5, u64::MAX).unwrap();
        assert_eq!(file, b"data");
        assert!(saw);
    }

    #[test]
    fn a_file_under_another_field_name_is_refused() {
        let body = form(&[
            "--XX\r\nContent-Disposition: form-data; name=\"other\"; filename=\"a.gpserver\"\r\n\r\ndata\r\n--XX--\r\n",
        ]);
        assert_eq!(
            run(&body, 3, u64::MAX).unwrap_err(),
            UploadError::UnexpectedField
        );
    }

    #[test]
    fn a_second_file_is_refused() {
        let body = form(&[FILE_PART, "one\r\n", FILE_PART, "two\r\n--XX--\r\n"]);
        assert_eq!(
            run(&body, 4096, u64::MAX).unwrap_err(),
            UploadError::UnexpectedField
        );
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let body = form(&[FILE_PART, "0123456789", "\r\n--XX--\r\n"]);
        assert_eq!(run(&body, 4, 9).unwrap_err(), UploadError::TooLarge);
        assert!(run(&body, 4, 10).is_ok());
    }

    #[test]
    fn a_form_with_no_file_saw_no_file() {
        let body =
            form(&["--XX\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\nv\r\n--XX--\r\n"]);
        let (_, _, saw) = run(&body, 8, u64::MAX).unwrap();
        assert!(!saw);
    }

    #[test]
    fn a_file_cut_short_is_unreadable() {
        let body = form(&[FILE_PART, "half a bundle"]);
        assert_eq!(
            run(&body, 4, u64::MAX).unwrap_err(),
            UploadError::Unreadable
        );
    }

    #[test]
    fn a_form_with_no_boundary_line_is_unreadable_or_empty() {
        let mut p = Multipart::new("XX", u64::MAX);
        assert!(p.push(b"just some bytes, no boundary").unwrap().is_empty());
        assert!(!p.saw_file());
        assert!(p.finish().is_ok());
    }

    #[test]
    fn boundaries_and_ids_are_read_as_node_writes_them() {
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=\"abc-123\"".parse().unwrap(),
        );
        assert_eq!(boundary_of(&h).as_deref(), Some("abc-123"));
        let mut other = HeaderMap::new();
        other.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        assert_eq!(boundary_of(&other), None);

        let id = new_upload_id().unwrap();
        assert!(is_upload_id(&id));
        assert_eq!(id.as_bytes()[14], b'4');
        assert!(!is_upload_id("../../etc/passwd"));
        assert!(!is_upload_id(&"g".repeat(36)));
    }

    #[test]
    fn refusals_carry_the_node_messages_and_codes() {
        assert_eq!(
            UploadError::Missing.response(),
            (
                400,
                json!({ "error": "A bundleFile is required.", "code": "bad_input" })
            )
        );
        assert_eq!(
            UploadError::UnexpectedField.response().1,
            json!({ "error": "Send the file as \"bundleFile\"." })
        );
        assert_eq!(UploadError::TooLarge.response().0, 413);
    }
}
