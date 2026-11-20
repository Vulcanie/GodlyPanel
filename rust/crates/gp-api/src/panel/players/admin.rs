//! The player routes: who is on, the player admin page, kicking, banning, unbanning, and the lists (Node's `routes/operations.js`
//! player section, over `services/playerAdmin.js`).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use gp_protocols::telnet::{clean_telnet_output, send_telnet_command, TelnetOptions};
use serde_json::{json, Map, Value};

use super::games::{self, Game, Run};
use super::lists::{
    default_op_level, folder_of, is_named, level_of, minecraft_uuid, parse_lines, parse_mc_json,
    parse_operators, pretty_json, read_lists, read_text, write_text,
};
use super::{
    answer, audit, entry_of, is_running, name_of, require_operator, require_permission, role_can,
    server_of, status_of, Failure, PlayersHost,
};
use crate::identity::Identity;
use crate::routes::{js_string, json_body, json_response, Caller};

/// Node's `requirePermission` after `requireOperator`: the player routes' gate for one server.
#[allow(clippy::result_large_err)]
async fn gate(
    p: &PlayersHost,
    caller: &Caller,
    name: &str,
    permission: &str,
) -> Result<(Identity, Value), Response> {
    let identity = require_operator(p, caller)?;
    let server = server_of(p, name).await?;
    require_permission(p, &identity, &name_of(&server), permission)?;
    Ok((identity, server))
}

/// Node's `requireName`: the value as text, trimmed, and checked against the game's rule for player ids.
fn require_name(value: Option<&Value>, game: &Game) -> Result<String, Failure> {
    let text = js_string(value).trim().to_string();
    if games::valid_who(&text, game.who) {
        Ok(text)
    } else {
        Err(Failure::refused(
            400,
            "bad_player",
            format!("That isn't a valid {}.", game.who_label),
        ))
    }
}

/// The game of a server, or Node's "can't do that here" refusal.
fn game_for(server: &Value) -> Option<&'static Game> {
    games::game_of(
        server
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
}

fn unsupported(message: &str) -> Failure {
    Failure::refused(409, "unsupported", message)
}

/// Node's `outcome`: the reply the game gave, and whether it counts as done.
fn outcome(game: &Game, reply: &str) -> Value {
    let text = reply.trim();
    json!({ "ok": !games::reply_means_nothing(game, text), "response": text })
}

/// Node's `runConsole`: the game's console, RCON or Telnet, for a server that is running.
async fn run_console(
    p: &PlayersHost,
    server: &Value,
    game: &Game,
    command: &str,
) -> Result<String, Failure> {
    match game.run {
        Run::Rcon => {
            if !games::console_ready(game, server) {
                return Err(Failure::refused(
                    409,
                    "no_console",
                    "RCON isn't set up for this server.",
                ));
            }
            let entry = entry_of(server)
                .ok_or_else(|| Failure::Broke("the server record can't be read".into()))?;
            if !is_running(p, &entry).await {
                return Err(Failure::refused(
                    409,
                    "not_running",
                    "The server isn't running.",
                ));
            }
            p.panel
                .process
                .engine
                .send_rcon_command(&entry, command)
                .await
                .map_err(|e| {
                    Failure::Broke(format!(
                        "RCON command failed: {}. The server may be busy (only one RCON session at a time) — try again in a few seconds.",
                        e.message
                    ))
                })
        }
        Run::Telnet => {
            let port = server.get("telnetPort").and_then(Value::as_u64);
            let Some(port) = port.and_then(|p| u16::try_from(p).ok()) else {
                return Err(Failure::refused(
                    409,
                    "no_console",
                    "The Telnet console isn't set up for this server.",
                ));
            };
            let host = server
                .get("host")
                .and_then(Value::as_str)
                .filter(|h| !h.is_empty())
                .unwrap_or("127.0.0.1");
            let password = server
                .get("telnetPassword")
                .and_then(Value::as_str)
                .map(str::to_string);
            let opts = TelnetOptions {
                max: Duration::from_millis(8000),
                after_send: Duration::from_millis(2500),
                password,
            };
            let text = send_telnet_command(host, port, command, &opts)
                .await
                .map_err(|e| Failure::Broke(e.to_string()))?;
            Ok(clean_telnet_output(&text, command))
        }
        Run::None => Err(unsupported("This game has no console to do that from.")),
    }
}

/// Node's `isMcOps`: the operator list of a Minecraft server.
fn is_mc_ops(server: &Value, list_id: &str) -> bool {
    server.get("type").and_then(Value::as_str) == Some("minecraft") && list_id == "admins"
}

/// Node's `mustBeStopped`.
fn must_be_stopped(what: &str) -> Failure {
    Failure::refused(
        409,
        "server_running",
        format!("Stop the server first: a running Minecraft server keeps its operator list in memory, so {what} would be lost or ignored."),
    )
}

/// Node's `kickPlayer`, `banPlayer` and `unbanPlayer` share this: the command, the reply, and the record when it worked.
async fn console_action(
    p: &PlayersHost,
    server: &Value,
    spec: ActionSpec,
    who: Option<&Value>,
    reason: Option<&Value>,
    actor: &str,
) -> Result<Value, Failure> {
    let game = spec.game;
    let target = require_name(who, game)?;
    let reason_text = games::reason_text(&js_string(reason));
    let kind = game.kind;
    let command = (spec.command)(kind, &target, reason_text.as_deref())
        .ok_or_else(|| unsupported(spec.refusal))?;
    let result = outcome(game, &run_console(p, server, game, &command).await?);
    if result["ok"] == json!(true) {
        let mut data = Map::new();
        data.insert("player".into(), json!(target));
        if spec.with_reason {
            data.insert(
                "reason".into(),
                reason_text.as_deref().map_or(Value::Null, |r| json!(r)),
            );
        }
        audit(
            p,
            &name_of(server),
            Some(actor),
            spec.kind,
            &format!(
                "{} {target} {} {}.",
                spec.verb,
                spec.preposition,
                name_of(server)
            ),
            Value::Object(data),
        );
    }
    Ok(result)
}

/// What one console action is: the game's rules, the command it sends, and what it is called in the record and its refusal.
struct ActionSpec {
    game: &'static Game,
    /// The command for a game kind, a target and an optional reason; `None` when the game has none.
    command: fn(&str, &str, Option<&str>) -> Option<String>,
    kind: &'static str,
    verb: &'static str,
    preposition: &'static str,
    refusal: &'static str,
    with_reason: bool,
}

/// `GET /api/server/:serverName/players`: who is on now, the recent joins and leaves, and the people who have been.
pub async fn players(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    let (_identity, server) = match gate(&p, &caller, &name, "server.players").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let server_name = name_of(&server);
    let mut data = p.tracker.players_for(&server_name);
    let online_count = data["online"].as_array().map_or(0, Vec::len);
    let unnamed = status_of(&p, &server_name)
        .filter(|s| s.online)
        .map_or(0, |s| {
            (s.player_count as usize).saturating_sub(online_count)
        });
    data["unnamed"] = json!(unnamed);
    json_response(200, &data)
}

/// `GET /api/server/:serverName/player-admin`: what the game can do, its lists, and whether the operator levels need a stop.
pub async fn player_admin(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    let (identity, server) = match gate(&p, &caller, &name, "server.players").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let mut caps = games::capabilities(&server);
    let mut lists: Vec<Value> = Vec::new();
    let mut list_error = Value::Null;
    let has_lists = caps["lists"].as_array().is_some_and(|l| !l.is_empty());
    if has_lists {
        if let Some(game) = game_for(&server) {
            match read_lists(&p, game, &server) {
                Ok(read) => lists = read,
                Err(Failure::Refused { message, .. } | Failure::Broke(message)) => {
                    list_error = json!(message);
                }
            }
        }
    }
    let levels = lists.iter().any(|l| l.get("levels").is_some());
    let running = if levels {
        match entry_of(&server) {
            Some(entry) => is_running(&p, &entry).await,
            None => false,
        }
    } else {
        false
    };
    caps["lists"] = Value::Array(lists);
    caps["listError"] = list_error;
    caps["running"] = json!(running);
    caps["canBan"] = json!(role_can(&p, &identity, "players.ban"));
    caps["canKick"] = json!(role_can(&p, &identity, "players.kick"));
    json_response(200, &caps)
}

/// `POST /api/server/:serverName/players/kick`.
pub async fn kick(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (identity, server) = match gate(&p, &caller, &name, "players.kick").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    let result = kick_player(
        &p,
        &server,
        fields.get("player"),
        fields.get("reason"),
        &identity.username,
    )
    .await;
    answer(result, "Kicking")
}

async fn kick_player(
    p: &PlayersHost,
    server: &Value,
    who: Option<&Value>,
    reason: Option<&Value>,
    actor: &str,
) -> Result<Value, Failure> {
    let game = game_for(server)
        .filter(|g| g.kick)
        .ok_or_else(|| unsupported("This game can't kick players from here."))?;
    console_action(
        p,
        server,
        ActionSpec {
            game,
            command: games::kick_command,
            kind: "player.kicked",
            verb: "Kicked",
            preposition: "from",
            refusal: "This game can't kick players from here.",
            with_reason: true,
        },
        who,
        reason,
        actor,
    )
    .await
}

/// `POST /api/server/:serverName/players/ban`.
pub async fn ban(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (identity, server) = match gate(&p, &caller, &name, "players.ban").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    let result = ban_player(
        &p,
        &server,
        fields.get("player"),
        fields.get("reason"),
        &identity.username,
    )
    .await;
    answer(result, "Banning")
}

async fn ban_player(
    p: &PlayersHost,
    server: &Value,
    who: Option<&Value>,
    reason: Option<&Value>,
    actor: &str,
) -> Result<Value, Failure> {
    let game = game_for(server)
        .filter(|g| g.ban)
        .ok_or_else(|| unsupported("This game can't ban players from here."))?;
    console_action(
        p,
        server,
        ActionSpec {
            game,
            command: games::ban_command,
            kind: "player.banned",
            verb: "Banned",
            preposition: "on",
            refusal: "This game can't ban players from here.",
            with_reason: true,
        },
        who,
        reason,
        actor,
    )
    .await
}

/// `POST /api/server/:serverName/players/unban`.
pub async fn unban(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let (identity, server) = match gate(&p, &caller, &name, "players.ban").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    let result = unban_player(&p, &server, fields.get("player"), &identity.username).await;
    answer(result, "Unbanning")
}

async fn unban_player(
    p: &PlayersHost,
    server: &Value,
    who: Option<&Value>,
    actor: &str,
) -> Result<Value, Failure> {
    let game = game_for(server)
        .filter(|g| g.unban)
        .ok_or_else(|| unsupported("This game can't unban players from here."))?;
    console_action(
        p,
        server,
        ActionSpec {
            game,
            command: |kind, who, _| games::unban_command(kind, who),
            kind: "player.unbanned",
            verb: "Unbanned",
            preposition: "on",
            refusal: "This game can't unban players from here.",
            with_reason: false,
        },
        who,
        None,
        actor,
    )
    .await
}

/// `POST /api/server/:serverName/player-lists/:list`: adds an id to a list (a console command, or a line in its file).
pub async fn add_to_list(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path((name, list)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let (identity, server) = match gate(&p, &caller, &name, "players.ban").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    let result = add_player_to_list(
        &p,
        &server,
        &list,
        fields.get("player"),
        &identity.username,
        fields.get("level"),
    )
    .await;
    answer(result, "Adding to the list")
}

async fn add_player_to_list(
    p: &PlayersHost,
    server: &Value,
    list_id: &str,
    who: Option<&Value>,
    actor: &str,
    level: Option<&Value>,
) -> Result<Value, Failure> {
    let game = game_for(server).ok_or_else(|| {
        Failure::refused(404, "bad_list", "That list doesn't exist for this game.")
    })?;
    let list = games::list_of(game, list_id).ok_or_else(|| {
        Failure::refused(404, "bad_list", "That list doesn't exist for this game.")
    })?;
    let target = require_name(who, game)?;
    let server_name = name_of(server);

    if is_mc_ops(server, list_id) {
        let chosen = match level {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            other => Some(level_of(other)?),
        };
        let entry = entry_of(server)
            .ok_or_else(|| Failure::Broke("the server record can't be read".into()))?;
        let running = is_running(p, &entry).await;
        let default = default_op_level(server);
        if running && chosen.is_some_and(|c| c != default) {
            return Err(Failure::refused(
                409,
                "server_running",
                format!("A running server can only make someone an operator at its default level ({default}). Stop the server to choose level {}, or add them now and change the level after stopping it.", chosen.unwrap_or_default()),
            ));
        }
        if !running {
            return write_operator(p, server, &target, chosen.unwrap_or(default), actor).await;
        }
    }

    if list.kind == Some(games::Kind::Lines) && list.add.is_none() {
        let folder = folder_of(p, game, server)?;
        let file = folder.join(list.file.unwrap_or_default());
        let text = read_text(&file)?;
        if parse_lines(&text).iter().any(|e| e["id"] == json!(target)) {
            return Ok(
                json!({ "ok": true, "changed": false, "message": format!("{target} is already on the list.") }),
            );
        }
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let mut next = text.trim_end().to_string();
        if !text.trim().is_empty() {
            next.push_str(eol);
        }
        next.push_str(&target);
        next.push_str(eol);
        write_text(&file, &next)?;
        audit(
            p,
            &server_name,
            Some(actor),
            "player.list_added",
            &format!(
                "Added {target} to {server_name}'s {}.",
                list.label.to_lowercase()
            ),
            json!({ "list": list_id, "player": target }),
        );
        return Ok(
            json!({ "ok": true, "changed": true, "message": format!("Added {target}. The game reads this list when it starts, so restart the server for it to apply.") }),
        );
    }

    if list.read_only {
        return Err(Failure::refused(
            409,
            "read_only",
            format!("Use Ban to add to the {}.", list.label.to_lowercase()),
        ));
    }
    let cmd = list
        .add
        .ok_or_else(|| Failure::Broke("list.add is not a function".into()))?;
    let result = outcome(
        game,
        &run_console(p, server, game, &games::list_command(cmd, &target)).await?,
    );
    let ok = result["ok"] == json!(true);
    if ok {
        audit(
            p,
            &server_name,
            Some(actor),
            "player.list_added",
            &format!(
                "Added {target} to {server_name}'s {}.",
                list.label.to_lowercase()
            ),
            json!({ "list": list_id, "player": target }),
        );
    }
    Ok(with_changed(result, ok))
}

/// `{...result, changed, message}` as Node builds the console answers of the lists.
fn with_changed(result: Value, changed: bool) -> Value {
    let response = result["response"].clone();
    let mut out = result;
    out["changed"] = json!(changed);
    out["message"] = response;
    out
}

/// `PUT /api/server/:serverName/player-lists/admins/:player/level`.
pub async fn set_level(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path((name, player)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let (identity, server) = match gate(&p, &caller, &name, "players.ban").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let fields = json_body(&body);
    let result = set_operator_level(
        &p,
        &server,
        &player,
        fields.get("level"),
        &identity.username,
    )
    .await;
    answer(result, "Changing the level")
}

async fn set_operator_level(
    p: &PlayersHost,
    server: &Value,
    who: &str,
    level: Option<&Value>,
    actor: &str,
) -> Result<Value, Failure> {
    if !is_mc_ops(server, "admins") {
        return Err(unsupported("Only Minecraft operators have levels."));
    }
    let game =
        game_for(server).ok_or_else(|| unsupported("Only Minecraft operators have levels."))?;
    let target = require_name(Some(&json!(who)), game)?;
    let chosen = level_of(level)?;
    let entry =
        entry_of(server).ok_or_else(|| Failure::Broke("the server record can't be read".into()))?;
    if is_running(p, &entry).await {
        return Err(must_be_stopped("a changed level"));
    }
    let folder = folder_of(p, game, server)?;
    let text = read_text(&folder.join("ops.json"))?;
    let entries = parse_mc_json(&text);
    if !entries.iter().any(|e| is_named(e, &target)) {
        return Err(Failure::refused(
            404,
            "not_found",
            format!("{target} isn't an operator."),
        ));
    }
    write_operator(p, server, &target, chosen, actor).await
}

/// Node's `writeOperator`: ops.json with this operator at this level, added with their UUID if they aren't there. The server
/// must be stopped.
async fn write_operator(
    p: &PlayersHost,
    server: &Value,
    target: &str,
    level: i64,
    actor: &str,
) -> Result<Value, Failure> {
    let game = game_for(server)
        .ok_or_else(|| unsupported("This game has no player lists the panel can manage."))?;
    let folder = folder_of(p, game, server)?;
    let file = folder.join("ops.json");
    let text = read_text(&file)?;
    let mut data = parse_operators(&text)?;
    let existing = data.iter().position(|e| is_named(e, target));
    let added = existing.is_none();
    match existing {
        Some(i) => {
            if let Value::Object(entry) = &mut data[i] {
                entry.insert("level".into(), json!(level));
            }
        }
        None => {
            let uuid = minecraft_uuid(server, target).await?;
            data.push(json!({ "uuid": uuid, "name": target, "level": level, "bypassesPlayerLimit": false }));
        }
    }
    write_text(&file, &pretty_json(&Value::Array(data)))?;
    let server_name = name_of(server);
    let message = format!(
        "{}{target}{} level {level} on {server_name}.",
        if added { "Made " } else { "Set " },
        if added { " an operator at" } else { " to" }
    );
    audit(
        p,
        &server_name,
        Some(actor),
        if added {
            "player.list_added"
        } else {
            "player.op_level"
        },
        &message,
        json!({ "list": "admins", "player": target, "level": level }),
    );
    Ok(json!({
        "ok": true,
        "changed": true,
        "message": format!(
            "{target} is {} level {level}. The server reads this list when it starts.",
            if added { "now an operator at" } else { "now" }
        ),
    }))
}

/// `DELETE /api/server/:serverName/player-lists/:list/:player`.
pub async fn remove_from_list(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path((name, list, player)): Path<(String, String, String)>,
) -> Response {
    let (identity, server) = match gate(&p, &caller, &name, "players.ban").await {
        Ok(v) => v,
        Err(refused) => return refused,
    };
    let result = remove_player_from_list(&p, &server, &list, &player, &identity.username).await;
    answer(result, "Removing from the list")
}

async fn remove_player_from_list(
    p: &PlayersHost,
    server: &Value,
    list_id: &str,
    who: &str,
    actor: &str,
) -> Result<Value, Failure> {
    let game = game_for(server).ok_or_else(|| {
        Failure::refused(404, "bad_list", "That list doesn't exist for this game.")
    })?;
    let list = games::list_of(game, list_id).ok_or_else(|| {
        Failure::refused(404, "bad_list", "That list doesn't exist for this game.")
    })?;
    let target = require_name(Some(&json!(who)), game)?;
    let server_name = name_of(server);

    // A stopped Minecraft server has no console to deop from: its operator is taken out of ops.json.
    if is_mc_ops(server, list_id) {
        let entry = entry_of(server)
            .ok_or_else(|| Failure::Broke("the server record can't be read".into()))?;
        if !is_running(p, &entry).await {
            let folder = folder_of(p, game, server)?;
            let file = folder.join("ops.json");
            let text = read_text(&file)?;
            let data = parse_operators(&text)?;
            let before = data.len();
            let kept: Vec<Value> = data.into_iter().filter(|e| !is_named(e, &target)).collect();
            if kept.len() == before {
                return Ok(
                    json!({ "ok": true, "changed": false, "message": format!("{target} isn't an operator.") }),
                );
            }
            write_text(&file, &pretty_json(&Value::Array(kept)))?;
            audit(
                p,
                &server_name,
                Some(actor),
                "player.list_removed",
                &format!("Removed {target} from {server_name}'s operators."),
                json!({ "list": list_id, "player": target }),
            );
            return Ok(
                json!({ "ok": true, "changed": true, "message": format!("Removed {target}. The server reads this list when it starts.") }),
            );
        }
    }

    if list.kind == Some(games::Kind::Lines) && list.add.is_none() {
        let folder = folder_of(p, game, server)?;
        let file = folder.join(list.file.unwrap_or_default());
        let text = read_text(&file)?;
        if !parse_lines(&text).iter().any(|e| e["id"] == json!(target)) {
            return Ok(
                json!({ "ok": true, "changed": false, "message": format!("{target} isn't on the list.") }),
            );
        }
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let kept: Vec<&str> = text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .filter(|l| l.trim() != target)
            .collect();
        write_text(&file, &kept.join(eol))?;
        audit(
            p,
            &server_name,
            Some(actor),
            "player.list_removed",
            &format!(
                "Removed {target} from {server_name}'s {}.",
                list.label.to_lowercase()
            ),
            json!({ "list": list_id, "player": target }),
        );
        return Ok(
            json!({ "ok": true, "changed": true, "message": format!("Removed {target}. The game reads this list when it starts, so restart the server for it to apply.") }),
        );
    }

    let cmd = list
        .remove
        .ok_or_else(|| Failure::Broke("list.remove is not a function".into()))?;
    let result = outcome(
        game,
        &run_console(p, server, game, &games::list_command(cmd, &target)).await?,
    );
    let ok = result["ok"] == json!(true);
    if ok {
        audit(
            p,
            &server_name,
            Some(actor),
            "player.list_removed",
            &format!(
                "Removed {target} from {server_name}'s {}.",
                list.label.to_lowercase()
            ),
            json!({ "list": list_id, "player": target }),
        );
    }
    Ok(with_changed(result, ok))
}
