//! The bot's connection to Discord (Node's `connect`, `scheduleReconnect`, `rest`, `registerCommands` and `onInteraction`):
//! a WebSocket for HELLO, heartbeats, IDENTIFY, READY and interactions, and plain web calls to register the commands and
//! answer them. Nothing is logged that holds the token or an address.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::Method;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::{interval_at, Instant, Interval};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{self, Message};

use super::commands::{self, Ctx};
use super::{js_slice, js_string, Creds, Inner};

const USER_AGENT: &str = "GodlyPanel (https://github.com/Vulcanie/GodlyPanel, 0.1)";
const REST_TIMEOUT: Duration = Duration::from_secs(15);
const DISCONNECTED: &str = "Disconnected from Discord.";

/// How one connection ended.
pub(crate) enum Outcome {
    /// Turned off or replaced: say nothing more.
    Stopped,
    /// The connection dropped: retry after the backoff, with this reason in the status.
    Lost(String),
    /// Discord refused for good: stop, with this message.
    Fatal(&'static str),
}

/// Keeps one run connected until it is stopped or Discord refuses it (Node's `connect` and `scheduleReconnect`).
pub(crate) async fn supervise(inner: Arc<Inner>, run: u64, mut stop: oneshot::Receiver<()>) {
    loop {
        let creds = Creds::from_settings(&inner.source.load());
        if !inner.is_wanted(run) || !creds.enabled || creds.token.is_empty() {
            return;
        }
        inner.update(run, |sh| {
            sh.has_socket = true;
            sh.bot.status = "connecting";
            sh.bot.detail = "Connecting to Discord…".to_string();
        });
        match session(&inner, run, &creds, &mut stop).await {
            Outcome::Stopped => return,
            Outcome::Fatal(detail) => {
                inner.give_up(run, detail);
                return;
            }
            Outcome::Lost(reason) => {
                let Some(wait) = inner.schedule_retry(run, &reason) else {
                    return;
                };
                tokio::select! {
                    _ = &mut stop => return,
                    () = tokio::time::sleep(Duration::from_millis(wait)) => {}
                }
            }
        }
    }
}

/// One WebSocket connection, from dialling to the close.
async fn session(
    inner: &Arc<Inner>,
    run: u64,
    creds: &Creds,
    stop: &mut oneshot::Receiver<()>,
) -> Outcome {
    // Node's WebSocket constructor throws for any other scheme, and the bot reports that as a connection error.
    let gateway = inner.config.gateway.as_str();
    if !(gateway.starts_with("ws://") || gateway.starts_with("wss://")) {
        return Outcome::Lost(
            "Couldn't connect: The URL's scheme must be either 'ws' or 'wss'.".to_string(),
        );
    }
    let dialing = connect_async(gateway);
    let ws = tokio::select! {
        _ = &mut *stop => return Outcome::Stopped,
        dialed = dialing => match dialed {
            Ok((ws, _)) => ws,
            Err(tungstenite::Error::Url(err)) => return Outcome::Lost(format!("Couldn't connect: {err}.")),
            Err(_) => return Outcome::Lost(DISCONNECTED.to_string()),
        },
    };
    let (mut write, mut read) = ws.split();
    let mut conn = Conn::default();
    loop {
        let incoming = tokio::select! {
            _ = &mut *stop => {
                let _ = write.send(close(1000)).await;
                return Outcome::Stopped;
            }
            () = tick(&mut conn.heartbeat) => {
                if conn.ack_pending {
                    // No answer to the last heartbeat: the connection is dead.
                    let _ = write.send(close(4000)).await;
                    return Outcome::Lost(DISCONNECTED.to_string());
                }
                conn.ack_pending = true;
                let _ = write.send(text(heartbeat_payload(&conn.last_seq))).await;
                None
            }
            frame = read.next() => Some(frame),
        };
        let Some(frame) = incoming else {
            continue;
        };
        let message = match frame {
            None | Some(Err(_)) => return Outcome::Lost(DISCONNECTED.to_string()),
            Some(Ok(message)) => message,
        };
        let body = match message {
            Message::Text(body) => body.as_str().to_owned(),
            Message::Binary(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Message::Close(closing) => return close_outcome(closing.map(|c| u16::from(c.code))),
            _ => continue,
        };
        // Anything that is not JSON is ignored, as in Node.
        let Ok(msg) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        let step = on_message(inner, run, creds, &msg, &mut conn);
        for payload in step.sends {
            let _ = write.send(text(payload)).await;
        }
        if let Some((code, outcome)) = step.leave {
            let _ = write.send(close(code)).await;
            return outcome;
        }
    }
}

/// What a closed connection means: a refusal Discord will not reverse, or a drop worth retrying.
fn close_outcome(code: Option<u16>) -> Outcome {
    match fatal_detail(code) {
        Some(detail) => Outcome::Fatal(detail),
        None => Outcome::Lost(DISCONNECTED.to_string()),
    }
}

fn fatal_detail(code: Option<u16>) -> Option<&'static str> {
    match code {
        Some(4004) => Some("Discord rejected the token. Check it in Settings."),
        Some(4013) => Some("Discord rejected the bot's settings (intents)."),
        Some(4014) => Some("The bot isn't allowed what it asked for."),
        _ => None,
    }
}

/// The per-connection bookkeeping: the last sequence number, whether the last heartbeat was answered, the heartbeat timer.
#[derive(Default)]
struct Conn {
    last_seq: Value,
    ack_pending: bool,
    heartbeat: Option<Interval>,
}

/// What handling one gateway message asks the connection to do.
#[derive(Default)]
struct Step {
    sends: Vec<String>,
    leave: Option<(u16, Outcome)>,
}

fn on_message(inner: &Arc<Inner>, run: u64, creds: &Creds, msg: &Value, conn: &mut Conn) -> Step {
    if let Some(seq) = msg.get("s").filter(|s| !s.is_null()) {
        conn.last_seq = seq.clone();
    }
    let mut step = Step::default();
    match msg.get("op").and_then(Value::as_i64) {
        // HELLO: start heartbeating at the interval it gives, then identify (no intents: only commands are needed).
        Some(10) => {
            let ms = msg
                .pointer("/d/heartbeat_interval")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .max(1.0) as u64;
            let period = Duration::from_millis(ms);
            conn.heartbeat = Some(interval_at(Instant::now() + period, period));
            step.sends.push(identify(creds));
        }
        Some(11) => conn.ack_pending = false,
        // Discord asks for a heartbeat now.
        Some(1) => step.sends.push(heartbeat_payload(&conn.last_seq)),
        Some(7) => step.leave = Some((4001, Outcome::Lost(DISCONNECTED.to_string()))),
        Some(9) => {
            inner.update(run, |sh| {
                sh.bot.status = "reconnecting";
                sh.bot.detail = "Discord refused the session.".to_string();
            });
            step.leave = Some((4002, Outcome::Lost(DISCONNECTED.to_string())));
        }
        Some(0) => match msg.get("t").and_then(Value::as_str) {
            Some("READY") => ready(inner, run, creds, msg),
            Some("INTERACTION_CREATE") => {
                let interaction = msg.get("d").cloned().unwrap_or(Value::Null);
                tokio::spawn(on_interaction(inner.clone(), interaction, creds.clone()));
            }
            _ => {}
        },
        _ => {}
    }
    step
}

/// READY: the bot is online; its commands are then registered in the one server (the outcome shows in the state).
fn ready(inner: &Arc<Inner>, run: u64, creds: &Creds, msg: &Value) {
    let user = msg
        .pointer("/d/user/username")
        .and_then(Value::as_str)
        .map(str::to_string);
    inner.update(run, |sh| {
        sh.attempts = 0;
        sh.bot.status = "online";
        sh.bot.detail = "Connected.".to_string();
        sh.bot.user = user;
    });
    let inner = inner.clone();
    let creds = creds.clone();
    tokio::spawn(async move {
        match register_commands(&inner.http, &inner.config.api, &creds).await {
            Ok(()) => inner.update(run, |sh| sh.bot.registered = true),
            Err(err) => inner.update(run, |sh| {
                sh.bot.registered = false;
                sh.bot.detail =
                    format!("Connected, but the commands couldn't be registered: {err}");
            }),
        }
    });
}

/// Make Discord's list of this bot's commands match ours, in the one server it is set up for.
pub async fn register_commands(
    http: &reqwest::Client,
    api: &str,
    creds: &Creds,
) -> Result<(), String> {
    let path = format!(
        "/applications/{}/guilds/{}/commands",
        creds.application_id, creds.guild_id
    );
    rest(
        http,
        api,
        Method::PUT,
        &path,
        Some(&commands::commands()),
        &creds.token,
    )
    .await
    .map(|_| ())
}

/// Answers one interaction: the response goes back to Discord, if there is one.
pub(crate) async fn on_interaction(inner: Arc<Inner>, interaction: Value, creds: Creds) {
    let ctx = Ctx {
        guild_id: Some(creds.guild_id.clone()),
        admin_role_id: inner.source.load().admin_role_id,
    };
    let Some(response) =
        commands::handle_interaction(&interaction, &ctx, inner.ports.as_ref()).await
    else {
        return;
    };
    let path = format!(
        "/interactions/{}/{}/callback",
        js_string(interaction.get("id")),
        js_string(interaction.get("token"))
    );
    if let Err(err) = rest(
        &inner.http,
        &inner.config.api,
        Method::POST,
        &path,
        Some(&response),
        &creds.token,
    )
    .await
    {
        tracing::warn!("[discord-bot] Couldn't answer a command: {err}");
    }
}

/// One call to Discord's web API (Node's `rest`). Errors carry Discord's status and the start of its answer, never the URL
/// or the token. Returns the JSON answer, or `None` for an empty one.
pub async fn rest(
    http: &reqwest::Client,
    api: &str,
    method: Method,
    path: &str,
    body: Option<&Value>,
    token: &str,
) -> Result<Option<Value>, String> {
    let mut request = http
        .request(method, format!("{api}{path}"))
        .header(reqwest::header::AUTHORIZATION, format!("Bot {token}"))
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .timeout(REST_TIMEOUT);
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.map_err(|err| {
        if err.is_timeout() {
            "The operation was aborted due to timeout".to_string()
        } else {
            "fetch failed".to_string()
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        let tail = if text.is_empty() {
            String::new()
        } else {
            format!(": {}", js_slice(&text, 200))
        };
        return Err(format!("Discord answered {}{tail}", status.as_u16()));
    }
    if status.as_u16() == 204 {
        return Ok(None);
    }
    Ok(response.json::<Value>().await.ok())
}

async fn tick(heartbeat: &mut Option<Interval>) {
    match heartbeat {
        Some(timer) => {
            timer.tick().await;
        }
        None => std::future::pending::<()>().await,
    }
}

fn identify(creds: &Creds) -> String {
    json!({
        "op": 2,
        "d": {
            "token": creds.token,
            "intents": 0,
            "properties": { "os": "windows", "browser": "godlypanel", "device": "godlypanel" },
        },
    })
    .to_string()
}

fn heartbeat_payload(seq: &Value) -> String {
    json!({ "op": 1, "d": seq }).to_string()
}

fn text(payload: String) -> Message {
    Message::Text(payload)
}

fn close(code: u16) -> Message {
    Message::Close(Some(CloseFrame {
        code: code.into(),
        reason: "".into(),
    }))
}

#[cfg(test)]
pub(crate) mod fake {
    //! A stand-in for Discord, mirroring `tests/helpers/fakeDiscord.js`: the gateway (a WebSocket accepted on 127.0.0.1:0)
    //! says hello, checks the token when the bot identifies, answers heartbeats, can push interactions and other frames, and
    //! records the commands the bot registered and the answers it gave. The web calls are served over HTTP on another port.

    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Duration;

    use axum::body::Bytes;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{post, put};
    use axum::Router;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio::net::TcpListener;
    use tokio::sync::{broadcast, mpsc};
    use tokio::task::JoinHandle;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::Message;

    /// How the stand-in behaves.
    #[derive(Clone)]
    pub(crate) struct Behaviour {
        pub token: String,
        pub application_id: String,
        pub guild_id: String,
        pub heartbeat_ms: u64,
        /// When false, heartbeats are never answered (a dead connection).
        pub ack_heartbeats: bool,
        /// When true, the command registration fails with a 500.
        pub register_fail: bool,
    }

    impl Behaviour {
        pub(crate) fn new(token: &str) -> Behaviour {
            Behaviour {
                token: token.to_string(),
                application_id: "111".to_string(),
                guild_id: "222".to_string(),
                heartbeat_ms: 60,
                ack_heartbeats: true,
                register_fail: false,
            }
        }
    }

    /// What the test asks a live connection to send.
    enum Push {
        Json(Value),
        Close(u16),
        Drop,
    }

    struct Live {
        tx: mpsc::UnboundedSender<Push>,
        identified: bool,
    }

    struct Shared {
        behaviour: Mutex<Behaviour>,
        registered: Mutex<Vec<Value>>,
        answers: broadcast::Sender<Value>,
        identifies: AtomicUsize,
        heartbeats: Mutex<Vec<Value>>,
        close_codes: Mutex<Vec<u16>>,
        live: Mutex<HashMap<u64, Live>>,
        next_id: AtomicU64,
    }

    impl Shared {
        fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
            mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    pub(crate) struct FakeDiscord {
        pub api: String,
        pub gateway: String,
        shared: Arc<Shared>,
        tasks: Vec<JoinHandle<()>>,
    }

    impl Drop for FakeDiscord {
        fn drop(&mut self) {
            for task in &self.tasks {
                task.abort();
            }
        }
    }

    impl FakeDiscord {
        pub(crate) async fn start(behaviour: Behaviour) -> FakeDiscord {
            let (answers, _) = broadcast::channel(64);
            let shared = Arc::new(Shared {
                behaviour: Mutex::new(behaviour),
                registered: Mutex::new(Vec::new()),
                answers,
                identifies: AtomicUsize::new(0),
                heartbeats: Mutex::new(Vec::new()),
                close_codes: Mutex::new(Vec::new()),
                live: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
            });

            let rest_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let rest_port = rest_listener.local_addr().unwrap().port();
            let app = Router::new()
                .route(
                    "/api/v10/applications/{app}/guilds/{guild}/commands",
                    put(register),
                )
                .route(
                    "/api/v10/interactions/{id}/{token}/callback",
                    post(callback),
                )
                .with_state(shared.clone());
            let rest_task = tokio::spawn(async move {
                let _ = axum::serve(rest_listener, app).await;
            });

            let gateway_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let gateway_port = gateway_listener.local_addr().unwrap().port();
            let accept_shared = shared.clone();
            let gateway_task = tokio::spawn(async move {
                while let Ok((stream, _)) = gateway_listener.accept().await {
                    tokio::spawn(gateway_session(accept_shared.clone(), stream));
                }
            });

            FakeDiscord {
                api: format!("http://127.0.0.1:{rest_port}/api/v10"),
                gateway: format!("ws://127.0.0.1:{gateway_port}/"),
                shared,
                tasks: vec![rest_task, gateway_task],
            }
        }

        /// Every command list the bot registered, in order.
        pub(crate) fn registered(&self) -> Vec<Value> {
            Shared::lock(&self.shared.registered).clone()
        }

        pub(crate) fn identifies(&self) -> usize {
            self.shared.identifies.load(Ordering::SeqCst)
        }

        /// The `d` of every heartbeat the bot sent.
        pub(crate) fn heartbeats(&self) -> Vec<Value> {
            Shared::lock(&self.shared.heartbeats).clone()
        }

        /// The close codes the bot sent.
        pub(crate) fn close_codes(&self) -> Vec<u16> {
            Shared::lock(&self.shared.close_codes).clone()
        }

        /// Is a bot connected and identified right now?
        pub(crate) fn connected(&self) -> bool {
            Shared::lock(&self.shared.live)
                .values()
                .any(|l| l.identified)
        }

        /// Sends a raw frame to every identified connection. False when none is connected.
        pub(crate) fn push(&self, frame: Value) -> bool {
            self.send_to_identified(Push::Json(frame))
        }

        /// Closes every identified connection with this code (a refusal such as 4013).
        pub(crate) fn close_session(&self, code: u16) -> bool {
            self.send_to_identified(Push::Close(code))
        }

        /// Drops every connection without a close frame.
        pub(crate) fn drop_connections(&self) {
            for live in Shared::lock(&self.shared.live).values() {
                let _ = live.tx.send(Push::Drop);
            }
        }

        fn send_to_identified(&self, push: Push) -> bool {
            let live = Shared::lock(&self.shared.live);
            let mut sent = false;
            for entry in live.values().filter(|l| l.identified) {
                sent |= entry.tx.send(clone_push(&push)).is_ok();
            }
            sent
        }

        /// Sends a slash command (or autocomplete) to the bot and waits for its answer.
        pub(crate) async fn interact(&self, payload: Value) -> Result<Value, String> {
            let id = self
                .shared
                .next_id
                .fetch_add(1, Ordering::SeqCst)
                .to_string();
            let mut answers = self.shared.answers.subscribe();
            let mut data = json!({
                "id": id,
                "token": format!("tok-{id}"),
                "application_id": "111",
                "guild_id": "222",
            });
            if let (Some(map), Some(extra)) = (data.as_object_mut(), payload.as_object()) {
                for (key, value) in extra {
                    map.insert(key.clone(), value.clone());
                }
            }
            let frame = json!({ "op": 0, "t": "INTERACTION_CREATE", "s": null, "d": data });
            if !self.push(frame) {
                return Err("the bot isn't connected".to_string());
            }
            let wait = async {
                loop {
                    match answers.recv().await {
                        Ok(answer) if answer["interactionId"] == json!(id) => return Ok(answer),
                        Ok(_) => continue,
                        Err(_) => return Err("the bot didn't answer".to_string()),
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), wait)
                .await
                .unwrap_or_else(|_| Err("the bot didn't answer".to_string()))
        }
    }

    fn clone_push(push: &Push) -> Push {
        match push {
            Push::Json(value) => Push::Json(value.clone()),
            Push::Close(code) => Push::Close(*code),
            Push::Drop => Push::Drop,
        }
    }

    fn authorized(headers: &HeaderMap, token: &str) -> bool {
        headers.get("authorization").and_then(|v| v.to_str().ok())
            == Some(format!("Bot {token}").as_str())
    }

    async fn register(
        State(shared): State<Arc<Shared>>,
        Path((app, guild)): Path<(String, String)>,
        headers: HeaderMap,
        body: Bytes,
    ) -> (StatusCode, String) {
        let behaviour = Shared::lock(&shared.behaviour).clone();
        if !authorized(&headers, &behaviour.token) {
            return (
                StatusCode::UNAUTHORIZED,
                r#"{"message":"401: Unauthorized"}"#.to_string(),
            );
        }
        if app != behaviour.application_id || guild != behaviour.guild_id {
            return (StatusCode::NOT_FOUND, "{}".to_string());
        }
        if behaviour.register_fail {
            return (StatusCode::INTERNAL_SERVER_ERROR, "boom".to_string());
        }
        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Shared::lock(&shared.registered).push(parsed.clone());
        (StatusCode::OK, parsed.to_string())
    }

    async fn callback(
        State(shared): State<Arc<Shared>>,
        Path((id, _token)): Path<(String, String)>,
        headers: HeaderMap,
        body: Bytes,
    ) -> StatusCode {
        let behaviour = Shared::lock(&shared.behaviour).clone();
        if !authorized(&headers, &behaviour.token) {
            return StatusCode::UNAUTHORIZED;
        }
        let mut answer: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if let Some(map) = answer.as_object_mut() {
            map.insert("interactionId".to_string(), json!(id));
        }
        let _ = shared.answers.send(answer);
        StatusCode::NO_CONTENT
    }

    /// One gateway connection: HELLO, then answers the bot's frames until either side closes.
    async fn gateway_session(shared: Arc<Shared>, stream: tokio::net::TcpStream) {
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let id = shared.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, mut rx) = mpsc::unbounded_channel();
        Shared::lock(&shared.live).insert(
            id,
            Live {
                tx,
                identified: false,
            },
        );
        let behaviour = Shared::lock(&shared.behaviour).clone();
        let mut seq: u64 = 0;
        let hello = json!({ "op": 10, "d": { "heartbeat_interval": behaviour.heartbeat_ms } });
        if ws.send(Message::Text(hello.to_string())).await.is_ok() {
            loop {
                tokio::select! {
                    push = rx.recv() => match push {
                        Some(Push::Json(frame)) => {
                            if ws.send(Message::Text(frame.to_string())).await.is_err() {
                                break;
                            }
                        }
                        Some(Push::Close(code)) => {
                            let _ = ws.send(close_frame(code)).await;
                            break;
                        }
                        Some(Push::Drop) | None => break,
                    },
                    incoming = ws.next() => {
                        let Some(Ok(message)) = incoming else {
                            break;
                        };
                        match message {
                            Message::Text(body) => {
                                let Ok(msg) = serde_json::from_str::<Value>(body.as_str()) else {
                                    continue;
                                };
                                let replies = answer_frame(&shared, id, &behaviour, &msg, &mut seq);
                                let mut keep_open = true;
                                for reply in replies {
                                    match reply {
                                        Reply::Frame(frame) => {
                                            if ws.send(Message::Text(frame.to_string())).await.is_err() {
                                                keep_open = false;
                                                break;
                                            }
                                        }
                                        Reply::Close(code) => {
                                            let _ = ws.send(close_frame(code)).await;
                                            keep_open = false;
                                            break;
                                        }
                                    }
                                }
                                if !keep_open {
                                    break;
                                }
                            }
                            Message::Close(closing) => {
                                if let Some(frame) = closing {
                                    Shared::lock(&shared.close_codes).push(u16::from(frame.code));
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        Shared::lock(&shared.live).remove(&id);
    }

    enum Reply {
        Frame(Value),
        Close(u16),
    }

    /// What the stand-in answers to one frame from the bot.
    fn answer_frame(
        shared: &Shared,
        id: u64,
        behaviour: &Behaviour,
        msg: &Value,
        seq: &mut u64,
    ) -> Vec<Reply> {
        match msg.get("op").and_then(Value::as_i64) {
            Some(1) => {
                Shared::lock(&shared.heartbeats).push(msg.get("d").cloned().unwrap_or(Value::Null));
                if behaviour.ack_heartbeats {
                    vec![Reply::Frame(json!({ "op": 11, "d": null }))]
                } else {
                    Vec::new()
                }
            }
            Some(2) => {
                shared.identifies.fetch_add(1, Ordering::SeqCst);
                if msg.pointer("/d/token").and_then(Value::as_str) != Some(behaviour.token.as_str())
                {
                    return vec![Reply::Close(4004)];
                }
                if let Some(live) = Shared::lock(&shared.live).get_mut(&id) {
                    live.identified = true;
                }
                *seq += 1;
                vec![Reply::Frame(json!({
                    "op": 0,
                    "t": "READY",
                    "s": *seq,
                    "d": { "user": { "username": "GodlyBot", "id": "999" }, "session_id": "s" },
                }))]
            }
            _ => Vec::new(),
        }
    }

    fn close_frame(code: u16) -> Message {
        Message::Close(Some(CloseFrame {
            code: code.into(),
            reason: "".into(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use reqwest::Method;
    use serde_json::json;

    use super::fake::{Behaviour, FakeDiscord};
    use super::*;
    use crate::bot::commands::testing::FakePorts;
    use crate::bot::{Bot, BotConfig};
    use crate::settings::{Settings, SettingsSource};

    struct Fixed(Mutex<Settings>);

    impl SettingsSource for Fixed {
        fn load(&self) -> Settings {
            self.0.lock().map(|s| s.clone()).unwrap_or_default()
        }
    }

    fn settings() -> Settings {
        Settings {
            bot_enabled: true,
            bot_application_id: "111".into(),
            bot_guild_id: "222".into(),
            discord_bot_token: "bot-token".into(),
            ..Settings::default()
        }
    }

    fn bot_for(discord: &FakeDiscord, settings: Settings) -> Bot {
        let config = BotConfig {
            api: discord.api.clone(),
            gateway: discord.gateway.clone(),
            reconnect_ms: [40, 60, 80, 100, 120],
        };
        let source = Arc::new(Fixed(Mutex::new(settings.clone())));
        let bot = Bot::new(config, source, Arc::new(FakePorts::default())).unwrap();
        bot.apply(&settings);
        bot
    }

    async fn until(mut condition: impl FnMut() -> bool, millis: u64) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_millis(millis);
        while std::time::Instant::now() < deadline {
            if condition() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        condition()
    }

    #[tokio::test]
    async fn rest_refusal_carries_discords_status_and_answer_but_not_the_token_or_url() {
        let discord = FakeDiscord::start(Behaviour::new("right-token")).await;
        let creds = Creds {
            enabled: true,
            token: "wrong-token".into(),
            application_id: "111".into(),
            guild_id: "222".into(),
        };
        let err = register_commands(&reqwest::Client::new(), &discord.api, &creds)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            r#"Discord answered 401: {"message":"401: Unauthorized"}"#
        );
        assert!(!err.contains("wrong-token") && !err.contains("127.0.0.1"));
    }

    #[tokio::test]
    async fn the_command_list_is_registered_with_the_bot_token_as_a_json_array() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let creds = Creds {
            enabled: true,
            token: "bot-token".into(),
            application_id: "111".into(),
            guild_id: "222".into(),
        };
        register_commands(&reqwest::Client::new(), &discord.api, &creds)
            .await
            .unwrap();
        let registered = discord.registered();
        assert_eq!(registered.len(), 1);
        assert_eq!(registered[0].as_array().map(Vec::len), Some(8));
    }

    #[tokio::test]
    async fn rest_fails_with_node_text_when_discord_cannot_be_reached() {
        // Nothing listens on port 1: the request fails before any answer.
        let err = rest(
            &reqwest::Client::new(),
            "http://127.0.0.1:1/api/v10",
            Method::GET,
            "/x",
            None,
            "t",
        )
        .await
        .unwrap_err();
        assert_eq!(err, "fetch failed");
    }

    #[tokio::test]
    async fn a_server_error_is_reported_with_its_status_and_text() {
        let discord = FakeDiscord::start(Behaviour {
            register_fail: true,
            ..Behaviour::new("bot-token")
        })
        .await;
        let creds = Creds {
            enabled: true,
            token: "bot-token".into(),
            application_id: "111".into(),
            guild_id: "222".into(),
        };
        let err = register_commands(&reqwest::Client::new(), &discord.api, &creds)
            .await
            .unwrap_err();
        assert_eq!(err, "Discord answered 500: boom");
    }

    #[tokio::test]
    async fn a_dead_gateway_address_is_reported_as_a_dropped_connection() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let config = BotConfig {
            api: discord.api.clone(),
            gateway: "ws://127.0.0.1:1/".to_string(),
            reconnect_ms: [40, 60, 80, 100, 120],
        };
        let bot = Bot::new(
            config,
            Arc::new(Fixed(Mutex::new(settings()))),
            Arc::new(FakePorts::default()),
        )
        .unwrap();
        bot.apply(&settings());
        assert!(
            until(
                || bot.state().detail.starts_with("Disconnected from Discord."),
                5000
            )
            .await,
            "{:?}",
            bot.state()
        );
        assert_eq!(bot.state().status, "reconnecting");
        bot.stop();
    }

    #[tokio::test]
    async fn a_malformed_gateway_address_is_reported_as_a_connection_error() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let config = BotConfig {
            api: discord.api.clone(),
            gateway: "not a url".to_string(),
            reconnect_ms: [40, 60, 80, 100, 120],
        };
        let bot = Bot::new(
            config,
            Arc::new(Fixed(Mutex::new(settings()))),
            Arc::new(FakePorts::default()),
        )
        .unwrap();
        bot.apply(&settings());
        assert!(
            until(|| bot.state().detail.starts_with("Couldn't connect:"), 5000).await,
            "{:?}",
            bot.state()
        );
        bot.stop();
    }

    #[tokio::test]
    async fn an_unacknowledged_heartbeat_closes_the_connection_with_4000_and_retries() {
        let discord = FakeDiscord::start(Behaviour {
            ack_heartbeats: false,
            heartbeat_ms: 50,
            ..Behaviour::new("bot-token")
        })
        .await;
        let bot = bot_for(&discord, settings());
        assert!(
            until(|| discord.close_codes().contains(&4000), 5000).await,
            "the bot closes a dead connection with 4000"
        );
        assert!(
            until(|| discord.identifies() >= 2, 5000).await,
            "and connects again"
        );
        assert!(!discord.heartbeats().is_empty());
        bot.stop();
    }

    #[tokio::test]
    async fn an_answered_heartbeat_keeps_the_connection_open() {
        let discord = FakeDiscord::start(Behaviour {
            heartbeat_ms: 30,
            ..Behaviour::new("bot-token")
        })
        .await;
        let bot = bot_for(&discord, settings());
        assert!(until(|| discord.heartbeats().len() >= 4, 5000).await);
        assert_eq!(
            discord.identifies(),
            1,
            "no reconnect while the heartbeats are answered"
        );
        assert!(discord.close_codes().is_empty());
        bot.stop();
    }

    #[tokio::test]
    async fn discord_asking_for_a_heartbeat_gets_one_at_once() {
        let discord = FakeDiscord::start(Behaviour {
            heartbeat_ms: 60_000,
            ..Behaviour::new("bot-token")
        })
        .await;
        let bot = bot_for(&discord, settings());
        assert!(until(|| discord.connected(), 5000).await);
        discord.push(json!({ "op": 0, "t": "UNKNOWN", "s": 42, "d": {} }));
        discord.push(json!({ "op": 1, "d": 42 }));
        assert!(
            until(|| discord.heartbeats().contains(&json!(42)), 5000).await,
            "{:?}",
            discord.heartbeats()
        );
        bot.stop();
    }

    #[tokio::test]
    async fn a_reconnect_request_closes_with_4001_and_reconnects() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let bot = bot_for(&discord, settings());
        assert!(until(|| bot.state().status == "online", 5000).await);
        assert!(discord.push(json!({ "op": 7, "d": null })));
        assert!(until(|| discord.close_codes().contains(&4001), 5000).await);
        assert!(
            until(
                || discord.identifies() >= 2 && bot.state().status == "online",
                5000
            )
            .await,
            "{:?}",
            bot.state()
        );
        bot.stop();
    }

    #[tokio::test]
    async fn an_invalid_session_closes_with_4002_and_reconnects() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let bot = bot_for(&discord, settings());
        assert!(until(|| bot.state().status == "online", 5000).await);
        assert!(discord.push(json!({ "op": 9, "d": false })));
        assert!(until(|| discord.close_codes().contains(&4002), 5000).await);
        assert!(
            until(
                || discord.identifies() >= 2 && bot.state().status == "online",
                5000
            )
            .await,
            "{:?}",
            bot.state()
        );
        bot.stop();
    }

    #[tokio::test]
    async fn a_refused_session_is_described_before_the_retry() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let bot = bot_for(&discord, settings());
        assert!(until(|| bot.state().status == "online", 5000).await);
        discord.push(json!({ "op": 9, "d": false }));
        // The retry message replaces the refusal message, as in Node.
        assert!(
            until(
                || bot.state().detail.starts_with("Disconnected from Discord."),
                5000
            )
            .await,
            "{:?}",
            bot.state()
        );
        bot.stop();
    }

    #[tokio::test]
    async fn a_bad_frame_is_ignored_and_the_connection_carries_on() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let bot = bot_for(&discord, settings());
        assert!(until(|| bot.state().status == "online", 5000).await);
        // Not JSON, and JSON without an op: neither closes the connection.
        assert!(discord.push(json!("just a string")));
        assert!(discord.push(json!({ "t": "nothing" })));
        let answer = discord
            .interact(json!({ "type": 2, "data": { "name": "servers" } }))
            .await
            .unwrap();
        assert!(answer["data"]["content"].is_string());
        assert_eq!(discord.identifies(), 1);
        bot.stop();
    }

    #[test]
    fn a_fatal_close_code_is_only_one_of_the_three_refusals() {
        assert_eq!(
            fatal_detail(Some(4004)),
            Some("Discord rejected the token. Check it in Settings.")
        );
        assert_eq!(
            fatal_detail(Some(4013)),
            Some("Discord rejected the bot's settings (intents).")
        );
        assert_eq!(
            fatal_detail(Some(4014)),
            Some("The bot isn't allowed what it asked for.")
        );
        assert_eq!(fatal_detail(Some(4000)), None);
        assert_eq!(fatal_detail(Some(1000)), None);
        assert_eq!(fatal_detail(None), None);
    }

    #[test]
    fn the_close_frames_carry_the_codes_the_bot_sends() {
        match close(4000) {
            Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 4000),
            other => panic!("not a close frame: {other:?}"),
        }
    }

    #[test]
    fn identify_asks_for_no_intents_and_names_the_client_as_node_does() {
        let creds = Creds {
            enabled: true,
            token: "t".into(),
            application_id: "1".into(),
            guild_id: "2".into(),
        };
        let value: Value = serde_json::from_str(&identify(&creds)).unwrap();
        assert_eq!(value["op"], json!(2));
        assert_eq!(value["d"]["intents"], json!(0));
        assert_eq!(
            value["d"]["properties"],
            json!({ "os": "windows", "browser": "godlypanel", "device": "godlypanel" })
        );
        assert_eq!(value["d"]["token"], json!("t"));
    }
}
