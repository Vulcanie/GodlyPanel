//! A small S3 client for offsite backups: port of `s3Client.js`. Signing is AWS Signature Version 4, written out here so
//! the behaviour is visible and the same as the Node client. Works with any S3-compatible service, and over plain
//! `http://` (a MinIO on the local network).
//!
//! No retries except for multipart parts (ADR-014): a part is tried again up to [`PART_RETRIES`] times with a short
//! back-off. Everything else fails at once, and the replication timers do the retrying.

use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Method, Response, Url};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// The size of each part of a multipart upload.
pub const PART_BYTES: u64 = 16 * 1024 * 1024;
/// Files up to this size go up in one PUT.
pub const SINGLE_PUT_LIMIT: u64 = PART_BYTES;
/// Each request, including a download's body, gives up after this long.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// How many times a failed part is tried again (ADR-014 fix). Node had none.
pub const PART_RETRIES: u32 = 3;
const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(500);
const STREAM_CHUNK: usize = 64 * 1024;

type HmacSha256 = Hmac<Sha256>;

/// A failed call. `message` is the text Node shows; `status` is 0 when no HTTP response came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Error {
    pub message: String,
    pub status: u16,
    pub code: Option<String>,
}

impl S3Error {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status: 0,
            code: None,
        }
    }
}

impl fmt::Display for S3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for S3Error {}

/// Connection details of one bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Config {
    /// The service address, for example `https://s3.us-west-000.backblazeb2.com`.
    pub endpoint: String,
    /// Empty means `us-east-1`.
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// `https://host/bucket/key` when true (the default), `https://bucket.host/key` when false.
    pub path_style: bool,
}

/// One object from a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Object {
    pub key: String,
    pub size: u64,
    /// The `LastModified` text as the service sent it.
    pub modified: Option<String>,
}

/// What [`S3Client::put_file`] sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutReport {
    pub size: u64,
    pub parts: u64,
}

/// The client. Cheap to keep: the HTTP connection pool is shared.
#[derive(Debug, Clone)]
pub struct S3Client {
    http: reqwest::Client,
    scheme: String,
    host: String,
    bucket: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
    path_style: bool,
    retry_delay: Duration,
}

/// The address one request goes to: the signed pieces.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    host: String,
    path: String,
    /// Already encoded and sorted: `k=v&k2=v2`. Empty for none.
    query: String,
}

/// The body of a request, and so the payload hash it signs.
enum Payload {
    Empty,
    Bytes(Vec<u8>),
    File { path: PathBuf, size: u64 },
}

impl S3Client {
    /// Builds a client. Fails when the endpoint is not an address.
    pub fn new(config: &S3Config) -> Result<Self, S3Error> {
        let url = Url::parse(&config.endpoint)
            .map_err(|_| S3Error::plain("That endpoint isn't a valid address."))?;
        let name = url
            .host_str()
            .ok_or_else(|| S3Error::plain("That endpoint isn't a valid address."))?;
        // The host as Node's `URL.host` writes it: a non-default port is kept.
        let host = match url.port() {
            Some(port) => format!("{name}:{port}"),
            None => name.to_string(),
        };
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|err| S3Error::plain(format!("Couldn't start the connection: {err}")))?;
        let region = if config.region.is_empty() {
            "us-east-1".to_string()
        } else {
            config.region.clone()
        };
        Ok(Self {
            http,
            scheme: url.scheme().to_string(),
            host,
            bucket: config.bucket.clone(),
            region,
            access_key_id: config.access_key_id.clone(),
            secret_access_key: config.secret_access_key.clone(),
            path_style: config.path_style,
            retry_delay: DEFAULT_RETRY_DELAY,
        })
    }

    /// Changes the pause between part retries. Tests use a short one.
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    /// Can these credentials see the bucket? Says what is wrong when they cannot.
    pub async fn test(&self) -> Result<(), S3Error> {
        let res = self
            .send(
                Method::GET,
                "",
                &[("list-type", "2".into()), ("max-keys", "1".into())],
                &[],
                Payload::Empty,
            )
            .await?;
        check(res, "Listing the bucket").await?;
        Ok(())
    }

    /// Uploads a file. Up to 16 MiB in one PUT, streamed from disk. Larger files go up in 16 MiB parts; a failed upload is
    /// aborted, so no object or open upload is left behind.
    pub async fn put_file(&self, key: &str, path: &Path) -> Result<PutReport, S3Error> {
        let size = tokio::fs::metadata(path)
            .await
            .map_err(|err| io_error(&err, path))?
            .len();
        if size <= SINGLE_PUT_LIMIT {
            let res = self
                .send(
                    Method::PUT,
                    key,
                    &[],
                    &[("content-type", "application/octet-stream")],
                    Payload::File {
                        path: path.to_path_buf(),
                        size,
                    },
                )
                .await?;
            check(res, &format!("Uploading {key}")).await?;
            return Ok(PutReport { size, parts: 1 });
        }
        self.put_multipart(key, path, size).await
    }

    async fn put_multipart(&self, key: &str, path: &Path, size: u64) -> Result<PutReport, S3Error> {
        let init = self
            .send(
                Method::POST,
                key,
                &[("uploads", String::new())],
                &[("content-type", "application/octet-stream")],
                Payload::Empty,
            )
            .await?;
        let init = check(init, &format!("Starting the upload of {key}")).await?;
        let init_text = init.text().await.unwrap_or_default();
        let upload_id = xml_value(&init_text, "UploadId")
            .filter(|id| !id.is_empty())
            .ok_or_else(|| S3Error::plain("The storage didn't start a multipart upload."))?
            .to_string();

        match self.upload_parts(key, path, size, &upload_id).await {
            Ok(parts) => Ok(PutReport {
                size,
                parts: parts as u64,
            }),
            Err(err) => {
                // Best effort: the upload is already failed, and leaving it open costs the user storage.
                let _ = self
                    .send(
                        Method::DELETE,
                        key,
                        &[("uploadId", upload_id.clone())],
                        &[],
                        Payload::Empty,
                    )
                    .await;
                Err(err)
            }
        }
    }

    /// Sends every part and then completes the upload. Returns the number of parts.
    async fn upload_parts(
        &self,
        key: &str,
        path: &Path,
        size: u64,
        upload_id: &str,
    ) -> Result<usize, S3Error> {
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|err| io_error(&err, path))?;
        let mut etags: Vec<(u64, String)> = Vec::new();
        let mut number: u64 = 1;
        let mut offset: u64 = 0;
        while offset < size {
            let length = PART_BYTES.min(size - offset);
            file.seek(SeekFrom::Start(offset))
                .await
                .map_err(|err| io_error(&err, path))?;
            let mut buffer = vec![0u8; length as usize];
            file.read_exact(&mut buffer)
                .await
                .map_err(|err| io_error(&err, path))?;
            let etag = self.upload_part(key, number, upload_id, buffer).await?;
            etags.push((number, etag));
            number += 1;
            offset += PART_BYTES;
        }

        let mut xml = String::from("<CompleteMultipartUpload>");
        for (number, etag) in &etags {
            xml.push_str(&format!(
                "<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>"
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");
        let res = self
            .send(
                Method::POST,
                key,
                &[("uploadId", upload_id.to_string())],
                &[("content-type", "application/xml")],
                Payload::Bytes(xml.into_bytes()),
            )
            .await?;
        check(res, &format!("Finishing the upload of {key}")).await?;
        Ok(etags.len())
    }

    /// One part, with up to [`PART_RETRIES`] more tries and a growing pause. Returns the part's ETag.
    async fn upload_part(
        &self,
        key: &str,
        number: u64,
        upload_id: &str,
        data: Vec<u8>,
    ) -> Result<String, S3Error> {
        let what = format!("Uploading part {number} of {key}");
        let mut last = S3Error::plain(what.clone());
        for attempt in 0..=PART_RETRIES {
            if attempt > 0 {
                tokio::time::sleep(self.retry_delay * attempt).await;
            }
            let sent = self
                .send(
                    Method::PUT,
                    key,
                    &[
                        ("partNumber", number.to_string()),
                        ("uploadId", upload_id.to_string()),
                    ],
                    &[],
                    Payload::Bytes(data.clone()),
                )
                .await;
            match sent {
                Ok(res) => match check(res, &what).await {
                    Ok(res) => {
                        return Ok(res
                            .headers()
                            .get("etag")
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or_default()
                            .to_string());
                    }
                    Err(err) => last = err,
                },
                Err(err) => last = err,
            }
        }
        Err(last)
    }

    /// Downloads an object into a file, streamed. The file is created only once the object is found.
    pub async fn get_file(&self, key: &str, dest: &Path) -> Result<(), S3Error> {
        let res = self
            .send(Method::GET, key, &[], &[], Payload::Empty)
            .await?;
        let res = check(res, &format!("Downloading {key}")).await?;
        let mut out = tokio::fs::File::create(dest)
            .await
            .map_err(|err| io_error(&err, dest))?;
        let mut stream = res.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|err| S3Error::plain(format!("Downloading {key} failed: {err}")))?;
            out.write_all(&chunk)
                .await
                .map_err(|err| io_error(&err, dest))?;
        }
        out.flush().await.map_err(|err| io_error(&err, dest))?;
        Ok(())
    }

    /// The text of a small object.
    pub async fn get_text(&self, key: &str) -> Result<String, S3Error> {
        let res = self
            .send(Method::GET, key, &[], &[], Payload::Empty)
            .await?;
        let res = check(res, &format!("Reading {key}")).await?;
        res.text()
            .await
            .map_err(|err| S3Error::plain(format!("Reading {key} failed: {err}")))
    }

    /// Every object under `prefix`, all pages, in the order the service gives them.
    pub async fn list(&self, prefix: &str) -> Result<Vec<S3Object>, S3Error> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![
                ("list-type", "2".to_string()),
                ("prefix", prefix.to_string()),
            ];
            if let Some(token) = &token {
                query.push(("continuation-token", token.clone()));
            }
            let res = self
                .send(Method::GET, "", &query, &[], Payload::Empty)
                .await?;
            let res = check(res, "Listing the bucket").await?;
            let xml = res
                .text()
                .await
                .map_err(|err| S3Error::plain(format!("Listing the bucket failed: {err}")))?;
            for block in xml_all(&xml, "Contents") {
                let Some(key) = xml_value(block, "Key") else {
                    continue;
                };
                out.push(S3Object {
                    key: unescape_xml(key),
                    size: xml_value(block, "Size")
                        .and_then(|text| text.parse::<u64>().ok())
                        .unwrap_or(0),
                    modified: xml_value(block, "LastModified").map(str::to_string),
                });
            }
            token = if xml_value(&xml, "IsTruncated") == Some("true") {
                xml_value(&xml, "NextContinuationToken")
                    .map(unescape_xml)
                    .filter(|next| !next.is_empty())
            } else {
                None
            };
            if token.is_none() {
                return Ok(out);
            }
        }
    }

    /// Deletes an object. One that is not there counts as deleted.
    pub async fn remove(&self, key: &str) -> Result<(), S3Error> {
        let res = self
            .send(Method::DELETE, key, &[], &[], Payload::Empty)
            .await?;
        if res.status().as_u16() == 404 {
            return Ok(());
        }
        check(res, &format!("Deleting {key}")).await?;
        Ok(())
    }

    fn target(&self, key: &str, query: &[(&str, String)]) -> Target {
        let (host, path) = if self.path_style {
            let path = if key.is_empty() {
                format!("/{}", encode(&self.bucket))
            } else {
                format!("/{}/{}", encode(&self.bucket), encode_path(key))
            };
            (self.host.clone(), path)
        } else {
            let path = if key.is_empty() {
                "/".to_string()
            } else {
                format!("/{}", encode_path(key))
            };
            (format!("{}.{}", self.bucket, self.host), path)
        };
        Target {
            host,
            path,
            query: query_string(query),
        }
    }

    fn url(&self, target: &Target) -> String {
        let query = if target.query.is_empty() {
            String::new()
        } else {
            format!("?{}", target.query)
        };
        format!("{}://{}{}{}", self.scheme, target.host, target.path, query)
    }

    /// The signed headers of one request, the extra ones included. `now` is a parameter so tests can fix it.
    fn sign_at(
        &self,
        method: &Method,
        target: &Target,
        payload_hash: &str,
        extra: &[(&str, &str)],
        now: DateTime<Utc>,
    ) -> Vec<(String, String)> {
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let day = &amz_date[..8];
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        headers.insert("host".into(), target.host.clone());
        headers.insert("x-amz-content-sha256".into(), payload_hash.to_string());
        headers.insert("x-amz-date".into(), amz_date.clone());
        for (name, value) in extra {
            headers.insert(name.to_ascii_lowercase(), (*value).to_string());
        }

        let mut canonical_headers = String::new();
        let mut signed = Vec::with_capacity(headers.len());
        for (name, value) in &headers {
            canonical_headers.push_str(&format!("{name}:{}\n", value.trim()));
            signed.push(name.as_str());
        }
        let signed_headers = signed.join(";");
        let canonical = [
            method.as_str(),
            target.path.as_str(),
            target.query.as_str(),
            canonical_headers.as_str(),
            signed_headers.as_str(),
            payload_hash,
        ]
        .join("\n");
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let to_sign = [
            "AWS4-HMAC-SHA256",
            amz_date.as_str(),
            scope.as_str(),
            &sha256_hex(canonical.as_bytes()),
        ]
        .join("\n");

        let k_date = hmac(
            format!("AWS4{}", self.secret_access_key).as_bytes(),
            day.as_bytes(),
        );
        let k_region = hmac(&k_date, self.region.as_bytes());
        let k_service = hmac(&k_region, b"s3");
        let k_signing = hmac(&k_service, b"aws4_request");
        let signature = hex(&hmac(&k_signing, to_sign.as_bytes()));

        let mut out: Vec<(String, String)> = headers.into_iter().collect();
        out.push((
            "Authorization".to_string(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                self.access_key_id
            ),
        ));
        out
    }

    async fn send(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, String)],
        extra: &[(&str, &str)],
        payload: Payload,
    ) -> Result<Response, S3Error> {
        let target = self.target(key, query);
        let hash = match &payload {
            Payload::Empty => sha256_hex(&[]),
            Payload::Bytes(data) => sha256_hex(data),
            Payload::File { path, .. } => sha256_file(path).await?,
        };
        let signed = self.sign_at(&method, &target, &hash, extra, Utc::now());
        let mut request = self.http.request(method, self.url(&target));
        for (name, value) in signed {
            request = request.header(name, value);
        }
        request = match payload {
            Payload::Empty => request,
            Payload::Bytes(data) => request.body(data),
            Payload::File { path, size } => {
                let file = tokio::fs::File::open(&path)
                    .await
                    .map_err(|err| io_error(&err, &path))?;
                request.header(CONTENT_LENGTH, size).body(file_body(file))
            }
        };
        request
            .send()
            .await
            .map_err(|err| unreachable_error(&self.host, &err))
    }
}

/// Node's `check`: a 2xx passes; anything else becomes an error that says what went wrong, with a hint for the usual
/// causes.
async fn check(res: Response, what: &str) -> Result<Response, S3Error> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    let code = xml_value(&text, "Code")
        .filter(|code| !code.is_empty())
        .map(str::to_string);
    let message = xml_value(&text, "Message")
        .filter(|message| !message.is_empty())
        .map(unescape_xml);
    let hint = match code.as_deref() {
        Some("SignatureDoesNotMatch" | "InvalidAccessKeyId") => " Check the access key and secret.",
        Some("NoSuchBucket") => " Check the bucket name.",
        _ if status == 403 => " The key may not be allowed to do this.",
        _ => "",
    };
    let mut detail = status.to_string();
    if let Some(code) = &code {
        detail.push(' ');
        detail.push_str(code);
    }
    if let Some(message) = &message {
        detail.push_str(": ");
        detail.push_str(message);
    }
    Err(S3Error {
        message: format!("{what} failed ({detail}).{hint}"),
        status,
        code,
    })
}

/// "Couldn't reach <host>: <reason>". A refused connection and a timeout get their Node names.
fn unreachable_error(host: &str, err: &reqwest::Error) -> S3Error {
    let mut reason = err.to_string();
    let mut source: Option<&(dyn StdError + 'static)> = err.source();
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => reason = "ECONNREFUSED".to_string(),
                std::io::ErrorKind::TimedOut => reason = "ETIMEDOUT".to_string(),
                _ => {}
            }
            break;
        }
        source = cause.source();
    }
    if err.is_timeout() && reason == err.to_string() {
        reason = "ETIMEDOUT".to_string();
    }
    S3Error::plain(format!("Couldn't reach {host}: {reason}"))
}

fn io_error(err: &std::io::Error, path: &Path) -> S3Error {
    S3Error::plain(format!("{err} ({})", path.display()))
}

/// The upload body: the file read in chunks, never whole in memory.
fn file_body(file: tokio::fs::File) -> reqwest::Body {
    let stream = futures_util::stream::try_unfold(file, |mut file| async move {
        let mut buffer = vec![0u8; STREAM_CHUNK];
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok(None);
        }
        buffer.truncate(read);
        Ok::<_, std::io::Error>(Some((buffer, file)))
    });
    reqwest::Body::wrap_stream(stream)
}

async fn sha256_file(path: &Path) -> Result<String, S3Error> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|err| io_error(&err, path))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; STREAM_CHUNK];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|err| io_error(&err, path))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // HMAC accepts a key of any length, so the error arm is not reached.
    match HmacSha256::new_from_slice(key) {
        Ok(mut mac) => {
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        Err(_) => Vec::new(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// RFC 3986 encoding as S3 wants it: only the unreserved characters stay. Same result as Node's `encode`.
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/').map(encode).collect::<Vec<_>>().join("/")
}

fn query_string(params: &[(&str, String)]) -> String {
    let mut sorted: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    sorted
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The text of the first `<tag>` element, as Node's `xmlValue` reads it.
fn xml_value<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(&xml[start..end])
}

/// The text of every `<tag>` element, as Node's `xmlAll` reads them.
fn xml_all<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let body = &rest[start + open.len()..];
        match body.find(&close) {
            Some(end) => {
                out.push(&body[..end]);
                rest = &body[end + close.len()..];
            }
            None => break,
        }
    }
    out
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn config(endpoint: &str, path_style: bool) -> S3Config {
        S3Config {
            endpoint: endpoint.to_string(),
            region: String::new(),
            bucket: "examplebucket".to_string(),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            path_style,
        }
    }

    fn signature_of(headers: &[(String, String)]) -> String {
        let auth = headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        auth.rsplit("Signature=")
            .next()
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn matches_the_published_sigv4_get_object_example() {
        // The AWS S3 "GET Object" example: virtual host style, a Range header, an empty payload.
        let client = S3Client::new(&config("https://s3.amazonaws.com", false)).unwrap();
        let target = client.target("test.txt", &[]);
        assert_eq!(target.host, "examplebucket.s3.amazonaws.com");
        assert_eq!(target.path, "/test.txt");
        let now = Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let headers = client.sign_at(
            &Method::GET,
            &target,
            &sha256_hex(&[]),
            &[("range", "bytes=0-9")],
            now,
        );
        assert_eq!(
            signature_of(&headers),
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn matches_node_golden_signatures_at_a_fixed_time() {
        // Captured from Node's createS3Client (src/server/services/s3Client.js) with the clock fixed at
        // 2026-11-18T10:00:00Z, against a server on 127.0.0.1:18765.
        let mut cfg = config("http://127.0.0.1:18765", true);
        cfg.bucket = "backups".to_string();
        cfg.access_key_id = "AKIATEST".to_string();
        cfg.secret_access_key = "s3cr3t/+key".to_string();
        let client = S3Client::new(&cfg).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 18, 10, 0, 0).unwrap();

        let list = client.target("", &[("list-type", "2".into()), ("max-keys", "1".into())]);
        assert_eq!(list.host, "127.0.0.1:18765");
        assert_eq!(list.path, "/backups");
        assert_eq!(list.query, "list-type=2&max-keys=1");
        let headers = client.sign_at(&Method::GET, &list, &sha256_hex(&[]), &[], now);
        assert_eq!(
            signature_of(&headers),
            "cce08268b1ccac4f25b4449839228e3521b1ec203a399934e45cd274fd391991"
        );

        let put = client.target("a b/c.zip", &[]);
        assert_eq!(put.path, "/backups/a%20b/c.zip");
        let headers = client.sign_at(
            &Method::PUT,
            &put,
            &sha256_hex(b"hello"),
            &[("content-type", "application/octet-stream")],
            now,
        );
        assert_eq!(
            signature_of(&headers),
            "c8f1d42cec3bcb4b389422ca4631625a27b775ffedce3308ffa1b555edd12fb4"
        );
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn virtual_and_path_style_addresses() {
        let virtual_style = S3Client::new(&config("https://s3.example.com", false)).unwrap();
        let t = virtual_style.target("", &[("list-type", "2".into())]);
        assert_eq!(
            virtual_style.url(&t),
            "https://examplebucket.s3.example.com/?list-type=2"
        );
        let path_style = S3Client::new(&config("https://s3.example.com", true)).unwrap();
        let t = path_style.target("", &[("list-type", "2".into())]);
        assert_eq!(
            path_style.url(&t),
            "https://s3.example.com/examplebucket?list-type=2"
        );
    }

    #[test]
    fn keeps_a_non_default_port_in_the_host() {
        let client = S3Client::new(&config("http://minio.lan:9000", true)).unwrap();
        assert_eq!(client.host, "minio.lan:9000");
        let client = S3Client::new(&config("https://s3.example.com:443", true)).unwrap();
        assert_eq!(client.host, "s3.example.com");
    }

    #[test]
    fn encodes_like_node() {
        assert_eq!(encode("a b(1)!*'"), "a%20b%281%29%21%2A%27");
        assert_eq!(encode("~-_."), "~-_.");
        assert_eq!(encode("é"), "%C3%A9");
        assert_eq!(encode_path("a b/c/d e"), "a%20b/c/d%20e");
    }

    #[test]
    fn xml_helpers() {
        let xml = "<Error><Code>NoSuchKey</Code><Message>a &amp; b &lt;c&gt;</Message></Error>";
        assert_eq!(xml_value(xml, "Code"), Some("NoSuchKey"));
        assert_eq!(
            unescape_xml(xml_value(xml, "Message").unwrap()),
            "a & b <c>"
        );
        assert_eq!(xml_value(xml, "Missing"), None);
        let list = "<Contents><Key>a</Key></Contents><Contents><Key>b</Key></Contents>";
        assert_eq!(xml_all(list, "Contents").len(), 2);
    }

    #[test]
    fn hmac_and_hash_known_values() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&hmac(
                b"key",
                b"The quick brown fox jumps over the lazy dog"
            )),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }
}
