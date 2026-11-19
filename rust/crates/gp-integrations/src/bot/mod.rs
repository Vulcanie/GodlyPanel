//! The Discord bot (Node's `discordBot.js`, `util/discordRole.js`): a gateway connection that answers slash commands. The bot
//! runs only while it is turned on, has a token, an application ID and a server ID. Settings are read through
//! [`SettingsSource`] on every connect, as Node reads `getConfig()` and `getSecrets()`.
//!
//! [`commands`] holds what a command answers, [`gateway`] the connection and Discord's REST calls. The text helpers here
//! (`js_trim`, `js_slice`, ...) reproduce JavaScript's string rules, so answers and the status post match Node byte for byte.

pub mod commands;
pub mod gateway;

use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::oneshot;

use crate::settings::{Settings, SettingsSource};
pub use commands::{handle_interaction, Action, BoxFuture, CommandPorts, Ctx, ServerInfo, Status};

/// Discord's addresses (Node's defaults). The daemon passes overrides in from `GHP_DISCORD_API` and `GHP_DISCORD_GATEWAY`.
pub const DISCORD_API: &str = "https://discord.com/api/v10";
pub const DISCORD_GATEWAY: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
/// Node's `RECONNECT_MS`: the wait before each retry, the last one repeating.
pub const RECONNECT_MS: [u64; 5] = [2_000, 5_000, 15_000, 30_000, 60_000];

/// Where the bot connects. Tests point these at a stand-in; `reconnect_ms` is shorter there so retries are quick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotConfig {
    pub api: String,
    pub gateway: String,
    pub reconnect_ms: [u64; 5],
}

impl Default for BotConfig {
    fn default() -> Self {
        BotConfig {
            api: DISCORD_API.to_string(),
            gateway: DISCORD_GATEWAY.to_string(),
            reconnect_ms: RECONNECT_MS,
        }
    }
}

/// What the settings screen shows of the bot (Node's `botState()`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BotState {
    /// `off`, `connecting`, `online`, `reconnecting` or `error`.
    pub status: &'static str,
    pub detail: String,
    pub user: Option<String>,
    pub registered: bool,
}

fn off_state() -> BotState {
    BotState {
        status: "off",
        detail: "The bot is off.".to_string(),
        user: None,
        registered: false,
    }
}

/// What one connection needs, read from settings when it connects.
#[derive(Clone)]
pub struct Creds {
    pub enabled: bool,
    pub token: String,
    pub application_id: String,
    pub guild_id: String,
}

impl Creds {
    pub fn from_settings(settings: &Settings) -> Creds {
        Creds {
            enabled: settings.bot_enabled,
            token: settings.discord_bot_token.clone(),
            application_id: settings.bot_application_id.clone(),
            guild_id: settings.bot_guild_id.clone(),
        }
    }
}

/// The bookkeeping Node keeps in module variables. Only the run that is current may change it.
pub(crate) struct Shared {
    pub(crate) bot: BotState,
    /// Node's `wanted`: false after a fatal refusal or when turned off.
    pub(crate) wanted: bool,
    /// Node's `socket !== null`: a connection exists or is being made.
    pub(crate) has_socket: bool,
    /// The settings the bot was last started for (Node's `appliedSignature`).
    applied: Option<(bool, String, String, String)>,
    pub(crate) attempts: usize,
    /// Bumped whenever a run is stopped or replaced, so a stale run's late updates are ignored.
    pub(crate) run_id: u64,
    stop: Option<oneshot::Sender<()>>,
}

pub(crate) struct Inner {
    pub(crate) config: BotConfig,
    pub(crate) source: Arc<dyn SettingsSource>,
    pub(crate) ports: Arc<dyn CommandPorts>,
    pub(crate) http: reqwest::Client,
    shared: Mutex<Shared>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Applies `change` only while `run` is still the current run.
    pub(crate) fn update(&self, run: u64, change: impl FnOnce(&mut Shared)) {
        let mut sh = self.lock();
        if sh.run_id == run {
            change(&mut sh);
        }
    }

    pub(crate) fn is_wanted(&self, run: u64) -> bool {
        let sh = self.lock();
        sh.run_id == run && sh.wanted
    }

    /// Node's `scheduleReconnect`: the wait before the next try, with the status saying so. `None` when the bot should stop.
    pub(crate) fn schedule_retry(&self, run: u64, reason: &str) -> Option<u64> {
        let mut sh = self.lock();
        if sh.run_id != run {
            return None;
        }
        sh.has_socket = false;
        if !sh.wanted {
            return None;
        }
        let wait = reconnect_wait_ms(sh.attempts, &self.config.reconnect_ms);
        sh.attempts += 1;
        sh.bot.status = "reconnecting";
        sh.bot.detail = format!("{reason} Trying again in {} seconds.", (wait + 500) / 1000);
        Some(wait)
    }

    /// Discord refused for good: stop trying and say why.
    pub(crate) fn give_up(&self, run: u64, detail: &str) {
        self.update(run, |sh| {
            sh.wanted = false;
            sh.has_socket = false;
            sh.stop = None;
            sh.bot.status = "error";
            sh.bot.detail = detail.to_string();
        });
    }
}

/// The wait before retry number `attempt` (0 for the first), from the table, the last entry repeating.
pub(crate) fn reconnect_wait_ms(attempt: usize, table: &[u64; 5]) -> u64 {
    table[attempt.min(table.len() - 1)]
}

/// The Discord bot. Cheap to clone: every clone drives the same connection.
#[derive(Clone)]
pub struct Bot {
    inner: Arc<Inner>,
}

impl Bot {
    /// Builds the bot. Nothing connects until [`Bot::apply`] is called. Must be called inside a Tokio runtime.
    pub fn new(
        config: BotConfig,
        source: Arc<dyn SettingsSource>,
        ports: Arc<dyn CommandPorts>,
    ) -> Result<Bot, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|_| "couldn't start the HTTP client".to_string())?;
        Ok(Bot {
            inner: Arc::new(Inner {
                config,
                source,
                ports,
                http,
                shared: Mutex::new(Shared {
                    bot: off_state(),
                    wanted: false,
                    has_socket: false,
                    applied: None,
                    attempts: 0,
                    run_id: 0,
                    stop: None,
                }),
            }),
        })
    }

    /// The status the settings screen shows.
    pub fn state(&self) -> BotState {
        self.inner.lock().bot.clone()
    }

    /// Start, stop or restart the bot to match `settings`. Safe to call whenever settings change: a change that does not
    /// concern the connection (the admin role) leaves it alone.
    pub fn apply(&self, settings: &Settings) {
        let signature = (
            settings.bot_enabled,
            settings.bot_application_id.clone(),
            settings.bot_guild_id.clone(),
            settings.discord_bot_token.clone(),
        );
        let mut sh = self.inner.lock();
        if sh.applied.as_ref() == Some(&signature) && (sh.has_socket || !sh.wanted) {
            return;
        }
        sh.applied = Some(signature);
        halt(&mut sh);
        sh.attempts = 0;
        if !settings.bot_enabled {
            sh.wanted = false;
            sh.bot = off_state();
            return;
        }
        let missing = missing_settings(settings);
        if !missing.is_empty() {
            sh.wanted = false;
            sh.bot = BotState {
                status: "error",
                detail: format!("Still needed: {missing}."),
                user: None,
                registered: false,
            };
            return;
        }
        sh.wanted = true;
        let (stop, stopped) = oneshot::channel();
        sh.stop = Some(stop);
        let run = sh.run_id;
        drop(sh);
        tokio::spawn(gateway::supervise(self.inner.clone(), run, stopped));
    }

    /// Turns the bot off. Node keeps the last user and registration flag here, and so does this.
    pub fn stop(&self) {
        let mut sh = self.inner.lock();
        sh.wanted = false;
        sh.applied = None;
        halt(&mut sh);
        sh.bot.status = "off";
        sh.bot.detail = "The bot is off.".to_string();
    }
}

/// Ends the current run: its connection is closed and its later updates are ignored.
fn halt(sh: &mut Shared) {
    sh.run_id += 1;
    sh.has_socket = false;
    if let Some(stop) = sh.stop.take() {
        let _ = stop.send(());
    }
}

/// The settings still missing, in Node's words ("the bot token, the application ID"). Empty when all are set.
fn missing_settings(settings: &Settings) -> String {
    let mut needed = Vec::new();
    if settings.discord_bot_token.is_empty() {
        needed.push("the bot token");
    }
    if settings.bot_application_id.is_empty() {
        needed.push("the application ID");
    }
    if settings.bot_guild_id.is_empty() {
        needed.push("the server (guild) ID");
    }
    needed.join(", ")
}

/// The role's id: the first run of digits in what was saved (a mention `<@&123>` or the bare id), or "" when there are none.
pub fn role_id_of(value: &str) -> String {
    match value.find(|c: char| c.is_ascii_digit()) {
        Some(start) => value[start..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect(),
        None => String::new(),
    }
}

/// The text that pings the role, or "" when no role is set.
pub fn role_mention(value: &str) -> String {
    let id = role_id_of(value);
    if id.is_empty() {
        String::new()
    } else {
        format!("<@&{id}>")
    }
}

/// JavaScript's `String.prototype.trim` (its whitespace, which includes the byte-order mark).
pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// JavaScript's `slice(0, n)`: the first `n` UTF-16 code units. A character that would be split is left out whole, since
/// Rust strings cannot hold half a surrogate pair.
pub(crate) fn js_slice(text: &str, units: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        let width = c.len_utf16();
        if used + width > units {
            break;
        }
        used += width;
        out.push(c);
    }
    out
}

/// JavaScript's `String(value ?? "")` for a JSON value.
pub(crate) fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(whole) => whole.to_string(),
            None => number.as_f64().map(|f| f.to_string()).unwrap_or_default(),
        },
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| js_string(Some(item)))
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// JavaScript truthiness of an optional JSON value.
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::commands::testing::FakePorts;
    use super::gateway::fake::{Behaviour, FakeDiscord};
    use super::*;

    const ADMIN_ROLE: &str = "777";

    /// Settings the bot can connect with, pointed at a stand-in Discord.
    fn live_settings() -> Settings {
        Settings {
            bot_enabled: true,
            bot_application_id: "111".into(),
            bot_guild_id: "222".into(),
            discord_bot_token: "bot-token".into(),
            ..Settings::default()
        }
    }

    /// Settings the test can change between calls, as the panel's files are.
    struct FixedSettings(Mutex<Settings>);

    impl FixedSettings {
        fn set(&self, settings: Settings) {
            if let Ok(mut current) = self.0.lock() {
                *current = settings;
            }
        }
    }

    impl SettingsSource for FixedSettings {
        fn load(&self) -> Settings {
            self.0.lock().map(|s| s.clone()).unwrap_or_default()
        }
    }

    struct Harness {
        bot: Bot,
        settings: Arc<FixedSettings>,
        ports: Arc<FakePorts>,
    }

    fn harness(discord: &FakeDiscord, ports: FakePorts, settings: Settings) -> Harness {
        let ports = Arc::new(ports);
        let source = Arc::new(FixedSettings(Mutex::new(settings)));
        let config = BotConfig {
            api: discord.api.clone(),
            gateway: discord.gateway.clone(),
            reconnect_ms: [40, 60, 80, 100, 120],
        };
        let bot = Bot::new(config, source.clone(), ports.clone()).unwrap();
        Harness {
            bot,
            settings: source,
            ports,
        }
    }

    /// Polls a condition until it holds or the time runs out.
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

    fn online(bot: &Bot) -> bool {
        bot.state().status == "online"
    }

    #[tokio::test]
    async fn is_off_until_it_is_turned_on() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), Settings::default());
        assert_eq!(h.bot.state().status, "off");
        h.bot.apply(&Settings::default());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            h.bot.state(),
            BotState {
                status: "off",
                detail: "The bot is off.".into(),
                user: None,
                registered: false
            }
        );
        assert!(!discord.connected());
    }

    #[tokio::test]
    async fn says_what_is_still_needed_instead_of_half_connecting() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let settings = Settings {
            bot_enabled: true,
            ..Settings::default()
        };
        let h = harness(&discord, FakePorts::default(), settings.clone());
        h.bot.apply(&settings);
        let state = h.bot.state();
        assert_eq!(state.status, "error");
        assert_eq!(
            state.detail,
            "Still needed: the bot token, the application ID, the server (guild) ID."
        );
        assert!(!discord.connected());

        let only_token = Settings {
            discord_bot_token: "t".into(),
            bot_application_id: "1".into(),
            ..settings
        };
        h.bot.apply(&only_token);
        assert_eq!(h.bot.state().detail, "Still needed: the server (guild) ID.");
    }

    #[tokio::test]
    async fn connects_says_who_it_is_and_registers_its_commands() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(
            &discord,
            FakePorts::with_servers(&["Fake Conan"]),
            live_settings(),
        );
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await, "{:?}", h.bot.state());
        assert_eq!(h.bot.state().user.as_deref(), Some("GodlyBot"));
        assert!(until(|| h.bot.state().registered, 5000).await);

        let registered = discord.registered();
        let mut names: Vec<String> = registered[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["backup", "players", "restart", "say", "servers", "start", "status", "stop"]
        );
        assert!(registered[0]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c.get("options").is_some())
            .all(|c| c["name"] == "say"
                || c["options"][0]["autocomplete"] == json!(true)
                || c["name"] == "servers"));
    }

    #[tokio::test]
    async fn answers_a_command_over_the_connection() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(
            &discord,
            FakePorts::with_servers(&["Fake Conan"]),
            live_settings(),
        );
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        let answer = discord.interact(json!({ "type": 2, "data": { "name": "servers" }, "member": { "user": { "username": "Pat" }, "roles": [] } })).await.unwrap();
        assert_eq!(
            answer["data"]["content"],
            json!("⚫ **Fake Conan** is offline")
        );
        assert_eq!(answer["data"]["allowed_mentions"], json!({ "parse": [] }));
    }

    #[tokio::test]
    async fn an_admin_command_reaches_the_ports_and_is_logged() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let settings = Settings {
            admin_role_id: ADMIN_ROLE.into(),
            ..live_settings()
        };
        let h = harness(
            &discord,
            FakePorts::with_servers(&["Fake Conan"]),
            settings.clone(),
        );
        h.bot.apply(&settings);
        assert!(until(|| online(&h.bot), 5000).await);
        let start = json!({ "type": 2, "data": { "name": "start", "options": [{ "name": "server", "type": 3, "value": "conan" }] }, "member": { "user": { "username": "Pat" }, "roles": [ADMIN_ROLE] } });
        let answer = discord.interact(start).await.unwrap();
        assert_eq!(answer["data"]["content"], json!("Starting **Fake Conan**…"));
        assert!(h
            .ports
            .calls()
            .contains(&"control:Start:Fake Conan".to_string()));
        assert!(h
            .ports
            .calls()
            .contains(&"audit:Fake Conan:Pat:start".to_string()));
    }

    #[tokio::test]
    async fn ignores_other_servers_and_private_messages_over_the_connection() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        let other = discord
            .interact(json!({ "type": 2, "guild_id": "999", "data": { "name": "servers" } }))
            .await
            .unwrap();
        assert!(other["data"]["content"]
            .as_str()
            .unwrap()
            .contains("only works in the Discord server"));
        let dm = discord
            .interact(json!({ "type": 2, "guild_id": null, "data": { "name": "servers" } }))
            .await
            .unwrap();
        assert_eq!(dm["data"]["flags"], json!(64));
    }

    #[tokio::test]
    async fn reconnects_by_itself_after_being_dropped() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        let before = discord.identifies();
        discord.drop_connections();
        assert!(
            until(|| discord.identifies() > before && online(&h.bot), 5000).await,
            "{:?}",
            h.bot.state()
        );
        assert!(discord.connected());
    }

    #[tokio::test]
    async fn stops_when_turned_off_and_says_so_without_forgetting_the_user() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        let off = Settings {
            bot_enabled: false,
            ..live_settings()
        };
        h.settings.set(off.clone());
        h.bot.apply(&off);
        assert!(until(|| !discord.connected(), 5000).await);
        assert_eq!(
            h.bot.state(),
            BotState {
                status: "off",
                detail: "The bot is off.".into(),
                user: None,
                registered: false
            }
        );
        let idle = discord.identifies();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            discord.identifies(),
            idle,
            "no reconnects after being turned off"
        );
    }

    #[tokio::test]
    async fn stop_closes_the_connection_normally_and_keeps_the_last_user() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        h.bot.stop();
        assert!(
            until(|| discord.close_codes().contains(&1000), 5000).await,
            "the bot closes with 1000"
        );
        let state = h.bot.state();
        assert_eq!(state.status, "off");
        assert_eq!(
            state.user.as_deref(),
            Some("GodlyBot"),
            "stop keeps the user, as Node does"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!discord.connected());
    }

    #[tokio::test]
    async fn gives_up_on_a_token_discord_rejects_instead_of_retrying_forever() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let settings = Settings {
            discord_bot_token: "wrong-token".into(),
            ..live_settings()
        };
        let h = harness(&discord, FakePorts::default(), settings.clone());
        let before = discord.identifies();
        h.bot.apply(&settings);
        assert!(
            until(|| h.bot.state().status == "error", 5000).await,
            "{:?}",
            h.bot.state()
        );
        assert_eq!(
            h.bot.state().detail,
            "Discord rejected the token. Check it in Settings."
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(discord.identifies(), before + 1, "it didn't try again");
        // The same settings again do nothing: the bot has given up until they change.
        h.bot.apply(&settings);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(discord.identifies(), before + 1);
    }

    #[tokio::test]
    async fn fatal_intents_and_permission_closes_say_what_is_wrong() {
        for (code, detail) in [
            (4013, "Discord rejected the bot's settings (intents)."),
            (4014, "The bot isn't allowed what it asked for."),
        ] {
            let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
            let h = harness(&discord, FakePorts::default(), live_settings());
            h.bot.apply(&live_settings());
            assert!(until(|| online(&h.bot), 5000).await);
            discord.close_session(code);
            assert!(
                until(|| h.bot.state().status == "error", 5000).await,
                "code {code}"
            );
            assert_eq!(h.bot.state().detail, detail);
            let before = discord.identifies();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(discord.identifies(), before, "code {code} is not retried");
        }
    }

    #[tokio::test]
    async fn a_changed_admin_role_does_not_restart_the_connection() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        let before = discord.identifies();
        let changed = Settings {
            admin_role_id: ADMIN_ROLE.into(),
            ..live_settings()
        };
        h.settings.set(changed.clone());
        h.bot.apply(&changed);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(discord.identifies(), before, "the connection is left alone");
        assert!(online(&h.bot));
    }

    #[tokio::test]
    async fn a_changed_token_starts_a_fresh_connection() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        let before = discord.identifies();
        let other = Settings {
            discord_bot_token: "wrong".into(),
            ..live_settings()
        };
        h.settings.set(other.clone());
        h.bot.apply(&other);
        assert!(until(|| discord.identifies() > before, 5000).await);
        assert!(until(|| h.bot.state().status == "error", 5000).await);
    }

    #[tokio::test]
    async fn a_refused_command_registration_is_reported_and_the_bot_stays_online() {
        let discord = FakeDiscord::start(Behaviour {
            register_fail: true,
            ..Behaviour::new("bot-token")
        })
        .await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(
            until(|| h.bot.state().detail.starts_with("Connected, but"), 5000).await,
            "{:?}",
            h.bot.state()
        );
        let state = h.bot.state();
        assert_eq!(state.status, "online");
        assert!(!state.registered);
        assert_eq!(
            state.detail,
            "Connected, but the commands couldn't be registered: Discord answered 500: boom"
        );
    }

    #[tokio::test]
    async fn heartbeats_answer_with_the_last_sequence_number() {
        let discord = FakeDiscord::start(Behaviour::new("bot-token")).await;
        let h = harness(&discord, FakePorts::default(), live_settings());
        h.bot.apply(&live_settings());
        assert!(until(|| online(&h.bot), 5000).await);
        discord.push(json!({ "op": 0, "t": "UNKNOWN", "s": 42, "d": {} }));
        discord.push(json!({ "op": 1, "d": null }));
        assert!(
            until(|| discord.heartbeats().contains(&json!(42)), 5000).await,
            "{:?}",
            discord.heartbeats()
        );
    }

    #[test]
    fn reconnect_waits_follow_the_node_schedule_and_repeat_the_last() {
        let waits: Vec<u64> = (0..7)
            .map(|attempt| reconnect_wait_ms(attempt, &RECONNECT_MS))
            .collect();
        assert_eq!(
            waits,
            [2_000, 5_000, 15_000, 30_000, 60_000, 60_000, 60_000]
        );
    }

    #[test]
    fn the_default_config_uses_discord_and_node_retries() {
        let config = BotConfig::default();
        assert_eq!(config.api, "https://discord.com/api/v10");
        assert_eq!(
            config.gateway,
            "wss://gateway.discord.gg/?v=10&encoding=json"
        );
        assert_eq!(config.reconnect_ms, RECONNECT_MS);
    }

    #[test]
    fn the_state_serialises_with_nodes_keys() {
        let value = serde_json::to_value(off_state()).unwrap();
        assert_eq!(
            value,
            json!({ "status": "off", "detail": "The bot is off.", "user": null, "registered": false })
        );
    }

    #[test]
    fn role_ids_come_from_a_mention_or_a_bare_number() {
        assert_eq!(role_id_of("<@&777>"), "777");
        assert_eq!(role_id_of("777"), "777");
        assert_eq!(role_id_of(" role 12 and 34 "), "12");
        assert_eq!(role_id_of("abc"), "");
        assert_eq!(role_mention("777"), "<@&777>");
        assert_eq!(role_mention("<@&777>"), "<@&777>");
        assert_eq!(role_mention("none"), "");
    }

    #[test]
    fn js_string_follows_string_of_for_json_values() {
        assert_eq!(js_string(None), "");
        assert_eq!(js_string(Some(&Value::Null)), "");
        assert_eq!(js_string(Some(&json!(5))), "5");
        assert_eq!(js_string(Some(&json!(1.5))), "1.5");
        assert_eq!(js_string(Some(&json!(1.0))), "1");
        assert_eq!(js_string(Some(&json!(true))), "true");
        assert_eq!(js_string(Some(&json!([1, null, "x"]))), "1,,x");
        assert_eq!(js_string(Some(&json!({}))), "[object Object]");
        assert!(!truthy(Some(&json!(0))));
        assert!(!truthy(Some(&json!(""))));
        assert!(truthy(Some(&json!("0"))));
        assert!(truthy(Some(&json!([]))));
    }
}
