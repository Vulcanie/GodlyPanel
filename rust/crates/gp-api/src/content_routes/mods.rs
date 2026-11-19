#![allow(clippy::result_large_err)]
//! The mod routes (Node's `src/server/routes/mods.js`): what is installed for a server, adding, turning off, removing, the
//! mod lock, updates. Admin only, as the Node mount is (ADR-013 item 8). Each change runs under the server's lease and needs the
//! server stopped. Games the Rust port does not cover, the pack and share routes, and ARK's start-script ids are forwarded to
//! the Node app through the proxy with the caller's identity.

mod engine;
mod list;
mod target;
#[cfg(test)]
mod tests;
mod upload;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path as AxPath, Request, State};
use axum::response::Response;
use axum::routing::{any, get, post, put};
use axum::Router;
use gp_mods::{
    apply_update, check_updates, install_from_source, install_upload, provider, record_installed,
    remove_mod, set_mod_enabled, Adapter, ModError, ModLocks, ModTemplate, Skipped, UpdateRow,
};
use serde_json::{json, Map, Value};

use crate::content::ContentHost;
use crate::identity::now_ms;
use crate::proxy::{proxy, ProxyState};
use crate::routes::{
    error_response, finish_admin, js_string, json_body, json_response, require_admin, Caller,
};
use crate::state::AppState;

use engine::{Engine, EngineError, RENEW_EVERY};
use target::{engine_error_body, install_context, mod_error_body, target_of, template_of};
use upload::{discard, Upload, MAX_UPLOAD_BYTES};

/// The longest pasted address or name the install route takes (Node's INPUT_MAX).
const INPUT_MAX: usize = 2000;
/// The longest mod id the update route takes (Node's UPDATE_ID_MAX).
const UPDATE_ID_MAX: usize = 600;
/// The most a JSON body is read to: a body this large is not a mod request.
const JSON_LIMIT: usize = 1024 * 1024;
/// The lease's operation name, as Node's `runOperation` takes it.
const LEASE_OP: &str = "changing mods";

/// What the mod routes share: the host, the mod lock (one writer for the folder), the engine client and the proxy to Node.
struct Mods {
    host: Arc<ContentHost>,
    locks: Arc<ModLocks>,
    engine: Engine,
    proxy: ProxyState,
}

type Shared = State<Arc<Mods>>;

/// The mod routes (public listener), merged in when the daemon owns content.
pub fn routes(host: Arc<ContentHost>) -> Router {
    let key = host.state.secrets.proxy_key.clone();
    let engine_port = env_u16("GP_INTERNAL_PORT", 8767);
    let upstream = std::env::var("GP_UPSTREAM")
        .ok()
        .and_then(|v| v.parse::<SocketAddr>().ok())
        .unwrap_or(SocketAddr::from(([127, 0, 0, 1], 8766)));
    let locks = Arc::new(ModLocks::new(host.dirs.data_dir.clone()));
    build(Arc::new(Mods {
        engine: Engine::new(engine_port, &key),
        proxy: ProxyState::with_identity(upstream, &key),
        locks,
        host,
    }))
}

fn env_u16(name: &str, default: u16) -> u16 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(default)
}

fn build(mods: Arc<Mods>) -> Router {
    let base = "/api/server/{serverName}/mods";
    Router::new()
        .route(base, get(list_handler))
        .route(
            &format!("{base}/upload"),
            // Node's limit plus room for the form around the file.
            post(upload_handler).layer(DefaultBodyLimit::max(
                MAX_UPLOAD_BYTES as usize + 1024 * 1024,
            )),
        )
        .route(&format!("{base}/install"), post(install_handler))
        .route(&format!("{base}/lock"), get(lock_handler))
        .route(&format!("{base}/updates"), get(updates_handler))
        .route(&format!("{base}/manifest"), any(forward_always))
        .route(&format!("{base}/client-pack"), any(forward_always))
        .route(&format!("{base}/share"), any(forward_always))
        .route(&format!("{base}/share/rotate"), any(forward_always))
        .route(&format!("{base}/update"), post(update_handler))
        .route(&format!("{base}/workshop"), post(workshop_handler))
        .route(&format!("{base}/thunderstore"), post(thunderstore_handler))
        .route(&format!("{base}/script-id"), any(forward_always))
        .route(&format!("{base}/enabled"), put(enabled_handler))
        .route(&format!("{base}/remove"), post(remove_handler))
        .with_state(mods)
}

/// Admin, then the server (404 when it is not there), then whether the Rust port takes the game. `Ok(None)` means the game
/// is left to Node.
async fn gate(
    mods: &Mods,
    caller: &Caller,
    name: &str,
) -> Result<Option<(Value, &'static ModTemplate)>, Response> {
    require_admin(caller)?;
    let Some(server) = mods.host.servers.get(name).await else {
        return Err(error_response(404, "Server not found", None));
    };
    Ok(template_of(&server).map(|template| (server, template)))
}

/// Hands the request to the Node app, which answers it as it always has.
async fn forward(mods: &Mods, req: Request) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
        .unwrap_or(SocketAddr::from(([127, 0, 0, 1], 0)));
    proxy(State(mods.proxy.clone()), ConnectInfo(peer), req).await
}

/// Reads a JSON object body. Anything else, or none, is an empty object (Node's `req.body ?? {}`).
async fn body_of(req: Request) -> Map<String, Value> {
    match to_bytes(req.into_body(), JSON_LIMIT).await {
        Ok(bytes) => json_body(&bytes),
        Err(_) => Map::new(),
    }
}

/// A mod error as Node's `fail` answers it.
fn fail(err: &ModError) -> Response {
    let (status, body) = mod_error_body(err);
    json_response(status, &body)
}

/// Why a change did not run: the engine could not say (its answer is passed on), or the work refused.
enum Stop {
    Engine(EngineError),
    Mod(ModError),
}

/// Records an activity line (Node's `logActivity`) in the log the Node app writes.
fn activity(state: &AppState, kind: &str, server: &str, message: &str) {
    let mut data = Map::new();
    data.insert("server".into(), Value::from(server));
    state
        .audit
        .record(now_ms(), kind, "info", message, Some(data));
}

/// Runs a change under the server's lease. A busy server is refused, the game must have really stopped, and the lease is
/// renewed while the work runs. The answer is `{success: true, ...the work's fields}`.
async fn change<F, Fut>(mods: &Mods, name: &str, work: F) -> Response
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Map<String, Value>, ModError>>,
{
    let token = match mods.engine.acquire(name, LEASE_OP).await {
        Ok(token) => token,
        Err(err) => {
            let (status, body) = engine_error_body(&err);
            return json_response(status, &body);
        }
    };
    let renewer = {
        let engine = mods.engine.clone();
        let token = token.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RENEW_EVERY).await;
                engine.renew(&token).await;
            }
        })
    };
    let outcome: Result<Map<String, Value>, Stop> = match mods.engine.fully_stopped(name).await {
        Err(err) => Err(Stop::Engine(err)),
        Ok(false) => Err(Stop::Mod(ModError::new(
            "server_running",
            409,
            "Stop the server first: a game reads its mods when it starts.",
        ))),
        Ok(true) => work().await.map_err(Stop::Mod),
    };
    renewer.abort();
    mods.engine.release(&token).await;
    match outcome {
        Ok(mut fields) => {
            let mut body = Map::new();
            body.insert("success".into(), Value::Bool(true));
            body.append(&mut fields);
            json_response(200, &Value::Object(body))
        }
        Err(Stop::Engine(err)) => {
            let (status, body) = engine_error_body(&err);
            json_response(status, &body)
        }
        Err(Stop::Mod(err)) => fail(&err),
    }
}

/// Runs a blocking piece of mod work (file and archive I/O) off the async threads.
async fn blocking<T, F>(work: F) -> Result<T, ModError>
where
    F: FnOnce() -> Result<T, ModError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err(ModError::new("io", 500, "That file operation failed.")))
}

/// The "couldn't be installed" error Node gives when the record of an install cannot be written. It never shows a panel path.
fn install_failed() -> ModError {
    ModError::new(
        "install_failed",
        500,
        "The mod couldn't be installed. The panel's log has the details.",
    )
}

/// Node's `labelOf`: a provider's label, or its id when it has none.
fn label_of(id: &str) -> String {
    provider(id).map_or_else(|| id.to_owned(), |p| p.label().to_owned())
}

/// The skipped dependencies, as Node lists them.
fn skipped_json(skipped: &[Skipped]) -> Value {
    Value::Array(
        skipped
            .iter()
            .map(|s| {
                let mut item = Map::new();
                item.insert("source".into(), Value::from(s.source.as_str()));
                item.insert("ref".into(), Value::from(s.reference.as_str()));
                item.insert("reason".into(), Value::from(s.reason));
                if let Some(parent) = &s.dependency_of {
                    item.insert("dependencyOf".into(), Value::from(parent.as_str()));
                }
                Value::Object(item)
            })
            .collect(),
    )
}

/// One update row as Node's update check shows it.
fn row_json(row: &UpdateRow) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), Value::from(row.id.as_str()));
    out.insert("name".into(), Value::from(row.name.as_str()));
    out.insert("source".into(), Value::from(row.source.as_str()));
    out.insert("ref".into(), Value::from(row.reference.as_str()));
    out.insert("current".into(), Value::from(row.current.as_str()));
    out.insert(
        "latest".into(),
        row.latest.as_deref().map_or(Value::Null, Value::from),
    );
    out.insert("status".into(), Value::from(row.status.as_str()));
    if let Some(err) = &row.error {
        out.insert(
            "error".into(),
            json!({ "code": err.code, "message": err.message }),
        );
    }
    out.insert("dependency".into(), Value::Bool(row.dependency));
    Value::Object(out)
}

// ---- reading -------------------------------------------------------------------------------------

async fn list_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let dirs = mods.host.dirs.clone();
    let listed = blocking(move || {
        let target = if template.adapter == Adapter::ScriptIds {
            None
        } else {
            Some(target_of(&name, template, &server, &dirs)?)
        };
        list::list_mods(template, &server, target.as_ref())
    })
    .await;
    match listed {
        Ok(body) => json_response(200, &body),
        Err(err) => fail(&err),
    }
}

async fn lock_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let dirs = mods.host.dirs.clone();
    let locks = mods.locks.clone();
    let read = blocking(move || {
        let folder = if template.adapter == Adapter::ScriptIds {
            None
        } else {
            Some(target_of(&name, template, &server, &dirs)?.mods_dir)
        };
        let entries = locks.read(&name);
        let drift = match &folder {
            Some(dir) => locks.diff_against_disk(&name, dir)?,
            None => Default::default(),
        };
        Ok(json!({
            "entries": entries,
            "drift": {
                "changed": drift.changed.iter().map(|d| json!({ "id": d.id, "path": d.path })).collect::<Vec<_>>(),
                "missing": drift.missing.iter().map(|d| json!({ "id": d.id, "path": d.path })).collect::<Vec<_>>(),
                "untracked": drift.untracked,
            },
            "orphans": locks.orphans(&name),
        }))
    })
    .await;
    match read {
        Ok(body) => json_response(200, &body),
        Err(err) => fail(&err),
    }
}

async fn updates_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let ctx = install_context(template, &server, &mods.host.dirs);
    let rows = check_updates(&mods.locks, &name, &ctx).await;
    json_response(
        200,
        &json!({ "updates": rows.iter().map(row_json).collect::<Vec<_>>() }),
    )
}

// ---- adding and changing ---------------------------------------------------------------------

async fn upload_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let uploads = mods.host.dirs.data_dir.join("uploads").join("mods");
    let file: Upload = match upload::receive(req, &uploads).await {
        Ok(Some(file)) => file,
        Ok(None) => {
            return json_response(400, &json!({ "error": "Choose a file to add." }));
        }
        Err(res) => return res,
    };
    let response = {
        let dirs = mods.host.dirs.clone();
        let state = mods.host.state.clone();
        let server_name = name.clone();
        let temp = file.path.clone();
        let original = file.original_name.clone();
        change(&mods, &name, move || async move {
            let target =
                blocking(move || target_of(&server_name, template, &server, &dirs)).await?;
            let names = {
                let target = target.clone();
                blocking(move || install_upload(&target, &original, &temp, false)).await?
            };
            for installed in &names {
                activity(
                    &state,
                    "mods.installed",
                    &target.name,
                    &format!("Installed {installed} on {}.", target.name),
                );
            }
            let mut out = Map::new();
            out.insert("installed".into(), json!(names));
            Ok(out)
        })
        .await
    };
    discard(Some(file));
    finish_admin(
        &mods.host.state,
        &caller,
        "POST",
        &format!("/api/server/{name}/mods/upload"),
        &format!("Added a mod to {name}"),
        response,
    )
}

async fn install_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let body = body_of(req).await;
    let input = match body.get("input") {
        Some(Value::String(s)) => s.trim().to_owned(),
        _ => String::new(),
    };
    if input.is_empty() || input.chars().count() > INPUT_MAX {
        return json_response(
            400,
            &json!({ "error": format!("Paste a mod's address or name, up to {INPUT_MAX} characters."), "code": "bad_input" }),
        );
    }
    let accepted: Vec<String> = template.sources.iter().map(|id| label_of(id)).collect();
    let Some(found) = gp_mods::detect_source(&input) else {
        return json_response(
            400,
            &json!({ "error": "I don't recognise that link.", "code": "unrecognised", "accepted": accepted }),
        );
    };
    if !template.sources.contains(&found.source) {
        return json_response(
            400,
            &json!({
                "error": format!("This game doesn't take mods from {}.", label_of(found.source)),
                "code": "source_not_supported",
                "accepted": accepted,
            }),
        );
    }
    let mut ctx = install_context(template, &server, &mods.host.dirs);
    ctx.trusted = body.get("trusted") == Some(&Value::Bool(true));
    ctx.asset_name = match body.get("assetName") {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    };
    let response = {
        let dirs = mods.host.dirs.clone();
        let locks = mods.locks.clone();
        let server_name = name.clone();
        let source = found.source.to_owned();
        let reference = found.reference.clone();
        change(&mods, &name, move || async move {
            let target =
                blocking(move || target_of(&server_name, template, &server, &dirs)).await?;
            if target.template.adapter == Adapter::ScriptIds {
                return Err(ModError::bad(
                    "unsupported",
                    "This game's mods can't be added from an address.",
                ));
            }
            let report = install_from_source(&target, &source, &reference, &ctx).await?;
            let answer = {
                let mut out = Map::new();
                out.insert("installed".into(), json!(report.installed));
                out.insert("unverified".into(), json!(report.unverified));
                out.insert("skipped".into(), skipped_json(&report.skipped));
                out
            };
            let record_target = target.clone();
            blocking(move || {
                record_installed(&locks, &record_target, &report).map_err(|_| install_failed())
            })
            .await?;
            Ok(answer)
        })
        .await
    };
    finish_admin(
        &mods.host.state,
        &caller,
        "POST",
        &format!("/api/server/{name}/mods/install"),
        &format!("Installed a mod on {name}"),
        response,
    )
}

async fn update_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let body = body_of(req).await;
    let id = match body.get("id") {
        Some(Value::String(s)) if !s.is_empty() && s.chars().count() <= UPDATE_ID_MAX => s.clone(),
        _ => {
            return json_response(
                400,
                &json!({ "error": format!("id is required, up to {UPDATE_ID_MAX} characters."), "code": "bad_input" }),
            );
        }
    };
    let ctx = install_context(template, &server, &mods.host.dirs);
    let response = {
        let dirs = mods.host.dirs.clone();
        let locks = mods.locks.clone();
        let server_name = name.clone();
        change(&mods, &name, move || async move {
            let target =
                blocking(move || target_of(&server_name, template, &server, &dirs)).await?;
            let outcome = apply_update(&locks, &target, &id, &ctx).await?;
            let mut out = Map::new();
            out.insert(
                "updated".into(),
                json!({ "id": outcome.id, "from": outcome.from, "to": outcome.to }),
            );
            out.insert("installed".into(), json!(outcome.installed));
            out.insert("unverified".into(), json!(outcome.unverified));
            out.insert("skipped".into(), skipped_json(&outcome.skipped));
            Ok(out)
        })
        .await
    };
    finish_admin(
        &mods.host.state,
        &caller,
        "POST",
        &format!("/api/server/{name}/mods/update"),
        &format!("Updated a mod on {name}"),
        response,
    )
}

async fn workshop_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let id = js_string(body_of(req).await.get("id"));
    let response = {
        let dirs = mods.host.dirs.clone();
        let state = mods.host.state.clone();
        let server_name = name.clone();
        change(&mods, &name, move || async move {
            let target =
                blocking(move || target_of(&server_name, template, &server, &dirs)).await?;
            let item = gp_mods::sources::workshop::install_item(&target, &id).await?;
            activity(
                &state,
                "mods.installed",
                &target.name,
                &format!(
                    "Installed Workshop item {id} on {} ({}).",
                    target.name,
                    item.installed.join(", ")
                ),
            );
            let mut out = Map::new();
            out.insert("installed".into(), json!(item.installed));
            Ok(out)
        })
        .await
    };
    finish_admin(
        &mods.host.state,
        &caller,
        "POST",
        &format!("/api/server/{name}/mods/workshop"),
        &format!("Added a Workshop item to {name}"),
        response,
    )
}

async fn thunderstore_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    let package = js_string(body_of(req).await.get("package"));
    let ctx = install_context(template, &server, &mods.host.dirs);
    let response = {
        let dirs = mods.host.dirs.clone();
        let state = mods.host.state.clone();
        let server_name = name.clone();
        change(&mods, &name, move || async move {
            let target =
                blocking(move || target_of(&server_name, template, &server, &dirs)).await?;
            if target.template.adapter != Adapter::Thunderstore {
                return Err(ModError::bad(
                    "unsupported",
                    "This game doesn't take Thunderstore mods.",
                ));
            }
            let source = provider("thunderstore").ok_or_else(|| {
                ModError::bad("unsupported", "This game doesn't take Thunderstore mods.")
            })?;
            let installed = source.install(&target, &package, &ctx).await?;
            activity(
                &state,
                "mods.installed",
                &target.name,
                &format!(
                    "Installed {} on {}.",
                    installed.installed.join(", "),
                    target.name
                ),
            );
            let mut out = Map::new();
            out.insert("installed".into(), json!(installed.installed));
            Ok(out)
        })
        .await
    };
    finish_admin(
        &mods.host.state,
        &caller,
        "POST",
        &format!("/api/server/{name}/mods/thunderstore"),
        &format!("Added a Thunderstore package to {name}"),
        response,
    )
}

async fn enabled_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    if template.adapter == Adapter::ScriptIds {
        return forward(&mods, req).await;
    }
    let body = body_of(req).await;
    let (Some(Value::Bool(enabled)), Some(Value::String(id))) =
        (body.get("enabled"), body.get("id"))
    else {
        return json_response(
            400,
            &json!({ "error": "id and enabled (true or false) are required." }),
        );
    };
    let (enabled, id) = (*enabled, id.clone());
    let response = {
        let dirs = mods.host.dirs.clone();
        let server_name = name.clone();
        change(&mods, &name, move || async move {
            let target =
                blocking(move || target_of(&server_name, template, &server, &dirs)).await?;
            blocking(move || set_mod_enabled(&target, &id, enabled)).await?;
            Ok(Map::new())
        })
        .await
    };
    finish_admin(
        &mods.host.state,
        &caller,
        "PUT",
        &format!("/api/server/{name}/mods/enabled"),
        &format!("Changed a mod on {name}"),
        response,
    )
}

async fn remove_handler(
    State(mods): Shared,
    AxPath(name): AxPath<String>,
    caller: Caller,
    req: Request,
) -> Response {
    let (server, template) = match gate(&mods, &caller, &name).await {
        Ok(Some(found)) => found,
        Ok(None) => return forward(&mods, req).await,
        Err(res) => return res,
    };
    if template.adapter == Adapter::ScriptIds {
        return forward(&mods, req).await;
    }
    let body = body_of(req).await;
    let Some(Value::String(id)) = body.get("id").cloned() else {
        return json_response(400, &json!({ "error": "id is required." }));
    };
    let response = {
        let dirs = mods.host.dirs.clone();
        let state = mods.host.state.clone();
        let locks = mods.locks.clone();
        let server_name = name.clone();
        change(&mods, &name, move || async move {
            let target =
                blocking(move || target_of(&server_name, template, &server, &dirs)).await?;
            let removed = id.clone();
            let remove_target = target.clone();
            blocking(move || remove_mod(&remove_target, &removed)).await?;
            // The mod is gone either way. A record that can't be updated is logged, not reported as a failed removal.
            let forget_target = target.name.clone();
            let forget_id = id.clone();
            if let Err(err) = blocking(move || locks.forget_name(&forget_target, &forget_id)).await
            {
                tracing::error!(code = err.code(), "updating the mod lock failed");
            }
            activity(
                &state,
                "mods.removed",
                &target.name,
                &format!("Removed {id} from {}.", target.name),
            );
            Ok(Map::new())
        })
        .await
    };
    finish_admin(
        &mods.host.state,
        &caller,
        "POST",
        &format!("/api/server/{name}/mods/remove"),
        &format!("Removed a mod from {name}"),
        response,
    )
}

/// For the routes Node keeps (pack, share, ARK's start-script ids): the proxy answers them, and Node checks the admin itself.
async fn forward_always(State(mods): Shared, req: Request) -> Response {
    forward(&mods, req).await
}
