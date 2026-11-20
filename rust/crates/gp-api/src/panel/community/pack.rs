//! The mod pack link on the community address (Node's `routes/communityPack.js`). A player opens a link with a secret token and gets
//! the manifest, the zip, the list or the Modrinth pack. No sign-in. Every failed link is the same plain 404, except a real link whose
//! pack is too big to send. Answers are kept out of caches, referrers and search engines. Built by `panel::jobs::client_pack`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderName, HeaderValue};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Router};
use gp_mods::{ModError, ModLocks};
use serde_json::{json, Value};

use super::listener::ClientIp;
use crate::content_routes::mods::target::{install_context, template_of};
use crate::panel::jobs::client_pack::{
    build_pack, gather, manifest, mods_folder, unsupported, verify,
};
use crate::panel::jobs::Shares;
use crate::panel::PanelHost;
use crate::routes::json_response;

/// A visitor may ask for at most this many pack requests a minute, so the link can't keep the PC busy.
const WINDOW: Duration = Duration::from_secs(60);
const MAX_PER_WINDOW: u32 = 30;
/// Building a zip reads and hashes every mod, so only a couple may run at once.
const MAX_BUILDS: usize = 2;

/// What the pack link keeps: the panel (for the shares and the servers), the visitor counts and the builds in progress.
pub struct PackHost {
    panel: Arc<PanelHost>,
    seen: Mutex<HashMap<String, (u32, Instant)>>,
    builds: AtomicUsize,
}

/// Which answer a pack route gives.
#[derive(Clone, Copy)]
enum Want {
    Manifest,
    /// A pack in a format: `zip`, `list` or `mrpack`.
    Pack(&'static str),
}

/// The pack routes, mounted on the community listener only.
pub fn routes(panel: Arc<PanelHost>) -> Router {
    let host = Arc::new(PackHost {
        panel,
        seen: Mutex::new(HashMap::new()),
        builds: AtomicUsize::new(0),
    });
    Router::new()
        .route("/api/pack/{token}/{file}", get(file_route))
        .route("/api/pack/{token}", get(other_route))
        .with_state(host)
}

impl PackHost {
    /// Counts this request for its visitor. `false` once the visitor is over the limit for the minute.
    fn admit(&self, ip: &str) -> bool {
        let now = Instant::now();
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let entry = seen.entry(ip.to_string()).or_insert((0, now));
        if now.duration_since(entry.1) > WINDOW {
            *entry = (1, now);
        } else {
            entry.0 += 1;
        }
        let ok = entry.0 <= MAX_PER_WINDOW;
        if seen.len() > 5000 {
            seen.retain(|_, (_, since)| now.duration_since(*since) <= WINDOW);
        }
        ok
    }

    /// The server a token names, or `None` when the link is off, wrong, or the server is gone.
    async fn server_for(&self, token: &str) -> Option<(String, Value)> {
        let shares = self.panel.get::<Shares>()?;
        let name = shares.server_for_token(token).await?;
        let server = self.panel.content.servers.get(&name).await?;
        Some((name, server))
    }
}

/// `manifest.json`, `mod-pack.zip`, `mod-list.txt` and `mod-pack.mrpack`; any other file name is the same plain 404 as a wrong link.
/// (One route with the file as a parameter: a catch-all next to `{token}/...` routes is a conflict in the router.)
/// The Modrinth pack is for a Minecraft modpack only; for any other game it is the same plain 404 as a wrong link.
async fn file_route(
    State(host): State<Arc<PackHost>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Path((token, file)): Path<(String, String)>,
) -> Response {
    let want = match file.as_str() {
        "manifest.json" => Want::Manifest,
        "mod-pack.zip" => Want::Pack("zip"),
        "mod-list.txt" => Want::Pack("list"),
        "mod-pack.mrpack" => Want::Pack("mrpack"),
        _ => return other_route(State(host), Extension(ClientIp(ip))).await,
    };
    answer(&host, &ip, &token, want).await
}

/// Anything else under the pack address is the same plain 404 as a wrong link.
async fn other_route(
    State(host): State<Arc<PackHost>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
) -> Response {
    let res = if host.admit(&ip) {
        not_found()
    } else {
        slow_down()
    };
    with_headers(res)
}

/// One pack request: the visitor's count, the link, then the answer. Every failure is the same 404 (a pack too big is a 413).
async fn answer(host: &PackHost, ip: &str, token: &str, want: Want) -> Response {
    if !host.admit(ip) {
        return with_headers(slow_down());
    }
    let res = match want {
        Want::Manifest => manifest_answer(host, token).await,
        Want::Pack(format) => pack_answer(host, token, format).await,
    };
    with_headers(res)
}

/// `manifest.json`: what the player's client should have, from the lock.
async fn manifest_answer(host: &PackHost, token: &str) -> Response {
    let Some((name, server)) = host.server_for(token).await else {
        return not_found();
    };
    match manifest_of(host, &name, &server).await {
        Ok(body) => json_response(200, &body),
        Err(_) => not_found(),
    }
}

/// The pack in `format`, read into memory and its temp folder removed straight away.
async fn pack_answer(host: &PackHost, token: &str, format: &str) -> Response {
    let Some((name, server)) = host.server_for(token).await else {
        return not_found();
    };
    let busy = host
        .builds
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < MAX_BUILDS).then_some(n + 1)
        })
        .is_err();
    if busy {
        let res = json_response(503, &json!({ "error": "Busy. Try again in a moment." }));
        return with_header_value(res, header::RETRY_AFTER, "5");
    }
    let built = build_pack(
        &name,
        &server,
        template_of(&server),
        &host.panel.content.dirs,
        format,
    )
    .await;
    host.builds.fetch_sub(1, Ordering::SeqCst);
    let pack = match built {
        Ok(pack) => pack,
        Err(err) if err.code() == "pack_too_big" => {
            return json_response(
                413,
                &json!({ "error": "This pack is too big to download." }),
            )
        }
        Err(_) => return not_found(),
    };
    let read = tokio::fs::read(&pack.file).await;
    let _ = tokio::fs::remove_dir_all(&pack.dir).await;
    let Ok(bytes) = read else {
        return not_found();
    };
    let mime = match pack.name.rsplit('.').next() {
        Some("zip") => "application/zip",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, mime)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", pack.name),
        )
        .body(Body::from(bytes))
        .unwrap_or_else(|_| not_found())
}

/// The manifest of a server's pack, as the panel's own manifest route builds it (Node's `buildManifest`).
async fn manifest_of(host: &PackHost, name: &str, server: &Value) -> Result<Value, ModError> {
    let template = template_of(server);
    let dirs = &host.panel.content.dirs;
    let mods_dir = mods_folder(name, template, server, dirs)?;
    let locks = ModLocks::new(dirs.data_dir.clone());
    let mut rows = gather(&locks, name, &mods_dir);
    let rows = tokio::task::spawn_blocking(move || {
        verify(&mut rows, false);
        rows
    })
    .await
    .map_err(|_| ModError::new("io", 500, "Reading the mod manifest failed."))?;
    let template = template.ok_or_else(unsupported)?;
    let ctx = install_context(template, server, dirs);
    Ok(manifest(template, &ctx, &rows))
}

fn not_found() -> Response {
    json_response(404, &json!({ "error": "Not found." }))
}

fn slow_down() -> Response {
    json_response(
        429,
        &json!({ "error": "Slow down a little.", "code": "rate_limited" }),
    )
}

/// The headers every pack answer carries, the refusals included.
fn with_headers(mut res: Response) -> Response {
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex"),
    );
    res
}

fn with_header_value(mut res: Response, name: HeaderName, value: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(value) {
        res.headers_mut().insert(name, v);
    }
    res
}
