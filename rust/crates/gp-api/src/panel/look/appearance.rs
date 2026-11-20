//! How each game type looks on the dashboard (Node's `routes/appearance.js` and `data/appearanceStore.js`). Reading is open to
//! any signed-in account, since the dashboard cannot draw a card without it; every change is for an administrator.
//!
//! Keyed by server type: the dashboard groups every instance of a type under one banner. The store is `appearance.json` in the
//! data folder, read on each request and written whole, under one lock.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as AxPath, Request, State};
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::Router;
use serde_json::{json, Map, Value};

use super::art;
use super::image;
use super::util::{audited, js_or_empty, js_text, safe_type_key};
use super::LookHost;
use crate::identity::now_ms;
use crate::routes::{json_body, json_response, require_admin, require_viewer, truthy, Caller};

/// The modes a card can be drawn in.
pub const MODES: [&str; 3] = ["auto", "color", "image"];

/// The appearance routes: the list (viewers), and the changes (administrators).
pub fn routes(look: Arc<LookHost>) -> Router {
    Router::new()
        .route("/api/appearance", get(list))
        .route("/api/appearance/{type}", put(set))
        .route(
            "/api/appearance/{type}/image",
            post(upload)
                .delete(remove_image)
                .layer(image::body_limit_lifted()),
        )
        .route("/api/appearance/{type}/refetch", post(refetch))
        .route("/api/appearance/{type}/steam-candidates", get(candidates))
        .with_state(look)
}

/// The public part of the appearance routes, for the community address (the list only; the art is served beside it).
pub fn public_routes(look: Arc<LookHost>) -> Router {
    Router::new()
        .route("/api/appearance", get(list))
        .with_state(look)
}

/// The stored appearances, by type. A missing or unreadable file is an empty store (Node's `readJson` default).
pub fn load_types(path: &Path) -> Map<String, Value> {
    match gp_store::atomic::read_json(path) {
        Ok(Some(stored)) => object_of_field(&stored, "types"),
        _ => Map::new(),
    }
}

fn object_of_field(value: &Value, field: &str) -> Map<String, Value> {
    value
        .get(field)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn save_types(path: &Path, types: &Map<String, Value>) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = json!({ "schemaVersion": 1, "types": Value::Object(types.clone()) });
    gp_store::atomic::write_json_atomic(path, &body).map_err(|e| e.to_string())
}

/// One type's stored appearance, if it has one.
pub fn stored_entry(look: &LookHost, key: &str) -> Option<Map<String, Value>> {
    load_types(&look.appearance_path())
        .get(key)
        .and_then(Value::as_object)
        .cloned()
}

fn is_hex_color(text: &str) -> bool {
    let body = match text.strip_prefix('#') {
        Some(body) => body,
        None => return false,
    };
    (body.len() == 3 || body.len() == 6) && body.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Merges a patch into one type's appearance (Node's `set`). Malformed colours are dropped, not refused; an unknown mode or a
/// non-numeric Steam app id is refused with Node's message.
pub fn apply_patch(
    current: Map<String, Value>,
    patch: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut next = current;
    if let Some(mode) = patch.get("mode") {
        match mode.as_str().filter(|m| MODES.contains(m)) {
            Some(known) => {
                next.insert("mode".into(), Value::from(known));
            }
            None => {
                return Err(format!(
                    "Unknown appearance mode \"{}\".",
                    js_text(Some(mode))
                ))
            }
        }
    }
    // Colours are kept while in image mode, so switching back and forth loses nothing.
    for field in ["color", "color2"] {
        let Some(value) = patch.get(field) else {
            continue;
        };
        if value.is_null() || value.as_str() == Some("") {
            next.remove(field);
        } else if let Some(hex) = value.as_str().filter(|s| is_hex_color(s)) {
            next.insert(field.into(), Value::from(hex));
        }
    }
    if let Some(value) = patch.get("appId") {
        let digits = js_text(Some(value)).trim().to_string();
        if digits.is_empty() {
            next.remove("appId");
        } else if super::util::is_digits(&digits, 1, 10) {
            next.insert("appId".into(), Value::from(digits));
        } else {
            return Err("A Steam app ID is a number, taken from the store page URL.".into());
        }
    }
    if let Some(image) = patch.get("image") {
        if image.is_null() {
            next.remove("image");
        } else {
            next.insert("image".into(), image.clone());
        }
    }
    next.insert("updatedAt".into(), json!(now_ms()));
    Ok(next)
}

/// Saves a patch into one type and returns the type's whole entry afterwards.
pub async fn set_type(
    look: &LookHost,
    key: &str,
    patch: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let _guard = look.appearance_lock.lock().await;
    let path = look.appearance_path();
    let mut types = load_types(&path);
    let current = object_of_field_entry(&types, key);
    let next = apply_patch(current, patch)?;
    types.insert(key.to_string(), Value::Object(next.clone()));
    save_types(&path, &types)?;
    Ok(next)
}

fn object_of_field_entry(types: &Map<String, Value>, key: &str) -> Map<String, Value> {
    types
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// What every signed-in account may know about a type's look (Node's `publicView`): never the stored file name.
pub fn public_view(entry: Option<&Map<String, Value>>) -> Map<String, Value> {
    let empty = Map::new();
    let e = entry.unwrap_or(&empty);
    let mut out = Map::new();
    out.insert(
        "mode".into(),
        e.get("mode")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(json!("auto")),
    );
    for field in ["color", "color2", "appId"] {
        out.insert(field.into(), e.get(field).cloned().unwrap_or(Value::Null));
    }
    let image = match e.get("image") {
        Some(image) if truthy(Some(image)) => {
            let mut view = Map::new();
            for field in ["width", "height", "bytes"] {
                if let Some(v) = image.get(field) {
                    view.insert(field.into(), v.clone());
                }
            }
            Value::Object(view)
        }
        _ => Value::Null,
    };
    out.insert("image".into(), image);
    out.insert(
        "version".into(),
        e.get("updatedAt").cloned().unwrap_or(json!(0)),
    );
    out
}

/// Tells every connected dashboard that a type changed (Node's `announce`).
pub fn announce(look: &LookHost, key: &str, saved: &Map<String, Value>) {
    look.panel.process.hub.broadcast_all(&json!({
        "type": "appearance_updated",
        "gameType": key,
        "appearance": Value::Object(public_view(Some(saved))),
    }));
}

/// The types the dashboard might draw: every server's type, plus any type with a saved look.
pub async fn known_types(look: &LookHost) -> Vec<String> {
    let mut types = BTreeSet::new();
    for server in art::servers(look).await {
        if let Some(key) = safe_type_key(&js_or_empty(server.get("type"))) {
            types.insert(key);
        }
    }
    types.extend(load_types(&look.appearance_path()).keys().cloned());
    types.into_iter().collect()
}

async fn list(State(look): State<Arc<LookHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_viewer(&look.panel.state, &caller) {
        return refused;
    }
    let stored = load_types(&look.appearance_path());
    let mut types = Map::new();
    for key in known_types(&look).await {
        let view = public_view(stored.get(&key).and_then(Value::as_object));
        types.insert(key, Value::Object(view));
    }
    json_response(
        200,
        &json!({
            "types": Value::Object(types),
            "modes": MODES,
            "recommended": { "width": image::RECOMMENDED.0, "height": image::RECOMMENDED.1 },
        }),
    )
}

/// Refuses a game type the store cannot take, with Node's message.
fn unrecognised() -> Response {
    super::util::fail(400, "Unrecognised game type.")
}

/// Whether two stored app ids name the same game (a missing one counts as none).
fn same_app(before: Option<&Value>, after: Option<&Value>) -> bool {
    let norm = |v: Option<&Value>| v.filter(|v| !v.is_null()).cloned();
    norm(before) == norm(after)
}

async fn set(
    State(look): State<Arc<LookHost>>,
    AxPath(raw): AxPath<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let res = set_inner(&look, &raw, &caller, &body).await;
    audited(&look, &caller, "PUT", "/appearance/:type", None, false, res)
}

async fn set_inner(look: &LookHost, raw: &str, caller: &Caller, body: &Bytes) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let Some(key) = safe_type_key(raw) else {
        return unrecognised();
    };
    let before = stored_entry(look, &key);
    let input = json_body(body);
    let mut patch = Map::new();
    for field in ["mode", "color", "color2", "appId"] {
        if let Some(value) = input.get(field) {
            patch.insert(field.into(), value.clone());
        }
    }
    match set_type(look, &key, &patch).await {
        Ok(saved) => {
            if !same_app(
                before.as_ref().and_then(|b| b.get("appId")),
                saved.get("appId"),
            ) {
                art::forget_steam_art(look, &key).await;
            }
            announce(look, &key, &saved);
            json_response(200, &Value::Object(public_view(Some(&saved))))
        }
        Err(message) => super::util::fail(400, &message),
    }
}

async fn upload(
    State(look): State<Arc<LookHost>>,
    AxPath(raw): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let res = upload_inner(&look, &raw, &caller, req).await;
    audited(
        &look,
        &caller,
        "POST",
        "/appearance/:type/image",
        None,
        false,
        res,
    )
}

async fn upload_inner(look: &LookHost, raw: &str, caller: &Caller, req: Request) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let file = match image::receive(req).await {
        Ok(file) => file,
        Err(refusal) => return refusal,
    };
    let Some(key) = safe_type_key(raw) else {
        return unrecognised();
    };
    let Some(bytes) = file else {
        return super::util::fail(400, "An image file is required.");
    };
    // The format comes from the bytes, never the filename or the browser's content type.
    let Some(meta) = image::sniff(&bytes) else {
        return super::util::fail(400, "That doesn't look like a PNG or JPEG image.");
    };
    let previous = stored_entry(look, &key)
        .and_then(|e| e.get("image").cloned())
        .and_then(|i| i.get("file").and_then(Value::as_str).map(str::to_string));
    let file_name = format!("{key}.{}", meta.ext);
    let dir = look.custom_art_dir();
    if let Err(err) =
        std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(&file_name), &bytes))
    {
        return super::util::fail(500, &err.to_string());
    }
    // Switching png to jpg would otherwise leave the old one behind.
    if let Some(old) = previous.filter(|old| *old != file_name) {
        if let Some(name) = Path::new(&old).file_name() {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
    let image_entry = json!({
        "file": file_name,
        "contentType": meta.content_type,
        "width": meta.width,
        "height": meta.height,
        "bytes": bytes.len(),
    });
    let mut patch = Map::new();
    patch.insert("mode".into(), json!("image"));
    patch.insert("image".into(), image_entry);
    match set_type(look, &key, &patch).await {
        Ok(saved) => {
            announce(look, &key, &saved);
            let mut view = public_view(Some(&saved));
            view.insert(
                "notes".into(),
                json!(image::describe_fit(meta.width, meta.height)),
            );
            json_response(200, &Value::Object(view))
        }
        Err(message) => super::util::fail(500, &message),
    }
}

async fn remove_image(
    State(look): State<Arc<LookHost>>,
    AxPath(raw): AxPath<String>,
    caller: Caller,
) -> Response {
    let res = remove_image_inner(&look, &raw, &caller).await;
    audited(
        &look,
        &caller,
        "DELETE",
        "/appearance/:type/image",
        None,
        false,
        res,
    )
}

async fn remove_image_inner(look: &LookHost, raw: &str, caller: &Caller) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let Some(key) = safe_type_key(raw) else {
        return unrecognised();
    };
    let file = stored_entry(look, &key)
        .and_then(|e| e.get("image").cloned())
        .and_then(|i| i.get("file").and_then(Value::as_str).map(str::to_string));
    if let Some(name) = file.as_deref().and_then(|f| Path::new(f).file_name()) {
        let _ = std::fs::remove_file(look.custom_art_dir().join(name));
    }
    let mut patch = Map::new();
    patch.insert("mode".into(), json!("auto"));
    patch.insert("image".into(), Value::Null);
    match set_type(look, &key, &patch).await {
        Ok(saved) => {
            announce(look, &key, &saved);
            json_response(200, &Value::Object(public_view(Some(&saved))))
        }
        Err(message) => super::util::fail(500, &message),
    }
}

async fn refetch(
    State(look): State<Arc<LookHost>>,
    AxPath(raw): AxPath<String>,
    caller: Caller,
) -> Response {
    let res = refetch_inner(&look, &raw, &caller).await;
    audited(
        &look,
        &caller,
        "POST",
        "/appearance/:type/refetch",
        None,
        false,
        res,
    )
}

async fn refetch_inner(look: &LookHost, raw: &str, caller: &Caller) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let Some(key) = safe_type_key(raw) else {
        return unrecognised();
    };
    art::forget_steam_art(look, &key).await;
    match set_type(look, &key, &Map::new()).await {
        Ok(saved) => {
            announce(look, &key, &saved);
            json_response(200, &Value::Object(public_view(Some(&saved))))
        }
        Err(message) => super::util::fail(500, &message),
    }
}

async fn candidates(
    State(look): State<Arc<LookHost>>,
    AxPath(raw): AxPath<String>,
    caller: Caller,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let Some(key) = safe_type_key(&raw) else {
        return super::util::fail(400, "Unrecognised game type.");
    };
    let app_ids = art::resolve_app_ids(&look, &key).await;
    json_response(200, &json!({ "appIds": app_ids }))
}

/// The stored file name of a custom banner, when it is a bare file name (the art route refuses anything else).
pub fn custom_file_name(entry: &Map<String, Value>) -> Option<String> {
    let file = entry.get("image")?.get("file")?.as_str()?;
    let bare = !file.is_empty() && Path::new(file).file_name().is_some_and(|n| n == file);
    bare.then(|| file.to_string())
}
