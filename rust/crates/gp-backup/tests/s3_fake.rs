#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The S3 client against a stand-in server (port of tests/unit/s3Client.test.js and the S3 part of tests/api/offsite.test.js).
//! The stand-in checks the request signature and the payload hash the way S3 does, so a client that signs wrongly fails.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::Router;
use chrono::{SecondsFormat, Utc};
use gp_backup::destinations::{
    DestinationDraft, DestinationStore, FileSecretStore, OffsiteConfig, S3Draft, SecretStore,
};
use gp_backup::layout::server_dir_name;
use gp_backup::replication::{ReplicationEvents, Replicator, ServerDirs, ServerSlot};
use gp_backup::s3::{S3Client, S3Config, S3Error};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};

const BUCKET: &str = "backups";
const ACCESS: &str = "AKIATEST";
const SECRET: &str = "s3cr3t/+key";

#[derive(Default)]
struct Store {
    objects: BTreeMap<String, Vec<u8>>,
    uploads: HashMap<String, (String, BTreeMap<u64, Vec<u8>>)>,
    requests: Vec<String>,
    fail_writes: u32,
    fail_parts: u32,
    next_upload: u64,
}

struct Shared {
    state: Mutex<Store>,
}

/// A running stand-in. Dropping it stops the server.
struct Fake {
    addr: SocketAddr,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fake {
    async fn start() -> Fake {
        let shared = Arc::new(Shared {
            state: Mutex::new(Store::default()),
        });
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Fake { addr, shared, task }
    }

    fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn with<T>(&self, f: impl FnOnce(&mut Store) -> T) -> T {
        f(&mut self.shared.state.lock().unwrap())
    }

    fn object(&self, key: &str) -> Option<Vec<u8>> {
        self.with(|s| s.objects.get(key).cloned())
    }

    fn put_object(&self, key: &str, data: &[u8]) {
        self.with(|s| s.objects.insert(key.to_string(), data.to_vec()));
    }

    fn open_uploads(&self) -> usize {
        self.with(|s| s.uploads.len())
    }

    fn requests(&self) -> Vec<String> {
        self.with(|s| s.requests.clone())
    }

    fn fail_next_writes(&self, n: u32) {
        self.with(|s| s.fail_writes = n);
    }

    fn fail_next_parts(&self, n: u32) {
        self.with(|s| s.fail_parts = n);
    }

    fn config(&self, secret: &str) -> S3Config {
        S3Config {
            endpoint: self.endpoint(),
            region: String::new(),
            bucket: BUCKET.to_string(),
            access_key_id: ACCESS.to_string(),
            secret_access_key: secret.to_string(),
            path_style: true,
        }
    }

    fn client(&self) -> S3Client {
        S3Client::new(&self.config(SECRET))
            .unwrap()
            .with_retry_delay(Duration::from_millis(1))
    }
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn enc(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn pct_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = format!(
        "<?xml version=\"1.0\"?><Error><Code>{code}</Code><Message>{}</Message></Error>",
        xml_escape(message)
    );
    Response::builder()
        .status(status)
        .header("content-type", "application/xml")
        .body(Body::from(body))
        .unwrap()
}

fn ok(status: StatusCode, body: impl Into<Body>, headers: &[(&str, String)]) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header("content-type", "application/xml");
    for (name, value) in headers {
        builder = builder.header(*name, value.as_str());
    }
    builder.body(body.into()).unwrap()
}

/// Checks the signature. Returns the error to send back when it is wrong.
fn verify(
    method: &Method,
    path: &str,
    query: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Option<Response> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let deny = |code: &str, message: &str| error(StatusCode::FORBIDDEN, code, message);
    let malformed = || deny("AccessDenied", "Missing or malformed Authorization header.");
    let Some(rest) = auth.strip_prefix("AWS4-HMAC-SHA256 Credential=") else {
        return Some(malformed());
    };
    let Some((credential, rest)) = rest.split_once(", SignedHeaders=") else {
        return Some(malformed());
    };
    let Some((signed, signature)) = rest.split_once(", Signature=") else {
        return Some(malformed());
    };
    let parts: Vec<&str> = credential.split('/').collect();
    if parts.len() != 5 {
        return Some(malformed());
    }
    let (akid, day, region) = (parts[0], parts[1], parts[2]);
    if akid != ACCESS {
        return Some(deny("InvalidAccessKeyId", "The access key is unknown."));
    }
    let payload_hash = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if payload_hash != sha256_hex(body) {
        return Some(deny(
            "XAmzContentSHA256Mismatch",
            "The payload hash doesn't match the body.",
        ));
    }

    let mut canonical_headers = String::new();
    for name in signed.split(';') {
        let value = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim();
        canonical_headers.push_str(&format!("{name}:{value}\n"));
    }
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (pct_decode(k), pct_decode(v))
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical_query = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&");
    let canonical = [
        method.as_str(),
        path,
        canonical_query.as_str(),
        canonical_headers.as_str(),
        signed,
        payload_hash.as_str(),
    ]
    .join("\n");
    let amz_date = headers
        .get("x-amz-date")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let to_sign = [
        "AWS4-HMAC-SHA256",
        amz_date.as_str(),
        &format!("{day}/{region}/s3/aws4_request"),
        &sha256_hex(canonical.as_bytes()),
    ]
    .join("\n");
    let k_date = hmac(format!("AWS4{SECRET}").as_bytes(), day.as_bytes());
    let k_region = hmac(&k_date, region.as_bytes());
    let k_service = hmac(&k_region, b"s3");
    let k_signing = hmac(&k_service, b"aws4_request");
    let expected: String = hmac(&k_signing, to_sign.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if expected != signature {
        return Some(deny(
            "SignatureDoesNotMatch",
            "The request signature we calculated does not match the signature you provided.",
        ));
    }
    None
}

async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap_or_default();
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().unwrap_or("").to_string();
    let method = parts.method.clone();
    shared.state.lock().unwrap().requests.push(format!(
        "{method} {path}{}",
        if query.is_empty() {
            String::new()
        } else {
            format!("?{query}")
        }
    ));

    if let Some(response) = verify(&method, &path, &query, &parts.headers, &body) {
        return response;
    }

    // Path style: the bucket is the first segment. Virtual style: it is the first part of the host name.
    let mut segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(pct_decode)
        .collect();
    let host = parts
        .headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if host.starts_with(&format!("{BUCKET}.")) {
        segments.insert(0, BUCKET.to_string());
    }
    if segments.first().map(String::as_str) != Some(BUCKET) {
        return error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            "The specified bucket does not exist",
        );
    }
    let key = segments[1..].join("/");
    let params: HashMap<String, String> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (pct_decode(k), pct_decode(v))
        })
        .collect();

    let mut state = shared.state.lock().unwrap();

    if key.is_empty() && method == Method::GET {
        let prefix = params.get("prefix").cloned().unwrap_or_default();
        let keys: Vec<String> = state
            .objects
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        // Small pages, so paging is exercised.
        let page = params
            .get("max-keys")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1000)
            .min(2);
        let start = match params.get("continuation-token") {
            Some(after) => keys.iter().position(|k| k > after),
            None => Some(0),
        };
        let slice: Vec<String> = match start {
            Some(start) => keys.iter().skip(start).take(page).cloned().collect(),
            None => Vec::new(),
        };
        let more = start.is_some_and(|start| start + slice.len() < keys.len());
        let mut xml = String::from("<?xml version=\"1.0\"?><ListBucketResult>");
        xml.push_str(&format!("<IsTruncated>{more}</IsTruncated>"));
        if more {
            if let Some(last) = slice.last() {
                xml.push_str(&format!(
                    "<NextContinuationToken>{}</NextContinuationToken>",
                    xml_escape(last)
                ));
            }
        }
        for k in &slice {
            let size = state.objects.get(k).map(Vec::len).unwrap_or(0);
            let modified = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
            xml.push_str(&format!(
                "<Contents><Key>{}</Key><LastModified>{modified}</LastModified><Size>{size}</Size></Contents>",
                xml_escape(k)
            ));
        }
        xml.push_str("</ListBucketResult>");
        return ok(StatusCode::OK, xml, &[]);
    }

    let is_write = matches!(method, Method::PUT | Method::POST | Method::DELETE);
    if is_write && state.fail_writes > 0 {
        state.fail_writes -= 1;
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            "We encountered an internal error. Please try again.",
        );
    }

    if method == Method::POST && params.contains_key("uploads") {
        state.next_upload += 1;
        let id = format!("upload{:08x}", state.next_upload);
        state
            .uploads
            .insert(id.clone(), (key.clone(), BTreeMap::new()));
        let xml = format!("<?xml version=\"1.0\"?><InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>");
        return ok(StatusCode::OK, xml, &[]);
    }
    if method == Method::PUT && params.contains_key("uploadId") {
        if state.fail_parts > 0 {
            state.fail_parts -= 1;
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                "Part failed.",
            );
        }
        let id = params["uploadId"].clone();
        let number: u64 = params
            .get("partNumber")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let Some((_, parts)) = state.uploads.get_mut(&id) else {
            return error(StatusCode::NOT_FOUND, "NoSuchUpload", "No such upload");
        };
        parts.insert(number, body.to_vec());
        let etag = format!("\"{}\"", &sha256_hex(&body)[..32]);
        return ok(StatusCode::OK, "", &[("etag", etag)]);
    }
    if method == Method::POST && params.contains_key("uploadId") {
        let id = params["uploadId"].clone();
        let Some((upload_key, parts)) = state.uploads.remove(&id) else {
            return error(StatusCode::NOT_FOUND, "NoSuchUpload", "No such upload");
        };
        let text = String::from_utf8_lossy(&body).into_owned();
        let mut assembled = Vec::new();
        for piece in text.split("<PartNumber>").skip(1) {
            let number: u64 = piece.split('<').next().unwrap_or("0").parse().unwrap_or(0);
            if let Some(data) = parts.get(&number) {
                assembled.extend_from_slice(data);
            }
        }
        state.objects.insert(upload_key.clone(), assembled);
        let xml = format!("<?xml version=\"1.0\"?><CompleteMultipartUploadResult><Key>{}</Key></CompleteMultipartUploadResult>", xml_escape(&upload_key));
        return ok(StatusCode::OK, xml, &[]);
    }
    if method == Method::DELETE && params.contains_key("uploadId") {
        state.uploads.remove(&params["uploadId"]);
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .unwrap();
    }
    if method == Method::PUT {
        let etag = format!("\"{}\"", &sha256_hex(&body)[..32]);
        state.objects.insert(key, body.to_vec());
        return ok(StatusCode::OK, "", &[("etag", etag)]);
    }
    if method == Method::GET {
        return match state.objects.get(&key) {
            Some(data) => Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/octet-stream")
                .body(Body::from(data.clone()))
                .unwrap(),
            None => error(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                "The specified key does not exist.",
            ),
        };
    }
    if method == Method::DELETE {
        state.objects.remove(&key);
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .unwrap();
    }
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        "MethodNotAllowed",
        "Not supported here",
    )
}

fn file_with(dir: &Path, name: &str, bytes: usize) -> PathBuf {
    let path = dir.join(name);
    let data: Vec<u8> = (0..bytes).map(|i| (i % 251) as u8).collect();
    std::fs::write(&path, data).unwrap();
    path
}

fn same(a: &Path, b: &Path) -> bool {
    std::fs::read(a).unwrap() == std::fs::read(b).unwrap()
}

// ---- client -------------------------------------------------------------------

#[tokio::test]
async fn accepts_good_credentials() {
    let fake = Fake::start().await;
    fake.client().test().await.unwrap();
}

#[tokio::test]
async fn says_what_is_wrong_with_bad_credentials_a_bad_key_or_a_missing_bucket() {
    let fake = Fake::start().await;
    let wrong_secret = S3Client::new(&fake.config("nope")).unwrap();
    let err = wrong_secret.test().await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SignatureDoesNotMatch"));
    assert!(
        err.message.contains("access key and secret"),
        "{}",
        err.message
    );

    let mut cfg = fake.config(SECRET);
    cfg.access_key_id = "OTHER".into();
    let err = S3Client::new(&cfg).unwrap().test().await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("InvalidAccessKeyId"));

    let mut cfg = fake.config(SECRET);
    cfg.bucket = "elsewhere".into();
    let err = S3Client::new(&cfg).unwrap().test().await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("NoSuchBucket"));
    assert!(err.message.contains("bucket name"), "{}", err.message);
}

#[tokio::test]
async fn says_so_plainly_when_the_address_cannot_be_reached() {
    let client = S3Client::new(&S3Config {
        endpoint: "http://127.0.0.1:1".into(),
        region: String::new(),
        bucket: "b".into(),
        access_key_id: "a".into(),
        secret_access_key: "b".into(),
        path_style: true,
    })
    .unwrap();
    let err = client.test().await.unwrap_err();
    assert!(
        err.message.contains("Couldn't reach 127.0.0.1:1"),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn uploads_and_downloads_a_small_file_with_a_key_that_needs_encoding() {
    let fake = Fake::start().await;
    let client = fake.client();
    let dir = tempfile::tempdir().unwrap();
    let src = file_with(dir.path(), "small.bin", 50_000);
    let key = "My Server-ab12cd/some file (1)_manual.zip";
    let report = client.put_file(key, &src).await.unwrap();
    assert_eq!((report.size, report.parts), (50_000, 1));
    assert!(fake.object(key).is_some());
    let back = dir.path().join("small.back");
    client.get_file(key, &back).await.unwrap();
    assert!(same(&src, &back));
}

#[tokio::test]
async fn uploads_a_large_file_in_parts_and_gets_identical_bytes_back() {
    let fake = Fake::start().await;
    let client = fake.client();
    let dir = tempfile::tempdir().unwrap();
    let size = 40 * 1024 * 1024 + 123;
    let src = file_with(dir.path(), "large.bin", size);
    let report = client.put_file("big/large.zip", &src).await.unwrap();
    assert_eq!(report.parts, 3);
    assert_eq!(fake.object("big/large.zip").unwrap().len(), size);
    let back = dir.path().join("large.back");
    client.get_file("big/large.zip", &back).await.unwrap();
    assert!(same(&src, &back));
    assert_eq!(fake.open_uploads(), 0, "no upload left open");
}

#[tokio::test]
async fn aborts_a_multipart_upload_whose_part_keeps_failing() {
    let fake = Fake::start().await;
    let client = fake.client();
    let dir = tempfile::tempdir().unwrap();
    let src = file_with(dir.path(), "fails.bin", 20 * 1024 * 1024);
    // The first try and the three retries all fail.
    fake.fail_next_parts(4);
    let err = client.put_file("big/fails.zip", &src).await.unwrap_err();
    assert!(err.message.contains("Uploading part 1"), "{}", err.message);
    assert!(fake.object("big/fails.zip").is_none());
    assert_eq!(fake.open_uploads(), 0);
}

#[tokio::test]
async fn a_part_that_fails_twice_lands_on_a_retry() {
    let fake = Fake::start().await;
    let client = fake.client();
    let dir = tempfile::tempdir().unwrap();
    let src = file_with(dir.path(), "flaky.bin", 20 * 1024 * 1024);
    fake.fail_next_parts(2);
    let report = client.put_file("big/flaky.zip", &src).await.unwrap();
    assert_eq!(report.parts, 2);
    let back = dir.path().join("flaky.back");
    client.get_file("big/flaky.zip", &back).await.unwrap();
    assert!(same(&src, &back));
    let parts_sent = fake
        .requests()
        .iter()
        .filter(|r| r.starts_with("PUT ") && r.contains("partNumber=1&"))
        .count();
    assert_eq!(parts_sent, 3, "two failures and the one that worked");
}

#[tokio::test]
async fn lists_everything_under_a_prefix_across_pages_and_only_that_prefix() {
    let fake = Fake::start().await;
    let client = fake.client();
    let dir = tempfile::tempdir().unwrap();
    for i in 0..5 {
        let src = file_with(dir.path(), &format!("l{i}.bin"), 100 + i);
        client
            .put_file(&format!("list/item-{i}.zip"), &src)
            .await
            .unwrap();
    }
    client
        .put_file("other/x.zip", &file_with(dir.path(), "x.bin", 10))
        .await
        .unwrap();
    let all = client.list("list/").await.unwrap();
    let keys: Vec<&str> = all.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "list/item-0.zip",
            "list/item-1.zip",
            "list/item-2.zip",
            "list/item-3.zip",
            "list/item-4.zip"
        ]
    );
    let sizes: Vec<u64> = all.iter().map(|o| o.size).collect();
    assert_eq!(sizes, vec![100, 101, 102, 103, 104]);
    let paged = fake
        .requests()
        .iter()
        .filter(|r| r.contains("list-type=2") && r.contains("continuation-token"))
        .count();
    assert!(paged >= 2, "it paged");
    assert!(client.list("nothing/").await.unwrap().is_empty());
}

#[tokio::test]
async fn deletes_and_deleting_what_is_not_there_is_fine() {
    let fake = Fake::start().await;
    let client = fake.client();
    fake.put_object("list/item-0.zip", b"x");
    client.remove("list/item-0.zip").await.unwrap();
    assert!(fake.object("list/item-0.zip").is_none());
    client.remove("list/item-0.zip").await.unwrap();
}

#[tokio::test]
async fn reports_a_missing_object_when_downloading() {
    let fake = Fake::start().await;
    let dir = tempfile::tempdir().unwrap();
    let err: S3Error = fake
        .client()
        .get_file("missing.zip", &dir.path().join("x"))
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("NoSuchKey"));
}

#[tokio::test]
async fn reads_a_small_object_as_text() {
    let fake = Fake::start().await;
    fake.put_object("note.txt", b"hello there");
    assert_eq!(
        fake.client().get_text("note.txt").await.unwrap(),
        "hello there"
    );
}

// ---- destinations on top of the client -------------------------------------------

struct Config;
impl OffsiteConfig for Config {
    fn local_backup_dir(&self) -> PathBuf {
        PathBuf::from("C:\\unused-local-backups")
    }
    fn keep_count(&self) -> i64 {
        2
    }
    fn keep_days(&self) -> i64 {
        0
    }
    fn stale_hours(&self) -> i64 {
        24
    }
}

struct Servers(PathBuf);
impl ServerDirs for Servers {
    fn servers(&self) -> Vec<ServerSlot> {
        vec![ServerSlot {
            name: "Fake S3".into(),
            backup_dir: self.0.clone(),
        }]
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<String>>);
impl ReplicationEvents for Events {
    fn activity(
        &self,
        kind: &str,
        _level: &str,
        _server: Option<&str>,
        _message: &str,
        _data: Value,
    ) {
        self.0.lock().unwrap().push(kind.to_string());
    }
}

#[derive(Default)]
struct MemSecrets(Mutex<HashMap<String, String>>);
impl SecretStore for MemSecrets {
    fn destination_key(&self, id: &str) -> Result<Option<String>, gp_core::error::Error> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    fn set_destination_key(&self, id: &str, secret: &str) -> Result<(), gp_core::error::Error> {
        self.0.lock().unwrap().insert(id.into(), secret.into());
        Ok(())
    }
    fn remove_destination_key(&self, id: &str) -> Result<(), gp_core::error::Error> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

#[tokio::test]
async fn an_s3_destination_receives_backups_and_brings_them_back() {
    let fake = Fake::start().await;
    let work = tempfile::tempdir().unwrap();
    let local = work.path().join("local");
    let server_dir = local.join(gp_backup::layout::server_dir_name("Fake S3"));
    std::fs::create_dir_all(&server_dir).unwrap();
    let id = "Fake-S3_20261118-090000_manual";
    std::fs::write(server_dir.join(format!("{id}.zip")), vec![7u8; 4096]).unwrap();
    std::fs::write(
        server_dir.join(format!("{id}.json")),
        r#"{"createdAt":"2026-11-18T09:00:00.000Z","kind":"manual"}"#,
    )
    .unwrap();

    let secrets = Arc::new(MemSecrets::default());
    let config: Arc<dyn OffsiteConfig> = Arc::new(Config);
    let destinations = Arc::new(DestinationStore::open(
        work.path().join("state").join("backup-destinations.json"),
        secrets.clone(),
        config.clone(),
    ));
    let saved = destinations
        .save(
            &DestinationDraft {
                kind: Some("s3".into()),
                name: Some("Cloud".into()),
                include_existing: true,
                s3: Some(S3Draft {
                    endpoint: Some(fake.endpoint()),
                    bucket: Some(BUCKET.into()),
                    prefix: Some("/vault/".into()),
                    access_key_id: Some(ACCESS.into()),
                    secret_access_key: Some(SECRET.into()),
                    ..S3Draft::default()
                }),
                ..DestinationDraft::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(saved.s3.as_ref().unwrap().prefix, "vault");
    assert_eq!(saved.s3.as_ref().unwrap().has_secret, Some(true));

    let events = Arc::new(Events::default());
    let servers: Arc<dyn ServerDirs> = Arc::new(Servers(server_dir.clone()));
    let replicator = Replicator::open(
        work.path().join("state").join("replication.json"),
        work.path()
            .join("state")
            .join("backup-destination-alerts.json"),
        destinations.clone(),
        config.clone(),
        servers,
        events.clone(),
    );
    let slot = ServerSlot {
        name: "Fake S3".into(),
        backup_dir: server_dir.clone(),
    };
    replicator.replicate_backup(&slot, id).await;

    let dir = gp_backup::layout::server_dir_name("Fake S3");
    assert_eq!(
        fake.object(&format!("vault/{dir}/{id}.zip")).unwrap().len(),
        4096
    );
    assert!(fake.object(&format!("vault/{dir}/{id}.json")).is_some());
    assert!(events
        .0
        .lock()
        .unwrap()
        .contains(&"backup.copied".to_string()));

    // The secret is never in the list or the file.
    let listed = serde_json::to_string(&destinations.list()).unwrap();
    assert!(!listed.contains(SECRET));
    let file = std::fs::read_to_string(work.path().join("state").join("backup-destinations.json"))
        .unwrap();
    assert!(!file.contains(SECRET));

    // Remove the local copy, fetch it back from the bucket.
    std::fs::remove_file(server_dir.join(format!("{id}.zip"))).unwrap();
    replicator.fetch_remote(&saved.id, &slot, id).await.unwrap();
    assert_eq!(
        std::fs::metadata(server_dir.join(format!("{id}.zip")))
            .unwrap()
            .len(),
        4096
    );
    assert!(server_dir.join(format!("{id}.json")).exists());
    assert!(!server_dir.join(format!("{id}.zip.partial")).exists());
}

#[tokio::test]
async fn a_wrong_secret_is_reported_by_the_destination_test() {
    let fake = Fake::start().await;
    let work = tempfile::tempdir().unwrap();
    let destinations = DestinationStore::open(
        work.path().join("backup-destinations.json"),
        Arc::new(FileSecretStore::new(work.path().join("secrets.json"))),
        Arc::new(Config),
    );
    let err = destinations
        .test(gp_backup::destinations::TestTarget::Draft(
            DestinationDraft {
                kind: Some("s3".into()),
                name: Some("Cloud".into()),
                s3: Some(S3Draft {
                    endpoint: Some(fake.endpoint()),
                    bucket: Some(BUCKET.into()),
                    access_key_id: Some(ACCESS.into()),
                    secret_access_key: Some("wrong".into()),
                    ..S3Draft::default()
                }),
                ..DestinationDraft::default()
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code, "unreachable");
    assert!(
        err.message.contains("access key and secret"),
        "{}",
        err.message
    );

    let ok_report = destinations
        .test(gp_backup::destinations::TestTarget::Draft(
            DestinationDraft {
                kind: Some("s3".into()),
                name: Some("Cloud".into()),
                s3: Some(S3Draft {
                    endpoint: Some(fake.endpoint()),
                    bucket: Some(BUCKET.into()),
                    access_key_id: Some(ACCESS.into()),
                    secret_access_key: Some(SECRET.into()),
                    ..S3Draft::default()
                }),
                ..DestinationDraft::default()
            },
        ))
        .await
        .unwrap();
    assert!(ok_report.free_bytes.is_none());
    assert!(destinations.list().is_empty(), "a test saves nothing");
}

#[tokio::test]
async fn a_failed_s3_copy_is_recorded_and_the_retry_lands_it() {
    let fake = Fake::start().await;
    let work = tempfile::tempdir().unwrap();
    let server_dir = work.path().join("local").join(server_dir_name("Fake S3"));
    std::fs::create_dir_all(&server_dir).unwrap();
    let id = "Fake-S3_20261118-090000_manual";
    std::fs::write(server_dir.join(format!("{id}.zip")), vec![3u8; 1024]).unwrap();
    std::fs::write(
        server_dir.join(format!("{id}.json")),
        r#"{"createdAt":"2026-11-18T09:00:00.000Z"}"#,
    )
    .unwrap();

    let config: Arc<dyn OffsiteConfig> = Arc::new(Config);
    let secrets = Arc::new(MemSecrets::default());
    let destinations = Arc::new(DestinationStore::open(
        work.path().join("state").join("backup-destinations.json"),
        secrets,
        config.clone(),
    ));
    let dest = destinations
        .save(
            &DestinationDraft {
                kind: Some("s3".into()),
                name: Some("Cloud".into()),
                include_existing: true,
                s3: Some(S3Draft {
                    endpoint: Some(fake.endpoint()),
                    bucket: Some(BUCKET.into()),
                    access_key_id: Some(ACCESS.into()),
                    secret_access_key: Some(SECRET.into()),
                    ..S3Draft::default()
                }),
                ..DestinationDraft::default()
            },
            None,
        )
        .unwrap();
    let events = Arc::new(Events::default());
    let replicator = Replicator::open(
        work.path().join("state").join("replication.json"),
        work.path()
            .join("state")
            .join("backup-destination-alerts.json"),
        destinations,
        config,
        Arc::new(Servers(server_dir.clone())),
        events.clone(),
    );
    let slot = ServerSlot {
        name: "Fake S3".into(),
        backup_dir: server_dir.clone(),
    };
    let object = format!("{}/{id}.zip", server_dir_name("Fake S3"));

    // The first write is refused: the backup is still there, the copy is recorded as failed.
    fake.fail_next_writes(1);
    replicator.replicate_backup(&slot, id).await;
    assert!(fake.object(&object).is_none());
    assert!(events
        .0
        .lock()
        .unwrap()
        .contains(&"backup.copy_failed".to_string()));
    assert!(server_dir.join(format!("{id}.zip")).exists());

    let sweep = replicator.retry_replication().await;
    assert_eq!((sweep.tried, sweep.copied), (1, 1));
    assert_eq!(fake.object(&object).map(|b| b.len()), Some(1024));
    let _ = dest;
}
