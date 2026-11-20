#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The account routes, run over a temp data folder with a signed-in identity put in place of the middleware.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Extension;
use gp_core::paths::DataDirs;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::invite::Invites;
use super::{router, Accounts};
use crate::identity::{Auth, Identity};
use crate::state::AppState;

struct Harness {
    _dir: tempfile::TempDir,
    acc: Arc<Accounts>,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let dirs = DataDirs::new(dir.path().join("data"), dir.path().join("secrets"), None);
    let state = Arc::new(AppState::open(dirs).unwrap());
    let file = state
        .dirs
        .data_dir
        .join("state")
        .join("community-invite.json");
    let acc = Arc::new(Accounts {
        invites: Arc::new(Invites::open(file)),
        state,
    });
    Harness { _dir: dir, acc }
}

fn identity(role: &str, name: &str) -> Identity {
    Identity {
        id: format!("id-{name}"),
        username: name.to_string(),
        role: role.to_string(),
        servers: None,
        server_roles: None,
        sid: format!("sid-{name}"),
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

/// One request through the account routes, as `who` (or nobody) from `ip`.
async fn call(
    acc: &Arc<Accounts>,
    who: Option<&Identity>,
    ip: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Reply {
    let addr: SocketAddr = format!("{ip}:4000").parse().unwrap();
    let app = router(acc.clone())
        .layer(Extension(Auth(who.cloned())))
        .layer(Extension(ConnectInfo(addr)));
    let mut builder = Request::builder().method(method).uri(uri);
    let payload = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let res = app.oneshot(builder.body(payload).unwrap()).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Reply {
        status,
        headers,
        body,
    }
}

async fn admin_call(acc: &Arc<Accounts>, method: &str, uri: &str, body: Option<Value>) -> Reply {
    call(
        acc,
        Some(&identity("admin", "root")),
        "127.0.0.1",
        method,
        uri,
        body,
    )
    .await
}

/// Makes the first admin through the setup route and returns their id.
async fn first_admin(acc: &Arc<Accounts>) -> String {
    let res = call(
        acc,
        None,
        "127.0.0.1",
        "POST",
        "/api/setup/admin",
        Some(json!({"username": "root", "password": "correct horse 9"})),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert!(res.headers.get("set-cookie").is_some());
    let users = admin_call(acc, "GET", "/api/users", None).await;
    users.body[0]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn setup_is_local_once_and_signs_the_admin_in() {
    let h = harness();
    let far = call(
        &h.acc,
        None,
        "10.0.0.2",
        "GET",
        "/api/setup/folder-defaults",
        None,
    )
    .await;
    assert_eq!(far.status, StatusCode::FORBIDDEN);
    assert_eq!(far.body["code"], "setup_local_only");

    let defaults = call(
        &h.acc,
        None,
        "127.0.0.1",
        "GET",
        "/api/setup/folder-defaults",
        None,
    )
    .await;
    assert_eq!(defaults.status, StatusCode::OK);
    assert_eq!(defaults.body["usingDefault"], true);

    let weak = call(
        &h.acc,
        None,
        "127.0.0.1",
        "POST",
        "/api/setup/admin",
        Some(json!({"username": "root", "password": "password"})),
    )
    .await;
    assert_eq!(weak.status, StatusCode::BAD_REQUEST);
    assert!(weak.body["error"].as_str().unwrap().contains("most common"));

    first_admin(&h.acc).await;
    let again = call(
        &h.acc,
        None,
        "127.0.0.1",
        "POST",
        "/api/setup/admin",
        Some(json!({"username": "x", "password": "y"})),
    )
    .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn users_are_admin_only_and_keep_the_last_admin() {
    let h = harness();
    let root = first_admin(&h.acc).await;

    let anon = call(&h.acc, None, "127.0.0.1", "GET", "/api/users", None).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    let guest = identity("guest", "gina");
    let refused = call(&h.acc, Some(&guest), "127.0.0.1", "GET", "/api/users", None).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);

    let listed = admin_call(&h.acc, "GET", "/api/users", None).await;
    assert!(listed.body[0].get("passwordHash").is_none());

    let made = admin_call(
        &h.acc,
        "POST",
        "/api/users",
        Some(json!({"username": "ann", "password": "correct horse 9", "role": "moderator"})),
    )
    .await;
    assert_eq!(made.status, StatusCode::OK);
    let ann = made.body["id"].as_str().unwrap().to_string();

    let dup = admin_call(
        &h.acc,
        "POST",
        "/api/users",
        Some(json!({"username": "ANN", "password": "correct horse 9"})),
    )
    .await;
    assert_eq!(dup.status, StatusCode::BAD_REQUEST);
    assert_eq!(dup.body["error"], "A user named \"ANN\" already exists.");

    let last = admin_call(
        &h.acc,
        "PUT",
        &format!("/api/users/{root}/role"),
        Some(json!({"role": "guest"})),
    )
    .await;
    assert_eq!(
        last.body["error"],
        "Cannot change the role of the only admin account."
    );

    let servers = admin_call(
        &h.acc,
        "PUT",
        &format!("/api/users/{ann}/servers"),
        Some(json!({"servers": ["alpha", "alpha"]})),
    )
    .await;
    assert_eq!(servers.body["servers"], json!(["alpha"]));

    let disabled = admin_call(
        &h.acc,
        "PUT",
        &format!("/api/users/{ann}/disabled"),
        Some(json!({"disabled": true})),
    )
    .await;
    assert_eq!(disabled.body["disabled"], true);

    let short = admin_call(
        &h.acc,
        "PUT",
        &format!("/api/users/{ann}/password"),
        Some(json!({"password": "short"})),
    )
    .await;
    assert_eq!(short.status, StatusCode::BAD_REQUEST);

    let gone = admin_call(&h.acc, "DELETE", "/api/users/nobody", None).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert_eq!(gone.body["error"], "No such user.");

    let deleted = admin_call(&h.acc, "DELETE", &format!("/api/users/{ann}"), None).await;
    assert_eq!(deleted.body["success"], true);
}

#[tokio::test]
async fn roles_are_made_checked_and_guarded() {
    let h = harness();
    first_admin(&h.acc).await;

    let listed = admin_call(&h.acc, "GET", "/api/roles", None).await;
    assert_eq!(listed.body["roles"].as_array().unwrap().len(), 3);
    assert_eq!(listed.body["permissions"].as_array().unwrap().len(), 22);
    assert_eq!(listed.body["commandPresets"].as_array().unwrap().len(), 3);

    let made = admin_call(
        &h.acc,
        "POST",
        "/api/roles",
        Some(json!({"name": "Helper", "permissions": ["server.logs"], "commandScope": {"mode": "allow", "patterns": ["list"]}})),
    )
    .await;
    assert_eq!(made.status, StatusCode::OK);
    let id = made.body["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("r-") && id.len() == 10);

    let clash = admin_call(
        &h.acc,
        "POST",
        "/api/roles",
        Some(json!({"name": "moderator", "permissions": []})),
    )
    .await;
    assert_eq!(
        clash.body["error"],
        "There is already a role called \"moderator\"."
    );

    let locked = admin_call(
        &h.acc,
        "PUT",
        "/api/roles/admin",
        Some(json!({"name": "Boss"})),
    )
    .await;
    assert_eq!(locked.status, StatusCode::CONFLICT);
    assert_eq!(locked.body["code"], "role_locked");

    let renamed = admin_call(
        &h.acc,
        "PUT",
        &format!("/api/roles/{id}"),
        Some(json!({"name": "Helpers"})),
    )
    .await;
    assert_eq!(renamed.body["name"], "Helpers");

    let user = admin_call(
        &h.acc,
        "POST",
        "/api/users",
        Some(json!({"username": "hal", "password": "correct horse 9", "role": id})),
    )
    .await;
    assert_eq!(user.status, StatusCode::OK);
    let busy = admin_call(&h.acc, "DELETE", &format!("/api/roles/{id}"), None).await;
    assert_eq!(busy.body["code"], "role_in_use");

    let moderator = identity("moderator", "mo");
    let no_manage = call(
        &h.acc,
        Some(&moderator),
        "127.0.0.1",
        "GET",
        "/api/roles",
        None,
    )
    .await;
    assert_eq!(no_manage.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_community_code_joins_and_slows_guessing() {
    let h = harness();
    first_admin(&h.acc).await;

    let closed = call(&h.acc, None, "10.0.0.9", "GET", "/api/auth/join", None).await;
    assert_eq!(closed.body["open"], false);

    let on = admin_call(
        &h.acc,
        "PUT",
        "/api/users/invite",
        Some(json!({"enabled": true, "maxJoins": 1})),
    )
    .await;
    assert_eq!(on.body["open"], true);
    let code = on.body["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 9);

    for _ in 0..8 {
        let wrong = call(
            &h.acc,
            None,
            "10.0.0.9",
            "POST",
            "/api/auth/join",
            Some(json!({"code": "NOPE-NOPE", "username": "bob", "password": "correct horse 9"})),
        )
        .await;
        assert_eq!(wrong.body["code"], "bad_code");
    }
    let blocked = call(
        &h.acc,
        None,
        "10.0.0.9",
        "POST",
        "/api/auth/join",
        Some(json!({"code": code, "username": "bob", "password": "correct horse 9"})),
    )
    .await;
    assert_eq!(blocked.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(blocked.headers.get("retry-after").unwrap(), "60");

    let fine = call(&h.acc, None, "10.0.0.10", "POST", "/api/auth/join", Some(json!({"code": code.to_lowercase().replace('-', " "), "username": "cyd", "password": "correct horse 9"}))).await;
    assert_eq!(fine.status, StatusCode::OK, "{}", fine.body);
    assert_eq!(fine.body["user"]["role"], "guest");
    assert!(fine.headers.get("set-cookie").is_some());

    let full = call(
        &h.acc,
        None,
        "10.0.0.11",
        "POST",
        "/api/auth/join",
        Some(json!({"code": code, "username": "dee", "password": "correct horse 9"})),
    )
    .await;
    assert_eq!(full.body["code"], "closed");
}

#[tokio::test]
async fn a_bad_invite_limit_is_refused_with_node_s_message() {
    let h = harness();
    first_admin(&h.acc).await;
    let bad = admin_call(
        &h.acc,
        "PUT",
        "/api/users/invite",
        Some(json!({"expiresInDays": 400})),
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad.body["error"],
        "Choose between 1 and 365 days, or no limit."
    );
}

#[tokio::test]
async fn the_folder_check_refuses_a_relative_path() {
    let h = harness();
    let res = call(
        &h.acc,
        None,
        "127.0.0.1",
        "POST",
        "/api/setup/check-folder",
        Some(json!({"path": "games"})),
    )
    .await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["ok"], false);
    assert_eq!(
        res.body["errors"][0],
        "Use a full path, like D:\\GameServers."
    );
}
