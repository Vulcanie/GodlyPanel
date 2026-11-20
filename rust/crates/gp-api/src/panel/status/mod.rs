//! Panel area: the status and activity routes. `/api/status` and `/api/status/latest`, `/api/operations`, `/api/system-stats`,
//! `/api/server-stats`, `/api/platform`, `/api/activity` (with `search` and `export`) and `/api/my-servers`. Behaviour is Node's
//! (`routes/dashboard.js`, `routes/operations.js`, `services/{pollingService,serverResourceStats,systemStats,activityLog}.js`).
//!
//! The daemon's poller does the probing; this area merges its readings over each server's entry (the join address, session,
//! password and tags the panel keeps), keeps the result for the other areas (`StatusCache`, provided through `PanelHost`) and
//! publishes the `server_update` events to the live streams as Node did.
#![allow(clippy::result_large_err)]

mod activity;
pub mod addresses;
mod merge;
mod system;

use std::time::SystemTime;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::header;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use serde_json::{json, Map, Value};

use super::PanelHost;
use crate::access::RoleBook;
use crate::host::sanitize_for_guest;
use crate::hub::Audience;
use crate::identity::{now_ms, Identity};
use crate::routes::{
    error_response, js_string, json_response, require_admin, require_viewer, Caller,
};

/// What the other areas read: the statuses the panel serves, as they were last worked out (`get`, `all`). Players and the community
/// listener take them from here; `start` provides it through `PanelHost`.
#[derive(Default)]
pub struct StatusCache {
    current: Mutex<Map<String, Value>>,
    /// What the live streams were last told, for the next change test.
    shown: Mutex<Option<Map<String, Value>>>,
    system: Mutex<Option<sysinfo::System>>,
    server_stats: Mutex<Option<(Instant, Vec<Value>)>>,
    /// The game port each start script sets, with the script file's modification time it was read at.
    script_ports: Mutex<HashMap<String, (SystemTime, Option<u16>)>>,
    /// The public address the last round saw.
    public: Mutex<Option<String>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

impl StatusCache {
    /// The last status worked out for a server.
    pub fn get(&self, name: &str) -> Option<Value> {
        lock(&self.current).get(name).cloned()
    }

    /// The last statuses worked out, every server, in the server list's order.
    pub fn all(&self) -> Map<String, Value> {
        lock(&self.current).clone()
    }

    /// Works every server's status out now, keeps it and returns it.
    pub async fn refresh(&self, host: &PanelHost) -> Map<String, Value> {
        let now = statuses(host, self).await;
        *lock(&self.current) = now.clone();
        now
    }

    /// Node tidies the stored addresses when the public address changes: this notices a change and does the tidy.
    async fn settle_public(&self, host: &PanelHost) {
        let public = public_address(host);
        let changed = lock(&self.public)
            .replace(public.clone())
            .is_some_and(|before| before != public);
        if changed {
            addresses::tidy(host).await;
        }
    }

    /// One round: the statuses now, and a `server_update` for each one that is new or changed since the last round.
    async fn publish(&self, host: &PanelHost) {
        self.settle_public(host).await;
        let now = self.refresh(host).await;
        let previous = lock(&self.shown).take();
        let roles = host.state.roles();
        for (name, status) in &now {
            let Value::Object(cur) = status else {
                continue;
            };
            let prev = previous
                .as_ref()
                .and_then(|p| p.get(name))
                .and_then(Value::as_object);
            if prev.is_none_or(|p| merge::changed(cur, p)) {
                broadcast(host, name, cur, &roles);
            }
        }
        *lock(&self.shown) = Some(now);
    }
}

/// The statuses of every server, in the server list's order: each server's entry and the daemon's reading of it.
async fn statuses(host: &PanelHost, cache: &StatusCache) -> Map<String, Value> {
    let public = public_address(host);
    let polled = host.process.poller.all();
    let mut out = Map::new();
    for server in host.content.servers.all().await {
        let name = js_string(server.get("name"));
        if name.is_empty() {
            continue;
        }
        let script = match server
            .get("startScriptPath")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        {
            Some(path) if merge::whole(server.get("port")).is_none() => {
                script_port(cache, &name, path).await
            }
            _ => None,
        };
        let merged = merge::merge(&server, polled.get(&name), &public, script);
        out.insert(name, Value::Object(merged));
    }
    out
}

/// The public address as the settings hold it (empty when none is set).
fn public_address(host: &PanelHost) -> String {
    setting(host, "/network/publicAddress")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The port a start script sets, read again only when the file has changed (Node's `connectPortOf`).
async fn script_port(cache: &StatusCache, name: &str, path: &str) -> Option<u16> {
    let modified = tokio::fs::metadata(path).await.ok()?.modified().ok()?;
    if let Some((at, port)) = lock(&cache.script_ports).get(name).copied() {
        if at == modified {
            return port;
        }
    }
    let text = tokio::fs::read_to_string(path).await.ok()?;
    let port = addresses::port_in_script(&text);
    lock(&cache.script_ports).insert(name.to_string(), (modified, port));
    port
}

/// Tells the streams one server's status: the full one to administrators, the guest view to everyone else (Node's
/// `broadcastServerUpdate`).
fn broadcast(host: &PanelHost, name: &str, status: &Map<String, Value>, roles: &RoleBook) {
    let full = Value::Object(status.clone());
    let event =
        |body: Value| json!({ "type": "server_update", "serverName": name, "status": body });
    host.process
        .hub
        .broadcast(&event(full.clone()), &Audience::Admin, roles);
    host.process.hub.broadcast(
        &event(sanitize_for_guest(&full)),
        &Audience::NonAdmin,
        roles,
    );
}

/// The cache of this area: the one `start` provided, or a new one if the routes came first.
fn cache_of(host: &PanelHost) -> Arc<StatusCache> {
    if let Some(cache) = host.get::<StatusCache>() {
        return cache;
    }
    let cache = Arc::new(StatusCache::default());
    host.provide(cache.clone());
    cache
}

/// Background work: publishes the status changes as they come from the poller, and once per polling interval (a change of a
/// join address or session name shows up only in the statuses, not the poller's). Called once when the panel owner starts.
pub fn start(host: &Arc<PanelHost>) {
    let cache = cache_of(host);
    let host = host.clone();
    let every = Duration::from_millis(setting_u64(&host, "/polling/serversMs", 7500).max(1000));
    let mut changes = host.process.poller.subscribe();
    // Node tidies the stored addresses once at start-up (and again when the public address changes).
    let tidy_host = host.clone();
    tokio::spawn(async move {
        addresses::tidy(&tidy_host).await;
    });
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                heard = changes.recv() => {
                    if matches!(heard, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        break;
                    }
                }
            }
            cache.publish(&host).await;
        }
    });
}

/// The routes of this area.
pub fn routes(host: Arc<PanelHost>) -> Router {
    Router::new()
        .route("/api/status", get(status))
        .route("/api/status/latest", get(status))
        .route("/api/operations", get(operations))
        .route("/api/system-stats", get(system_stats))
        .route("/api/server-stats", get(server_stats))
        .route("/api/platform", get(platform))
        .route("/api/activity", get(activity_list))
        .route("/api/activity/search", get(activity_search))
        .route("/api/activity/export", get(activity_export))
        .route("/api/my-servers", get(my_servers))
        .with_state(host)
}

fn forbidden() -> Response {
    error_response(403, "You don't have access to that.", Some("forbidden"))
}

/// Node's `requireViewer`: any signed-in account whose role exists (the dashboard's routes).
fn viewer(host: &PanelHost, caller: &Caller) -> Result<Identity, Response> {
    require_viewer(&host.state, caller)
}

/// Node's `requireOperator`: signed in, and the role or a per-server role grants something.
fn operator(host: &PanelHost, caller: &Caller) -> Result<Identity, Response> {
    let identity = caller
        .identity
        .clone()
        .ok_or_else(|| error_response(401, "Sign in required.", Some("unauthenticated")))?;
    if !operates_somewhere(&host.state.roles(), &identity) {
        return Err(forbidden());
    }
    Ok(identity)
}

/// Node's `requireOperator` followed by `requirePermission` on a route without a server.
fn operator_with(
    host: &PanelHost,
    caller: &Caller,
    permission: &str,
) -> Result<Identity, Response> {
    let identity = operator(host, caller)?;
    if !host.state.roles().can(&identity.role, permission) {
        return Err(forbidden());
    }
    Ok(identity)
}

/// True when the role grants something, or any per-server role does (never the `admin` entry).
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

/// Node's `canAccessServer`: admins, and anyone not limited to a list of servers, reach every server.
fn can_access(identity: &Identity, server: &str) -> bool {
    identity.role == "admin"
        || identity
            .servers
            .as_ref()
            .is_none_or(|list| list.iter().any(|s| s == server))
}

fn forbidden_server() -> Response {
    error_response(
        403,
        "You don't have access to that server.",
        Some("forbidden_server"),
    )
}

/// `GET /api/status` and `/api/status/latest`: every server's status, guests and moderators get the guest view.
async fn status(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    let identity = match viewer(&host, &caller) {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let admin = identity.role == "admin";
    let cache = cache_of(&host);
    cache.settle_public(&host).await;
    let map = cache.refresh(&host).await;
    let view: Map<String, Value> = map
        .iter()
        .map(|(name, status)| {
            let shown = if admin {
                status.clone()
            } else {
                sanitize_for_guest(status)
            };
            (name.clone(), shown)
        })
        .collect();
    json_response(200, &Value::Object(view))
}

/// `GET /api/operations`: what each server is in the middle of, from the daemon's job locks.
async fn operations(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = viewer(&host, &caller) {
        return refused;
    }
    let snapshot = host.process.snapshot();
    let mut out = Map::new();
    if let Some(ops) = snapshot.get("ops").and_then(Value::as_object) {
        for (name, entry) in ops {
            out.insert(
                name.clone(),
                json!({
                    "op": entry.get("op").cloned().unwrap_or(Value::Null),
                    "since": entry.get("since").cloned().unwrap_or(Value::Null),
                }),
            );
        }
    }
    // A panel update holds its own locks (it must not refuse its own stops), so what it is doing is added here.
    for (name, op, since) in crate::content_routes::creation::services::services(&host.content)
        .ops
        .all()
    {
        out.entry(name)
            .or_insert_with(|| json!({ "op": op, "since": since }));
    }
    json_response(200, &Value::Object(out))
}

/// `GET /api/system-stats`: memory and CPU of the machine, read now.
async fn system_stats(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = viewer(&host, &caller) {
        return refused;
    }
    let cache = cache_of(&host);
    json_response(200, &system::system_stats(&cache.system, now_ms()))
}

/// `GET /api/server-stats`: each server's programs' CPU and memory. Nothing when the setting is off; the last reading while it is
/// younger than `polling.serverStatsMs`.
async fn server_stats(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    if let Err(refused) = viewer(&host, &caller) {
        return refused;
    }
    let rows = server_stats_now(&host).await;
    json_response(200, &Value::Array(rows))
}

async fn server_stats_now(host: &PanelHost) -> Vec<Value> {
    if !setting_bool(host, "/polling/enableServerStats", true) {
        return Vec::new();
    }
    let cache = cache_of(host);
    let max_age = Duration::from_millis(setting_u64(host, "/polling/serverStatsMs", 15_000));
    let fresh = lock(&cache.server_stats)
        .as_ref()
        .and_then(|(at, rows)| (at.elapsed() <= max_age).then(|| rows.clone()));
    if let Some(rows) = fresh {
        return rows;
    }
    let mut rows = Vec::new();
    for server in host.content.servers.all().await {
        let name = js_string(server.get("name"));
        if name.is_empty() {
            continue;
        }
        if let Some(stat) = host.process.poller.resources(&name).await {
            rows.push(json!({
                "name": stat.name,
                "running": stat.running,
                "cpuPercent": system::num(stat.cpu_percent),
                "ramMB": stat.ram_mb,
            }));
        }
    }
    *lock(&cache.server_stats) = Some((Instant::now(), rows.clone()));
    rows
}

/// `GET /api/platform`: public, as Node's is.
async fn platform() -> Response {
    json_response(200, &system::platform())
}

/// `GET /api/my-servers`: the names of the servers this person may act on.
async fn my_servers(State(host): State<Arc<PanelHost>>, caller: Caller) -> Response {
    let identity = match operator(&host, &caller) {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let names: Vec<Value> = host
        .content
        .servers
        .all()
        .await
        .iter()
        .map(|s| js_string(s.get("name")))
        .filter(|name| can_access(&identity, name))
        .map(Value::from)
        .collect();
    json_response(200, &Value::Array(names))
}

/// `GET /api/activity`: the newest events the person may see.
async fn activity_list(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    RawQuery(raw): RawQuery,
) -> Response {
    let identity = match operator_with(&host, &caller, "activity.view") {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let query = Query::parse(raw.as_deref());
    let limit = activity::or_default(js_number(query.single("limit")), 100.0).min(500.0);
    let types = split_list(query.single("types"));
    let server = query.single("server").filter(|s| !s.is_empty());
    if server.is_some_and(|s| !can_access(&identity, s)) {
        return forbidden_server();
    }
    let events = log_of(&host).recent(server, types.as_deref(), limit, &|name| {
        can_access(&identity, name)
    });
    json_response(200, &Value::Array(events))
}

/// `GET /api/activity/search`: the whole log, searched and paged, with the servers and kinds it holds.
async fn activity_search(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    RawQuery(raw): RawQuery,
) -> Response {
    let identity = match operator_with(&host, &caller, "activity.view") {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let query = Query::parse(raw.as_deref());
    let text: String = query
        .single("q")
        .map(|q| q.chars().take(200).collect())
        .unwrap_or_default();
    let types = split_list(query.single("types"));
    let levels = split_list(query.single("level"));
    let server = query.single("server").filter(|s| !s.is_empty());
    if server.is_some_and(|s| !can_access(&identity, s)) {
        return forbidden_server();
    }
    let search = activity::Search {
        text: &text,
        types: types.as_deref(),
        levels: levels.as_deref(),
        server,
        from: activity::valid_date(query.single("from")),
        to: activity::valid_date(query.single("to")),
        ascending: query.single("order") == Some("asc"),
        limit: js_number(query.single("limit")),
        offset: js_number(query.single("offset")),
    };
    let result = log_of(&host).search(&search, &|name| can_access(&identity, name));
    json_response(200, &result)
}

/// `GET /api/activity/export`: the whole log as CSV (for a spreadsheet) or JSON Lines. Administrators only.
async fn activity_export(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    RawQuery(raw): RawQuery,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let query = Query::parse(raw.as_deref());
    let jsonl = query.single("format") == Some("jsonl");
    let types = split_list_raw(query.single("types"));
    let server = query.single("server").filter(|s| !s.is_empty());
    let events = log_of(&host).all(
        activity::valid_date(query.single("from")),
        activity::valid_date(query.single("to")),
        types.as_deref(),
        server,
    );
    let bom = if jsonl { "" } else { "\u{feff}" };
    let body = format!("{bom}{}", activity::format(&events, jsonl));
    let (kind, ext) = if jsonl {
        ("application/x-ndjson; charset=utf-8", "jsonl")
    } else {
        ("text/csv; charset=utf-8", "csv")
    };
    let day = chrono::Utc::now().format("%Y-%m-%d");
    Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, kind)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"godlypanel-activity-{day}.{ext}\""),
        )
        .body(Body::from(body))
        .unwrap_or_default()
}

fn log_of(host: &PanelHost) -> activity::Log {
    activity::Log::new(&host.state.dirs.data_dir)
}

/// A comma list, trimmed, with the empty entries left out (`null` when the query has none). The search reads it this way.
fn split_list(value: Option<&str>) -> Option<Vec<String>> {
    value.filter(|v| !v.is_empty()).map(|v| {
        v.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    })
}

/// A comma list as the export reads it: split as it is, with no trimming.
fn split_list_raw(value: Option<&str>) -> Option<Vec<String>> {
    value
        .filter(|v| !v.is_empty())
        .map(|v| v.split(',').map(String::from).collect())
}

/// `Number(text)` for a query value: NaN when it is missing or not a number, zero for blank.
fn js_number(text: Option<&str>) -> f64 {
    let Some(text) = text else {
        return f64::NAN;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
        .unwrap_or(f64::NAN)
}

/// The query string as Express reads it: a key given twice is a list, which the routes treat as missing.
struct Query(HashMap<String, Option<String>>);

impl Query {
    fn parse(raw: Option<&str>) -> Query {
        let mut map: HashMap<String, Option<String>> = HashMap::new();
        for pair in raw.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = decode(key);
            let repeated = map.contains_key(&key);
            map.insert(key, if repeated { None } else { Some(decode(value)) });
        }
        Query(map)
    }

    fn single(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_deref()
    }
}

/// Percent-decoding with `+` as a space.
fn decode(part: &str) -> String {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len()
                && hex(bytes[i + 1]).is_some()
                && hex(bytes[i + 2]).is_some() =>
            {
                let high = hex(bytes[i + 1]).unwrap_or(0);
                let low = hex(bytes[i + 2]).unwrap_or(0);
                out.push(high * 16 + low);
                i += 3;
            }
            other => {
                out.push(other);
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

fn setting(host: &PanelHost, pointer: &str) -> Option<Value> {
    host.ops.config.document().pointer(pointer).cloned()
}

fn setting_bool(host: &PanelHost, pointer: &str, default: bool) -> bool {
    setting(host, pointer)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn setting_u64(host: &PanelHost, pointer: &str, default: u64) -> u64 {
    setting(host, pointer)
        .and_then(|v| v.as_f64())
        .filter(|f| f.is_finite() && *f >= 0.0)
        .map_or(default, |f| f as u64)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::collections::BTreeMap;

    fn identity(role: &str, servers: Option<Vec<&str>>) -> Identity {
        Identity {
            id: "u".into(),
            username: "u".into(),
            role: role.into(),
            servers: servers.map(|list| list.into_iter().map(String::from).collect()),
            server_roles: None::<BTreeMap<String, String>>,
            sid: String::new(),
        }
    }

    #[test]
    fn a_limited_moderator_reaches_only_their_servers() {
        assert!(can_access(&identity("admin", Some(vec!["A"])), "B"));
        assert!(can_access(&identity("moderator", None), "B"));
        let limited = identity("moderator", Some(vec!["A"]));
        assert!(can_access(&limited, "A"));
        assert!(!can_access(&limited, "B"));
    }

    #[test]
    fn the_query_reads_like_express() {
        let q = Query::parse(Some("q=disk%20is+full&types=a.,b.&types=c&empty=&x"));
        assert_eq!(q.single("q"), Some("disk is full"));
        assert_eq!(
            q.single("types"),
            None,
            "a repeated key is a list, which is no string"
        );
        assert_eq!(q.single("empty"), Some(""));
        assert_eq!(q.single("x"), Some(""));
        assert_eq!(q.single("missing"), None);
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%2"), "%2");
    }

    #[test]
    fn numbers_read_as_node_reads_them() {
        assert!(js_number(None).is_nan());
        assert_eq!(js_number(Some("")), 0.0);
        assert_eq!(js_number(Some(" 12 ")), 12.0);
        assert!(js_number(Some("abc")).is_nan());
    }

    #[test]
    fn lists_split_as_the_search_and_the_export_split_them() {
        assert_eq!(
            split_list(Some("a, ,b")),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(
            split_list(Some(",")),
            Some(Vec::new()),
            "a list of nothing matches nothing"
        );
        assert_eq!(
            split_list_raw(Some("a, b")),
            Some(vec!["a".to_string(), " b".to_string()])
        );
        assert_eq!(split_list(Some("")), None);
    }

    #[test]
    fn guests_get_only_the_public_fields_of_a_status() {
        let mut map = Map::new();
        map.insert(
            "A".into(),
            json!({ "type": "minecraft", "online": true, "serverPassword": "secret", "port": 25565 }),
        );
        let guest: Map<String, Value> = map
            .iter()
            .map(|(name, status)| (name.clone(), sanitize_for_guest(status)))
            .collect();
        assert_eq!(
            guest["A"],
            json!({ "type": "minecraft", "online": true, "port": 25565 })
        );
    }
}
