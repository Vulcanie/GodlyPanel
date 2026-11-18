//! Runtime profiles: `games/runtime/profiles.toml`, keyed by a server entry's `type`.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;

#[derive(Debug)]
pub struct ProfileError(pub String);

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runtime profiles: {}", self.0)
    }
}

impl std::error::Error for ProfileError {}

/// How RCON replies are matched to requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RconDialect {
    /// Standard: a reply carries the id of its request.
    Source,
    /// Conan and Palworld: replies carry the wrong id, so the next reply is taken as the answer.
    Sequential,
}

/// How a game's console lists players.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayersParse {
    /// ARK: lines like `0. Name, 7656...`; the id follows the last comma (a name can contain commas).
    Numbered,
    /// Zomboid: a header, then one `-name` line per player.
    Dash,
    /// Rust: JSON `[{"SteamID": "...", "DisplayName": "..."}]`.
    JsonDisplayName,
}

impl PlayersParse {
    pub fn parse(self, text: &str) -> Vec<String> {
        match self {
            Self::Numbered => text
                .split('\n')
                .map(str::trim)
                .filter(|line| starts_with_number_dot(line))
                .map(|line| {
                    let after = line[line.find('.').map_or(0, |i| i + 1)..].trim();
                    match after.rfind(',') {
                        Some(i) => after[..i].trim(),
                        None => after,
                    }
                })
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect(),
            Self::Dash => text
                .lines()
                .map(str::trim)
                .filter_map(|l| l.strip_prefix('-'))
                .map(|l| l.trim().to_string())
                .collect(),
            Self::JsonDisplayName => match serde_json::from_str::<serde_json::Value>(text) {
                Ok(serde_json::Value::Array(list)) => list
                    .iter()
                    .filter_map(|p| p.get("DisplayName").and_then(|v| v.as_str()))
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            },
        }
    }
}

fn starts_with_number_dot(line: &str) -> bool {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && line[digits..].starts_with('.')
}

/// An in-game announcement template with `{message}` in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broadcast {
    template: String,
    quotes_to_apostrophes: bool,
}

impl Broadcast {
    pub fn render(&self, message: &str) -> String {
        let message = if self.quotes_to_apostrophes {
            message.replace('"', "'")
        } else {
            message.to_string()
        };
        self.template.replace("{message}", &message)
    }
}

/// What the panel does with one game while it runs.
#[derive(Debug, Clone)]
pub struct Profile {
    pub stop_command: String,
    pub stop_grace: Duration,
    pub rcon_dialect: RconDialect,
    pub players_command: String,
    pub players_parse: PlayersParse,
    /// A command that forces a world save, or `None` when the game has none.
    pub save: Option<String>,
    /// Commands that stop a game writing while a live backup copies it, and let it carry on: `(off, on)`.
    pub save_pause: Option<(String, String)>,
    pub broadcast: Option<Broadcast>,
    /// Commands matching this are answered with nothing, so waiting for a reply only times out.
    pub no_reply: Option<Regex>,
    /// The query counts players but names none; the game's log has the names.
    pub names_from_log: bool,
}

impl Profile {
    pub fn answers_nothing(&self, command: &str) -> bool {
        self.no_reply.as_ref().is_some_and(|r| r.is_match(command))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Raw {
    r#type: String,
    stop_command: Option<String>,
    stop_grace_secs: Option<u64>,
    rcon_dialect: Option<RconDialect>,
    players_command: Option<String>,
    players_parse: Option<PlayersParse>,
    save: Option<String>,
    save_pause_off: Option<String>,
    save_pause_on: Option<String>,
    broadcast: Option<String>,
    broadcast_quotes: Option<String>,
    no_reply: Option<String>,
    names_from_log: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct File {
    schema: u32,
    default: Raw,
    #[serde(default)]
    game: Vec<Raw>,
}

/// All profiles. A `type` without its own entry gets the default.
#[derive(Debug, Clone)]
pub struct Profiles {
    default: Profile,
    games: HashMap<String, Profile>,
}

impl Profiles {
    pub fn parse(text: &str) -> Result<Self, ProfileError> {
        let file: File = toml::from_str(text).map_err(|e| ProfileError(e.to_string()))?;
        if file.schema != 1 {
            return Err(ProfileError(format!("unsupported schema {}", file.schema)));
        }
        let default = build(&file.default, None)?;
        let mut games = HashMap::new();
        for raw in &file.game {
            if raw.r#type.is_empty() {
                return Err(ProfileError("a [[game]] has no type".into()));
            }
            let profile = build(raw, Some(&default))?;
            if games.insert(raw.r#type.clone(), profile).is_some() {
                return Err(ProfileError(format!("type {} appears twice", raw.r#type)));
            }
        }
        Ok(Self { default, games })
    }

    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ProfileError(format!("{}: {e}", path.display())))?;
        Self::parse(&text)
    }

    /// The profile for a server entry's `type` (exact match, case sensitive, as the Node app does).
    pub fn for_type(&self, game_type: &str) -> &Profile {
        self.games.get(game_type).unwrap_or(&self.default)
    }
}

fn build(raw: &Raw, base: Option<&Profile>) -> Result<Profile, ProfileError> {
    let missing = |what: &str| ProfileError(format!("[default] needs {what}"));
    let inherit = |own: &Option<String>, pick: fn(&Profile) -> String, what: &str| match (own, base)
    {
        (Some(v), _) => Ok(v.clone()),
        (None, Some(b)) => Ok(pick(b)),
        (None, None) => Err(missing(what)),
    };
    let stop_command = inherit(
        &raw.stop_command,
        |b| b.stop_command.clone(),
        "stop_command",
    )?;
    let players_command = inherit(
        &raw.players_command,
        |b| b.players_command.clone(),
        "players_command",
    )?;
    let stop_grace = match (raw.stop_grace_secs, base) {
        (Some(s), _) => Duration::from_secs(s),
        (None, Some(b)) => b.stop_grace,
        (None, None) => return Err(missing("stop_grace_secs")),
    };
    let rcon_dialect = match (raw.rcon_dialect, base) {
        (Some(d), _) => d,
        (None, Some(b)) => b.rcon_dialect,
        (None, None) => return Err(missing("rcon_dialect")),
    };
    let players_parse = match (raw.players_parse, base) {
        (Some(p), _) => p,
        (None, Some(b)) => b.players_parse,
        (None, None) => return Err(missing("players_parse")),
    };
    let save_pause = match (&raw.save_pause_off, &raw.save_pause_on) {
        (Some(off), Some(on)) => Some((off.clone(), on.clone())),
        (None, None) => None,
        _ => {
            return Err(ProfileError(format!(
                "{}: save_pause_off and save_pause_on go together",
                raw.r#type
            )))
        }
    };
    let broadcast = raw.broadcast.as_ref().map(|template| Broadcast {
        template: template.clone(),
        quotes_to_apostrophes: raw.broadcast_quotes.as_deref() == Some("apostrophe"),
    });
    let no_reply = raw
        .no_reply
        .as_deref()
        .map(Regex::new)
        .transpose()
        .map_err(|e| ProfileError(format!("{}: no_reply: {e}", raw.r#type)))?;
    Ok(Profile {
        stop_command,
        stop_grace,
        rcon_dialect,
        players_command,
        players_parse,
        save: raw.save.clone(),
        save_pause,
        broadcast,
        no_reply,
        names_from_log: raw.names_from_log.unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn repo_profiles() -> Profiles {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games/runtime/profiles.toml");
        Profiles::load(&path).unwrap()
    }

    #[test]
    fn the_shipped_file_loads_and_defaults_apply() {
        let p = repo_profiles();
        let d = p.for_type("somethingelse");
        assert_eq!(d.stop_command, "DoExit");
        assert_eq!(d.stop_grace, Duration::from_secs(15));
        assert_eq!(d.rcon_dialect, RconDialect::Source);
        assert!(d.save.is_none() && d.broadcast.is_none() && !d.answers_nothing("say hi"));
    }

    #[test]
    fn game_rules_match_the_node_tables() {
        let p = repo_profiles();
        assert_eq!(p.for_type("ark").save.as_deref(), Some("saveworld"));
        assert_eq!(
            p.for_type("ark").broadcast.as_ref().unwrap().render("hi"),
            "serverchat hi"
        );
        let mc = p.for_type("minecraft");
        assert_eq!(mc.save_pause, Some(("save-off".into(), "save-on".into())));
        assert_eq!(mc.stop_command, "stop");
        assert_eq!(p.for_type("conan").stop_command, "Shutdown");
        assert_eq!(p.for_type("conan").rcon_dialect, RconDialect::Sequential);
        assert_eq!(p.for_type("Palword").rcon_dialect, RconDialect::Sequential);
        assert_eq!(
            p.for_type("palworld").rcon_dialect,
            RconDialect::Source,
            "the entry type is spelled Palword"
        );
        let rust = p.for_type("rust");
        assert!(
            rust.answers_nothing("say hello")
                && !rust.answers_nothing("saysomething")
                && !rust.answers_nothing("playerlist")
        );
        assert_eq!(
            p.for_type("zomboid")
                .broadcast
                .as_ref()
                .unwrap()
                .render("a \"b\""),
            "servermsg \"a 'b'\""
        );
        assert_eq!(
            p.for_type("satisfactory").stop_grace,
            Duration::from_secs(30)
        );
        assert_eq!(p.for_type("scum").stop_grace, Duration::from_secs(30));
        assert!(p.for_type("valheim").names_from_log);
    }

    #[test]
    fn ark_players_use_the_last_comma() {
        let text = "0. Ann, 7656119800\n1. Bob, the Builder, 7656119801\nnoise\n2. Solo\n3.  , 5\n";
        assert_eq!(
            PlayersParse::Numbered.parse(text),
            vec!["Ann", "Bob, the Builder", "Solo"]
        );
        assert!(PlayersParse::Numbered
            .parse("No Players Connected")
            .is_empty());
    }

    #[test]
    fn zomboid_and_rust_players() {
        assert_eq!(
            PlayersParse::Dash.parse("Players connected (2):\r\n-ann\r\n- bob \r\n"),
            vec!["ann", "bob"]
        );
        let json = r#"[{"SteamID":"1","DisplayName":"Ann"},{"SteamID":"2","DisplayName":""},{"SteamID":"3"}]"#;
        assert_eq!(PlayersParse::JsonDisplayName.parse(json), vec!["Ann"]);
        assert!(PlayersParse::JsonDisplayName.parse("not json").is_empty());
        assert!(PlayersParse::JsonDisplayName.parse("{}").is_empty());
    }

    #[test]
    fn bad_files_are_refused() {
        let ok = "schema = 1\n[default]\nstop_command=\"x\"\nstop_grace_secs=1\nrcon_dialect=\"source\"\nplayers_command=\"p\"\nplayers_parse=\"dash\"\n";
        assert!(Profiles::parse(ok).is_ok());
        assert!(Profiles::parse(&ok.replace("schema = 1", "schema = 2")).is_err());
        assert!(
            Profiles::parse(&format!("{ok}[[game]]\ntype=\"a\"\n[[game]]\ntype=\"a\"\n")).is_err()
        );
        assert!(
            Profiles::parse(&format!("{ok}[[game]]\ntype=\"a\"\nsave_pause_off=\"x\"\n")).is_err()
        );
        assert!(Profiles::parse(&format!("{ok}[[game]]\ntype=\"a\"\nno_reply=\"(\"\n")).is_err());
        assert!(Profiles::parse("schema = 1\n[default]\nstop_command=\"x\"\n").is_err());
    }
}
