//! What the bot answers to a slash command (Node's `discordCommands.js`). Looking is open to everyone in the Discord server;
//! changing anything needs the admin role chosen in Settings. This module only turns an interaction into the response;
//! talking to Discord is `gateway.rs`, and what the servers do is behind [`CommandPorts`].

use std::pin::Pin;

use serde_json::{json, Value};

use super::{js_slice, js_string, js_trim, role_id_of, truthy};

/// A boxed future, as the rest of the workspace's ports return them.
pub type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Discord's `EPHEMERAL` flag: only the person who typed the command sees the answer.
const EPHEMERAL: u64 = 64;
/// The longest content Discord takes in one message (Node cuts to this in `reply`).
const MAX_CONTENT: usize = 1900;
const KNOWN_COMMANDS: [&str; 7] = [
    "status", "players", "start", "stop", "restart", "backup", "say",
];

/// The slash commands the bot registers with Discord (Node's `COMMANDS`).
pub fn commands() -> Value {
    json!([
        { "name": "servers", "description": "List every server and whether it is running" },
        { "name": "status", "description": "How one server is doing", "options": [server_option()] },
        { "name": "players", "description": "Who is on a server", "options": [server_option()] },
        { "name": "start", "description": "Start a server (admins)", "options": [server_option()] },
        { "name": "stop", "description": "Stop a server (admins)", "options": [server_option()] },
        { "name": "restart", "description": "Restart a server (admins)", "options": [server_option()] },
        { "name": "backup", "description": "Back a server up now (admins)", "options": [server_option()] },
        {
            "name": "say",
            "description": "Send a message to everyone in a server (admins)",
            "options": [
                server_option(),
                { "type": 3, "name": "message", "description": "What to say", "required": true, "max_length": 200 }
            ]
        }
    ])
}

fn server_option() -> Value {
    json!({ "type": 3, "name": "server", "description": "Which server", "required": true, "autocomplete": true })
}

/// A server as the commands see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
}

/// One server's live status (the fields of Node's `serverStatus` entry that the commands read).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub online: bool,
    pub player_count: Option<i64>,
    pub maxplayers: Option<i64>,
    pub join_address: Option<String>,
    /// As the game reports it. Non-string entries are ignored, as Node does.
    pub player_list: Vec<Value>,
}

/// The server actions the bot can start from Discord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

/// What the request's context says: the Discord server the bot is set up for, and the admin role chosen in Settings
/// (read fresh per interaction, as Node reads `getConfig()`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ctx {
    /// Empty or `None` means no server is set up, so the server check is skipped (as Node's falsy `guildId`).
    pub guild_id: Option<String>,
    pub admin_role_id: String,
}

/// What the commands need from the panel. The daemon implements it over its engine, status, ops and activity log.
///
/// The async methods resolve once the action is accepted (Node's `runDetached` resolves on the first report), not when it
/// finishes. `Err` carries the message to show the person. For `say`, `Err` is the reason the message was not sent.
pub trait CommandPorts: Send + Sync {
    fn servers(&self) -> Vec<ServerInfo>;
    fn status(&self, name: &str) -> Option<Status>;
    /// What the server is busy with now (`starting`, `backing up`), if anything.
    fn current_operation(&self, name: &str) -> Option<String>;
    fn control<'a>(&'a self, name: &'a str, action: Action) -> BoxFuture<'a, Result<(), String>>;
    /// Starts a manual backup with this reason (the port must record it as a manual backup).
    fn backup<'a>(&'a self, name: &'a str, reason: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Sends `text` to the game's chat. The text is already prefixed with `[Discord] who: `.
    fn say<'a>(&'a self, name: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Records the command in the activity log (Node's `logActivity` of `discord.command`).
    fn audit(&self, server: &str, who: &str, command: &str);
}

fn reply(content: &str, ephemeral: bool) -> Value {
    let mut data = json!({
        "content": js_slice(content, MAX_CONTENT),
        "allowed_mentions": { "parse": [] },
    });
    if ephemeral {
        data["flags"] = json!(EPHEMERAL);
    }
    json!({ "type": 4, "data": data })
}

fn error_reply(message: &str) -> Value {
    reply(
        if message.is_empty() {
            "That didn't work."
        } else {
            message
        },
        true,
    )
}

/// May this person change servers? They need the admin role chosen in Settings (Discord's own Administrator permission does not count).
pub fn is_admin_member(interaction: &Value, admin_role_id: &str) -> bool {
    let id = role_id_of(admin_role_id);
    if id.is_empty() {
        return false;
    }
    interaction
        .pointer("/member/roles")
        .and_then(Value::as_array)
        .is_some_and(|roles| roles.iter().any(|role| role.as_str() == Some(id.as_str())))
}

/// Find a server by the name typed, ignoring case: an exact name, else a unique part of one.
pub fn find_server<'a>(servers: &'a [ServerInfo], text: &str) -> Option<&'a ServerInfo> {
    let query = js_trim(text).to_lowercase();
    if query.is_empty() {
        return None;
    }
    if let Some(exact) = servers.iter().find(|s| s.name.to_lowercase() == query) {
        return Some(exact);
    }
    let mut partial = servers
        .iter()
        .filter(|s| s.name.to_lowercase().contains(&query));
    let first = partial.next()?;
    if partial.next().is_some() {
        None
    } else {
        Some(first)
    }
}

/// Turn an interaction into the response to send, or `None` when there is nothing to say.
pub async fn handle_interaction(
    interaction: &Value,
    ctx: &Ctx,
    ports: &dyn CommandPorts,
) -> Option<Value> {
    // Slash commands (type 2) and their autocomplete (type 4) only.
    let kind = interaction.get("type").and_then(Value::as_i64);
    if kind != Some(2) && kind != Some(4) {
        return None;
    }
    if let Some(refusal) = guild_refusal(interaction, ctx) {
        return Some(refusal);
    }
    if kind == Some(4) {
        return Some(autocomplete(interaction, ports));
    }

    let who = who(interaction);
    let command = interaction.pointer("/data/name").and_then(Value::as_str);
    if command == Some("servers") {
        return Some(list_servers(ports));
    }
    let Some(command) = command.filter(|c| KNOWN_COMMANDS.contains(c)) else {
        return Some(reply("I don't know that command.", true));
    };

    let typed = js_string(option_value(interaction, "server"));
    let Some(server) = find_server(&ports.servers(), &typed).cloned() else {
        let shown = js_slice(&typed, 60);
        return Some(reply(
            &format!("I couldn't find a server called \"{shown}\". Start typing its name and pick it from the list."),
            true,
        ));
    };
    let name = server.name;
    let status = ports.status(&name);

    if command == "status" {
        return Some(reply(&describe(ports, &name, status.as_ref(), true), false));
    }
    if command == "players" {
        return Some(reply(&players(&name, status.as_ref()), false));
    }

    // Everything below changes something.
    if !is_admin_member(interaction, &ctx.admin_role_id) {
        let hint = if ctx.admin_role_id.is_empty() {
            "Changing servers from Discord is off: choose an admin role in the panel's Settings first."
        } else {
            "You need the admin role for that."
        };
        return Some(reply(hint, true));
    }
    match command {
        "start" | "stop" | "restart" => {
            let (action, verb) = match command {
                "start" => (Action::Start, "Starting"),
                "stop" => (Action::Stop, "Stopping"),
                _ => (Action::Restart, "Restarting"),
            };
            Some(match ports.control(&name, action).await {
                Ok(()) => {
                    ports.audit(&name, &who, command);
                    reply(&format!("{verb} **{name}**…"), false)
                }
                Err(message) => error_reply(&message),
            })
        }
        "backup" => {
            let reason = js_slice(&format!("Asked for on Discord by {who}"), 200);
            Some(match ports.backup(&name, &reason).await {
                Ok(()) => {
                    ports.audit(&name, &who, command);
                    reply(
                        &format!(
                            "Backing up **{name}**. It is listed in the panel when it finishes."
                        ),
                        false,
                    )
                }
                Err(message) => error_reply(&message),
            })
        }
        "say" => {
            let message = say_text(&js_string(option_value(interaction, "message")));
            if message.is_empty() {
                return Some(reply("There was nothing to say.", true));
            }
            let text = format!("[Discord] {who}: {message}");
            Some(match ports.say(&name, &text).await {
                Ok(()) => {
                    ports.audit(&name, &who, command);
                    reply(&format!("Sent to **{name}**."), false)
                }
                Err(reason) => reply(&format!("I couldn't send that: {reason}."), true),
            })
        }
        _ => None,
    }
}

/// Only in the Discord server the bot was set up for, never in a private message to it.
fn guild_refusal(interaction: &Value, ctx: &Ctx) -> Option<Value> {
    let refusal = || {
        Some(reply(
            "This bot only works in the Discord server it was set up for.",
            true,
        ))
    };
    let Some(guild) = interaction.get("guild_id").filter(|g| truthy(Some(*g))) else {
        return refusal();
    };
    let expected = ctx.guild_id.as_deref().filter(|g| !g.is_empty());
    match expected {
        Some(expected) if js_string(Some(guild)) != expected => refusal(),
        _ => None,
    }
}

/// The name of the person who typed the command (Node's `member.user.username`, then `user.username`).
fn who(interaction: &Value) -> String {
    interaction
        .pointer("/member/user/username")
        .and_then(Value::as_str)
        .or_else(|| {
            interaction
                .pointer("/user/username")
                .and_then(Value::as_str)
        })
        .unwrap_or("someone on Discord")
        .to_string()
}

fn option_value<'a>(interaction: &'a Value, name: &str) -> Option<&'a Value> {
    interaction
        .pointer("/data/options")
        .and_then(Value::as_array)?
        .iter()
        .find(|option| option.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|option| option.get("value"))
}

/// The chat text: line breaks become spaces, the ends are trimmed, and it is cut to 200 characters.
fn say_text(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut in_break = false;
    for c in raw.chars() {
        if c == '\r' || c == '\n' {
            if !in_break {
                collapsed.push(' ');
            }
            in_break = true;
        } else {
            in_break = false;
            collapsed.push(c);
        }
    }
    js_slice(js_trim(&collapsed), 200)
}

fn autocomplete(interaction: &Value, ports: &dyn CommandPorts) -> Value {
    let focused = interaction
        .pointer("/data/options")
        .and_then(Value::as_array)
        .and_then(|options| options.iter().find(|o| truthy(o.get("focused"))))
        .map(|o| js_string(o.get("value")));
    let typed = focused.unwrap_or_default().to_lowercase();
    let choices: Vec<Value> = ports
        .servers()
        .iter()
        .filter(|s| s.name.to_lowercase().contains(&typed))
        .take(25)
        .map(|s| {
            let name = js_slice(&s.name, 100);
            json!({ "name": name, "value": name })
        })
        .collect();
    json!({ "type": 8, "data": { "choices": choices } })
}

fn list_servers(ports: &dyn CommandPorts) -> Value {
    let servers = ports.servers();
    if servers.is_empty() {
        return reply("No servers are set up yet.", false);
    }
    let lines: Vec<String> = servers
        .iter()
        .map(|s| describe(ports, &s.name, ports.status(&s.name).as_ref(), false))
        .collect();
    reply(&lines.join("\n"), false)
}

/// One server's line: its icon, whether it is online, its players, what it is busy with, and (for `status`) its address.
fn describe(ports: &dyn CommandPorts, name: &str, status: Option<&Status>, detail: bool) -> String {
    let online = status.is_some_and(|s| s.online);
    let icon = if online { "🟢" } else { "⚫" };
    let players = match status {
        Some(s) if s.online => {
            let max = s
                .maxplayers
                .filter(|m| *m != 0)
                .map(|m| format!("/{m}"))
                .unwrap_or_default();
            format!(" · {}{max} players", s.player_count.unwrap_or(0))
        }
        _ => String::new(),
    };
    let operation = ports
        .current_operation(name)
        .filter(|op| !op.is_empty())
        .map(|op| format!(" ({op}…)"))
        .unwrap_or_default();
    let join = match status
        .and_then(|s| s.join_address.as_deref())
        .filter(|a| !a.is_empty())
    {
        Some(address) if detail => format!("\nJoin: `{address}`"),
        _ => String::new(),
    };
    let state = if online { " is online" } else { " is offline" };
    format!("{icon} **{name}**{state}{players}{operation}{join}")
}

fn players(name: &str, status: Option<&Status>) -> String {
    let Some(status) = status.filter(|s| s.online) else {
        return format!("**{name}** is offline.");
    };
    let list: Vec<&str> = status
        .player_list
        .iter()
        .filter_map(Value::as_str)
        .filter(|p| !js_trim(p).is_empty())
        .collect();
    let unnamed = status.player_count.unwrap_or(0) - list.len() as i64;
    if list.is_empty() && unnamed > 0 {
        let plural = if unnamed == 1 { "" } else { "s" };
        return format!(
            "**{name}** has {unnamed} player{plural} on, but the game doesn't say who."
        );
    }
    if list.is_empty() {
        return format!("Nobody is on **{name}** right now.");
    }
    let names: Vec<String> = list
        .iter()
        .map(|p| format!("`{}`", p.replace('`', "")))
        .collect();
    format!("On **{name}** ({}): {}", list.len(), names.join(", "))
}

#[cfg(test)]
pub(crate) mod testing {
    //! A panel that records what the commands asked of it.

    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    pub(crate) struct FakePorts {
        pub server_names: Vec<String>,
        pub statuses: HashMap<String, Status>,
        pub operations: HashMap<String, String>,
        /// When set, every control action fails with this message.
        pub control_error: Option<String>,
        /// When set, backups fail with this message.
        pub backup_error: Option<String>,
        /// When set, `say` fails with this reason.
        pub say_error: Option<String>,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakePorts {
        pub(crate) fn with_servers(names: &[&str]) -> FakePorts {
            FakePorts {
                server_names: names.iter().map(|n| n.to_string()).collect(),
                ..FakePorts::default()
            }
        }

        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }

        fn record(&self, call: String) {
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(call);
            }
        }
    }

    impl CommandPorts for FakePorts {
        fn servers(&self) -> Vec<ServerInfo> {
            self.server_names
                .iter()
                .map(|name| ServerInfo { name: name.clone() })
                .collect()
        }

        fn status(&self, name: &str) -> Option<Status> {
            self.statuses.get(name).cloned()
        }

        fn current_operation(&self, name: &str) -> Option<String> {
            self.operations.get(name).cloned()
        }

        fn control<'a>(
            &'a self,
            name: &'a str,
            action: Action,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.record(format!("control:{action:?}:{name}"));
                match &self.control_error {
                    Some(message) => Err(message.clone()),
                    None => Ok(()),
                }
            })
        }

        fn backup<'a>(
            &'a self,
            name: &'a str,
            reason: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.record(format!("backup:{name}:{reason}"));
                match &self.backup_error {
                    Some(message) => Err(message.clone()),
                    None => Ok(()),
                }
            })
        }

        fn say<'a>(&'a self, name: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.record(format!("say:{name}:{text}"));
                match &self.say_error {
                    Some(reason) => Err(reason.clone()),
                    None => Ok(()),
                }
            })
        }

        fn audit(&self, server: &str, who: &str, command: &str) {
            self.record(format!("audit:{server}:{who}:{command}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::testing::FakePorts;
    use super::*;

    const ADMIN_ROLE: &str = "777";

    fn member(roles: &[&str]) -> Value {
        json!({ "user": { "username": "Pat", "id": "5" }, "roles": roles, "permissions": "0" })
    }

    /// A slash command in the Discord server the bot is set up for.
    fn command(name: &str, options: &[(&str, Value)], who: Value) -> Value {
        let options: Vec<Value> = options
            .iter()
            .map(|(n, value)| json!({ "name": n, "type": 3, "value": value }))
            .collect();
        json!({ "type": 2, "guild_id": "222", "data": { "name": name, "options": options }, "member": who })
    }

    fn ctx() -> Ctx {
        Ctx {
            guild_id: Some("222".to_string()),
            admin_role_id: ADMIN_ROLE.to_string(),
        }
    }

    async fn ask(ports: &FakePorts, interaction: Value, ctx: &Ctx) -> Value {
        handle_interaction(&interaction, ctx, ports)
            .await
            .unwrap_or(Value::Null)
    }

    fn content(response: &Value) -> String {
        response["data"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    fn online(players: i64, max: i64, list: &[&str]) -> Status {
        Status {
            online: true,
            player_count: Some(players),
            maxplayers: Some(max),
            join_address: None,
            player_list: list.iter().map(|p| json!(p)).collect(),
        }
    }

    #[test]
    fn registers_the_same_commands_node_does() {
        let all = commands();
        let names: Vec<&str> = all
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["servers", "status", "players", "start", "stop", "restart", "backup", "say"]
        );
        let say = &all[7];
        assert_eq!(say["options"][1]["max_length"], json!(200));
        assert_eq!(say["options"][0]["autocomplete"], json!(true));
        assert_eq!(say["options"][0]["required"], json!(true));
        assert_eq!(all[0].get("options"), None, "servers takes no server");
        assert_eq!(all[1]["description"], json!("How one server is doing"));
    }

    #[tokio::test]
    async fn only_slash_commands_and_autocomplete_are_answered() {
        let ports = FakePorts::with_servers(&["A"]);
        for kind in [1, 3, 5] {
            let interaction =
                json!({ "type": kind, "guild_id": "222", "data": { "name": "servers" } });
            assert_eq!(
                handle_interaction(&interaction, &ctx(), &ports).await,
                None,
                "type {kind}"
            );
        }
        assert_eq!(
            handle_interaction(&json!({ "guild_id": "222" }), &ctx(), &ports).await,
            None,
            "no type"
        );
    }

    #[tokio::test]
    async fn refuses_other_servers_and_private_messages_privately() {
        let ports = FakePorts::with_servers(&["A"]);
        let mut other = command("servers", &[], member(&[]));
        other["guild_id"] = json!("999");
        let r = ask(&ports, other, &ctx()).await;
        assert!(content(&r).contains("only works in the Discord server it was set up for"));
        assert_eq!(r["data"]["flags"], json!(64));
        assert_eq!(r["data"]["allowed_mentions"], json!({ "parse": [] }));

        let mut dm = command("servers", &[], member(&[]));
        dm["guild_id"] = Value::Null;
        assert!(
            content(&ask(&ports, dm, &ctx()).await).contains("only works in the Discord server")
        );
    }

    #[tokio::test]
    async fn guild_check_is_skipped_when_no_server_is_configured() {
        let ports = FakePorts::with_servers(&["A"]);
        let unset = Ctx {
            guild_id: None,
            admin_role_id: String::new(),
        };
        let mut dm = command("servers", &[], member(&[]));
        dm["guild_id"] = Value::Null;
        assert!(
            content(&ask(&ports, dm, &unset).await).contains("only works in the Discord server")
        );
        let any = command("servers", &[], member(&[]));
        assert_eq!(
            content(&ask(&ports, any, &unset).await),
            "⚫ **A** is offline"
        );
        let empty = Ctx {
            guild_id: Some(String::new()),
            admin_role_id: String::new(),
        };
        let any = command("servers", &[], member(&[]));
        assert_eq!(
            content(&ask(&ports, any, &empty).await),
            "⚫ **A** is offline"
        );
    }

    #[tokio::test]
    async fn lists_servers_with_status_and_busy_operations() {
        let mut ports = FakePorts::with_servers(&["Fake Conan", "Other"]);
        ports
            .statuses
            .insert("Fake Conan".into(), online(2, 10, &["Steve"]));
        ports
            .operations
            .insert("Fake Conan".into(), "restarting".into());
        let r = ask(&ports, command("servers", &[], member(&[])), &ctx()).await;
        assert_eq!(
            content(&r),
            "🟢 **Fake Conan** is online · 2/10 players (restarting…)\n⚫ **Other** is offline"
        );
        assert_eq!(r["type"], json!(4));
        assert_eq!(r["data"].get("flags"), None, "the list is public");
    }

    #[tokio::test]
    async fn says_when_there_are_no_servers() {
        let ports = FakePorts::default();
        let r = ask(&ports, command("servers", &[], member(&[])), &ctx()).await;
        assert_eq!(content(&r), "No servers are set up yet.");
    }

    #[tokio::test]
    async fn suggests_server_names_as_you_type() {
        let names: Vec<String> = (0..30).map(|i| format!("Conan {i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut ports = FakePorts::with_servers(&refs);
        ports.server_names.push("Valheim".into());
        let typing = |typed: &str| json!({ "type": 4, "guild_id": "222", "data": { "name": "status", "options": [{ "name": "server", "type": 3, "value": typed, "focused": true }] }, "member": member(&[]) });
        let r = ask(&ports, typing("CONan"), &ctx()).await;
        assert_eq!(r["type"], json!(8));
        let choices = r["data"]["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 25, "at most 25 choices");
        assert_eq!(
            choices[0],
            json!({ "name": "Conan 00", "value": "Conan 00" })
        );
        let none = ask(&ports, typing("zzz"), &ctx()).await;
        assert_eq!(none["data"]["choices"], json!([]));
        let valheim = ask(&ports, typing("val"), &ctx()).await;
        assert_eq!(
            valheim["data"]["choices"],
            json!([{ "name": "Valheim", "value": "Valheim" }])
        );
    }

    #[tokio::test]
    async fn autocomplete_cuts_long_names_to_100_characters() {
        let long = "x".repeat(150);
        let ports = FakePorts::with_servers(&[long.as_str()]);
        let typing = json!({ "type": 4, "guild_id": "222", "data": { "name": "status", "options": [{ "name": "server", "value": "", "focused": true }] } });
        let r = ask(&ports, typing, &ctx()).await;
        assert_eq!(
            r["data"]["choices"][0]["name"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            100
        );
    }

    #[tokio::test]
    async fn says_when_it_cannot_find_a_server_and_cuts_the_name_shown() {
        let ports = FakePorts::with_servers(&["Fake Conan"]);
        let r = ask(
            &ports,
            command("status", &[("server", json!("Nope"))], member(&[])),
            &ctx(),
        )
        .await;
        assert!(content(&r).starts_with("I couldn't find a server called \"Nope\"."));
        assert_eq!(r["data"]["flags"], json!(64));
        let long = "y".repeat(100);
        let r = ask(
            &ports,
            command("status", &[("server", json!(long))], member(&[])),
            &ctx(),
        )
        .await;
        let expected = format!("I couldn't find a server called \"{}\".", "y".repeat(60));
        assert!(content(&r).starts_with(&expected));
    }

    #[test]
    fn finds_by_exact_name_then_unique_part_ignoring_case() {
        let servers = vec![
            ServerInfo {
                name: "Fake Conan".into(),
            },
            ServerInfo {
                name: "Conan Two".into(),
            },
            ServerInfo {
                name: "Valheim".into(),
            },
        ];
        assert_eq!(
            find_server(&servers, " fake conan ").map(|s| s.name.as_str()),
            Some("Fake Conan")
        );
        assert_eq!(
            find_server(&servers, "valh").map(|s| s.name.as_str()),
            Some("Valheim")
        );
        assert_eq!(
            find_server(&servers, "conan"),
            None,
            "two partial matches are ambiguous"
        );
        assert_eq!(find_server(&servers, "   "), None);
        assert_eq!(find_server(&servers, "nothing"), None);
        // An exact name wins even when it is also part of another name.
        let both = vec![
            ServerInfo {
                name: "Conan".into(),
            },
            ServerInfo {
                name: "Conan Two".into(),
            },
        ];
        assert_eq!(
            find_server(&both, "conan").map(|s| s.name.as_str()),
            Some("Conan")
        );
    }

    #[tokio::test]
    async fn status_shows_the_join_address_and_offline_players() {
        let mut ports = FakePorts::with_servers(&["Fake Conan"]);
        ports.statuses.insert(
            "Fake Conan".into(),
            Status {
                online: true,
                player_count: Some(1),
                join_address: Some("1.2.3.4:5".into()),
                ..Status::default()
            },
        );
        let r = ask(
            &ports,
            command("status", &[("server", json!("Fake Conan"))], member(&[])),
            &ctx(),
        )
        .await;
        assert_eq!(
            content(&r),
            "🟢 **Fake Conan** is online · 1 players\nJoin: `1.2.3.4:5`"
        );

        let offline = FakePorts::with_servers(&["Fake Conan"]);
        let r = ask(
            &offline,
            command("status", &[("server", json!("Fake Conan"))], member(&[])),
            &ctx(),
        )
        .await;
        assert_eq!(content(&r), "⚫ **Fake Conan** is offline");
        let r = ask(
            &offline,
            command("players", &[("server", json!("Fake Conan"))], member(&[])),
            &ctx(),
        )
        .await;
        assert_eq!(content(&r), "**Fake Conan** is offline.");
    }

    async fn players_text(ports: &FakePorts) -> String {
        let interaction = command("players", &[("server", json!("S"))], member(&[]));
        content(&ask(ports, interaction, &ctx()).await)
    }

    #[tokio::test]
    async fn players_names_the_people_or_says_what_is_missing() {
        let mut ports = FakePorts::with_servers(&["S"]);
        ports
            .statuses
            .insert("S".into(), online(2, 0, &["Steve", "Alex"]));
        assert_eq!(players_text(&ports).await, "On **S** (2): `Steve`, `Alex`");

        ports.statuses.insert("S".into(), online(0, 0, &[]));
        assert_eq!(players_text(&ports).await, "Nobody is on **S** right now.");

        ports.statuses.insert("S".into(), online(1, 0, &[]));
        assert_eq!(
            players_text(&ports).await,
            "**S** has 1 player on, but the game doesn't say who."
        );

        ports.statuses.insert("S".into(), online(3, 0, &[]));
        assert_eq!(
            players_text(&ports).await,
            "**S** has 3 players on, but the game doesn't say who."
        );

        // Blank names and names that are not text don't count; backticks are stripped from the names shown.
        let messy = Status {
            online: true,
            player_count: Some(4),
            maxplayers: None,
            join_address: None,
            player_list: vec![json!("  "), json!(7), json!("a`b")],
        };
        ports.statuses.insert("S".into(), messy);
        assert_eq!(players_text(&ports).await, "On **S** (1): `ab`");
    }

    #[tokio::test]
    async fn changing_things_is_refused_while_no_admin_role_is_chosen() {
        let ports = FakePorts::with_servers(&["Fake Conan"]);
        let unset = Ctx {
            guild_id: Some("222".into()),
            admin_role_id: String::new(),
        };
        let r = ask(
            &ports,
            command(
                "start",
                &[("server", json!("Fake Conan"))],
                member(&[ADMIN_ROLE]),
            ),
            &unset,
        )
        .await;
        assert!(content(&r).contains("off: choose an admin role"));
        assert_eq!(r["data"]["flags"], json!(64));
        assert!(ports.calls().is_empty());
    }

    #[tokio::test]
    async fn changing_things_is_refused_for_someone_without_the_role() {
        let ports = FakePorts::with_servers(&["Fake Conan"]);
        let r = ask(
            &ports,
            command(
                "start",
                &[("server", json!("Fake Conan"))],
                member(&["1", "2"]),
            ),
            &ctx(),
        )
        .await;
        assert!(content(&r).contains("need the admin role"));
        assert!(ports.calls().is_empty());
        // Discord's own Administrator permission does not count.
        let admin = json!({ "user": { "username": "Pat" }, "roles": [], "permissions": "8" });
        let r = ask(
            &ports,
            command("stop", &[("server", json!("Fake Conan"))], admin),
            &ctx(),
        )
        .await;
        assert!(content(&r).contains("need the admin role"));
        assert!(ports.calls().is_empty());
    }

    #[tokio::test]
    async fn the_role_can_be_saved_as_a_mention_or_a_bare_id() {
        let ports = FakePorts::with_servers(&["Fake Conan"]);
        let mention = Ctx {
            guild_id: Some("222".into()),
            admin_role_id: "<@&777>".into(),
        };
        let r = ask(
            &ports,
            command(
                "start",
                &[("server", json!("Fake Conan"))],
                member(&[ADMIN_ROLE]),
            ),
            &mention,
        )
        .await;
        assert_eq!(content(&r), "Starting **Fake Conan**…");
        let as_member = |m: Value| json!({ "member": m });
        assert!(is_admin_member(&as_member(member(&["777"])), "777"));
        assert!(
            !is_admin_member(&as_member(member(&["777"])), "abc"),
            "a role with no digits matches nothing"
        );
        assert!(
            !is_admin_member(&as_member(member(&["777"])), ""),
            "no role chosen means nobody is admin"
        );
        assert!(!is_admin_member(&json!({}), "777"), "no member roles");
    }

    #[tokio::test]
    async fn an_admin_starts_stops_and_restarts_a_server_and_it_is_logged() {
        let ports = FakePorts::with_servers(&["Fake Conan"]);
        for (command_name, verb, action) in [
            ("start", "Starting", "Start"),
            ("stop", "Stopping", "Stop"),
            ("restart", "Restarting", "Restart"),
        ] {
            let r = ask(
                &ports,
                command(
                    command_name,
                    &[("server", json!("fake conan"))],
                    member(&[ADMIN_ROLE]),
                ),
                &ctx(),
            )
            .await;
            assert_eq!(content(&r), format!("{verb} **Fake Conan**…"));
            assert_eq!(r["data"].get("flags"), None, "the change is public");
            assert!(ports
                .calls()
                .contains(&format!("control:{action}:Fake Conan")));
            assert!(ports
                .calls()
                .contains(&format!("audit:Fake Conan:Pat:{command_name}")));
        }
    }

    #[tokio::test]
    async fn a_failed_action_answers_privately_with_its_message() {
        let mut ports = FakePorts::with_servers(&["Fake Conan"]);
        ports.control_error = Some("Fake Conan is busy (restarting).".into());
        let r = ask(
            &ports,
            command(
                "stop",
                &[("server", json!("Fake Conan"))],
                member(&[ADMIN_ROLE]),
            ),
            &ctx(),
        )
        .await;
        assert_eq!(content(&r), "Fake Conan is busy (restarting).");
        assert_eq!(r["data"]["flags"], json!(64));
        assert!(
            !ports.calls().iter().any(|c| c.starts_with("audit:")),
            "nothing is logged when nothing happened"
        );

        ports.control_error = Some(String::new());
        let r = ask(
            &ports,
            command(
                "stop",
                &[("server", json!("Fake Conan"))],
                member(&[ADMIN_ROLE]),
            ),
            &ctx(),
        )
        .await;
        assert_eq!(
            content(&r),
            "That didn't work.",
            "an empty message gets the default"
        );
    }

    #[tokio::test]
    async fn backup_passes_the_reason_cut_to_200_characters() {
        let ports = FakePorts::with_servers(&["Fake Conan"]);
        let who = "P".repeat(300);
        let mut named = member(&[ADMIN_ROLE]);
        named["user"]["username"] = json!(who);
        let r = ask(
            &ports,
            command("backup", &[("server", json!("Fake Conan"))], named),
            &ctx(),
        )
        .await;
        assert!(content(&r)
            .starts_with("Backing up **Fake Conan**. It is listed in the panel when it finishes."));
        let call = ports
            .calls()
            .into_iter()
            .find(|c| c.starts_with("backup:"))
            .unwrap_or_default();
        let reason = call.trim_start_matches("backup:Fake Conan:");
        assert_eq!(reason.chars().count(), 200);
        assert!(reason.starts_with("Asked for on Discord by PPP"));
    }

    #[tokio::test]
    async fn backup_failure_is_reported_privately() {
        let mut ports = FakePorts::with_servers(&["Fake Conan"]);
        ports.backup_error = Some("A backup of Fake Conan is already running.".into());
        let r = ask(
            &ports,
            command(
                "backup",
                &[("server", json!("Fake Conan"))],
                member(&[ADMIN_ROLE]),
            ),
            &ctx(),
        )
        .await;
        assert_eq!(content(&r), "A backup of Fake Conan is already running.");
        assert_eq!(r["data"]["flags"], json!(64));
    }

    #[tokio::test]
    async fn say_sends_one_line_with_the_speakers_name() {
        let ports = FakePorts::with_servers(&["Fake Conan"]);
        let r = ask(
            &ports,
            command(
                "say",
                &[
                    ("server", json!("Fake Conan")),
                    ("message", json!("restart in 5\nminutes @everyone")),
                ],
                member(&[ADMIN_ROLE]),
            ),
            &ctx(),
        )
        .await;
        assert_eq!(content(&r), "Sent to **Fake Conan**.");
        assert!(ports
            .calls()
            .contains(&"say:Fake Conan:[Discord] Pat: restart in 5 minutes @everyone".to_string()));
        assert!(ports
            .calls()
            .contains(&"audit:Fake Conan:Pat:say".to_string()));
    }

    #[tokio::test]
    async fn say_collapses_line_breaks_trims_and_cuts_to_200() {
        let ports = FakePorts::with_servers(&["S"]);
        let message = format!("  a\r\n\r\nb\n{}  ", "c".repeat(300));
        ports_say(&ports, &message).await;
        let call = ports
            .calls()
            .into_iter()
            .find(|c| c.starts_with("say:"))
            .unwrap_or_default();
        let text = call.trim_start_matches("say:S:[Discord] Pat: ");
        assert_eq!(text.chars().count(), 200);
        assert!(text.starts_with("a b "));
    }

    async fn ports_say(ports: &FakePorts, message: &str) {
        let _ = ask(
            ports,
            command(
                "say",
                &[("server", json!("S")), ("message", json!(message))],
                member(&[ADMIN_ROLE]),
            ),
            &ctx(),
        )
        .await;
    }

    #[tokio::test]
    async fn say_refuses_an_empty_message_and_reports_why_it_was_not_sent() {
        let mut ports = FakePorts::with_servers(&["S"]);
        let r = ask(
            &ports,
            command(
                "say",
                &[("server", json!("S")), ("message", json!(" \r\n "))],
                member(&[ADMIN_ROLE]),
            ),
            &ctx(),
        )
        .await;
        assert_eq!(content(&r), "There was nothing to say.");
        assert_eq!(r["data"]["flags"], json!(64));
        assert!(ports.calls().is_empty());

        ports.say_error = Some("RCON isn't set up for this server".into());
        let r = ask(
            &ports,
            command(
                "say",
                &[("server", json!("S")), ("message", json!("hi"))],
                member(&[ADMIN_ROLE]),
            ),
            &ctx(),
        )
        .await;
        assert_eq!(
            content(&r),
            "I couldn't send that: RCON isn't set up for this server."
        );
        assert_eq!(r["data"]["flags"], json!(64));
    }

    #[tokio::test]
    async fn an_unknown_command_is_refused() {
        let ports = FakePorts::with_servers(&["S"]);
        let r = ask(&ports, command("dance", &[], member(&[])), &ctx()).await;
        assert_eq!(content(&r), "I don't know that command.");
        assert_eq!(r["data"]["flags"], json!(64));
        let nameless = json!({ "type": 2, "guild_id": "222", "member": member(&[]) });
        assert_eq!(
            content(&ask(&ports, nameless, &ctx()).await),
            "I don't know that command."
        );
    }

    #[tokio::test]
    async fn an_answer_is_cut_to_1900_characters() {
        let long = "n".repeat(3000);
        let ports = FakePorts::with_servers(&[long.as_str()]);
        let r = ask(&ports, command("servers", &[], member(&[])), &ctx()).await;
        assert_eq!(content(&r).chars().count(), 1900);
    }

    #[tokio::test]
    async fn the_author_falls_back_to_the_user_then_to_someone() {
        let ports = FakePorts::with_servers(&["S"]);
        let via_user = json!({ "type": 2, "guild_id": "222", "data": { "name": "backup", "options": [{ "name": "server", "value": "S" }] }, "user": { "username": "Dm" }, "member": { "roles": [ADMIN_ROLE] } });
        let ctx = Ctx {
            guild_id: Some("222".into()),
            admin_role_id: ADMIN_ROLE.into(),
        };
        let _ = ask(&ports, via_user, &ctx).await;
        assert!(ports
            .calls()
            .iter()
            .any(|c| c.starts_with("backup:S:Asked for on Discord by Dm")));
        let anonymous = json!({ "type": 2, "guild_id": "222", "data": { "name": "backup", "options": [{ "name": "server", "value": "S" }] }, "member": { "roles": [ADMIN_ROLE] } });
        let _ = ask(&ports, anonymous, &ctx).await;
        assert!(ports
            .calls()
            .iter()
            .any(|c| c.starts_with("backup:S:Asked for on Discord by someone on Discord")));
    }

    #[test]
    fn js_helpers_match_javascript_on_the_edges() {
        // Trimming follows JavaScript's whitespace, which includes the byte-order mark.
        assert_eq!(js_trim("\u{feff} a \u{3000}"), "a");
        assert_eq!(
            js_trim("\u{85}x"),
            "\u{85}x",
            "NEL is not whitespace in JavaScript"
        );
        // Lengths are counted in UTF-16 units, so an emoji is two.
        assert_eq!(js_slice("🟢🟢", 2), "🟢");
        assert_eq!(
            js_slice("🟢🟢", 3),
            "🟢",
            "a split surrogate pair is dropped, not kept half-made"
        );
        assert_eq!(js_slice("abc", 10), "abc");
    }
}
