//! The file routes over the HTTP layer: the gate, the path rules, links, uploads that stop midway, and the launcher rule.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::{Request as HttpRequest, StatusCode};
use axum::Router;
use gp_core::paths::DataDirs;
use gp_install::servers_store::ServerStore;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{routes, transfer};
use crate::content::ContentHost;
use crate::host::Feed;
use crate::identity::{Auth, Identity};
use crate::state::AppState;

#[allow(clippy::unwrap_used, clippy::expect_used)]
mod helpers {
    use super::*;

    pub const EDITOR: &str = "r-0123abcd";
    pub const VIEWER: &str = "r-11111111";

    pub struct Fixture {
        pub _dir: tempfile::TempDir,
        pub folder: PathBuf,
        pub host: Arc<ContentHost>,
    }

    /// A server named "Files" whose folder is a fresh temp folder, outside the data folder, and a roles file with an editor and a
    /// viewer role.
    pub async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let folder = dir.path().join("server");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            data.join("roles.json"),
            json!({"schemaVersion": 1, "roles": [
                {"id": EDITOR, "name": "Editor", "permissions": ["files.view", "files.edit"]},
                {"id": VIEWER, "name": "Watcher", "permissions": ["files.view"]}
            ]})
            .to_string(),
        )
        .unwrap();
        let dirs = DataDirs {
            data_dir: data.clone(),
            secrets_dir: dir.path().join("secrets"),
            ui_dir: None,
        };
        let state = Arc::new(AppState::open(dirs.clone()).unwrap());
        let servers = ServerStore::open(data.join("servers.json")).await.unwrap();
        servers
            .add(json!({"name": "Files", "installDir": folder.to_string_lossy()}))
            .await
            .unwrap();
        let host = ContentHost::new(state, dirs, servers, Arc::new(Feed::default()));
        Fixture {
            _dir: dir,
            folder,
            host,
        }
    }

    pub fn admin() -> Identity {
        who("admin", None, None)
    }

    pub fn editor() -> Identity {
        who(EDITOR, None, None)
    }

    pub fn viewer() -> Identity {
        who(VIEWER, None, None)
    }

    pub fn who(
        role: &str,
        servers: Option<Vec<String>>,
        server_roles: Option<BTreeMap<String, String>>,
    ) -> Identity {
        Identity {
            id: "u-test".into(),
            username: "tester".into(),
            role: role.into(),
            servers,
            server_roles,
            sid: "s-test".into(),
        }
    }

    /// One request through the router, as the given identity (or no one).
    pub async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        who: Option<Identity>,
        content_type: Option<&str>,
        body: Body,
    ) -> (StatusCode, Vec<u8>) {
        let mut builder = HttpRequest::builder().method(method).uri(uri);
        if let Some(content_type) = content_type {
            builder = builder.header("content-type", content_type);
        }
        let mut req = builder.body(body).unwrap();
        req.extensions_mut().insert(Auth(who));
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, bytes.to_vec())
    }

    pub async fn json_call(
        app: &Router,
        method: &str,
        uri: &str,
        who: Option<Identity>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (content_type, body) = match body {
            Some(value) => (Some("application/json"), Body::from(value.to_string())),
            None => (None, Body::empty()),
        };
        let (status, bytes) = call(app, method, uri, who, content_type, body).await;
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    pub fn url(rest: &str) -> String {
        format!("/api/server/Files/files/{rest}")
    }

    /// A multipart body with one file field, named `field`.
    pub fn multipart(field: &str, filename: &str, content: &[u8]) -> (String, Body) {
        let boundary = "XGPBOUNDARY";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(content);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        (
            format!("multipart/form-data; boundary={boundary}"),
            Body::from(body),
        )
    }

    pub async fn upload(
        app: &Router,
        who: Option<Identity>,
        dir: &str,
        filename: &str,
        content: &[u8],
    ) -> (StatusCode, Value) {
        let (content_type, body) = multipart("file", filename, content);
        let (status, bytes) = call(
            app,
            "POST",
            &url(&format!("upload?dir={dir}")),
            who,
            Some(&content_type),
            body,
        )
        .await;
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Names in a folder, sorted, with anything the upload could have left behind shown too.
    pub fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

use helpers::*;

#[tokio::test]
async fn the_gate_refuses_by_sign_in_permission_and_server_limit() {
    let f = fixture().await;
    let app = routes(f.host.clone());

    let (status, body) = json_call(&app, "GET", &url("list"), None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthenticated");

    let (status, body) = json_call(
        &app,
        "PUT",
        &url("write"),
        Some(viewer()),
        Some(json!({"path": "a.txt", "content": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
    assert!(!f.folder.join("a.txt").exists());

    let limited = who(EDITOR, Some(vec!["Elsewhere".into()]), None);
    let (status, body) = json_call(&app, "GET", &url("list"), Some(limited), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden_server");

    let (status, body) = json_call(
        &app,
        "GET",
        "/api/server/Missing/files/list",
        Some(admin()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Server not found");

    // A per-server role applies on this server only: a viewer role there takes the editor's rights away.
    let per_server = who(
        "admin",
        None,
        Some(BTreeMap::from([("Files".to_string(), VIEWER.to_string())])),
    );
    let (status, _) = json_call(&app, "GET", &url("list"), Some(per_server), None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn lists_writes_reads_and_moves_inside_the_folder() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    let (status, body) = json_call(
        &app,
        "PUT",
        &url("write"),
        Some(admin()),
        Some(json!({"path": "notes.txt", "content": "first"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], true);
    assert_eq!(body["size"], 5);
    assert_eq!(
        std::fs::read_to_string(f.folder.join("notes.txt")).unwrap(),
        "first"
    );

    let (status, body) = json_call(
        &app,
        "GET",
        &url("read?path=notes.txt"),
        Some(admin()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["content"], "first");

    let (status, body) = json_call(&app, "GET", &url("list"), Some(admin()), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entries"][0]["name"], "notes.txt");
    assert_eq!(body["entries"][0]["type"], "file");
    assert_eq!(body["entries"][0]["size"], 5);

    let (status, _) = json_call(
        &app,
        "POST",
        &url("mkdir"),
        Some(admin()),
        Some(json!({"path": "docs"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = json_call(
        &app,
        "POST",
        &url("rename"),
        Some(admin()),
        Some(json!({"from": "notes.txt", "to": "docs/notes.txt"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(f.folder.join("docs").join("notes.txt").is_file());
}

#[tokio::test]
async fn hostile_names_are_refused_and_nothing_is_created() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    let hostile = [
        "CON", "nul.txt", "a.", "a ", "x:stream", "..", "a\\..\\b", "bad<name", "x\u{1}y", "a\0b",
    ];
    for name in hostile {
        let (status, body) = json_call(
            &app,
            "PUT",
            &url("write"),
            Some(admin()),
            Some(json!({"path": name, "content": "x"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
        assert!(
            body["code"] == "outside" || body["code"] == "bad_path",
            "{name:?}: {body}"
        );

        let (status, _) = json_call(
            &app,
            "POST",
            &url("mkdir"),
            Some(admin()),
            Some(json!({"path": name})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "mkdir {name:?}");
    }
    // Names that multipart quoting would change (a backslash, a quote, a NUL) are only tried through JSON above.
    for name in ["CON.txt", "a.", "x:stream", "..", "bad<name"] {
        let (status, _) = upload(&app, Some(admin()), "", name, b"x").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "upload {name:?}");
    }
    assert!(names(&f.folder).is_empty(), "{:?}", names(&f.folder));
}

#[tokio::test]
async fn traversal_and_links_are_refused_through_http() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    let outside = f.folder.parent().unwrap().join("outside-target");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "private").unwrap();
    if !make_link(&outside, &f.folder.join("link")) {
        eprintln!("skipped the link checks: this machine cannot make a link");
        return;
    }

    for (method, rest, body) in [
        ("GET", "list?path=../outside-target", None),
        ("GET", "list?path=link", None),
        ("GET", "read?path=link/secret.txt", None),
        ("GET", "download?path=link/secret.txt", None),
        ("GET", "download?path=link", None),
        (
            "PUT",
            "write",
            Some(json!({"path": "link/new.txt", "content": "x"})),
        ),
        (
            "PUT",
            "write",
            Some(json!({"path": "../escape.txt", "content": "x"})),
        ),
        ("POST", "mkdir", Some(json!({"path": "link/made"}))),
        (
            "POST",
            "rename",
            Some(json!({"from": "link/secret.txt", "to": "moved.txt"})),
        ),
        ("POST", "delete", Some(json!({"path": "link"}))),
    ] {
        let (status, reply) = match body {
            Some(body) => json_call(&app, method, &url(rest), Some(admin()), Some(body)).await,
            None => json_call(&app, method, &url(rest), Some(admin()), None).await,
        };
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {rest}: {reply}");
        assert_eq!(reply["code"], "outside", "{method} {rest}");
    }
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "private"
    );
    assert!(!outside.join("new.txt").exists());
    assert!(!outside.join("made").exists());
    assert!(!f.folder.parent().unwrap().join("escape.txt").exists());
}

#[tokio::test]
async fn an_upload_lands_whole_and_an_existing_name_is_refused() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    json_call(
        &app,
        "POST",
        &url("mkdir"),
        Some(admin()),
        Some(json!({"path": "docs"})),
    )
    .await;

    let (status, body) = upload(&app, Some(admin()), "docs", "photo.txt", b"uploaded bytes").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["path"], "docs/photo.txt");
    assert_eq!(body["size"], 14);
    assert_eq!(
        std::fs::read(f.folder.join("docs").join("photo.txt")).unwrap(),
        b"uploaded bytes"
    );
    assert_eq!(names(&f.folder.join("docs")), ["photo.txt"]);

    let (status, body) = upload(&app, Some(admin()), "docs", "photo.txt", b"other").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "exists");
    assert_eq!(
        std::fs::read(f.folder.join("docs").join("photo.txt")).unwrap(),
        b"uploaded bytes"
    );
    assert_eq!(names(&f.folder.join("docs")), ["photo.txt"]);
}

#[tokio::test]
async fn an_oversize_upload_is_refused_with_the_node_message_and_leaves_nothing() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    // One byte over the cap, sent in 1 MiB pieces so the test does not hold it all in one buffer.
    let chunk = vec![b'a'; 1024 * 1024];
    let mut pieces: Vec<Result<Bytes, io::Error>> = Vec::new();
    let boundary = "XGPBOUNDARY";
    pieces.push(Ok(Bytes::from(format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    ))));
    for _ in 0..100 {
        pieces.push(Ok(Bytes::from(chunk.clone())));
    }
    pieces.push(Ok(Bytes::from_static(b"a")));
    pieces.push(Ok(Bytes::from(format!("\r\n--{boundary}--\r\n"))));
    let body = Body::from_stream(tokio_stream::iter(pieces));
    let (status, bytes) = call(
        &app,
        "POST",
        &url("upload?dir="),
        Some(admin()),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        body,
    )
    .await;
    let reply: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{reply}");
    assert_eq!(
        reply["error"],
        "That file is too large \u{2014} the limit is 100 MB."
    );
    assert!(reply.get("code").is_none());
    assert!(names(&f.folder).is_empty(), "{:?}", names(&f.folder));
}

#[tokio::test]
async fn an_upload_interrupted_midway_leaves_no_partial_file() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    let boundary = "XGPBOUNDARY";
    let pieces: Vec<Result<Bytes, io::Error>> = vec![
        Ok(Bytes::from(format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"half.txt\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        ))),
        Ok(Bytes::from(vec![b'h'; 4096])),
        Err(io::Error::other("the connection was cut")),
    ];
    let (status, bytes) = call(
        &app,
        "POST",
        &url("upload?dir="),
        Some(admin()),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        Body::from_stream(tokio_stream::iter(pieces)),
    )
    .await;
    let reply: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["error"], "That upload could not be read.");
    assert!(
        names(&f.folder).is_empty(),
        "a part file was left: {:?}",
        names(&f.folder)
    );
}

#[tokio::test]
async fn launcher_files_are_refused_for_anyone_but_an_administrator() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    std::fs::write(f.folder.join("a.txt"), "hello").unwrap();
    std::fs::create_dir_all(f.folder.join("pack")).unwrap();
    std::fs::write(f.folder.join("pack").join("b.txt"), "b").unwrap();

    for name in ["x.bat", "Run.CMD", "a.ps1", "x.exe", "x.dll"] {
        let (status, body) = json_call(
            &app,
            "PUT",
            &url("write"),
            Some(editor()),
            Some(json!({"path": name, "content": "echo hi"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{name}");
        assert_eq!(body["code"], "restricted_type", "{name}");
        assert!(!f.folder.join(name).exists(), "{name}");
    }

    let (status, body) = upload(&app, Some(editor()), "", "x.exe", b"MZ").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "restricted_type");
    assert_eq!(
        names(&f.folder),
        ["a.txt", "pack"],
        "no part file may remain"
    );

    let (status, body) = json_call(
        &app,
        "POST",
        &url("rename"),
        Some(editor()),
        Some(json!({"from": "a.txt", "to": "y.vbs"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "restricted_type");
    assert!(f.folder.join("a.txt").exists());

    let (status, body) = json_call(
        &app,
        "POST",
        &url("mkdir"),
        Some(editor()),
        Some(json!({"path": "run.bat"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "restricted_type");

    let (status, body) = json_call(
        &app,
        "POST",
        &url("extract"),
        Some(editor()),
        Some(json!({"path": "a.txt"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
    assert_eq!(body["error"], "Only an administrator can unpack a zip.");

    // A name that only looks like one is fine, and an administrator may save a launcher.
    let (status, _) = json_call(
        &app,
        "PUT",
        &url("write"),
        Some(editor()),
        Some(json!({"path": "x.txt", "content": "fine"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = json_call(
        &app,
        "PUT",
        &url("write"),
        Some(admin()),
        Some(json!({"path": "x.bat", "content": "echo hi"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(f.folder.join("x.bat").is_file());
}

#[tokio::test]
async fn a_zip_unpacks_beside_itself_for_an_administrator() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    let zip = zip_of(&[("pack/a.txt", b"A"), ("pack/sub/b.txt", b"B")]);
    let (status, _) = upload(&app, Some(admin()), "", "bundle.zip", &zip).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = json_call(
        &app,
        "POST",
        &url("extract"),
        Some(admin()),
        Some(json!({"path": "bundle.zip"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["files"], 2);
    assert_eq!(
        std::fs::read_to_string(f.folder.join("pack").join("a.txt")).unwrap(),
        "A"
    );
    assert_eq!(
        std::fs::read_to_string(f.folder.join("pack").join("sub").join("b.txt")).unwrap(),
        "B"
    );

    // An entry that would land on the panel's own items is refused before anything is written.
    let hostile = zip_of(&[("ok.txt", b"ok"), (".godlypanel-trash/x.txt", b"x")]);
    upload(&app, Some(admin()), "", "hostile.zip", &hostile).await;
    let (status, body) = json_call(
        &app,
        "POST",
        &url("extract"),
        Some(admin()),
        Some(json!({"path": "hostile.zip"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "unsafe_archive");
    assert!(!f.folder.join("ok.txt").exists());
}

#[tokio::test]
async fn the_trash_moves_lists_restores_and_empties() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    std::fs::write(f.folder.join("gone.txt"), "keep me").unwrap();

    let (status, body) = json_call(
        &app,
        "POST",
        &url("delete"),
        Some(admin()),
        Some(json!({"path": "gone.txt"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let trash_id = body["trashId"].as_str().unwrap().to_string();
    assert!(!f.folder.join("gone.txt").exists());

    let (status, body) = json_call(&app, "GET", &url("trash"), Some(admin()), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"][0]["id"], trash_id);
    assert_eq!(body["items"][0]["originalPath"], "gone.txt");

    let (status, body) = json_call(
        &app,
        "POST",
        &url("trash/restore"),
        Some(admin()),
        Some(json!({"id": trash_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["path"], "gone.txt");
    assert_eq!(
        std::fs::read_to_string(f.folder.join("gone.txt")).unwrap(),
        "keep me"
    );

    json_call(
        &app,
        "POST",
        &url("delete"),
        Some(admin()),
        Some(json!({"path": "gone.txt"})),
    )
    .await;
    let (status, body) = json_call(
        &app,
        "POST",
        &url("trash/purge"),
        Some(admin()),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["removed"], 1);

    // The trash is the panel's own: a viewer may read it no more than an editor may.
    let (status, _) = json_call(&app, "GET", &url("trash"), Some(editor()), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_file_downloads_as_it_is_and_a_folder_as_a_zip() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    std::fs::write(f.folder.join("notes.txt"), "second").unwrap();
    std::fs::create_dir_all(f.folder.join("pack").join("sub")).unwrap();
    std::fs::write(f.folder.join("pack").join("a.txt"), "A").unwrap();
    std::fs::write(f.folder.join("pack").join("sub").join("b.txt"), "B").unwrap();

    let (status, bytes) = call(
        &app,
        "GET",
        &url("download?path=notes.txt"),
        Some(admin()),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"second");

    let res = {
        let mut req = HttpRequest::builder()
            .method("GET")
            .uri(url("download?path=pack"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(Auth(Some(admin())));
        app.clone().oneshot(req).await.unwrap()
    };
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("application/zip"));
    assert!(res.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains("pack.zip"));
    let zip = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let names = zip_names(&zip);
    assert!(names.contains(&"a.txt".to_string()), "{names:?}");
    assert!(names.contains(&"sub/b.txt".to_string()), "{names:?}");
}

#[tokio::test]
async fn a_downloaded_folder_leaves_no_temp_copy_once_it_is_dropped() {
    let f = fixture().await;
    std::fs::create_dir_all(f.folder.join("pack")).unwrap();
    std::fs::write(f.folder.join("pack").join("a.txt"), "A").unwrap();
    let prepared = transfer::prepare_download(&f.folder, "pack").ok().unwrap();
    let file: PathBuf = prepared.file.clone();
    assert!(file.is_file());
    drop(prepared);
    assert!(!file.exists(), "the temp zip outlived its download");
    assert!(
        !file.parent().unwrap().exists(),
        "the temp folder outlived its download"
    );
}

#[tokio::test]
async fn json_bodies_are_read_the_way_express_reads_them() {
    let f = fixture().await;
    let app = routes(f.host.clone());
    let (status, body) = call(
        &app,
        "PUT",
        &url("write"),
        Some(admin()),
        Some("application/json"),
        Body::from("{not json"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"],
        "That request wasn't valid JSON."
    );

    let big = json!({"path": "big.txt", "content": "x".repeat(101 * 1024)}).to_string();
    let (status, body) = call(
        &app,
        "PUT",
        &url("write"),
        Some(admin()),
        Some("application/json"),
        Body::from(big),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"],
        "request entity too large"
    );
    assert!(!f.folder.join("big.txt").exists());

    // A key sent twice is refused, as an array is in Node.
    let (status, body) =
        json_call(&app, "GET", &url("list?path=a&path=b"), Some(admin()), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_input");

    // A value that is not text is refused too.
    let (status, body) = json_call(
        &app,
        "PUT",
        &url("write"),
        Some(admin()),
        Some(json!({"path": ["a.txt"], "content": "y"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "bad_input");
}

/// Makes a link to a folder, as a symbolic link where the system allows it and as a junction on Windows otherwise.
fn make_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return true;
        }
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }
}

/// A zip with the given entries, written by gp-archive from a folder built for the test.
fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    for (name, bytes) in entries {
        let path = src.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let out = dir.path().join("out.zip");
    gp_archive::create_zip(&src, &out, &gp_archive::ZipOptions::default()).unwrap();
    std::fs::read(out).unwrap()
}

/// The entry names in a zip's bytes, read back with gp-archive.
fn zip_names(bytes: &[u8]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("listed.zip");
    std::fs::write(&path, bytes).unwrap();
    gp_archive::inspect(&path)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}
