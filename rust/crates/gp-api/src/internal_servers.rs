//! The content routes the Node app uses to read and write `servers.json` when the daemon owns content (`GP_CONTENT_OWNER=rust`,
//! ADR-013). They sit on the internal listener, behind the same proxy-key guard as the process routes, and are mounted only
//! when the daemon has a [`ContentHost`]; otherwise they do not exist and answer 404.
//!
//! Answers are JSON. Successful writes return the entry as written; a failure is `{error}` with 400 (bad body), 404 (no such
//! server), 409 (name taken) or 500 (the file could not be read or written).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_install::servers_store::StoreError;
use serde_json::{json, Value};

use crate::content::ContentHost;
use crate::internal::require_key_for;
use crate::routes::{error_response, json_response};

async fn require_key(
    State(content): State<Arc<ContentHost>>,
    req: Request,
    next: Next,
) -> Response {
    require_key_for(&content.state, req, next).await
}

fn store_error(err: &StoreError) -> Response {
    let status = match err {
        StoreError::Duplicate(_) => 409,
        StoreError::NotFound(_) => 404,
        StoreError::Invalid(_) => 400,
        StoreError::Storage(_) => 500,
    };
    error_response(status, &err.to_string(), None)
}

#[allow(clippy::result_large_err)]
fn body_value(body: &Bytes) -> Result<Value, Response> {
    serde_json::from_slice::<Value>(body)
        .map_err(|_| error_response(400, "The request body must be JSON.", None))
}

async fn list(State(content): State<Arc<ContentHost>>) -> Response {
    json_response(200, &json!({ "servers": content.servers.all().await }))
}

async fn get_by(content: &ContentHost, name: &str) -> Response {
    match content.servers.get(name).await {
        Some(server) => json_response(200, &json!({ "server": server })),
        None => store_error(&StoreError::NotFound(name.to_string())),
    }
}

async fn add(State(content): State<Arc<ContentHost>>, body: Bytes) -> Response {
    let entry = match body_value(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match content.servers.add(entry).await {
        Ok(server) => json_response(200, &json!({ "server": server })),
        Err(err) => store_error(&err),
    }
}

async fn add_many(State(content): State<Arc<ContentHost>>, body: Bytes) -> Response {
    let value = match body_value(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(entries) = value.get("entries").and_then(Value::as_array) else {
        return error_response(400, "entries must be a list.", None);
    };
    // The store checks every entry before it writes, so a bad one leaves the file as it was.
    match content.servers.add_many(entries.clone()).await {
        Ok(added) => json_response(200, &json!({ "added": added })),
        Err(err) => store_error(&err),
    }
}

async fn update_by(content: &ContentHost, name: &str, body: &Bytes) -> Response {
    let patch = match body_value(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match content.servers.update(name, patch).await {
        Ok(server) => json_response(200, &json!({ "server": server })),
        Err(err) => store_error(&err),
    }
}

async fn remove_by(content: &ContentHost, name: &str) -> Response {
    match content.servers.remove(name).await {
        Ok(()) => json_response(200, &json!({ "ok": true })),
        Err(err) => store_error(&err),
    }
}

async fn get_named(State(content): State<Arc<ContentHost>>, Path(name): Path<String>) -> Response {
    get_by(&content, &name).await
}

async fn update_named(
    State(content): State<Arc<ContentHost>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    update_by(&content, &name, &body).await
}

async fn remove_named(
    State(content): State<Arc<ContentHost>>,
    Path(name): Path<String>,
) -> Response {
    remove_by(&content, &name).await
}

// `/internal/servers/bulk` is a route of its own, so a server really named "bulk" cannot be reached through the name route
// by method. These three answer for it under its name, so every server can be read, changed and removed.
async fn get_bulk(State(content): State<Arc<ContentHost>>) -> Response {
    get_by(&content, "bulk").await
}

async fn update_bulk(State(content): State<Arc<ContentHost>>, body: Bytes) -> Response {
    update_by(&content, "bulk", &body).await
}

async fn remove_bulk(State(content): State<Arc<ContentHost>>) -> Response {
    remove_by(&content, "bulk").await
}

/// The content routes, guarded by the proxy key.
pub fn router(content: Arc<ContentHost>) -> Router {
    Router::new()
        .route("/internal/servers", get(list).post(add))
        .route(
            "/internal/servers/bulk",
            post(add_many)
                .get(get_bulk)
                .patch(update_bulk)
                .delete(remove_bulk),
        )
        .route(
            "/internal/servers/{name}",
            get(get_named).patch(update_named).delete(remove_named),
        )
        .layer(from_fn_with_state(content.clone(), require_key))
        .with_state(content)
}

/// Adds the content routes to `app` when the daemon owns content. With `None` the app is returned as it is, so the routes do not
/// exist and answer 404 (`GP_CONTENT_OWNER=node`).
pub fn mount(content: Option<Arc<ContentHost>>, app: Router) -> Router {
    match content {
        Some(content) => app
            .merge(router(content.clone()))
            .merge(crate::content_routes::creation::internal::router(content)),
        None => app,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    use axum::body::{to_bytes, Body};
    use axum::http::StatusCode;
    use gp_core::paths::DataDirs;
    use gp_install::servers_store::ServerStore;
    use tower::ServiceExt;

    use crate::host::Feed;
    use crate::state::AppState;

    struct Fixture {
        _dir: tempfile::TempDir,
        content: Arc<ContentHost>,
        key: String,
        path: PathBuf,
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let dirs = DataDirs::new(dir.path().join("data"), dir.path().join("secrets"), None);
        let path = dirs.data_dir.join("servers.json");
        let state = Arc::new(AppState::open(dirs).unwrap());
        let key = state.secrets.proxy_key.clone();
        let content = ContentHost::open(state, Arc::new(Feed::default()))
            .await
            .unwrap();
        content.spawn_background();
        Fixture {
            _dir: dir,
            content,
            key,
            path,
        }
    }

    async fn send(
        app: &Router,
        method: &str,
        uri: &str,
        key: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = axum::http::Request::builder().method(method).uri(uri);
        if let Some(key) = key {
            req = req.header("x-gp-proxy-key", key);
        }
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn app(f: &Fixture) -> Router {
        router(f.content.clone())
    }

    fn text(path: &std::path::Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[tokio::test]
    async fn add_list_get_round_trip() {
        let f = fixture().await;
        let app = app(&f);
        let (s, body) = send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Alpha", "port": 1})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["server"]["name"], "Alpha");
        assert_eq!(body["server"]["source"], "created");
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Beta"})),
        )
        .await;

        let (s, body) = send(&app, "GET", "/internal/servers", Some(&f.key), None).await;
        assert_eq!(s, StatusCode::OK);
        let names: Vec<&str> = body["servers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Alpha", "Beta"], "file order");

        let (s, body) = send(&app, "GET", "/internal/servers/Alpha", Some(&f.key), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["server"]["port"], 1);
        let (s, _) = send(&app, "GET", "/internal/servers/Nope", Some(&f.key), None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn duplicate_is_409_and_bad_bodies_are_400() {
        let f = fixture().await;
        let app = app(&f);
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Alpha"})),
        )
        .await;
        let (s, body) = send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Alpha"})),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert_eq!(body["error"], "A server named \"Alpha\" already exists.");

        let (s, _) = send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"port": 1})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "a name is needed");
        let (s, _) = send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!([1, 2])),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "an entry must be an object");
        let (s, _) = send(
            &app,
            "PATCH",
            "/internal/servers/Alpha",
            Some(&f.key),
            Some(json!("x")),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn bulk_skips_names_taken_and_is_all_or_nothing() {
        let f = fixture().await;
        let app = app(&f);
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Alpha"})),
        )
        .await;

        let (s, body) = send(
            &app,
            "POST",
            "/internal/servers/bulk",
            Some(&f.key),
            Some(json!({"entries": [{"name": "Alpha"}, {"name": "Beta"}, {"name": "Beta"}, {"name": "Gamma"}]})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let added: Vec<&str> = body["added"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        assert_eq!(added, ["Beta", "Gamma"]);
        assert_eq!(body["added"][0]["source"], "imported");

        let before = text(&f.path);
        let (s, _) = send(
            &app,
            "POST",
            "/internal/servers/bulk",
            Some(&f.key),
            Some(json!({"entries": [{"name": "Delta"}, {"port": 3}]})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(
            text(&f.path),
            before,
            "nothing written when one entry is bad"
        );
        let (s, _) = send(
            &app,
            "POST",
            "/internal/servers/bulk",
            Some(&f.key),
            Some(json!({"names": []})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn patch_merges_renames_and_reports_errors() {
        let f = fixture().await;
        let app = app(&f);
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Alpha", "type": "valheim"})),
        )
        .await;
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Beta"})),
        )
        .await;

        let (s, body) = send(
            &app,
            "PATCH",
            "/internal/servers/Alpha",
            Some(&f.key),
            Some(json!({"port": 2457})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["server"]["port"], 2457);
        assert_eq!(body["server"]["type"], "valheim");

        let (s, body) = send(
            &app,
            "PATCH",
            "/internal/servers/Alpha",
            Some(&f.key),
            Some(json!({"name": "Gamma"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["server"]["name"], "Gamma");

        let (s, body) = send(
            &app,
            "PATCH",
            "/internal/servers/Gamma",
            Some(&f.key),
            Some(json!({"name": "Beta"})),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert_eq!(body["error"], "A server named \"Beta\" already exists.");

        let (s, _) = send(
            &app,
            "PATCH",
            "/internal/servers/Nope",
            Some(&f.key),
            Some(json!({})),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn delete_round_trip() {
        let f = fixture().await;
        let app = app(&f);
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Alpha"})),
        )
        .await;
        let (s, body) = send(
            &app,
            "DELETE",
            "/internal/servers/Alpha",
            Some(&f.key),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["ok"], true);
        let (s, _) = send(
            &app,
            "DELETE",
            "/internal/servers/Alpha",
            Some(&f.key),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = send(&app, "GET", "/internal/servers/Alpha", Some(&f.key), None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_server_named_bulk_is_reachable_by_name() {
        let f = fixture().await;
        let app = app(&f);
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "bulk"})),
        )
        .await;
        let (s, body) = send(&app, "GET", "/internal/servers/bulk", Some(&f.key), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["server"]["name"], "bulk");
        let (s, _) = send(
            &app,
            "PATCH",
            "/internal/servers/bulk",
            Some(&f.key),
            Some(json!({"port": 9})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = send(&app, "DELETE", "/internal/servers/bulk", Some(&f.key), None).await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn every_route_needs_the_proxy_key() {
        let f = fixture().await;
        let app = app(&f);
        let calls = [
            ("GET", "/internal/servers", None),
            ("GET", "/internal/servers/Alpha", None),
            ("POST", "/internal/servers", Some(json!({"name": "Alpha"}))),
            (
                "POST",
                "/internal/servers/bulk",
                Some(json!({"entries": []})),
            ),
            ("PATCH", "/internal/servers/Alpha", Some(json!({}))),
            ("DELETE", "/internal/servers/Alpha", None),
        ];
        for (method, uri, body) in calls {
            let (s, _) = send(&app, method, uri, None, body.clone()).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri} without a key");
            let (s, _) = send(&app, method, uri, Some("wrong"), body).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri} with a wrong key");
        }
    }

    #[tokio::test]
    async fn the_file_matches_what_node_writes() {
        let f = fixture().await;
        let app = app(&f);
        let initial = text(&f.path);
        assert_eq!(
            initial,
            "{\n\t\"schemaVersion\": 1,\n\t\"servers\": []\n}\n"
        );

        send(
            &app,
            "POST",
            "/internal/servers/bulk",
            Some(&f.key),
            Some(json!({"entries": [{"id": "a", "createdAt": "2020-01-01T00:00:00.000Z", "source": "imported", "name": "Alpha"}]})),
        )
        .await;
        assert_eq!(
            text(&f.path),
            "{\n\t\"schemaVersion\": 1,\n\t\"servers\": [\n\t\t{\n\t\t\t\"id\": \"a\",\n\t\t\t\"createdAt\": \"2020-01-01T00:00:00.000Z\",\n\t\t\t\"source\": \"imported\",\n\t\t\t\"name\": \"Alpha\"\n\t\t}\n\t]\n}\n"
        );
        assert_eq!(
            text(&f.path.with_file_name("servers.json.bak")),
            initial,
            ".bak holds the version before"
        );

        send(
            &app,
            "PATCH",
            "/internal/servers/Alpha",
            Some(&f.key),
            Some(json!({"port": 2456})),
        )
        .await;
        assert!(text(&f.path).contains("\t\t\t\"port\": 2456\n\t\t}\n\t]\n}\n"));
        assert!(
            text(&f.path.with_file_name("servers.json.bak")).contains("\"source\": \"imported\"")
        );
        assert!(!text(&f.path.with_file_name("servers.json.bak")).contains("\"port\""));
    }

    #[tokio::test]
    async fn twenty_simultaneous_patches_all_land() {
        let f = fixture().await;
        let app = app(&f);
        let entries: Vec<Value> = (0..20).map(|i| json!({"name": format!("S{i}")})).collect();
        send(
            &app,
            "POST",
            "/internal/servers/bulk",
            Some(&f.key),
            Some(json!({"entries": entries})),
        )
        .await;

        let mut tasks = Vec::new();
        for i in 0..20 {
            let app = app.clone();
            let key = f.key.clone();
            tasks.push(tokio::spawn(async move {
                let uri = format!("/internal/servers/S{i}");
                send(
                    &app,
                    "PATCH",
                    &uri,
                    Some(&key),
                    Some(json!({"port": 3000 + i})),
                )
                .await
            }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap().0, StatusCode::OK);
        }

        let reopened = ServerStore::open(f.path.clone()).await.unwrap();
        let all = reopened.all().await;
        assert_eq!(all.len(), 20);
        for i in 0..20 {
            let server = reopened.get(&format!("S{i}")).await.unwrap();
            assert_eq!(server["port"], 3000 + i, "S{i} kept its port");
        }
    }

    #[tokio::test]
    async fn each_change_reaches_the_feed_in_node_shape() {
        let f = fixture().await;
        let app = app(&f);
        send(
            &app,
            "POST",
            "/internal/servers",
            Some(&f.key),
            Some(json!({"name": "Alpha"})),
        )
        .await;
        send(
            &app,
            "PATCH",
            "/internal/servers/Alpha",
            Some(&f.key),
            Some(json!({"name": "Beta"})),
        )
        .await;
        send(&app, "DELETE", "/internal/servers/Beta", Some(&f.key), None).await;

        let mut seen = Vec::new();
        for _ in 0..200 {
            let (events, _) = f.content.feed.after(0);
            seen = events
                .iter()
                .map(|e| e["event"]["change"].clone())
                .collect();
            if seen.len() == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            seen,
            vec![
                json!({"type": "add", "name": "Alpha"}),
                json!({"type": "update", "name": "Beta", "previousName": "Alpha"}),
                json!({"type": "remove", "name": "Beta"}),
            ]
        );
        let (events, _) = f.content.feed.after(0);
        assert!(events
            .iter()
            .all(|e| e["event"]["type"] == "servers.changed"));
    }

    #[tokio::test]
    async fn with_no_content_owner_the_routes_do_not_exist() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = DataDirs::new(dir.path().join("data"), dir.path().join("secrets"), None);
        let state = Arc::new(AppState::open(dirs).unwrap());
        let key = state.secrets.proxy_key.clone();
        let app = mount(None, Router::new());
        let (s, _) = send(&app, "GET", "/internal/servers", Some(&key), None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = send(
            &app,
            "POST",
            "/internal/servers",
            Some(&key),
            Some(json!({"name": "A"})),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(
            !dir.path().join("data").join("servers.json").exists(),
            "node owns the file: nothing written"
        );
        drop(state);
    }
}
