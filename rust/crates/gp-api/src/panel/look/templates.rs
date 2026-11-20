//! The one-click game templates (Node's `routes/api.js` `/templates`, `services/serverCreationService.js` `listTemplates`,
//! `suggestParams`, `services/serverCreationService.js` `templateOfServer`, and the port rules of `data/portRules.js`).
//!
//! The catalogue, in Node's order: the 17 templates still written in JavaScript (a snapshot in `inline_templates.json`, taken
//! from Node's definitions), then every visible game pack in id order (`games/*.toml`, hidden packs left out), then Terraria
//! with tModLoader (also a snapshot, last). Packs are read from `GP_GAMES_DIR`, or `games` beside the daemon.

use std::collections::HashSet;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as AxPath, State};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use gp_games::Pack;
use serde_json::{json, Map, Value};

use super::util::{js_text, random_password, resolve_path};
use super::LookHost;
use crate::routes::{error_response, json_response, require_admin, truthy, Caller};

/// The templates written in JavaScript, and Terraria, as Node defined them (see the module note).
const INLINE: &str = include_str!("inline_templates.json");
/// The companion port Node keeps free next to a game port unless the template names offset 1 itself.
const COMPANION_LABEL: &str = "a companion port";

/// One game template, as the creation form and the port suggestion see it.
#[derive(Debug, Clone)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub shared: bool,
    pub update_app_id: Option<String>,
    pub store_app_id: Option<String>,
    /// The port keys in template order (`port`, `queryPort`, `rconPort`, ...).
    pub port_keys: Vec<String>,
    /// The ports the game keeps beside its game port, sorted by offset, the companion included (`implicitPortsOf`).
    pub implicit: Vec<Value>,
    /// The entry for `GET /api/templates`, or None when there is none to show.
    pub listing: Option<Value>,
    /// False for a pack that does not run on this platform: it is left out of the listing, not out of the lookups.
    pub runs_here: bool,
}

/// Every template, in Node's order.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub templates: Vec<Template>,
}

impl Catalog {
    /// Loads the packs of `dir` and the snapshot. A folder that does not load leaves the packs out and logs why.
    pub fn load(dir: &Path) -> Catalog {
        let packs = match gp_games::load_all_packs(dir) {
            Ok(packs) => packs,
            Err(err) => {
                tracing::warn!(dir = %dir.display(), error = %err, "the game packs did not load; templates list without them");
                Vec::new()
            }
        };
        let mut visible: Vec<Pack> = packs
            .into_iter()
            .filter(|p| !truthy(p.value.pointer("/game/hidden")))
            .collect();
        visible.sort_by(|a, b| a.id.cmp(&b.id));

        let inline: Vec<Value> = match serde_json::from_str::<Value>(INLINE) {
            Ok(Value::Array(items)) => items,
            _ => {
                tracing::error!("the template snapshot is not a list; only the packs are offered");
                Vec::new()
            }
        };
        let mut templates = Vec::new();
        // A game that has a pack is built from the pack; the old JavaScript ones keep their place in the list.
        let has_pack = |id: &str| visible.iter().any(|p| p.id == id);
        for item in inline.iter().filter(|t| !flag(t, "afterPacks")) {
            let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
            match visible.iter().find(|p| p.id == id) {
                Some(pack) => templates.push(from_pack(pack)),
                None => templates.push(from_inline(item)),
            }
        }
        let placed: Vec<&str> = inline
            .iter()
            .filter(|t| !flag(t, "afterPacks"))
            .filter_map(|t| t.get("id").and_then(Value::as_str))
            .collect();
        for pack in visible.iter().filter(|p| !placed.contains(&p.id.as_str())) {
            templates.push(from_pack(pack));
        }
        for item in inline.iter().filter(|t| flag(t, "afterPacks")) {
            let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
            if !has_pack(id) {
                templates.push(from_inline(item));
            }
        }
        Catalog { templates }
    }

    /// The first template with this id, whether or not it runs on this platform (Node's `getTemplate`).
    pub fn find(&self, id: &str) -> Option<&Template> {
        self.templates.iter().find(|t| t.id == id)
    }

    /// The template a stored server came from: the first of its type, with the matching store app id preferred (Node's
    /// `templateOfServer`). Two templates can share a type, so the app id settles which.
    pub fn of_server(&self, server: &Value) -> Option<&Template> {
        let kind = server.get("type").and_then(Value::as_str);
        let same: Vec<&Template> = self
            .templates
            .iter()
            .filter(|t| Some(t.kind.as_str()) == kind)
            .collect();
        let app = js_text(server.get("updateAppId"));
        same.iter()
            .copied()
            .find(|t| {
                t.update_app_id
                    .as_deref()
                    .is_some_and(|u| !u.is_empty() && u == app)
            })
            .or_else(|| same.first().copied())
    }
}

fn flag(item: &Value, field: &str) -> bool {
    item.get(field).and_then(Value::as_bool).unwrap_or(false)
}

fn text_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

fn array_of(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

fn key_of(port: &Value) -> Option<String> {
    port.get("key").and_then(Value::as_str).map(str::to_string)
}

fn from_pack(pack: &Pack) -> Template {
    let v = &pack.value;
    let game = v.get("game");
    let install = v.get("install");
    Template {
        id: text_of(game.and_then(|g| g.get("id"))).unwrap_or_else(|| pack.id.clone()),
        name: text_of(game.and_then(|g| g.get("name"))).unwrap_or_default(),
        kind: text_of(game.and_then(|g| g.get("type"))).unwrap_or_default(),
        shared: truthy(install.and_then(|i| i.get("shared"))),
        update_app_id: text_of(install.and_then(|i| i.get("steam_app_id"))),
        store_app_id: text_of(install.and_then(|i| i.get("store_app_id"))),
        port_keys: array_of(v.get("port")).iter().filter_map(key_of).collect(),
        implicit: implicit_ports_of(&array_of(v.get("implicit_port"))),
        listing: gp_install::plan::listing_from_pack(v),
        runs_here: gp_games::supports_os(v, gp_install::plan::CURRENT_OS),
    }
}

fn from_inline(item: &Value) -> Template {
    let ports = array_of(item.get("ports"));
    let implicit = implicit_ports_of(&array_of(item.get("implicitPorts")));
    let port_keys: Vec<String> = ports.iter().filter_map(key_of).collect();
    let has_game_port = port_keys.iter().any(|k| k == "port");
    let id = text_of(item.get("id")).unwrap_or_default();
    let listing = json!({
        "id": id,
        "displayName": item.get("displayName").cloned().unwrap_or(Value::Null),
        "type": item.get("type").cloned().unwrap_or(Value::Null),
        "sharedInstall": flag(item, "sharedInstall"),
        "fields": item.get("fields").cloned().unwrap_or(Value::Null),
        "ports": ports,
        "implicitPorts": if has_game_port { Value::Array(implicit.clone()) } else { json!([]) },
        "mapChoices": item.get("mapChoices").cloned().unwrap_or(Value::Null),
        "fieldMeta": item.get("fieldMeta").cloned().unwrap_or(Value::Null),
        "requiresEula": flag(item, "requiresEula"),
        "sessionIsAddress": flag(item, "sessionIsAddress"),
        "zipInstall": item.get("zipInstall").cloned().unwrap_or(Value::Null),
        "webInstall": item.get("webInstall").cloned().unwrap_or(Value::Null),
    });
    Template {
        id,
        name: text_of(item.get("displayName")).unwrap_or_default(),
        kind: text_of(item.get("type")).unwrap_or_default(),
        shared: flag(item, "sharedInstall"),
        update_app_id: text_of(item.get("updateAppId")),
        store_app_id: text_of(item.get("storeAppId")),
        port_keys,
        implicit,
        listing: Some(listing),
        runs_here: true,
    }
}

/// Node's `implicitPortsOf`: the known ports, with the companion port at offset 1 added when none is known there, sorted by
/// offset (stable).
pub fn implicit_ports_of(known: &[Value]) -> Vec<Value> {
    let offset = |v: &Value| v.get("offset").and_then(Value::as_i64).unwrap_or(0);
    let mut all: Vec<Value> = known.to_vec();
    if !known.iter().any(|v| offset(v) == 1) {
        all.insert(
            0,
            json!({ "offset": 1, "label": COMPANION_LABEL, "precaution": true }),
        );
    }
    all.sort_by_key(offset);
    all
}

/// The game's port layout (Node's `blockLayout`): the run of consecutive ports it takes, counted from its game port.
/// Returns the query port's offset (when it has one) and the run's size.
pub fn block_layout(template: &Template) -> (Option<i64>, i64) {
    let max = template
        .implicit
        .iter()
        .filter_map(|v| v.get("offset").and_then(Value::as_i64))
        .max()
        .unwrap_or(0);
    let after_held = max + 1;
    let has_query = template.port_keys.iter().any(|k| k == "queryPort");
    if has_query {
        (Some(after_held), after_held + 1)
    } else {
        (None, after_held)
    }
}

/// The port allocation settings (`portAllocation` in the config), with Node's defaults.
#[derive(Debug, Clone, Copy)]
pub struct Allocation {
    pub game_start: i64,
    pub game_step: i64,
    pub rcon_start: i64,
    pub rcon_step: i64,
}

impl Allocation {
    pub fn from_config(config: &Value) -> Allocation {
        let number = |field: &str, default: i64| {
            config
                .pointer(&format!("/portAllocation/{field}"))
                .and_then(Value::as_i64)
                .unwrap_or(default)
        };
        Allocation {
            game_start: number("gameStart", 8000),
            game_step: number("gameStep", 3),
            rcon_start: number("rconStart", 26000),
            rcon_step: number("rconStep", -1),
        }
    }
}

/// Whether something on this PC holds a port, over TCP or UDP (Node's `portBusy`): by binding it. Only an address-in-use or a
/// permission refusal counts as busy; any other failure is not.
pub fn port_busy(port: u16) -> bool {
    tcp_busy(port) || udp_busy(port)
}

fn tcp_busy(port: u16) -> bool {
    match TcpListener::bind(("0.0.0.0", port)) {
        Ok(listener) => {
            drop(listener);
            false
        }
        Err(err) => matches!(
            err.kind(),
            std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
        ),
    }
}

fn udp_busy(port: u16) -> bool {
    match UdpSocket::bind(("0.0.0.0", port)) {
        Ok(socket) => {
            drop(socket);
            false
        }
        Err(err) => matches!(
            err.kind(),
            std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
        ),
    }
}

/// The first base port from `start` moving by `step`, where `width` consecutive ports are all free (Node's `firstFreeRun`).
pub fn first_free_run(
    start: i64,
    step: i64,
    width: i64,
    is_taken: impl Fn(i64) -> bool,
) -> Option<i64> {
    let stride = if step == 0 { 1 } else { step };
    let mut base = start;
    while base >= 1024 && base + width - 1 <= 65535 {
        let clear = (base..base + width).all(|port| !is_taken(port));
        if clear {
            return Some(base);
        }
        base += stride;
    }
    None
}

/// Adds the ports named by `-Port=`, `-QueryPort=` and `-RCONPort=` in a start script (ARK's way). A game port also keeps the
/// one after it free.
pub fn add_script_ports(text: &str, taken: &mut HashSet<u64>) {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'-' {
            continue;
        }
        let rest = &lower[i + 1..];
        let (name, after) = if let Some(r) = rest.strip_prefix("queryport=") {
            ("queryport", r)
        } else if let Some(r) = rest.strip_prefix("rconport=") {
            ("rconport", r)
        } else if let Some(r) = rest.strip_prefix("port=") {
            ("port", r)
        } else {
            continue;
        };
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            continue;
        }
        let value: u64 = digits.parse().unwrap_or(u64::MAX);
        taken.insert(value);
        if name == "port" {
            taken.insert(value.saturating_add(1));
        }
    }
}

/// Every port the servers already take, with the ports their games keep beside them, and the ports of the start scripts in a
/// shared install folder (Node's `usedPorts`, `portOwners`).
pub fn used_ports(catalog: &Catalog, servers: &[Value], scan_dir: Option<&Path>) -> HashSet<u64> {
    let mut taken = HashSet::new();
    for server in servers {
        for key in ["port", "queryPort", "rconPort"] {
            if let Some(n) = server.get(key).and_then(Value::as_u64) {
                if n > 0 {
                    taken.insert(n);
                }
            }
        }
        if let Some(game_port) = server
            .get("port")
            .and_then(Value::as_u64)
            .filter(|p| *p > 0)
        {
            let template = catalog.of_server(server);
            let implicit = match template {
                Some(t) => t.implicit.clone(),
                None => implicit_ports_of(&[]),
            };
            for item in implicit {
                if let Some(offset) = item.get("offset").and_then(Value::as_u64) {
                    taken.insert(game_port + offset);
                }
            }
        }
        let is_ark = server.get("type").and_then(Value::as_str) == Some("ark");
        if is_ark {
            if let Some(script) = server.get("startScriptPath").and_then(Value::as_str) {
                if let Ok(text) = std::fs::read_to_string(script) {
                    add_script_ports(&text, &mut taken);
                }
            }
        }
    }
    if let Some(dir) = scan_dir {
        if let Ok(read) = std::fs::read_dir(dir) {
            for entry in read.filter_map(Result::ok) {
                let name = entry.file_name().to_string_lossy().into_owned();
                let lower = name.to_lowercase();
                if lower.starts_with("start_") && lower.ends_with(".bat") {
                    if let Ok(text) = std::fs::read_to_string(entry.path()) {
                        add_script_ports(&text, &mut taken);
                    }
                }
            }
        }
    }
    taken
}

/// The ports a new server of this template gets (Node's `suggestPorts`): the game's run from the game start, and each RCON
/// port from the RCON start, skipping what is taken, reserved, or busy on this PC.
pub fn suggest_ports(
    template: &Template,
    mut taken: HashSet<u64>,
    alloc: Allocation,
) -> Result<Map<String, Value>, String> {
    let claim = |taken: &mut HashSet<u64>,
                 pool: &str,
                 start: i64,
                 step: i64,
                 width: i64|
     -> Result<i64, String> {
        let base = {
            let snapshot = &*taken;
            first_free_run(start, step, width, |port| {
                let Ok(p) = u64::try_from(port) else {
                    return true;
                };
                snapshot.contains(&p) || u16::try_from(port).map(port_busy).unwrap_or(true)
            })
        };
        let Some(base) = base else {
            return Err(format!(
                "There is no free {pool} port left going from {start} by {step}. Change the starting port or step in Settings."
            ));
        };
        for port in base..base + width {
            taken.insert(u64::try_from(port).unwrap_or(0));
        }
        Ok(base)
    };

    let mut game: Map<String, Value> = Map::new();
    if template.port_keys.iter().any(|k| k == "port") {
        let (query_offset, size) = block_layout(template);
        let base = claim(&mut taken, "game", alloc.game_start, alloc.game_step, size)?;
        game.insert("port".into(), json!(base));
        if let Some(offset) = query_offset {
            game.insert("queryPort".into(), json!(base + offset));
        }
    }
    let mut ports = Map::new();
    for key in &template.port_keys {
        let value = match game.get(key) {
            Some(v) => v.clone(),
            None => json!(claim(
                &mut taken,
                "RCON",
                alloc.rcon_start,
                alloc.rcon_step,
                1
            )?),
        };
        ports.insert(key.clone(), value);
    }
    Ok(ports)
}

/// The RCON password a new server is offered: the fixed one from the secrets when the settings say so and there is one, a new
/// random one otherwise.
fn suggested_rcon_password(config: &Value, secrets_file: &Path) -> String {
    let fixed_mode = config
        .pointer("/servers/defaultRconPasswordMode")
        .and_then(Value::as_str)
        == Some("fixed");
    if fixed_mode {
        let fixed = std::fs::read_to_string(secrets_file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|v| {
                v.get("fixedRconPassword")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .filter(|s| !s.is_empty());
        if let Some(password) = fixed {
            return password;
        }
    }
    random_password()
}

/// Where the games' folders go by default and where the servers root is (Node's `defaultServersRoot` and `inspectFolder`):
/// the configured folder, or the data folder's `servers` when none is set.
fn default_install_parent(config: &Value, data_dir: &Path) -> String {
    let raw = config
        .pointer("/paths/serversRoot")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if raw.is_empty() {
        return resolve_path(&data_dir.join("servers").to_string_lossy());
    }
    resolve_path(&raw)
}

/// The servers folder entries that name a sibling of a shared install (Node's `suggestParams`): the install folder of the first
/// server of the same type and app id, with a trailing separator removed.
fn shared_install_dir(template: &Template, servers: &[Value]) -> Option<String> {
    let sibling = servers.iter().find(|s| {
        s.get("type").and_then(Value::as_str) == Some(template.kind.as_str())
            && s.get("updateAppId").and_then(Value::as_str) == template.update_app_id.as_deref()
    })?;
    let dir = sibling.get("installDir").and_then(Value::as_str)?;
    Some(dir.strip_suffix(['/', '\\']).unwrap_or(dir).to_string())
}

/// The template list (`GET /api/templates`), for an administrator.
pub fn routes(look: Arc<LookHost>) -> Router {
    Router::new()
        .route("/api/templates", get(list))
        .route("/api/templates/{id}/suggest", get(suggest))
        .with_state(look)
}

async fn list(State(look): State<Arc<LookHost>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let items: Vec<Value> = look
        .catalog
        .templates
        .iter()
        .filter(|t| t.runs_here)
        .filter_map(|t| t.listing.clone())
        .collect();
    json_response(200, &Value::Array(items))
}

async fn suggest(
    State(look): State<Arc<LookHost>>,
    AxPath(id): AxPath<String>,
    caller: Caller,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let Some(template) = look.catalog.find(&id).cloned() else {
        return error_response(404, &format!("Unknown template: {id}"), None);
    };
    let servers = super::art::servers(&look).await;
    let config = look.panel.ops.config.document();
    let alloc = Allocation::from_config(&config);
    let reserved: Vec<u64> = array_of(config.pointer("/portAllocation/reservedPorts"))
        .iter()
        .filter_map(Value::as_u64)
        .collect();
    let shared = if template.shared {
        shared_install_dir(&template, &servers)
    } else {
        None
    };
    let public_address = config
        .pointer("/network/publicAddress")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let install_parent = default_install_parent(&config, &look.panel.state.dirs.data_dir);
    let secrets_file = look.panel.state.dirs.secrets_path();
    let rcon_password = suggested_rcon_password(&config, &secrets_file);
    let catalog = look.catalog.clone();
    let scan = shared.as_ref().map(PathBuf::from);
    let shared_for_task = scan.clone();

    let ports = tokio::task::spawn_blocking(move || {
        let mut taken = used_ports(&catalog, &servers, shared_for_task.as_deref());
        taken.extend(reserved);
        suggest_ports(&template, taken, alloc)
    })
    .await;
    match ports {
        Ok(Ok(ports)) => json_response(
            200,
            &json!({
                "ports": Value::Object(ports),
                "sharedInstallDir": shared.map_or(Value::Null, Value::from),
                "rconPassword": rcon_password,
                "publicAddress": public_address,
                "defaultInstallParent": install_parent,
            }),
        ),
        Ok(Err(message)) => error_response(404, &message, None),
        Err(_) => error_response(404, "The ports could not be suggested.", None),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn template(ports: &[&str], implicit: &[(i64, &str)]) -> Template {
        Template {
            id: "t".into(),
            name: "T".into(),
            kind: "t".into(),
            shared: false,
            update_app_id: None,
            store_app_id: None,
            port_keys: ports.iter().map(|p| (*p).to_string()).collect(),
            implicit: implicit_ports_of(
                &implicit
                    .iter()
                    .map(|(o, l)| json!({ "offset": o, "label": l }))
                    .collect::<Vec<_>>(),
            ),
            listing: None,
            runs_here: true,
        }
    }

    #[test]
    fn the_companion_port_is_kept_free_unless_named() {
        let bare = implicit_ports_of(&[]);
        assert_eq!(
            bare,
            vec![json!({ "offset": 1, "label": COMPANION_LABEL, "precaution": true })]
        );
        let named = implicit_ports_of(&[
            json!({ "offset": 2, "label": "x" }),
            json!({ "offset": 1, "label": "y" }),
        ]);
        assert_eq!(named.len(), 2, "offset 1 is named, so no companion");
        assert_eq!(named[0]["offset"], 1);
    }

    #[test]
    fn a_query_port_takes_the_run_after_the_held_ports() {
        // Most games: game, game + 1 (kept), query = game + 2.
        let t = template(&["port", "queryPort"], &[]);
        assert_eq!(block_layout(&t), (Some(2), 3));
        let plain = template(&["port"], &[]);
        assert_eq!(block_layout(&plain), (None, 2));
        let seven = template(&["port", "queryPort"], &[(1, "a"), (2, "b"), (3, "c")]);
        assert_eq!(block_layout(&seven), (Some(4), 5));
    }

    #[test]
    fn a_free_run_moves_by_step_until_it_fits() {
        let taken = [8000, 8001, 8002];
        assert_eq!(
            first_free_run(8000, 3, 3, |p| taken.contains(&p)),
            Some(8003)
        );
        assert_eq!(first_free_run(26000, -1, 1, |p| p == 26000), Some(25999));
        assert_eq!(
            first_free_run(1030, -1, 1, |_| true),
            None,
            "stops at the 1024 floor"
        );
    }

    #[test]
    fn script_ports_are_read_as_ark_writes_them() {
        let mut taken = HashSet::new();
        add_script_ports(
            "start.exe TheIsland -Port=7777 -QueryPort=27015 -RCONPort=27020",
            &mut taken,
        );
        for port in [7777u64, 7778, 27015, 27020] {
            assert!(taken.contains(&port), "{port}");
        }
        assert!(!taken.contains(&27016));
    }

    #[test]
    fn a_server_finds_its_template_by_app_id() {
        let mut a = template(&["port"], &[]);
        a.kind = "ark".into();
        a.update_app_id = Some("2430930".into());
        let mut b = a.clone();
        b.id = "ark-asa".into();
        b.update_app_id = Some("2430931".into());
        let catalog = Catalog {
            templates: vec![a, b],
        };
        let server = json!({ "type": "ark", "updateAppId": 2430931 });
        assert_eq!(
            catalog.of_server(&server).map(|t| t.id.as_str()),
            Some("ark-asa")
        );
        let other = json!({ "type": "ark" });
        assert_eq!(
            catalog.of_server(&other).map(|t| t.id.as_str()),
            Some("t"),
            "falls to the first of its type"
        );
    }

    #[test]
    fn the_snapshot_loads_with_terraria_last() {
        let items: Vec<Value> = serde_json::from_str(INLINE).expect("the snapshot is a JSON list");
        assert!(items.len() >= 18);
        let last = items.last().expect("at least one");
        assert_eq!(last["id"], "terraria");
        assert_eq!(last["afterPacks"], true);
    }

    #[test]
    fn a_password_is_sixteen_url_safe_characters() {
        let p = random_password();
        assert_eq!(p.len(), 16);
        assert!(p
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }
}
