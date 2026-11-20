//! Panel area: the mod pack link (ADR-017). Ported from `routes/mods.js` (`GET`, `PUT` and `POST .../mods/share/rotate`) and
//! `services/packShare.js`. The community address reads the same file to find the server a token names, through
//! [`Shares::server_for_token`], which the community area gets from the panel host.
//!
//! The file is `state/pack-shares.json`, `{shares: {<key>: {server, token, createdAt}}}`, where the key is the first 24 hex
//! digits of the SHA-256 of the server's name. A missing or damaged file reads as no shares. Writes go through one lock and
//! `gp_store`'s atomic write.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use gp_mods::{modpack_variables, template, Adapter};
use gp_process::activity::{Activity, ActivityEvent, Level};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::ops_routes::adapters::activity_listener;
use crate::panel::PanelHost;
use crate::routes::{
    error_response, finish_admin, json_body, json_response, require_admin, Caller,
};

/// The random part of a link: 32 bytes, base64url, always 43 characters.
const TOKEN_BYTES: usize = 32;

/// The pack-share store: the file, the activity log and the write lock. It needs nothing else, so tests run it over a temp folder.
pub struct Shares {
    path: PathBuf,
    activity: Activity,
    /// One write of `pack-shares.json` at a time.
    lock: Mutex<()>,
}

/// The mod routes' state: the panel host (for the server lookup and the audit trail) and the store, which the community address
/// also reads. Derefs to the store.
pub struct ShareHost {
    panel: Arc<PanelHost>,
    shares: Arc<Shares>,
}

impl std::ops::Deref for ShareHost {
    type Target = Shares;

    fn deref(&self) -> &Shares {
        &self.shares
    }
}

impl ShareHost {
    /// The routes' state for a panel host. The file lives under the data folder's `state` folder.
    pub fn new(panel: Arc<PanelHost>) -> ShareHost {
        let data = panel.state.dirs.data_dir.clone();
        let activity = Activity::new(
            data.join("state").join("activity.jsonl"),
            Some(activity_listener(panel.process.clone())),
        );
        let shares = Arc::new(Shares::at(
            data.join("state").join("pack-shares.json"),
            activity,
        ));
        ShareHost { panel, shares }
    }
}

/// One server's share as the routes show it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Status {
    enabled: bool,
    token: Option<String>,
    created_at: Option<String>,
}

impl Status {
    fn off() -> Status {
        Status {
            enabled: false,
            token: None,
            created_at: None,
        }
    }

    fn of(entry: &Value) -> Status {
        Status {
            enabled: true,
            token: entry
                .get("token")
                .and_then(Value::as_str)
                .map(str::to_string),
            created_at: entry
                .get("createdAt")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }
}

/// The pack-share store's failure. The text is for the log only; the person hears a generic line.
#[derive(Debug)]
pub struct StoreError(String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Shares {
    /// The store at `path`, logging to `activity`.
    pub fn at(path: PathBuf, activity: Activity) -> Shares {
        Shares {
            path,
            activity,
            lock: Mutex::new(()),
        }
    }

    /// The whole `shares` object. Anything not an object reads as empty, as Node's `readJson` fallback does.
    async fn load(&self) -> Map<String, Value> {
        let data = gp_store::atomic::read_json(&self.path).ok().flatten();
        match data.as_ref().and_then(|d| d.get("shares")) {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        }
    }

    async fn save(&self, shares: Map<String, Value>) -> Result<(), StoreError> {
        let mut doc = Map::new();
        doc.insert("shares".into(), Value::Object(shares));
        gp_store::atomic::write_json_atomic(&self.path, &Value::Object(doc))
            .map_err(|e| StoreError(e.to_string()))
    }

    /// Whether a server's pack is shared, with its link's token if so.
    async fn status(&self, server: &str) -> Status {
        match self.load().await.get(&key_of(server)) {
            Some(entry) => Status::of(entry),
            None => Status::off(),
        }
    }

    /// The name of the server a token belongs to, or `None`. The token must have the right shape before the file is read,
    /// and every stored token is compared (no stop at the first mismatch).
    pub async fn server_for_token(&self, token: &str) -> Option<String> {
        if !is_token(token) {
            return None;
        }
        let mut found = None;
        for entry in self.load().await.values() {
            let (Some(stored), Some(server)) = (
                entry.get("token").and_then(Value::as_str),
                entry.get("server").and_then(Value::as_str),
            ) else {
                continue;
            };
            if constant_time_eq(stored.as_bytes(), token.as_bytes()) {
                found = Some(server.to_string());
            }
        }
        found
    }

    /// Turns the share on, or keeps the link it already has.
    async fn enable(&self, server: &str) -> Result<Status, StoreError> {
        let _guard = self.lock.lock().await;
        let mut shares = self.load().await;
        let key = key_of(server);
        if !shares.contains_key(&key) {
            let token = new_token()?;
            shares.insert(
                key.clone(),
                serde_json::json!({
                    "server": server,
                    "token": token,
                    "createdAt": now_iso(),
                }),
            );
            self.save(shares.clone()).await?;
        }
        Ok(shares.get(&key).map_or_else(Status::off, Status::of))
    }

    /// A new link; the old one stops at once. `None` when the share is not on.
    async fn rotate(&self, server: &str) -> Result<Option<Status>, StoreError> {
        let _guard = self.lock.lock().await;
        let mut shares = self.load().await;
        let key = key_of(server);
        let Some(entry) = shares.get(&key).and_then(Value::as_object).cloned() else {
            return Ok(None);
        };
        let mut next = entry;
        next.insert("token".into(), Value::from(new_token()?));
        shares.insert(key.clone(), Value::Object(next));
        self.save(shares.clone()).await?;
        Ok(shares.get(&key).map(Status::of))
    }

    /// Turns the share off. Nothing happens when there was none.
    async fn disable(&self, server: &str) -> Result<(), StoreError> {
        let _guard = self.lock.lock().await;
        let mut shares = self.load().await;
        let key = key_of(server);
        if shares.remove(&key).is_some() {
            self.save(shares).await?;
        }
        Ok(())
    }

    fn log(&self, server: &str, message: String) {
        self.activity.log(ActivityEvent {
            kind: "mods.share".into(),
            server: Some(server.to_string()),
            level: Level::Info,
            message,
            data: None,
        });
    }
}

/// The routes of the mod pack link, merged in front of the 404 (administrators only).
pub fn routes(panel: Arc<PanelHost>) -> Router {
    let host = Arc::new(ShareHost::new(panel.clone()));
    panel.provide(host.shares.clone());
    Router::new()
        .route("/api/server/{serverName}/mods/share", get(show).put(set))
        .route("/api/server/{serverName}/mods/share/rotate", post(rotate))
        .with_state(host)
}

/// Node's `requireRole("admin")` and then `router.param("serverName")`: the caller first, then the server or a 404.
#[allow(clippy::result_large_err)]
async fn gate(shares: &ShareHost, caller: &Caller, name: &str) -> Result<Value, Response> {
    require_admin(caller)?;
    shares
        .panel
        .content
        .servers
        .get(name)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// The body of every answer: `{enabled, token, createdAt, path}`, the path only while the share is on.
fn share_body(status: &Status) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("enabled".into(), Value::Bool(status.enabled));
    body.insert("token".into(), opt(&status.token));
    body.insert("createdAt".into(), opt(&status.created_at));
    let path = match (&status.enabled, &status.token) {
        (true, Some(token)) => Value::from(format!("/api/pack/{token}/")),
        _ => Value::Null,
    };
    body.insert("path".into(), path);
    body
}

fn opt(value: &Option<String>) -> Value {
    value
        .as_ref()
        .map_or(Value::Null, |s| Value::from(s.as_str()))
}

fn json_error_body(status: u16, message: &str, code: &str) -> Response {
    error_response(status, message, Some(code))
}

/// `GET /api/server/:serverName/mods/share`: the link, and whether the game can make the Modrinth pack.
async fn show(
    State(shares): State<Arc<ShareHost>>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    let server = match gate(&shares, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let status = shares.status(&name).await;
    let mut body = share_body(&status);
    body.insert("mrpack".into(), Value::Bool(can_make_mrpack(&server)));
    json_response(200, &Value::Object(body))
}

/// `PUT /api/server/:serverName/mods/share`: turns the share on (a game with a mods folder only) or off.
async fn set(
    State(shares): State<Arc<ShareHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let server = match gate(&shares, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let res = set_inner(&shares, &server, &name, &body).await;
    finish_admin(
        &shares.panel.state,
        &caller,
        "PUT",
        "/server/:serverName/mods/share",
        &format!("PUT /server/{name}/mods/share"),
        res,
    )
}

async fn set_inner(shares: &ShareHost, server: &Value, name: &str, body: &Bytes) -> Response {
    let Some(enabled) = json_body(body).get("enabled").and_then(Value::as_bool) else {
        return json_error_body(400, "enabled must be true or false.", "bad_input");
    };
    let before = shares.status(name).await;
    if enabled {
        if !has_mods_folder(server) {
            return json_error_body(400, "This game's mods can't be shared.", "unsupported");
        }
        return match shares.enable(name).await {
            Ok(status) => {
                if !before.enabled {
                    shares.log(
                        name,
                        format!("Sharing the mod pack of {name} was turned on"),
                    );
                }
                json_response(200, &Value::Object(share_body(&status)))
            }
            Err(err) => store_failure(err),
        };
    }
    if let Err(err) = shares.disable(name).await {
        return store_failure(err);
    }
    if before.enabled {
        shares.log(
            name,
            format!("Sharing the mod pack of {name} was turned off"),
        );
    }
    let after = shares.status(name).await;
    json_response(200, &Value::Object(share_body(&after)))
}

/// `POST /api/server/:serverName/mods/share/rotate`: a new link. The share must be on.
async fn rotate(
    State(shares): State<Arc<ShareHost>>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    if let Err(refused) = gate(&shares, &caller, &name).await {
        return refused;
    }
    let res = match shares.rotate(&name).await {
        Ok(Some(status)) => {
            shares.log(
                &name,
                format!("Sharing the mod pack of {name}: its link was changed"),
            );
            json_response(200, &Value::Object(share_body(&status)))
        }
        Ok(None) => json_error_body(
            409,
            "Turn the share on before making a new link.",
            "not_enabled",
        ),
        Err(err) => store_failure(err),
    };
    finish_admin(
        &shares.panel.state,
        &caller,
        "POST",
        "/server/:serverName/mods/share/rotate",
        &format!("POST /server/{name}/mods/share/rotate"),
        res,
    )
}

/// A failed write: the text stays in the log, and the person hears what Node's `fail` says without the detail.
fn store_failure(err: StoreError) -> Response {
    tracing::error!("Changing the pack link failed: {err}");
    error_response(
        500,
        "Changing the pack link failed. The panel's log has the details.",
        None,
    )
}

/// The template id a server's record means, for the two checks here (Node's `templateOfServer`, reduced to the games with mods).
fn template_id_of(server: &Value) -> Option<&'static str> {
    let game = server
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let app = server
        .get("updateAppId")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    match game {
        "minecraft" => Some("minecraft-modpack"),
        "7days" => Some("7days"),
        "Palword" => Some("palworld"),
        "conan" => Some("conan"),
        "valheim" => Some("valheim"),
        "ark" if app == "376030" => Some("ark-ase"),
        "ark" => Some("ark-asa"),
        _ => None,
    }
}

/// Node's `modsFolderOf` is set: the game has a mods folder (its mods are not numbers in the start script).
fn has_mods_folder(server: &Value) -> bool {
    template_id_of(server)
        .and_then(template)
        .is_some_and(|t| t.adapter != Adapter::ScriptIds)
}

/// Node's `canMakeMrpack`: a Minecraft modpack whose game version is known.
fn can_make_mrpack(server: &Value) -> bool {
    if template_id_of(server) != Some("minecraft-modpack") {
        return false;
    }
    let root = ["workingDir", "installDir"]
        .iter()
        .filter_map(|k| server.get(*k).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty());
    let Some(root) = root else {
        return false;
    };
    matches!(modpack_variables(std::path::Path::new(root)).0, Some(v) if !v.is_empty())
}

/// The key a server's entry is kept under: the first 24 hex digits of the SHA-256 of its name.
pub fn key_of(server: &str) -> String {
    Sha256::digest(server.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()[..24]
        .to_string()
}

/// A link's shape: 43 characters of letters, digits, `-` and `_`.
fn is_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Compares two byte strings without stopping at the first mismatch.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A new random link.
fn new_token() -> Result<String, StoreError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::getrandom(&mut bytes).map_err(|e| StoreError(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The current time as Node's `toISOString()` writes it.
fn now_iso() -> String {
    gp_process::logs::iso_utc_ms(u64::try_from(crate::identity::now_ms()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn store(dir: &std::path::Path) -> Shares {
        let activity = Activity::new(dir.join("activity.jsonl"), None);
        Shares::at(dir.join("pack-shares.json"), activity)
    }

    #[test]
    fn the_key_is_the_first_24_hex_digits_of_the_name_hash() {
        // SHA-256 of "alpha" starts 8a... as hex; the key is 24 digits of it.
        let key = key_of("alpha");
        assert_eq!(key.len(), 24);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(key, key_of("alpha"));
        assert_ne!(key, key_of("Alpha"));
    }

    #[test]
    fn a_token_has_43_url_safe_characters() {
        let token = new_token().unwrap();
        assert_eq!(token.len(), 43);
        assert!(is_token(&token));
        assert!(!is_token(&format!("{}=", &token[..42])));
        assert!(!is_token("short"));
        assert!(!is_token(&format!("{}/", &token[..42])));
    }

    #[test]
    fn share_body_names_the_path_only_while_on() {
        let on = Status {
            enabled: true,
            token: Some("t".repeat(43)),
            created_at: Some("2026-01-01T00:00:00.000Z".into()),
        };
        let body = share_body(&on);
        assert_eq!(
            body["path"],
            Value::from(format!("/api/pack/{}/", "t".repeat(43)))
        );
        let keys: Vec<&str> = body.keys().map(String::as_str).collect();
        assert_eq!(keys, ["enabled", "token", "createdAt", "path"]);
        let off = share_body(&Status::off());
        assert_eq!(off["enabled"], Value::Bool(false));
        assert_eq!(off["token"], Value::Null);
        assert_eq!(off["path"], Value::Null);
    }

    #[test]
    fn the_game_families_map_to_their_mod_templates() {
        let minecraft = serde_json::json!({ "type": "minecraft" });
        assert_eq!(template_id_of(&minecraft), Some("minecraft-modpack"));
        let ase = serde_json::json!({ "type": "ark", "updateAppId": "376030" });
        assert_eq!(template_id_of(&ase), Some("ark-ase"));
        let asa = serde_json::json!({ "type": "ark", "updateAppId": 2430930 });
        assert_eq!(template_id_of(&asa), Some("ark-asa"));
        assert!(has_mods_folder(&minecraft));
        // ARK's ASA mods are numbers in the start script: no folder.
        assert!(!has_mods_folder(&asa));
        assert_eq!(template_id_of(&serde_json::json!({ "type": "nope" })), None);
    }

    #[test]
    fn a_token_comparison_is_exact() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn enable_keeps_the_link_and_disable_forgets_it() {
        let dir = tempfile::tempdir().unwrap();
        let shares = store(dir.path());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            assert!(!shares.status("alpha").await.enabled);
            let first = shares.enable("alpha").await.unwrap();
            assert!(first.enabled);
            let token = first.token.clone().unwrap();
            assert!(is_token(&token));
            // Turning on again keeps the same link.
            let again = shares.enable("alpha").await.unwrap();
            assert_eq!(again.token.as_deref(), Some(token.as_str()));
            assert_eq!(
                shares.server_for_token(&token).await.as_deref(),
                Some("alpha")
            );
            assert_eq!(shares.server_for_token("nope").await, None);
            shares.disable("alpha").await.unwrap();
            assert!(!shares.status("alpha").await.enabled);
            assert_eq!(shares.server_for_token(&token).await, None);
        });
    }

    #[test]
    fn rotate_replaces_the_link_and_needs_the_share_on() {
        let dir = tempfile::tempdir().unwrap();
        let shares = store(dir.path());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            assert!(shares.rotate("beta").await.unwrap().is_none());
            let old = shares.enable("beta").await.unwrap().token.unwrap();
            let new = shares.rotate("beta").await.unwrap().unwrap().token.unwrap();
            assert_ne!(old, new);
            assert_eq!(shares.server_for_token(&old).await, None);
            assert_eq!(shares.server_for_token(&new).await.as_deref(), Some("beta"));
        });
    }

    #[test]
    fn a_damaged_file_reads_as_no_shares() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pack-shares.json"), "{not json").unwrap();
        let shares = store(dir.path());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            assert!(!shares.status("gamma").await.enabled);
            // A write over the damaged file replaces it.
            assert!(shares.enable("gamma").await.unwrap().enabled);
        });
    }
}
