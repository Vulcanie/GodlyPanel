//! The routes the daemon answers itself, driven over a real socket.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use gp_api::content::ContentHost;
use gp_api::host::ProcessHost;
use gp_api::integrations::IntegrationsHost;
use gp_api::lan_only::LanPolicy;
use gp_api::ops_routes::OpsHost;
use gp_api::panel::PanelHost;
use gp_api::router::{build_app, AppConfig};
use gp_api::state::AppState;
use gp_auth::users::NewUser;
use gp_core::paths::DataDirs;
use gp_games::Profiles;
use gp_install::servers_store::ServerStore;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
    /// `gp_session=...` from the last `Set-Cookie`, ready to send back; `None` if none was set.
    fn cookie(&self) -> Option<String> {
        self.head
            .lines()
            .rev()
            .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
            .map(|l| l[11..].trim().split(';').next().unwrap_or("").to_string())
    }
    fn header(&self, name: &str) -> Option<String> {
        let prefix = format!("{}:", name.to_ascii_lowercase());
        self.head
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with(&prefix))
            .map(|l| l[prefix.len()..].trim().to_string())
    }
}

async fn serve(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    addr
}

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<&Value>,
) -> Reply {
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nUser-Agent: Mozilla/5.0 (X11; Linux x86_64) Firefox/120\r\n"
    );
    if let Some(c) = cookie {
        raw.push_str(&format!("Cookie: {c}\r\n"));
    }
    if !body.is_empty() {
        raw.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    raw.push_str("\r\n");
    raw.push_str(&body);
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(raw.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        head: head.to_string(),
        body: body.to_string(),
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    addr: SocketAddr,
}

async fn harness(with_admin: bool) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let dirs = DataDirs::new(dir.path().join("data"), dir.path().join("secrets"), None);
    let state = Arc::new(AppState::open(dirs).unwrap());
    if with_admin {
        let hash = gp_auth::password::hash("correct horse battery").unwrap();
        state
            .users_write()
            .create(
                NewUser {
                    username: "ann".into(),
                    password_hash: hash,
                    role: "admin".into(),
                    servers: Value::Null,
                },
                |_| true,
            )
            .unwrap();
    }
    let addr = serve(build_app(
        AppConfig::with_policy(LanPolicy::default(), Vec::new(), None).with_state(state.clone()),
    ))
    .await;
    Harness {
        _dir: dir,
        state,
        addr,
    }
}

async fn sign_in(h: &Harness) -> String {
    let r = send(
        h.addr,
        "POST",
        "/api/auth/login",
        None,
        Some(&json!({"username":"Ann","password":"correct horse battery"})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.cookie().unwrap()
}

fn log_text(h: &Harness) -> String {
    std::fs::read_to_string(h.state.dirs.data_dir.join("state/activity.jsonl")).unwrap_or_default()
}

#[tokio::test]
async fn setup_status_follows_the_accounts() {
    let h = harness(false).await;
    let r = send(h.addr, "GET", "/api/setup/status", None, None).await;
    assert_eq!(r.json(), json!({"setupRequired": true}));
    let r = send(
        h.addr,
        "POST",
        "/api/auth/login",
        None,
        Some(&json!({"username":"a","password":"b"})),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (409, json!("setup_required"))
    );
    let r = send(h.addr, "GET", "/api/auth/me", None, None).await;
    assert_eq!(r.status, 401);
    assert_eq!(
        r.json(),
        json!({"error":"Not signed in.","code":"setup_required","setupRequired":true})
    );
}

#[tokio::test]
async fn sign_in_me_sessions_and_sign_out() {
    let h = harness(true).await;

    let r = send(
        h.addr,
        "POST",
        "/api/auth/login",
        None,
        Some(&json!({"username":"ann"})),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (400, json!("Username and password are required."))
    );
    let r = send(
        h.addr,
        "POST",
        "/api/auth/login",
        None,
        Some(&json!({"username":"ann","password":"nope nope nope"})),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (401, json!("Incorrect username or password."))
    );

    let cookie = sign_in(&h).await;
    let me = send(h.addr, "GET", "/api/auth/me", Some(&cookie), None).await;
    assert_eq!(me.status, 200);
    let me = me.json();
    let u = &me["user"];
    assert_eq!(
        (u["username"].clone(), u["roleName"].clone()),
        (json!("ann"), json!("Administrator"))
    );
    assert_eq!(u["permissions"].as_array().unwrap().len(), 22);
    assert!(u["servers"].is_null() && u["serverPermissions"] == json!({}));

    let list = send(h.addr, "GET", "/api/auth/sessions", Some(&cookie), None)
        .await
        .json();
    let rows = list["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0]["current"].clone(), rows[0]["device"].clone()),
        (json!(true), json!("Firefox on Linux"))
    );

    let all = send(h.addr, "GET", "/api/users/sessions", Some(&cookie), None).await;
    assert_eq!(all.json()["sessions"].as_array().unwrap().len(), 1);
    let log = log_text(&h);
    assert!(
        log.contains("\"auth.failed\"") && log.contains("ann (admin) signed in."),
        "{log}"
    );

    let out = send(h.addr, "POST", "/api/auth/logout", Some(&cookie), None).await;
    assert_eq!(out.json(), json!({"success": true}));
    assert!(out.cookie().unwrap().starts_with("gp_session="));
    let again = send(h.addr, "GET", "/api/auth/me", Some(&cookie), None).await;
    assert_eq!(again.status, 401);
}

#[tokio::test]
async fn other_sign_ins_can_be_ended() {
    let h = harness(true).await;
    let a = sign_in(&h).await;
    let b = sign_in(&h).await;
    assert_ne!(a, b);
    let r = send(
        h.addr,
        "POST",
        "/api/auth/sessions/revoke-others",
        Some(&a),
        None,
    )
    .await;
    assert_eq!(r.json()["revoked"], json!(1));
    assert_eq!(
        send(h.addr, "GET", "/api/auth/me", Some(&b), None)
            .await
            .status,
        401
    );
    assert_eq!(
        send(h.addr, "GET", "/api/auth/me", Some(&a), None)
            .await
            .status,
        200
    );
    let r = send(h.addr, "DELETE", "/api/auth/sessions/nope", Some(&a), None).await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (404, json!("not_found"))
    );
    let r = send(
        h.addr,
        "DELETE",
        "/api/users/missing/sessions",
        Some(&a),
        None,
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (404, json!("That account doesn't exist."))
    );
    let log = log_text(&h);
    assert!(
        log.contains("ann (admin): signed out everywhere else"),
        "{log}"
    );
}

#[tokio::test]
async fn too_many_wrong_passwords_are_refused() {
    let h = harness(true).await;
    for _ in 0..8 {
        let r = send(
            h.addr,
            "POST",
            "/api/auth/login",
            None,
            Some(&json!({"username":"ann","password":"wrong wrong"})),
        )
        .await;
        assert_eq!(r.status, 401);
    }
    let r = send(
        h.addr,
        "POST",
        "/api/auth/login",
        None,
        Some(&json!({"username":"ANN","password":"correct horse battery"})),
    )
    .await;
    assert_eq!(r.status, 429);
    assert_eq!(r.json()["code"], "rate_limited");
    assert!(r.json()["error"].as_str().unwrap().ends_with("minute(s)."));
    assert!(r.header("retry-after").is_some());
}

#[tokio::test]
async fn preferences_and_password_change() {
    let h = harness(true).await;
    let cookie = sign_in(&h).await;
    let r = send(
        h.addr,
        "PUT",
        "/api/auth/preferences",
        Some(&cookie),
        Some(&json!({"nonsense": true})),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (400, json!("Not a setting that can be kept: nonsense"))
    );
    let r = send(h.addr, "GET", "/api/auth/preferences", Some(&cookie), None).await;
    assert_eq!(r.json(), json!({"prefs": {}}));

    let change = |current: &'static str, new: &'static str| json!({"currentPassword": current, "newPassword": new});
    let r = send(
        h.addr,
        "POST",
        "/api/auth/change-password",
        Some(&cookie),
        Some(&change("bad bad bad", "brand new password")),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["error"].clone()),
        (403, json!("Your current password is incorrect."))
    );
    let r = send(
        h.addr,
        "POST",
        "/api/auth/change-password",
        Some(&cookie),
        Some(&change("correct horse battery", "short")),
    )
    .await;
    assert_eq!(r.status, 400);

    let other = sign_in(&h).await;
    let r = send(
        h.addr,
        "POST",
        "/api/auth/change-password",
        Some(&cookie),
        Some(&change("correct horse battery", "brand new password")),
    )
    .await;
    assert_eq!(r.json(), json!({"success": true}));
    let fresh = r.cookie().unwrap();
    assert_ne!(fresh, cookie);
    assert_eq!(
        send(h.addr, "GET", "/api/auth/me", Some(&fresh), None)
            .await
            .status,
        200
    );
    assert_eq!(
        send(h.addr, "GET", "/api/auth/me", Some(&cookie), None)
            .await
            .status,
        401
    );
    assert_eq!(
        send(h.addr, "GET", "/api/auth/me", Some(&other), None)
            .await
            .status,
        401
    );
}

#[tokio::test]
async fn admin_routes_need_sign_in_and_unknown_api_paths_are_not_found() {
    let h = harness(true).await;
    let r = send(h.addr, "GET", "/api/users/sessions", None, None).await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (401, json!("unauthenticated"))
    );

    for path in [
        "/api/users/abc",
        "/api/auth/join",
        "/api/auth/other",
        "/api/users/sessions/a/b",
        "/api/setup/admin",
    ] {
        let r = send(h.addr, "GET", path, None, None).await;
        assert_eq!(
            (r.status, r.json()["error"].clone()),
            (404, json!("API route not found")),
            "{path}"
        );
    }
}

/// The harness with the panel's own routes, over a stored server list.
async fn panel_harness(servers: Value) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let dirs = DataDirs::new(dir.path().join("data"), dir.path().join("secrets"), None);
    let state = Arc::new(AppState::open(dirs.clone()).unwrap());
    let hash = gp_auth::password::hash("correct horse battery").unwrap();
    let ann = NewUser {
        username: "ann".into(),
        password_hash: hash,
        role: "admin".into(),
        servers: Value::Null,
    };
    state.users_write().create(ann, |_| true).unwrap();
    let store = dirs.data_dir.join("servers.json");
    std::fs::write(
        &store,
        json!({"schemaVersion": 1, "servers": servers}).to_string(),
    )
    .unwrap();
    let games = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("games");
    let profiles = Arc::new(Profiles::load(&games.join("runtime").join("profiles.toml")).unwrap());
    let servers = ServerStore::open(store).await.unwrap();
    let process = ProcessHost::new(state.clone(), profiles);
    let content = ContentHost::new(state.clone(), dirs, servers, process.feed.clone());
    let ops = OpsHost::open(content.clone(), process.clone(), &games)
        .await
        .unwrap();
    let integrations = IntegrationsHost::open(ops.clone()).unwrap();
    let panel = PanelHost::new(state.clone(), content, process, ops, integrations);
    let addr = serve(build_app(
        AppConfig::with_policy(LanPolicy::default(), Vec::new(), None)
            .with_state(state.clone())
            .with_panel(panel),
    ))
    .await;
    Harness {
        _dir: dir,
        state,
        addr,
    }
}

#[tokio::test]
async fn saved_launch_options_change_how_a_pack_server_starts() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("srv");
    std::fs::create_dir_all(&folder).unwrap();
    let script = folder.join("Start_Valheim.bat");
    let line = |args: &str| {
        format!("@echo off\r\ncd /d \"%~dp0\"\r\nstart /MIN \"V\" valheim_server.exe {args}\r\n")
    };
    std::fs::write(&script, line("-port 2456")).unwrap();
    let entry = json!({
        "name": "V", "type": "valheim", "installDir": folder, "startScriptPath": script,
        "launch": {"exe": folder.join("valheim_server.exe"), "args": "-port 2456", "cwd": folder, "fromPack": true},
    });
    let h = panel_harness(json!([entry])).await;
    let cookie = sign_in(&h).await;
    let store = h.state.dirs.data_dir.join("servers.json");
    let save = |content: String| json!({"fileName": "Launch options", "content": content});
    let stored_args = || {
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        doc["servers"][0]["launch"]["args"].clone()
    };

    let edited = line("-port 2500 -name \"My World\" -motd \"50%% off\"");
    let r = send(
        h.addr,
        "POST",
        "/api/config/V",
        Some(&cookie),
        Some(&save(edited)),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        stored_args(),
        json!("-port 2500 -name \"My World\" -motd \"50% off\"")
    );

    let before = std::fs::read_to_string(&script).unwrap();
    let broken = "@echo off\r\necho nothing to start\r\n".to_string();
    let r = send(
        h.addr,
        "POST",
        "/api/config/V",
        Some(&cookie),
        Some(&save(broken)),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(std::fs::read_to_string(&script).unwrap(), before);
}
