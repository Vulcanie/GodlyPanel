//! The internal API the Node app drives the process engine through: the key, the job locks, the stream events and the snapshot.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use gp_api::host::ProcessHost;
use gp_api::hub::Viewer;
use gp_api::state::AppState;
use gp_core::paths::DataDirs;
use gp_games::Profiles;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Fixture {
    _root: tempfile::TempDir,
    host: Arc<ProcessHost>,
    addr: SocketAddr,
    key: String,
}

async fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let dirs = DataDirs::new(root.path().join("data"), root.path().join("secrets"), None);
    std::fs::create_dir_all(&dirs.data_dir).unwrap();
    std::fs::write(
        dirs.data_dir.join("servers.json"),
        json!({ "servers": [{ "name": "Alpha", "type": "conan" }] }).to_string(),
    )
    .unwrap();
    let state = Arc::new(AppState::open(dirs).unwrap());
    let profiles = Profiles::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games/runtime/profiles.toml"),
    )
    .unwrap();
    let host = ProcessHost::new(state.clone(), Arc::new(profiles));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(gp_api::internal::serve(listener, host.clone()));
    Fixture {
        key: state.secrets.proxy_key.clone(),
        _root: root,
        host,
        addr,
    }
}

impl Fixture {
    async fn call(&self, method: &str, path: &str, key: Option<&str>, body: Value) -> (u16, Value) {
        let body = body.to_string();
        let key_line = key.map_or(String::new(), |k| format!("x-gp-proxy-key: {k}\r\n"));
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{key_line}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.unwrap();
        let text = String::from_utf8_lossy(&out).into_owned();
        let status = text.split(' ').nth(1).unwrap().parse().unwrap();
        let json = text
            .split_once("\r\n\r\n")
            .and_then(|(_, b)| serde_json::from_str(b).ok())
            .unwrap_or(Value::Null);
        (status, json)
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        self.call("GET", path, Some(&self.key), Value::Null).await
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.call("POST", path, Some(&self.key), body).await
    }
}

fn viewer(role: &str, user: &str) -> Viewer {
    Viewer {
        user_id: Some(user.into()),
        sid: Some(format!("sid-{user}")),
        role: Some(role.into()),
        servers: None,
        server_roles: None,
    }
}

#[tokio::test]
async fn nothing_is_answered_without_the_shared_key() {
    let f = fixture().await;
    assert_eq!(
        f.call("GET", "/internal/health", None, Value::Null).await.0,
        404
    );
    assert_eq!(
        f.call("GET", "/internal/health", Some("wrong"), Value::Null)
            .await
            .0,
        404
    );
    let (status, body) = f.get("/internal/health").await;
    assert_eq!(status, 200);
    assert_eq!(body["owner"], "rust");
    assert_eq!(body["servers"], 1);
}

#[tokio::test]
async fn a_job_lock_is_held_until_released_and_shows_in_the_snapshot() {
    let f = fixture().await;
    let (status, got) = f
        .post(
            "/internal/ops/acquire",
            json!({"name": "Alpha", "op": "backup"}),
        )
        .await;
    assert_eq!(status, 200);
    let token = got["token"].as_str().unwrap().to_string();

    let (status, busy) = f
        .post(
            "/internal/ops/acquire",
            json!({"name": "Alpha", "op": "restart"}),
        )
        .await;
    assert_eq!(status, 409);
    assert_eq!(busy["code"], "server_busy");
    assert_eq!(busy["op"], "backup");

    let snap = f.get("/internal/snapshot").await.1;
    assert_eq!(snap["ops"]["Alpha"]["op"], "backup");
    assert_eq!(snap["statuses"]["Alpha"]["online"], false);

    assert_eq!(
        f.post(
            "/internal/ops/label",
            json!({"token": token, "op": "restore"})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        f.get("/internal/snapshot").await.1["ops"]["Alpha"]["op"],
        "restore"
    );

    let (_, cancelled) = f
        .post("/internal/ops/cancel", json!({"name": "Alpha"}))
        .await;
    assert_eq!(cancelled["cancelled"], true);
    let (status, renewed) = f.post("/internal/ops/renew", json!({"token": token})).await;
    assert_eq!((status, &renewed["cancelled"]), (200, &json!(true)));

    let (_, released) = f
        .post("/internal/ops/release", json!({"token": token}))
        .await;
    assert_eq!(released["released"], true);
    assert_eq!(
        f.post("/internal/ops/renew", json!({"token": token}))
            .await
            .0,
        404
    );
    assert_eq!(
        f.post(
            "/internal/ops/acquire",
            json!({"name": "Alpha", "op": "restart"})
        )
        .await
        .0,
        200
    );
}

#[tokio::test]
async fn a_job_can_wait_for_the_lock() {
    let f = fixture().await;
    let (_, first) = f
        .post(
            "/internal/ops/acquire",
            json!({"name": "Alpha", "op": "backup"}),
        )
        .await;
    let token = first["token"].as_str().unwrap().to_string();
    let waiting = f.post(
        "/internal/ops/acquire",
        json!({"name": "Alpha", "op": "update", "wait": 5000}),
    );
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        f.post("/internal/ops/release", json!({"token": token}))
            .await
    };
    let ((status, got), _) = tokio::join!(waiting, release);
    assert_eq!(status, 200, "{got}");
    assert!(got["token"].is_string());
}

#[tokio::test]
async fn events_reach_only_their_audience_and_streams_can_be_cut() {
    let f = fixture().await;
    let connect = |role: &str, user: &str| {
        f.host
            .hub
            .connect(viewer(role, user), None, None, 32, usize::MAX)
            .unwrap()
    };
    let (mut admin, mut guest) = (connect("admin", "u1"), connect("guest", "u2"));
    admin.try_recv().unwrap();
    guest.try_recv().unwrap();

    let say =
        |kind: &str, audience: Value| json!({"payload": {"type": kind}, "audience": audience});
    f.post("/internal/events", say("secret", json!({"kind": "admin"})))
        .await;
    f.post("/internal/events", say("news", json!({"kind": "all"})))
        .await;
    f.post("/internal/events", json!({"payload": {"type": "plain"}}))
        .await;
    assert!(admin.try_recv().unwrap().contains("secret"));
    assert!(admin.try_recv().unwrap().contains("news"));
    assert!(admin.try_recv().unwrap().contains("plain"));
    assert!(guest.try_recv().unwrap().contains("news"));
    assert!(guest.try_recv().unwrap().contains("plain"));
    assert!(guest.try_recv().is_err());

    assert_eq!(
        f.post("/internal/events", json!({"payload": 5})).await.0,
        400
    );
    assert_eq!(
        f.post("/internal/events", say("x", json!({"kind": "nobody"})))
            .await
            .0,
        400
    );

    assert_eq!(f.post("/internal/streams/drop", json!({})).await.0, 400);
    let (_, dropped) = f
        .post("/internal/streams/drop", json!({"userId": "u2"}))
        .await;
    assert_eq!(dropped["dropped"], 1);
    let (_, dropped) = f
        .post("/internal/streams/drop", json!({"sid": "sid-u1"}))
        .await;
    assert_eq!(dropped["dropped"], 1);
    assert_eq!(f.host.hub.count(), 0);
}

#[tokio::test]
async fn activity_written_here_is_handed_to_node_in_order() {
    let f = fixture().await;
    assert_eq!(f.get("/internal/feed?after=0").await.1["events"], json!([]));
    f.host.feed.push(json!({"type": "server.crashed"}));
    f.host.feed.push(json!({"type": "server.restarted"}));
    let (_, feed) = f.get("/internal/feed?after=0").await;
    assert_eq!(feed["last"], 2);
    assert_eq!(feed["events"][1]["event"]["type"], "server.restarted");
    let (_, rest) = f.get("/internal/feed?after=1").await;
    assert_eq!(rest["events"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_server_that_is_not_running_says_so_and_unknown_ones_are_not_found() {
    let f = fixture().await;
    let (status, state) = f
        .get("/internal/process/Alpha/state?seenOnline=false")
        .await;
    assert_eq!(status, 200);
    assert_eq!(state["running"], false);
    assert_eq!(state["pid"], Value::Null);
    assert_eq!(state["intent"], Value::Null);

    assert_eq!(f.get("/internal/process/Nope/state").await.0, 404);
    assert_eq!(
        f.post("/internal/process/Nope/start", json!({})).await.0,
        404
    );
    assert_eq!(
        f.post("/internal/process/Nope/poll", json!({})).await.0,
        404
    );

    let (status, polled) = f.post("/internal/process/Alpha/poll", json!({})).await;
    assert_eq!((status, &polled["online"]), (200, &json!(false)));
    assert_eq!(
        f.post("/internal/process/Alpha/reset-recovery", json!({}))
            .await
            .0,
        200
    );
    assert_eq!(
        f.post("/internal/process/Alpha/forget", json!({})).await.0,
        200
    );
}
