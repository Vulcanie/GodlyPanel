#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]
//! Shared test helpers: stand-in servers on 127.0.0.1, the context that points the providers at them, zip fixtures, and a
//! Modrinth stand-in several suites use.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path as AxPath, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use gp_mods::{Ctx, Endpoints, ModTemplate, NetPolicy, ServerTarget};
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512};
use tokio::net::TcpListener;

/// Starts a stand-in server on 127.0.0.1. `build` gets the server's base address ("http://127.0.0.1:port") and returns its routes.
pub async fn start(build: impl FnOnce(String) -> Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = build(base.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    base
}

/// A context whose providers point at the stand-in, with plain http allowed for loopback and the host list narrowed to 127.0.0.1.
pub fn ctx(base: &str) -> Ctx {
    Ctx {
        endpoints: Endpoints {
            thunderstore: base.to_owned(),
            modrinth: format!("{base}/v2"),
            curseforge: format!("{base}/v1"),
            github: base.to_owned(),
        },
        net: NetPolicy {
            allow_http_loopback: true,
            hosts: Some(vec!["127.0.0.1".to_owned()]),
            resolver: None,
        },
        ..Ctx::default()
    }
}

pub fn sha512_hex(bytes: &[u8]) -> String {
    Sha512::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::Digest as _;
    sha1::Sha1::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A folder that holds nothing but the given files (paths may have folders in them).
pub fn write_tree(root: &Path, entries: &[(&str, &[u8])]) {
    for (rel, bytes) in entries {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

/// Builds a zip named `name` under `dir` holding the given entries, through gp-archive's own writer.
pub fn make_zip(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
    let src = dir.join(format!("src-{name}"));
    fs::create_dir_all(&src).unwrap();
    write_tree(&src, entries);
    let out = dir.join(name);
    gp_archive::create_zip(&src, &out, &gp_archive::ZipOptions::default()).unwrap();
    out
}

/// The target for a template under a fresh install folder and working folder.
pub fn target_for(template_id: &str, install: &Path, working: &Path) -> ServerTarget {
    let template: &'static ModTemplate = gp_mods::template(template_id).unwrap();
    ServerTarget::new("srv", template, Some(install), Some(working), None).unwrap()
}

/// A JSON answer with a 200 status.
pub fn json_response(value: &Value) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

/// A bare answer with a status and no body.
pub fn status_only(code: u16) -> Response {
    Response::builder()
        .status(code)
        .body(Body::empty())
        .unwrap()
}

/// Raw bytes with a 200 status.
pub fn bytes_response(bytes: Vec<u8>) -> Response {
    (StatusCode::OK, bytes).into_response()
}

/// A redirect to `location`.
pub fn redirect(location: &str) -> Response {
    Response::builder()
        .status(302)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .unwrap()
}

// ---- Modrinth stand-in ------------------------------------------------------------------------------------------

/// One file of a version, as the stand-in serves it. `served_sha512` is what the listing claims, which may be wrong on purpose.
#[derive(Clone)]
pub struct FileDef {
    pub name: String,
    pub bytes: Vec<u8>,
    pub served_sha512: String,
}

impl FileDef {
    /// A file whose listed checksum is its real one.
    pub fn good(name: &str, bytes: &[u8]) -> Self {
        Self {
            name: name.to_owned(),
            bytes: bytes.to_vec(),
            served_sha512: sha512_hex(bytes),
        }
    }
}

#[derive(Clone)]
pub struct VersionDef {
    pub number: String,
    pub date: String,
    pub version_type: String,
    pub loaders: Vec<String>,
    pub game_versions: Vec<String>,
    pub file: FileDef,
    pub deps: Vec<String>,
}

#[derive(Clone)]
pub struct ProjectDef {
    pub title: String,
    pub server_side: String,
    pub client_side: String,
    pub versions: Vec<VersionDef>,
}

impl ProjectDef {
    /// A project that is for both sides, with the given versions.
    pub fn both(title: &str, versions: Vec<VersionDef>) -> Self {
        Self {
            title: title.to_owned(),
            server_side: "required".to_owned(),
            client_side: "required".to_owned(),
            versions,
        }
    }
}

/// A release on the fabric loader for 1.20.1, published on `date`.
pub fn version(number: &str, date: &str, file: FileDef, deps: &[&str]) -> VersionDef {
    VersionDef {
        number: number.to_owned(),
        date: date.to_owned(),
        version_type: "release".to_owned(),
        loaders: vec!["fabric".to_owned()],
        game_versions: vec!["1.20.1".to_owned()],
        file,
        deps: deps.iter().map(|d| (*d).to_owned()).collect(),
    }
}

#[derive(Clone)]
struct ModrinthState {
    base: String,
    projects: Arc<HashMap<String, ProjectDef>>,
}

/// Routes for a Modrinth stand-in serving `projects`. Build it with `start`.
pub fn modrinth_routes(base: String, projects: HashMap<String, ProjectDef>) -> Router {
    let state = ModrinthState {
        base,
        projects: Arc::new(projects),
    };
    Router::new()
        .route("/v2/project/{slug}", get(modrinth_project))
        .route("/v2/project/{slug}/version", get(modrinth_versions))
        .route("/v2/files/{slug}/{file}", get(modrinth_file))
        .with_state(state)
}

async fn modrinth_project(
    State(s): State<ModrinthState>,
    AxPath(slug): AxPath<String>,
) -> Response {
    match s.projects.get(&slug) {
        None => status_only(404),
        Some(p) => json_response(&json!({
            "title": p.title,
            "server_side": p.server_side,
            "client_side": p.client_side,
        })),
    }
}

async fn modrinth_versions(
    State(s): State<ModrinthState>,
    AxPath(slug): AxPath<String>,
) -> Response {
    let Some(p) = s.projects.get(&slug) else {
        return status_only(404);
    };
    let list: Vec<Value> = p
        .versions
        .iter()
        .map(|v| {
            json!({
                "version_number": v.number,
                "version_type": v.version_type,
                "loaders": v.loaders,
                "game_versions": v.game_versions,
                "date_published": v.date,
                "dependencies": v.deps.iter().map(|d| json!({"project_id": d, "dependency_type": "required"})).collect::<Vec<_>>(),
                "files": [{
                    "url": format!("{}/v2/files/{slug}/{}", s.base, v.file.name),
                    "filename": v.file.name,
                    "primary": true,
                    "size": v.file.bytes.len(),
                    "hashes": {"sha512": v.file.served_sha512},
                }],
            })
        })
        .collect();
    json_response(&Value::Array(list))
}

async fn modrinth_file(
    State(s): State<ModrinthState>,
    AxPath((slug, file)): AxPath<(String, String)>,
) -> Response {
    let Some(p) = s.projects.get(&slug) else {
        return status_only(404);
    };
    match p.versions.iter().find(|v| v.file.name == file) {
        Some(v) => bytes_response(v.file.bytes.clone()),
        None => status_only(404),
    }
}
