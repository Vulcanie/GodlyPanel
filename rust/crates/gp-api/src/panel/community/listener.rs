//! The community listener: a second, much smaller web server on this PC's loopback address, which a tunnel publishes (Node's
//! `services/communityListener.js`). It offers the page, guest sign-in and sign-up with a community code, the signed-in
//! account routes (sign-out, who am I, preferences, change password, sessions), the live-update stream and the read-only data a
//! guest sees, plus the mod pack link ([`super::pack`]). Administrators and moderators are signed out here unless the owner has
//! allowed staff sign-in; then the panel's own routes answer them, with their own role checks, except first-run setup.
//! Everything else under `/api` answers "Not found".
//!
//! Listener rules that differ from the panel's: its own login limiters (8 wrong guesses per account and 30 per address, or 5 and
//! 12 while staff may sign in), its own wrong-guess and staff messages, sign-ins recorded as `community`, a 4 KB body limit for
//! anyone who is not staff, a 300 s limit on receiving a request (408), and a cap of 600 requests a minute per visitor.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::response::Response;
use axum::routing::{any, delete, get, post};
use axum::{Extension, Router};
use gp_auth::limiter::LoginLimiter;
use gp_auth::password;
use gp_process::activity::{ActivityEvent, Level};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tower::ServiceExt;

use super::pack;
use super::CommunityHost;
use crate::audit::{data as audit_data, one_line};
use crate::hub::{frame, Viewer};
use crate::identity::{attach_user, issue_session, now_ms, Auth, RequestFacts};
use crate::lan_only::normalise_ip;
use crate::panel::accounts::{join_create, join_info, JoinInput};
use crate::panel::look;
use crate::panel::status;
use crate::panel::PanelHost;
use crate::routes::{auth, sessions};
use crate::routes::{
    error_response, js_string, json_body, json_response, require_viewer, truthy, with_cookie,
    with_header, Caller,
};
use crate::same_origin::same_origin;
use crate::security_headers::security_headers;
use crate::state::AppState;
use crate::static_ui::static_ui;

/// A visitor may make this many requests a minute, so one person can't use the PC up.
const WINDOW: Duration = Duration::from_secs(60);
const MAX_REQUESTS: u32 = 600;
/// What a stranger may send: a small body (Node's `express.json({limit: "4kb"})`).
const SMALL_BODY: usize = 4 * 1024;
/// How long a request may take to arrive in full (Node's `requestTimeout`). Live-update streams answer at once, so they are not cut.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// The limit above; debug builds (the test daemon) may shorten it with `GP_TEST_COMMUNITY_REQUEST_TIMEOUT_MS`.
fn request_timeout() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("GP_TEST_COMMUNITY_REQUEST_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        return Duration::from_millis(ms);
    }
    REQUEST_TIMEOUT
}

/// Live-update streams a community viewer may hold, in all and per address (Node's `SSE_GROUP`).
const SSE_MAX_GROUP: usize = 24;
const SSE_PER_ADDRESS: usize = 2;
/// The reads a guest may make (Node's `GUEST_READS`), besides the appearance and the artwork.
const GUEST_READS: [&str; 5] = [
    "/api/status",
    "/api/status/latest",
    "/api/operations",
    "/api/system-stats",
    "/api/server-stats",
];

/// The visitor's address, as the tunnel reports it (or the peer's, when the tunnel did not say).
#[derive(Clone, Debug)]
pub struct ClientIp(pub String);

/// A running listener: its port, and what stops it.
pub struct Listener {
    pub port: u16,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

/// The per-visitor request counts (Node's `seen`).
#[derive(Default)]
pub struct Counts(Mutex<HashMap<String, (u32, Instant)>>);

/// What the listener's routes and middleware share.
pub struct Ctx {
    pub host: Arc<CommunityHost>,
    /// Node's guest limiter, and the stricter staff one used while staff sign-in is on. Kept apart from the panel's own counts.
    guest_limiter: LoginLimiter,
    staff_limiter: LoginLimiter,
    counts: Counts,
    /// The panel's own routes for staff signed in here (Node's `staffApi`), with the panel's role checks.
    staff_api: Router,
}

impl Ctx {
    fn limiter(&self) -> &LoginLimiter {
        if self.host.staff_sign_in_on() {
            &self.staff_limiter
        } else {
            &self.guest_limiter
        }
    }
}

/// Binds the listener to this PC only (127.0.0.1) and serves it in the background.
pub async fn start(host: Arc<CommunityHost>, port: u16) -> Result<Listener, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(addr).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::AddrInUse {
            format!("Port {port} is in use by something else. Choose another port for the community view.")
        } else {
            format!("Couldn't open port {port}: {err}")
        }
    })?;
    let bound = listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|err| err.to_string())?;
    let app = app_on_large_stack(host).into_make_service_with_connect_info::<SocketAddr>();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let serving = axum::serve(listener, app).with_graceful_shutdown(async {
            let _ = stopped.await;
        });
        if let Err(err) = serving.await {
            tracing::warn!("the community listener stopped: {err}");
        }
    });
    Ok(Listener {
        port: bound,
        stop,
        task,
    })
}

/// Builds the listener's application on a thread with a large stack. The panel's router is very deep, and a debug build of it
/// overflows the 2 MB stack of a request worker, which took the whole daemon down when the view was switched on.
fn app_on_large_stack(host: Arc<CommunityHost>) -> Router {
    let for_thread = host.clone();
    let built = std::thread::Builder::new()
        .name("gp-community-app".into())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || app(for_thread));
    match built {
        Ok(handle) => match handle.join() {
            Ok(router) => router,
            Err(_) => app(host),
        },
        Err(_) => app(host),
    }
}

/// Stops the listener and closes what is still open on it.
pub async fn stop(listener: Listener) {
    let _ = listener.stop.send(());
    let abort = listener.task.abort_handle();
    if tokio::time::timeout(Duration::from_secs(2), listener.task)
        .await
        .is_err()
    {
        abort.abort();
    }
}

/// The panel's own API as staff see it through the listener: the same routes, minus the sign-in ones the listener answers itself.
fn staff_api(panel: &Arc<PanelHost>) -> Router {
    Router::new()
        .merge(crate::routes::owned_routes(panel.state.clone()))
        .merge(crate::content_routes::routes(panel.content.clone()))
        .merge(crate::ops_routes::routes(panel.ops.clone()))
        .merge(crate::panel::routes(panel))
        .fallback(not_found)
        .layer(from_fn(no_setup))
}

/// First-run setup is for the computer running the panel only: through the listener it does not exist.
async fn no_setup(req: Request, next: Next) -> Response {
    if req.uri().path().starts_with("/api/setup") {
        return not_found().await;
    }
    next.run(req).await
}

/// The listener's application: the same middleware order as Node's, then the routes it offers, then the page.
pub fn app(host: Arc<CommunityHost>) -> Router {
    let panel = host.panel.clone();
    let state = panel.state.clone();
    let ctx = Arc::new(Ctx {
        host: host.clone(),
        guest_limiter: LoginLimiter::new(8, 30),
        staff_limiter: LoginLimiter::new(5, 12),
        counts: Counts::default(),
        staff_api: staff_api(&panel),
    });
    let public = Router::new()
        .route("/api/auth/login", post(login_route))
        .route("/api/auth/change-password", post(change_password_route))
        .route(
            "/api/auth/join",
            get(join_info_route).post(join_create_route),
        )
        .route("/api/events", get(events_route))
        .with_state(ctx.clone());
    let accounts = Router::new()
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/me", get(auth::me))
        .route(
            "/api/auth/preferences",
            get(auth::preferences).put(auth::set_preferences),
        )
        .route("/api/auth/sessions", get(sessions::own))
        .route(
            "/api/auth/sessions/revoke-others",
            post(sessions::revoke_others),
        )
        .route("/api/auth/sessions/{id}", delete(sessions::revoke_own))
        .with_state(state.clone());
    let routes = public
        .merge(accounts)
        .merge(pack::routes(panel.clone()))
        .merge(status::routes(panel.clone()))
        .merge(look::public_routes(panel.clone()))
        .route("/api", any(not_found));
    // (No `/api/{*rest}` route: a path matched there would carry its `rest` parameter into the staff routes' own matching.)
    let ui = static_ui(state.dirs.ui_dir.clone());
    routes
        .fallback(move |req: Request| {
            let ui = ui.clone();
            async move {
                if req.uri().path().starts_with("/api/") {
                    return not_found().await;
                }
                ui.oneshot(req)
                    .await
                    .unwrap_or_else(|never: Infallible| match never {})
            }
        })
        .layer(from_fn_with_state(ctx.clone(), guest_gate))
        .layer(from_fn_with_state(ctx.clone(), staff_gate))
        .layer(from_fn_with_state(state, attach_user))
        .layer(from_fn_with_state(ctx.clone(), visitor_gate))
        .layer(from_fn_with_state(ctx.clone(), host_gate))
        .layer(from_fn(no_store))
        .layer(from_fn_with_state(
            Arc::new(Vec::<String>::new()),
            same_origin,
        ))
        .layer(from_fn(security_headers))
        .layer(from_fn(deadline))
}

async fn not_found() -> Response {
    json_response(404, &json!({"error": "Not found."}))
}

async fn no_store(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// A request that does not arrive in full within the limit is answered 408 and closed (Node's `requestTimeout`).
async fn deadline(req: Request, next: Next) -> Response {
    match tokio::time::timeout(request_timeout(), next.run(req)).await {
        Ok(res) => res,
        Err(_) => Response::builder()
            .status(StatusCode::REQUEST_TIMEOUT)
            .header(header::CONNECTION, "close")
            .body(Body::empty())
            .unwrap_or_default(),
    }
}

/// Only the chosen public name gets in. Anything else, including the PC's own address, is refused.
async fn host_gate(State(ctx): State<Arc<Ctx>>, req: Request, next: Next) -> Response {
    let header_value = header_text(req.headers(), "host");
    if !ctx.host.view_allows(&header_value) {
        return json_response(421, &json!({"error": "This address isn't served here."}));
    }
    next.run(req).await
}

/// Works out who is asking (the tunnel's header, when it is a real address), and holds each visitor to the request cap.
async fn visitor_gate(State(ctx): State<Arc<Ctx>>, mut req: Request, next: Next) -> Response {
    let claimed = header_text(req.headers(), "cf-connecting-ip")
        .trim()
        .to_string();
    let ip = if claimed.parse::<IpAddr>().is_ok() {
        claimed
    } else {
        req.extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| normalise_ip(&c.0.ip().to_string()))
            .unwrap_or_default()
    };
    let now = Instant::now();
    let over = {
        let mut seen = ctx.counts.0.lock().unwrap_or_else(|e| e.into_inner());
        let entry = seen.entry(ip.clone()).or_insert((0, now));
        if now.duration_since(entry.1) > WINDOW {
            *entry = (1, now);
        } else {
            entry.0 += 1;
        }
        let over = entry.0 > MAX_REQUESTS;
        if seen.len() > 5000 {
            seen.retain(|_, (_, since)| now.duration_since(*since) <= WINDOW);
        }
        over
    };
    if over {
        return error_response(429, "Slow down a little.", Some("rate_limited"));
    }
    req.extensions_mut().insert(ClientIp(ip));
    next.run(req).await
}

/// Routes that the listener answers itself, whoever asks: the sign-in and account routes, the live stream, the mod pack link.
fn listener_owns(method: &Method, path: &str) -> bool {
    matches!(
        path,
        "/api/auth/login"
            | "/api/auth/logout"
            | "/api/auth/me"
            | "/api/auth/join"
            | "/api/auth/change-password"
            | "/api/auth/preferences"
            | "/api/auth/sessions"
            | "/api/events"
    ) || path.starts_with("/api/auth/sessions/")
        || (*method == Method::GET && path.starts_with("/api/pack/"))
}

/// Node's staff rule. With staff sign-in off, an administrator or moderator is treated as signed out here. With it on, the panel's
/// own API answers them, except the routes the listener answers itself and first-run setup. Anyone who is not staff gets the
/// small body limit.
async fn staff_gate(State(ctx): State<Arc<Ctx>>, mut req: Request, next: Next) -> Response {
    let staff = req
        .extensions()
        .get::<Auth>()
        .and_then(|a| a.0.as_ref())
        .is_some_and(|id| id.role != "guest");
    let allowed = staff && ctx.host.staff_sign_in_on();
    if staff && !allowed {
        req.extensions_mut().insert(Auth(None));
    }
    if !allowed {
        if too_large(&req) {
            return json_response(413, &json!({"error": "That request wasn't valid."}));
        }
        return next.run(req).await;
    }
    let path = req.uri().path().to_string();
    if path.starts_with("/api/") && !listener_owns(req.method(), &path) {
        if path == "/api/setup/status" {
            return not_found().await;
        }
        return ctx
            .staff_api
            .clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|never: Infallible| match never {});
    }
    next.run(req).await
}

/// A JSON body over the small limit (Node's `express.json({limit: "4kb"})`).
fn too_large(req: &Request) -> bool {
    let json = header_text(req.headers(), "content-type")
        .to_ascii_lowercase()
        .starts_with("application/json");
    let length = header_text(req.headers(), "content-length")
        .parse::<usize>()
        .unwrap_or(0);
    json && length > SMALL_BODY
}

/// Everything under `/api` that the listener does not answer itself needs a guest's sign-in, and only the reads a guest may make
/// answer. Anything else is "Not found". The page itself is not gated.
async fn guest_gate(State(_ctx): State<Arc<Ctx>>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if !path.starts_with("/api/") || listener_owns(req.method(), &path) {
        return next.run(req).await;
    }
    let identity = req.extensions().get::<Auth>().and_then(|a| a.0.clone());
    match identity {
        None => return error_response(401, "Sign in required.", Some("unauthenticated")),
        Some(id) if id.role != "guest" => {
            return error_response(403, "You don't have access to that.", Some("forbidden"))
        }
        Some(_) => {}
    }
    if !is_guest_read(req.method(), &path) {
        return json_response(404, &json!({"error": "Not found."}));
    }
    next.run(req).await
}

fn is_guest_read(method: &Method, path: &str) -> bool {
    if *method != Method::GET {
        return false;
    }
    if GUEST_READS.contains(&path) || path == "/api/appearance" {
        return true;
    }
    path.strip_prefix("/api/art/")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

/// `POST /api/auth/login`: a guest's sign-in (Node's listener login). A staff account gets the right password's answer only while
/// staff sign-in is on.
async fn login_route(
    State(ctx): State<Arc<Ctx>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let limiter = ctx.limiter();
    let body = json_body(&body);
    let name = js_string(body.get("username"));
    let account = name.to_lowercase();
    if let Some(wait) = limiter.check(&ip, &account) {
        return rate_limited(wait);
    }
    if !truthy(body.get("username")) || !truthy(body.get("password")) {
        return error_response(400, "Username and password are required.", None);
    }
    let supplied = js_string(body.get("password"));
    let state = ctx.host.panel.state.clone();
    let setup = state.users_read().needs_setup();
    let found = state.users_read().get_by_username(&name);
    let usable = found.filter(|u| !u.disabled);
    let hash = usable.as_ref().map_or_else(
        || password::dummy_hash().to_string(),
        |u| u.password_hash.clone(),
    );
    let matched = check_password(supplied, hash).await;
    // A wrong password, an unknown name and a disabled account all read the same, so this page can't be used to find out which
    // names exist.
    let Some(user) = usable.filter(|_| matched && !setup) else {
        limiter.record_failure(&ip, &account);
        let shown = one_line(&name, 40);
        state.audit.record(
            now_ms(),
            "auth.failed",
            "warn",
            &format!("A sign-in as \"{shown}\" failed from outside the home network."),
            Some(audit_data(&[("user", shown.as_str()), ("ip", ip.as_str())])),
        );
        return error_response(401, "Incorrect username or password.", None);
    };
    let staff = user.role != "guest";
    // The right password for an administrator or moderator while staff sign-in is off: told what is going on. Only reached with the
    // correct password, so it tells a stranger nothing new, and it is not counted as a wrong guess.
    if staff && !ctx.host.staff_sign_in_on() {
        return error_response(
            403,
            &format!(
                "Your password is right, but {} accounts can't sign in on this public address. Open GodlyPanel on your own network (or through your VPN) instead. The owner can also allow staff to sign in here: Settings → Community view → \"Let administrators and moderators sign in here too\".",
                user.role
            ),
            Some("staff_not_allowed_here"),
        );
    }
    limiter.clear(&account);
    // The sign-in is recorded at the visitor's own address, as the tunnel reports it.
    let facts = RequestFacts {
        ip: &ip,
        ..caller.facts()
    };
    let (cookie, evicted) = match issue_session(&state, &user, &facts, "community", now_ms()) {
        Ok(done) => done,
        Err(err) => {
            tracing::error!("couldn't record a sign-in on the community listener: {err}");
            return error_response(500, "Something went wrong.", None);
        }
    };
    state.sessions_ended(&evicted);
    if staff {
        ctx.host.activity.log(ActivityEvent {
            kind: "community.staff-signin".to_string(),
            server: None,
            level: Level::Info,
            message: format!(
                "{} ({}) signed in from outside the home network.",
                user.username, user.role
            ),
            data: Some(json!({ "ip": ip })),
        });
    }
    with_cookie(
        json_response(
            200,
            &json!({ "user": { "username": user.username, "role": user.role } }),
        ),
        &cookie,
    )
}

/// `POST /api/auth/change-password`: the panel's change, with the fresh sign-in recorded as a community one.
async fn change_password_route(
    State(ctx): State<Arc<Ctx>>,
    caller: Caller,
    body: Bytes,
) -> Response {
    auth::change_password_as(ctx.host.panel.state.clone(), caller, body, "community").await
}

/// The 429 a sign-in answers with when a limiter says wait (Node's `loginGuard`).
fn rate_limited(wait: u64) -> Response {
    let res = error_response(
        429,
        &format!(
            "Too many failed sign-in attempts. Try again in {} minute(s).",
            wait.div_ceil(60)
        ),
        Some("rate_limited"),
    );
    with_header(res, header::RETRY_AFTER, &wait.to_string())
}

/// Compares a password against a hash on a blocking thread (bcrypt takes a quarter of a second).
async fn check_password(password: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || password::verify(&password, &hash))
        .await
        .unwrap_or(false)
}

/// `GET /api/auth/join`: whether a community code is being taken right now.
async fn join_info_route(State(ctx): State<Arc<Ctx>>) -> Response {
    json_response(200, &json!({ "open": join_info(&ctx.host.panel) }))
}

/// `POST /api/auth/join`: makes a guest account for someone with the community code, and signs them in.
async fn join_create_route(
    State(ctx): State<Arc<Ctx>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > SMALL_BODY {
        return json_response(413, &json!({"error": "That request wasn't valid."}));
    }
    let parsed: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(_) => return json_response(400, &json!({"error": "That request wasn't valid."})),
        }
    };
    let text = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let (code, username, password) = (text("code"), text("username"), text("password"));
    if code.is_empty() || username.is_empty() || password.is_empty() {
        return json_response(
            400,
            &json!({"error": "A code, a username and a password are all needed."}),
        );
    }
    let made = join_create(
        &ctx.host.panel,
        JoinInput {
            code,
            username,
            password,
        },
        &ip,
    )
    .await;
    let user = match made {
        Ok(user) => user,
        Err(failure) => {
            let mut body = json!({ "error": failure.message });
            if let (Some(obj), Some(code)) = (body.as_object_mut(), failure.code) {
                obj.insert("code".into(), Value::from(code));
            }
            let mut res = json_response(failure.status, &body);
            if failure.status == 429 {
                res.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
            }
            return res;
        }
    };
    let user_agent = header_text(&headers, "user-agent");
    let facts = RequestFacts {
        cookie: None,
        forwarded_proto: header_text_opt(&headers, "x-forwarded-proto"),
        cf_ray: header_text_opt(&headers, "cf-ray"),
        ip: &ip,
        user_agent: &user_agent,
    };
    let state = ctx.host.panel.state.clone();
    let signed = match issue_session(&state, &user, &facts, "community", now_ms()) {
        Ok(signed) => signed,
        Err(err) => {
            tracing::error!("couldn't start a sign-in on the community listener: {err}");
            return json_response(500, &json!({"error": "Something went wrong."}));
        }
    };
    state.sessions_ended(&signed.1);
    let mut res = json_response(
        200,
        &json!({ "user": { "username": user.username, "role": user.role } }),
    );
    if let Ok(value) = HeaderValue::from_str(&signed.0) {
        res.headers_mut().append(header::SET_COOKIE, value);
    }
    res
}

/// `GET /api/events`: the live-update stream for everyone signed in here (Node's `addSseClient` with the community group).
async fn events_route(
    State(ctx): State<Arc<Ctx>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    caller: Caller,
) -> Response {
    let state: Arc<AppState> = ctx.host.panel.state.clone();
    let identity = match require_viewer(&state, &caller) {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let viewer = Viewer::of(Some(&identity));
    let hub = ctx.host.panel.process.hub.clone();
    match hub.connect(
        viewer,
        Some("community".to_string()),
        Some(ip),
        SSE_MAX_GROUP,
        SSE_PER_ADDRESS,
    ) {
        Ok(rx) => {
            let frames = ReceiverStream::new(rx)
                .map(|f| Ok::<Bytes, Infallible>(Bytes::copy_from_slice(f.as_bytes())));
            stream_response(Body::from_stream(frames))
        }
        Err(_) => {
            let said = frame(&json!({ "type": "error", "message": "Too many live connections." }));
            stream_response(Body::from(said.to_string()))
        }
    }
}

fn stream_response(body: Body) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(body)
        .unwrap_or_default()
}

fn header_text(headers: &HeaderMap, name: &str) -> String {
    header_text_opt(headers, name).unwrap_or("").to_string()
}

fn header_text_opt<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_listener_answers_its_own_routes_whoever_asks() {
        assert!(listener_owns(&Method::POST, "/api/auth/login"));
        assert!(listener_owns(&Method::GET, "/api/auth/sessions/abc"));
        assert!(listener_owns(&Method::GET, "/api/events"));
        assert!(listener_owns(&Method::GET, "/api/pack/x/mod-list.txt"));
        assert!(!listener_owns(&Method::POST, "/api/pack/x/mod-list.txt"));
        assert!(!listener_owns(&Method::GET, "/api/users/sessions"));
    }

    #[test]
    fn guests_may_only_read_the_dashboard_and_artwork() {
        assert!(is_guest_read(&Method::GET, "/api/status"));
        assert!(is_guest_read(&Method::GET, "/api/art/cover"));
        assert!(!is_guest_read(&Method::GET, "/api/art/cover/extra"));
        assert!(!is_guest_read(&Method::POST, "/api/status"));
    }
}
