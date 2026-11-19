//! The file manager's routes under `/api/server/:serverName/files` (ADR-013), ported from `src/server/routes/files.js`. The path
//! rules and the file work are `gp-fs`; the zip work is `gp-archive`. Uploads stream to a part file beside their target and
//! downloads stream out, so neither is held whole in memory.
//!
//! Order of checks, as Node has it: the JSON body (Node's `express.json` runs before everything), then the operator gate, the
//! server lookup (404), the permission and the server limit (403), then the route's own checks. Every change is recorded in the
//! audit trail and, once it has worked, in the activity log.

// A refusal carries a whole HTTP response, as the other route modules' errors do (see routes/mod.rs).
#![allow(clippy::result_large_err)]

mod archive;
mod transfer;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path as AxPath, RawQuery, Request, State};
use axum::http::header;
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::Router;
use gp_fs::classify::is_launcher_name;
use gp_fs::manager::{DirEntry, Listing};
use gp_fs::{FileManager, FsError};
use gp_process::activity::{Activity, ActivityEvent, Level};
use serde_json::{json, Map, Value};

use crate::access::RoleBook;
use crate::audit::one_line;
use crate::content::ContentHost;
use crate::identity::Identity;
use crate::routes::{error_response, finish_admin, json_response, Caller};

/// The largest file that can be uploaded, in bytes (Node's `MAX_UPLOAD`).
pub(crate) const MAX_UPLOAD: u64 = 100 * 1024 * 1024;
/// Headroom over the file cap for the multipart framing and any other fields.
const UPLOAD_FRAMING: u64 = 1024 * 1024;
/// The largest JSON body a route reads: `express.json()`'s default.
const JSON_LIMIT: usize = 100 * 1024;
/// The panel's own data folder, which no server folder may hold or sit in.
const OVERLAP_MSG: &str =
    "This server's folder holds the panel's own data, so it can't be browsed here.";

/// What every route needs: the content host, and the activity log the Node app writes to.
pub(crate) struct Ctx {
    host: Arc<ContentHost>,
    activity: Activity,
}

/// The files routes (public listener), merged in when the daemon owns content.
pub fn routes(host: Arc<ContentHost>) -> Router {
    let activity = Activity::new(
        host.dirs.data_dir.join("state").join("activity.jsonl"),
        None,
    );
    let ctx = Arc::new(Ctx { host, activity });
    let base = "/api/server/{serverName}/files";
    Router::new()
        .route(&format!("{base}/list"), get(list))
        .route(&format!("{base}/read"), get(read))
        .route(&format!("{base}/download"), get(download))
        .route(&format!("{base}/write"), put(write))
        .route(&format!("{base}/mkdir"), post(mkdir))
        .route(&format!("{base}/rename"), post(rename))
        .route(
            &format!("{base}/upload"),
            post(upload).layer(DefaultBodyLimit::max(
                (MAX_UPLOAD + UPLOAD_FRAMING) as usize,
            )),
        )
        .route(&format!("{base}/extract"), post(extract))
        .route(&format!("{base}/delete"), post(delete))
        .route(&format!("{base}/trash"), get(trash))
        .route(&format!("{base}/trash/restore"), post(restore))
        .route(&format!("{base}/trash/purge"), post(purge))
        .with_state(ctx)
}

// ---- answers and refusals -------------------------------------------------------------------------------------------

/// A refusal: the response to send in place of the result.
pub(crate) struct Fail(pub(crate) Response);

impl Fail {
    /// `{error, code}`.
    pub(crate) fn coded(status: u16, message: &str, code: &str) -> Fail {
        Fail(error_response(status, message, Some(code)))
    }

    /// `{error}` only, as Node's multer and body-parser answers have it.
    pub(crate) fn plain(status: u16, message: &str) -> Fail {
        Fail(error_response(status, message, None))
    }

    pub(crate) fn bad_input() -> Fail {
        Fail::coded(400, "That request isn't valid.", "bad_input")
    }

    pub(crate) fn restricted() -> Fail {
        Fail::coded(
            403,
            "Only an administrator can save that kind of file.",
            "restricted_type",
        )
    }
}

impl From<FsError> for Fail {
    fn from(err: FsError) -> Fail {
        match err {
            // A raw file-system error holds absolute paths, so only the generic answer reaches the caller.
            FsError::Io(err) => {
                tracing::error!(kind = ?err.kind(), "file manager: a file operation failed");
                Fail::plain(500, "That file operation failed.")
            }
            other => Fail::coded(other.status(), &other.to_string(), other.code()),
        }
    }
}

type Reply = Result<Response, Fail>;

fn answer(reply: Reply) -> Response {
    match reply {
        Ok(response) => response,
        Err(Fail(response)) => response,
    }
}

/// Runs blocking file work off the async threads. A panic in the work is the generic failure.
async fn blocking<T, F>(work: F) -> Result<T, Fail>
where
    F: FnOnce() -> Result<T, Fail> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(_) => Err(Fail::plain(500, "That file operation failed.")),
    }
}

// ---- the gate ---------------------------------------------------------------------------------------------------------

/// The server the request is about, once the caller has been let through.
struct Access {
    identity: Identity,
    server: Value,
    name: String,
}

impl Access {
    fn is_admin(&self) -> bool {
        self.identity.role == "admin"
    }

    fn folder_root(&self, ctx: &Ctx) -> Result<FileManager, Fail> {
        root_for(&self.server, &ctx.host.dirs.data_dir)
    }

    fn record(&self, ctx: &Ctx, kind: &str, message: String) {
        ctx.activity.log(ActivityEvent {
            kind: kind.to_string(),
            server: Some(self.name.clone()),
            level: Level::Info,
            message,
            data: None,
        });
    }

    fn who(&self) -> &str {
        &self.identity.username
    }
}

/// True when the role grants something, or any per-server role does (never the `admin` entry, which can't be used to get past this).
fn operates_somewhere(book: &RoleBook, identity: &Identity) -> bool {
    if !book.permission_names(&identity.role).is_empty() {
        return true;
    }
    identity
        .server_roles
        .iter()
        .flatten()
        .any(|(_, role)| role != "admin" && !book.permission_names(role).is_empty())
}

/// The role that applies on a server: a per-server role when one is set, except `admin`.
fn role_for<'a>(identity: &'a Identity, server: &str) -> &'a str {
    identity
        .server_roles
        .as_ref()
        .and_then(|roles| roles.get(server))
        .filter(|role| role.as_str() != "admin")
        .map(String::as_str)
        .unwrap_or(identity.role.as_str())
}

/// Operator gate, then the server lookup, then the route's permission and the server limit.
async fn gate(
    ctx: &Ctx,
    caller: &Caller,
    server_name: &str,
    permission: &str,
) -> Result<Access, Fail> {
    let identity = caller
        .identity
        .clone()
        .ok_or_else(|| Fail::coded(401, "Sign in required.", "unauthenticated"))?;
    let book = ctx.host.state.roles();
    if !operates_somewhere(&book, &identity) {
        return Err(Fail::coded(
            403,
            "You don't have access to that.",
            "forbidden",
        ));
    }
    let server = ctx
        .host
        .servers
        .get(server_name)
        .await
        .ok_or_else(|| Fail::plain(404, "Server not found"))?;
    let name = server
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(server_name)
        .to_string();
    if !book.can(role_for(&identity, &name), permission) {
        return Err(Fail::coded(
            403,
            "You don't have access to that.",
            "forbidden",
        ));
    }
    let reachable = identity.role == "admin"
        || identity
            .servers
            .as_ref()
            .is_none_or(|list| list.contains(&name));
    if !reachable {
        return Err(Fail::coded(
            403,
            "You don't have access to that server.",
            "forbidden_server",
        ));
    }
    Ok(Access {
        identity,
        server,
        name,
    })
}

// ---- the server's folder ----------------------------------------------------------------------------------------------

/// `path.resolve`, as far as Rust's absolute path does it.
fn resolved(p: &str) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p))
}

/// The folder a server lives in: its install folder, else the one its start script is in, else its working folder.
fn folder_of(server: &Value) -> Option<PathBuf> {
    let text = |key: &str| {
        server
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    if let Some(dir) = text("installDir") {
        return Some(resolved(dir));
    }
    if let Some(script) = text("startScriptPath") {
        let dir = Path::new(script).parent().unwrap_or(Path::new("."));
        return Some(resolved(&dir.to_string_lossy()));
    }
    text("workingDir").map(resolved)
}

/// The server's folder as a file manager. Refused when it is missing, or when it is, holds or sits inside the data folder, both as
/// written and with links resolved.
fn root_for(server: &Value, data_dir: &Path) -> Result<FileManager, Fail> {
    let folder = folder_of(server).ok_or(FsError::NoFolder)?;
    let manager = FileManager::new(folder.clone())?;
    let data = resolved(&data_dir.to_string_lossy());
    let overlaps = [
        (folder.clone(), data.clone()),
        (real(&folder), real(data_dir)),
    ]
    .iter()
    .any(|(a, b)| within(a, b) || within(b, a));
    if overlaps {
        return Err(Fail::coded(400, OVERLAP_MSG, "outside"));
    }
    Ok(manager)
}

/// The path with links resolved, without the Windows verbatim prefix. Falls back to the absolute path when it does not exist.
fn real(p: &Path) -> PathBuf {
    match std::fs::canonicalize(p) {
        Ok(found) => strip_verbatim(found),
        Err(_) => resolved(&p.to_string_lossy()),
    }
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let text = p.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p
    }
}

/// Lower case, without trailing separators, so two spellings of one folder compare equal (Windows is case-blind).
fn key_of(p: &Path) -> String {
    p.to_string_lossy()
        .to_lowercase()
        .trim_end_matches(['\\', '/'])
        .to_string()
}

/// True when `child` is `parent` or sits under it, by whole path pieces.
fn within(child: &Path, parent: &Path) -> bool {
    let c = key_of(child);
    let p = key_of(parent);
    c == p || c.starts_with(&format!("{p}\\")) || c.starts_with(&format!("{p}/"))
}

// ---- request fields ---------------------------------------------------------------------------------------------------

/// The request's JSON body as an object. Like `express.json()`: only a JSON content type is read, a body over 100 KB is refused,
/// and a body that is not JSON is refused. Anything that is not an object reads as empty.
async fn json_fields(req: Request) -> Result<Map<String, Value>, Fail> {
    let (parts, body) = req.into_parts();
    let is_json = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|ct| {
            ct.trim()
                .to_ascii_lowercase()
                .starts_with("application/json")
        });
    if !is_json {
        return Ok(Map::new());
    }
    let bytes = axum::body::to_bytes(body, JSON_LIMIT)
        .await
        .map_err(|_| Fail::plain(413, "request entity too large"))?;
    if bytes.is_empty() {
        return Ok(Map::new());
    }
    let first = bytes.iter().find(|b| !b.is_ascii_whitespace());
    if !matches!(first, Some(b'{') | Some(b'[')) {
        return Err(Fail::plain(400, "That request wasn't valid JSON."));
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Ok(Map::new()),
        Err(_) => Err(Fail::plain(400, "That request wasn't valid JSON.")),
    }
}

/// A required text field of a JSON body. Anything but a string is refused.
fn field(fields: &Map<String, Value>, key: &str) -> Result<String, Fail> {
    match fields.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        _ => Err(Fail::bad_input()),
    }
}

/// A text value from the query string. Absent is `None`; a key sent twice is refused.
fn query_text(raw: Option<&str>, key: &str) -> Result<Option<String>, Fail> {
    let mut values = Vec::new();
    for pair in raw.unwrap_or("").split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode(name) == key {
            values.push(decode(value));
        }
    }
    match values.len() {
        0 => Ok(None),
        1 => Ok(values.pop()),
        _ => Err(Fail::bad_input()),
    }
}

/// A `path` query value: required for reads, and "" (the server folder) when absent for listings.
fn query_path(raw: Option<&str>, required: bool) -> Result<String, Fail> {
    match query_text(raw, "path")? {
        Some(path) => Ok(path),
        None if required => Err(Fail::bad_input()),
        None => Ok(String::new()),
    }
}

/// Percent-decoding, with `+` as a space, as a query string is read.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push(hi * 16 + lo);
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            },
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Megabytes to one decimal place, as the Node messages print them.
pub(crate) fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_048_576.0)
}

// ---- JSON shapes ------------------------------------------------------------------------------------------------------

fn entry_json(entry: &DirEntry) -> Value {
    json!({
        "name": entry.name,
        "path": entry.path,
        "type": entry.kind.as_str(),
        "size": entry.size,
        "modifiedAt": entry.modified_at,
        "protected": entry.protected,
    })
}

fn listing_json(listing: &Listing) -> Value {
    json!({
        "path": listing.path,
        "entries": listing.entries.iter().map(entry_json).collect::<Vec<_>>(),
        "truncated": listing.truncated,
    })
}

/// The label the audit trail gives a file route: the method and the address with the server's name filled in.
fn audit_what(method: &str, server: &str, tail: &str) -> String {
    format!("{method} /server/{}/files/{tail}", one_line(server, 80))
}

// ---- browse and read ----------------------------------------------------------------------------------------------------

async fn list(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    RawQuery(raw): RawQuery,
) -> Response {
    answer(list_op(&ctx, &caller, &server, raw.as_deref()).await)
}

async fn list_op(ctx: &Ctx, caller: &Caller, server: &str, raw: Option<&str>) -> Reply {
    let access = gate(ctx, caller, server, "files.view").await?;
    let rel = query_path(raw, false)?;
    let manager = access.folder_root(ctx)?;
    let listing = blocking(move || Ok(manager.list(&rel)?)).await?;
    Ok(json_response(200, &listing_json(&listing)))
}

async fn read(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    RawQuery(raw): RawQuery,
) -> Response {
    answer(read_op(&ctx, &caller, &server, raw.as_deref()).await)
}

async fn read_op(ctx: &Ctx, caller: &Caller, server: &str, raw: Option<&str>) -> Reply {
    let access = gate(ctx, caller, server, "files.view").await?;
    let rel = query_path(raw, true)?;
    let manager = access.folder_root(ctx)?;
    let file = blocking(move || Ok(manager.read_text(&rel)?)).await?;
    Ok(json_response(
        200,
        &json!({ "content": file.content, "size": file.size, "modifiedAt": file.modified_at }),
    ))
}

async fn download(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    RawQuery(raw): RawQuery,
) -> Response {
    match download_op(&ctx, &caller, &server, raw.as_deref()).await {
        Ok(response) => response,
        Err(Fail(response)) => response,
    }
}

async fn download_op(ctx: &Ctx, caller: &Caller, server: &str, raw: Option<&str>) -> Reply {
    let access = gate(ctx, caller, server, "files.view").await?;
    let rel = query_path(raw, true)?;
    let manager = access.folder_root(ctx)?;
    let root = manager.root().to_path_buf();
    let prepared = blocking(move || transfer::prepare_download(&root, &rel)).await?;
    Ok(transfer::send(prepared).await)
}

// ---- change ---------------------------------------------------------------------------------------------------------------

async fn write(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let fields = match json_fields(req).await {
        Ok(fields) => fields,
        Err(Fail(response)) => return response,
    };
    let res = answer(write_op(&ctx, &caller, &server, &fields).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "PUT",
        "/server/:serverName/files/write",
        &audit_what("PUT", &server, "write"),
        res,
    )
}

async fn write_op(ctx: &Ctx, caller: &Caller, server: &str, fields: &Map<String, Value>) -> Reply {
    let access = gate(ctx, caller, server, "files.edit").await?;
    let rel = field(fields, "path")?;
    let content = match fields.get("content") {
        Some(Value::String(text)) => text.clone(),
        _ => return Err(Fail::bad_input()),
    };
    if !access.is_admin() && is_launcher_name(&rel) {
        return Err(Fail::restricted());
    }
    let manager = access.folder_root(ctx)?;
    let target = rel.clone();
    let outcome = blocking(move || Ok(manager.write_text(&target, &content)?)).await?;
    access.record(
        ctx,
        "files.saved",
        format!("{}: Saved {rel} in the file manager.", access.who()),
    );
    Ok(json_response(
        200,
        &json!({ "success": true, "size": outcome.size, "modifiedAt": outcome.modified_at }),
    ))
}

async fn mkdir(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let fields = match json_fields(req).await {
        Ok(fields) => fields,
        Err(Fail(response)) => return response,
    };
    let res = answer(mkdir_op(&ctx, &caller, &server, &fields).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "POST",
        "/server/:serverName/files/mkdir",
        &audit_what("POST", &server, "mkdir"),
        res,
    )
}

async fn mkdir_op(ctx: &Ctx, caller: &Caller, server: &str, fields: &Map<String, Value>) -> Reply {
    let access = gate(ctx, caller, server, "files.edit").await?;
    let rel = field(fields, "path")?;
    if !access.is_admin() && is_launcher_name(&rel) {
        return Err(Fail::restricted());
    }
    let manager = access.folder_root(ctx)?;
    let target = rel.clone();
    blocking(move || Ok(manager.mkdir(&target)?)).await?;
    access.record(
        ctx,
        "files.created",
        format!(
            "{}: Made the folder {rel} in the file manager.",
            access.who()
        ),
    );
    Ok(json_response(200, &json!({ "success": true })))
}

async fn rename(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let fields = match json_fields(req).await {
        Ok(fields) => fields,
        Err(Fail(response)) => return response,
    };
    let res = answer(rename_op(&ctx, &caller, &server, &fields).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "POST",
        "/server/:serverName/files/rename",
        &audit_what("POST", &server, "rename"),
        res,
    )
}

async fn rename_op(ctx: &Ctx, caller: &Caller, server: &str, fields: &Map<String, Value>) -> Reply {
    let access = gate(ctx, caller, server, "files.edit").await?;
    let from = field(fields, "from")?;
    let to = field(fields, "to")?;
    if !access.is_admin() && is_launcher_name(&to) {
        return Err(Fail::restricted());
    }
    let manager = access.folder_root(ctx)?;
    let (source, target) = (from.clone(), to.clone());
    blocking(move || Ok(manager.rename(&source, &target)?)).await?;
    access.record(
        ctx,
        "files.renamed",
        format!(
            "{}: Renamed {from} to {to} in the file manager.",
            access.who()
        ),
    );
    Ok(json_response(200, &json!({ "success": true })))
}

async fn upload(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    RawQuery(raw): RawQuery,
    req: Request,
) -> Response {
    let res = answer(upload_op(&ctx, &caller, &server, raw.as_deref(), req).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "POST",
        "/server/:serverName/files/upload",
        &audit_what("POST", &server, "upload"),
        res,
    )
}

async fn upload_op(
    ctx: &Ctx,
    caller: &Caller,
    server: &str,
    raw: Option<&str>,
    req: Request,
) -> Reply {
    let access = gate(ctx, caller, server, "files.edit").await?;
    // The folder comes from the query string. A repeated key is only refused once a file has arrived, as Node does it.
    let dir = match query_text(raw, "dir") {
        Ok(dir) => Some(dir.unwrap_or_default()),
        Err(_) => None,
    };
    let manager = access.folder_root(ctx)?;
    let saved =
        transfer::receive(manager.root().to_path_buf(), dir, access.is_admin(), req).await?;
    access.record(
        ctx,
        "files.uploaded",
        format!(
            "{}: Uploaded {} in the file manager.",
            access.who(),
            saved.path
        ),
    );
    Ok(json_response(
        200,
        &json!({ "success": true, "path": saved.path, "size": saved.size }),
    ))
}

async fn extract(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let fields = match json_fields(req).await {
        Ok(fields) => fields,
        Err(Fail(response)) => return response,
    };
    let res = answer(extract_op(&ctx, &caller, &server, &fields).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "POST",
        "/server/:serverName/files/extract",
        &audit_what("POST", &server, "extract"),
        res,
    )
}

async fn extract_op(
    ctx: &Ctx,
    caller: &Caller,
    server: &str,
    fields: &Map<String, Value>,
) -> Reply {
    let access = gate(ctx, caller, server, "files.edit").await?;
    let rel = field(fields, "path")?;
    if !access.is_admin() {
        return Err(Fail::coded(
            403,
            "Only an administrator can unpack a zip.",
            "forbidden",
        ));
    }
    let manager = access.folder_root(ctx)?;
    let root = manager.root().to_path_buf();
    let target = rel.clone();
    let counts = blocking(move || archive::unzip_here(&root, &target)).await?;
    access.record(
        ctx,
        "files.extracted",
        format!(
            "{}: Unpacked {rel} ({} files) in the file manager.",
            access.who(),
            counts.files
        ),
    );
    Ok(json_response(
        200,
        &json!({ "success": true, "files": counts.files, "folders": counts.folders }),
    ))
}

// ---- the trash ------------------------------------------------------------------------------------------------------------

async fn delete(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let fields = match json_fields(req).await {
        Ok(fields) => fields,
        Err(Fail(response)) => return response,
    };
    let res = answer(delete_op(&ctx, &caller, &server, &fields).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "POST",
        "/server/:serverName/files/delete",
        &audit_what("POST", &server, "delete"),
        res,
    )
}

async fn delete_op(ctx: &Ctx, caller: &Caller, server: &str, fields: &Map<String, Value>) -> Reply {
    let access = gate(ctx, caller, server, "files.delete").await?;
    let rel = field(fields, "path")?;
    let manager = access.folder_root(ctx)?;
    let target = rel.clone();
    let trash_id = blocking(move || Ok(manager.move_to_trash(&target)?)).await?;
    access.record(
        ctx,
        "files.deleted",
        format!(
            "{}: Moved {rel} to the trash in the file manager.",
            access.who()
        ),
    );
    Ok(json_response(
        200,
        &json!({ "success": true, "trashId": trash_id }),
    ))
}

async fn trash(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
) -> Response {
    answer(trash_op(&ctx, &caller, &server).await)
}

async fn trash_op(ctx: &Ctx, caller: &Caller, server: &str) -> Reply {
    let access = gate(ctx, caller, server, "files.delete").await?;
    let manager = access.folder_root(ctx)?;
    let items = blocking(move || Ok(manager.list_trash()?)).await?;
    let items: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "id": item.id,
                "originalPath": item.original_path,
                "deletedAt": item.deleted_at,
                "type": item.kind,
            })
        })
        .collect();
    Ok(json_response(200, &json!({ "items": items })))
}

async fn restore(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let fields = match json_fields(req).await {
        Ok(fields) => fields,
        Err(Fail(response)) => return response,
    };
    let res = answer(restore_op(&ctx, &caller, &server, &fields).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "POST",
        "/server/:serverName/files/trash/restore",
        &audit_what("POST", &server, "trash/restore"),
        res,
    )
}

async fn restore_op(
    ctx: &Ctx,
    caller: &Caller,
    server: &str,
    fields: &Map<String, Value>,
) -> Reply {
    let access = gate(ctx, caller, server, "files.delete").await?;
    let id = field(fields, "id")?;
    let manager = access.folder_root(ctx)?;
    let target = id.clone();
    let path = blocking(move || Ok(manager.restore_from_trash(&target)?)).await?;
    access.record(
        ctx,
        "files.restored",
        format!(
            "{}: Restored {path} from the trash in the file manager.",
            access.who()
        ),
    );
    Ok(json_response(
        200,
        &json!({ "success": true, "path": path }),
    ))
}

async fn purge(
    State(ctx): State<Arc<Ctx>>,
    AxPath(server): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let fields = match json_fields(req).await {
        Ok(fields) => fields,
        Err(Fail(response)) => return response,
    };
    let res = answer(purge_op(&ctx, &caller, &server, &fields).await);
    finish_admin(
        &ctx.host.state,
        &caller,
        "POST",
        "/server/:serverName/files/trash/purge",
        &audit_what("POST", &server, "trash/purge"),
        res,
    )
}

async fn purge_op(ctx: &Ctx, caller: &Caller, server: &str, _fields: &Map<String, Value>) -> Reply {
    let access = gate(ctx, caller, server, "files.delete").await?;
    let manager = access.folder_root(ctx)?;
    // Zero age: everything in the trash goes now, not only what is a week old.
    let removed = blocking(move || Ok(manager.purge_trash(std::time::Duration::ZERO)?)).await?;
    if removed > 0 {
        access.record(
            ctx,
            "files.purged",
            format!(
                "{}: Emptied {removed} items from the trash in the file manager.",
                access.who()
            ),
        );
    }
    Ok(json_response(
        200,
        &json!({ "success": true, "removed": removed }),
    ))
}
