//! What each game can do about its players (Node's `playerAdmin.js` table): the console commands, the list files, and the
//! checks that a name or id can't carry a second command. Pure: nothing here touches a file or the network.

use serde_json::{json, Value};

/// The kind of thing that identifies a player to a game (Node's `who.pattern`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    /// A name: no line break, tab, quote, backslash or semicolon, 1 to 64 characters.
    Name,
    /// A SteamID64: exactly 17 digits.
    Steam64,
    /// A Minecraft name: 1 to 17 letters, digits, dots or underscores.
    McName,
    /// A Palworld id: a SteamID64, with an optional `steam_` in front.
    PalworldId,
}

/// Where a game's console is, if it has one (Node's `run`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    Rcon,
    Telnet,
    None,
}

/// The format of a list file (Node's `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Minecraft's JSON list: an array of objects with a `name` and a `uuid`.
    McJson,
    /// One id per line, `//` and `#` for comments.
    Lines,
}

/// Where a game keeps its list files (Node's `listsDir`, `listsIn` and the save folder fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    /// The server's working folder (or install folder): Minecraft's JSON lists, ARK's join list and ban list.
    Working,
    /// `userdata` in the working folder (Sons of the Forest).
    Userdata,
    /// `save-data\Settings` in the working folder (V Rising).
    VRisingSettings,
    /// The game's save folder, as the backup settings name it (Valheim, 7 Days to Die).
    Saves,
}

/// A list a game keeps (Node's entries in `lists`).
#[derive(Debug, Clone, Copy)]
pub struct ListDef {
    pub id: &'static str,
    pub label: &'static str,
    /// The file the list lives in. `None` for the 7 Days to Die lists, which the panel can't read (as Node).
    pub file: Option<&'static str>,
    pub kind: Option<Kind>,
    pub read_only: bool,
    /// The console command that adds an id to the list, when the list is changed through the console.
    pub add: Option<Cmd>,
    pub remove: Option<Cmd>,
}

/// A console command with its one id (and the list's add or remove verb).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Whitelist,
    WhitelistRemove,
    Op,
    Deop,
    MinecraftBan,
    MinecraftPardon,
    ArkAllow,
    ArkDisallow,
    ArkBan,
    ArkUnban,
    SevenAdmin,
    SevenAdminRemove,
    SevenWhitelist,
    SevenWhitelistRemove,
}

/// One game's rules. `game` is the server's `type`, as Node's keys are.
#[derive(Debug, Clone, Copy)]
pub struct Game {
    pub kind: &'static str,
    pub who: Who,
    pub who_label: &'static str,
    pub who_hint: &'static str,
    pub run: Run,
    pub kick: bool,
    pub ban: bool,
    pub unban: bool,
    pub lists: &'static [ListDef],
    pub folder: Option<Folder>,
    /// What the game answers when nothing happened; a reply matching it is "not ok".
    pub nothing: Nothing,
}

/// The replies that mean nothing happened (Node's `nothing` regular expressions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nothing {
    None,
    /// Any of these, ignoring case, anywhere in the reply.
    Contains(&'static [&'static str]),
    /// The reply starts with this, ignoring case.
    Starts(&'static str),
}

const MC_LISTS: &[ListDef] = &[
    ListDef {
        id: "whitelist",
        label: "Whitelist",
        file: Some("whitelist.json"),
        kind: Some(Kind::McJson),
        read_only: false,
        add: Some(Cmd::Whitelist),
        remove: Some(Cmd::WhitelistRemove),
    },
    ListDef {
        id: "admins",
        label: "Operators",
        file: Some("ops.json"),
        kind: Some(Kind::McJson),
        read_only: false,
        add: Some(Cmd::Op),
        remove: Some(Cmd::Deop),
    },
    ListDef {
        id: "bans",
        label: "Banned players",
        file: Some("banned-players.json"),
        kind: Some(Kind::McJson),
        read_only: true,
        add: Some(Cmd::MinecraftBan),
        remove: Some(Cmd::MinecraftPardon),
    },
];

const SOTF_LISTS: &[ListDef] = &[ListDef {
    id: "admins",
    label: "Owners (in-game admins)",
    file: Some("ownerswhitelist.txt"),
    kind: Some(Kind::Lines),
    read_only: false,
    add: None,
    remove: None,
}];

const VRISING_LISTS: &[ListDef] = &[
    ListDef {
        id: "admins",
        label: "Admins",
        file: Some("adminlist.txt"),
        kind: Some(Kind::Lines),
        read_only: false,
        add: None,
        remove: None,
    },
    ListDef {
        id: "bans",
        label: "Banned",
        file: Some("banlist.txt"),
        kind: Some(Kind::Lines),
        read_only: false,
        add: None,
        remove: None,
    },
];

const ARK_LISTS: &[ListDef] = &[
    ListDef {
        id: "whitelist",
        label: "Allowed to join (whitelist)",
        file: Some("PlayersJoinNoCheckList.txt"),
        kind: Some(Kind::Lines),
        read_only: false,
        add: Some(Cmd::ArkAllow),
        remove: Some(Cmd::ArkDisallow),
    },
    ListDef {
        id: "bans",
        label: "Banned",
        file: Some("BanList.txt"),
        kind: Some(Kind::Lines),
        read_only: true,
        add: Some(Cmd::ArkBan),
        remove: Some(Cmd::ArkUnban),
    },
];

const SEVEN_DAYS_LISTS: &[ListDef] = &[
    ListDef {
        id: "whitelist",
        label: "Whitelist",
        file: None,
        kind: None,
        read_only: false,
        add: Some(Cmd::SevenWhitelist),
        remove: Some(Cmd::SevenWhitelistRemove),
    },
    ListDef {
        id: "admins",
        label: "Admins",
        file: None,
        kind: None,
        read_only: false,
        add: Some(Cmd::SevenAdmin),
        remove: Some(Cmd::SevenAdminRemove),
    },
];

const VALHEIM_LISTS: &[ListDef] = &[
    ListDef {
        id: "admins",
        label: "Admins",
        file: Some("adminlist.txt"),
        kind: Some(Kind::Lines),
        read_only: false,
        add: None,
        remove: None,
    },
    ListDef {
        id: "bans",
        label: "Banned",
        file: Some("bannedlist.txt"),
        kind: Some(Kind::Lines),
        read_only: false,
        add: None,
        remove: None,
    },
    ListDef {
        id: "whitelist",
        label: "Allowed (whitelist)",
        file: Some("permittedlist.txt"),
        kind: Some(Kind::Lines),
        read_only: false,
        add: None,
        remove: None,
    },
];

const GAMES: &[Game] = &[
    Game {
        kind: "minecraft",
        who: Who::McName,
        who_label: "player name",
        who_hint: "Minecraft name",
        run: Run::Rcon,
        kick: true,
        ban: true,
        unban: true,
        lists: MC_LISTS,
        folder: Some(Folder::Working),
        nothing: Nothing::Contains(&[
            "no player was found",
            "nothing changed",
            "already",
            "that player does not exist",
            "is not whitelisted",
            "not an operator",
            "isn't banned",
        ]),
    },
    Game {
        kind: "Palword",
        who: Who::PalworldId,
        who_label: "Steam ID",
        who_hint: "17-digit SteamID64 (see ShowPlayers)",
        run: Run::Rcon,
        kick: true,
        ban: true,
        unban: true,
        lists: &[],
        folder: None,
        nothing: Nothing::Starts("failed to"),
    },
    Game {
        kind: "sotf",
        who: Who::Steam64,
        who_label: "Steam ID",
        who_hint: "17-digit SteamID64",
        run: Run::None,
        kick: false,
        ban: false,
        unban: false,
        lists: SOTF_LISTS,
        folder: Some(Folder::Userdata),
        nothing: Nothing::None,
    },
    Game {
        kind: "vrising",
        who: Who::Steam64,
        who_label: "Steam ID",
        who_hint: "17-digit SteamID64",
        run: Run::None,
        kick: false,
        ban: false,
        unban: false,
        lists: VRISING_LISTS,
        folder: Some(Folder::VRisingSettings),
        nothing: Nothing::None,
    },
    Game {
        kind: "zomboid",
        who: Who::Name,
        who_label: "player name",
        who_hint: "exact account name",
        run: Run::Rcon,
        kick: true,
        ban: true,
        unban: true,
        lists: &[],
        folder: None,
        nothing: Nothing::Contains(&["doesn't exist"]),
    },
    Game {
        kind: "rust",
        who: Who::Name,
        who_label: "Steam ID or name",
        who_hint: "SteamID64 or exact name",
        run: Run::Rcon,
        kick: true,
        ban: true,
        unban: true,
        lists: &[],
        folder: None,
        nothing: Nothing::Contains(&["not found", "isn't banned"]),
    },
    Game {
        kind: "ark",
        who: Who::Steam64,
        who_label: "Steam ID",
        who_hint: "17-digit SteamID64 (see ListPlayers)",
        run: Run::Rcon,
        kick: true,
        ban: true,
        unban: true,
        lists: ARK_LISTS,
        folder: Some(Folder::Working),
        nothing: Nothing::None,
    },
    Game {
        kind: "7days",
        who: Who::Name,
        who_label: "player name or id",
        who_hint: "name if online, else Steam_<id>",
        run: Run::Telnet,
        kick: true,
        ban: true,
        unban: true,
        lists: SEVEN_DAYS_LISTS,
        folder: Some(Folder::Saves),
        nothing: Nothing::Contains(&[
            "not a valid",
            "not found",
            "unknown",
            "no such",
            "invalid",
            "could not",
            "couldn't",
        ]),
    },
    Game {
        kind: "valheim",
        who: Who::Steam64,
        who_label: "Steam ID",
        who_hint: "17-digit SteamID64",
        run: Run::None,
        kick: false,
        ban: false,
        unban: false,
        lists: VALHEIM_LISTS,
        folder: Some(Folder::Saves),
        nothing: Nothing::None,
    },
];

/// The rules for a server's game type, if the panel manages its players at all.
pub fn game_of(kind: &str) -> Option<&'static Game> {
    GAMES.iter().find(|g| g.kind == kind)
}

/// A list of a game by its id.
pub fn list_of(game: &Game, id: &str) -> Option<&'static ListDef> {
    game.lists.iter().find(|l| l.id == id)
}

/// Whether a game's console is set up for this server (RCON with a port and password, or Telnet with a port).
pub fn console_ready(game: &Game, server: &Value) -> bool {
    match game.run {
        Run::Rcon => truthy_field(server, "rconPort") && truthy_field(server, "rconPassword"),
        Run::Telnet => truthy_field(server, "telnetPort"),
        Run::None => false,
    }
}

fn truthy_field(server: &Value, key: &str) -> bool {
    crate::routes::truthy(server.get(key))
}

/// The capabilities block of `GET player-admin` (Node's `capabilities`).
pub fn capabilities(server: &Value) -> Value {
    let kind = crate::routes::js_string(server.get("type"));
    let Some(game) = game_of(&kind) else {
        return json!({ "supported": false, "kick": false, "ban": false, "lists": [], "who": null });
    };
    let console = console_ready(game, server);
    let lists: Vec<Value> = game
        .lists
        .iter()
        .map(|l| {
            let mut row = json!({ "id": l.id, "label": l.label });
            if let Some(kind) = l.kind {
                row["kind"] = json!(kind_name(kind));
            }
            row["readOnly"] = json!(l.read_only);
            row
        })
        .collect();
    let note = if game.run == Run::None {
        json!("This game has no console to kick or ban from, so players are kept out with its lists. The game reads them when it starts, so restart the server after changing them.")
    } else {
        Value::Null
    };
    json!({
        "supported": true,
        "who": { "label": game.who_label, "hint": game.who_hint },
        "console": console,
        "kick": game.kick && console,
        "ban": game.ban && console,
        "unban": game.unban && console,
        "lists": lists,
        "note": note,
    })
}

/// The name a list kind has in the JSON (Node's `kind` strings).
pub fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::McJson => "mcjson",
        Kind::Lines => "lines",
    }
}

/// Why a value isn't a valid player identifier for a game (Node's `requireName`): the trimmed text, if it matches.
pub fn valid_who(value: &str, who: Who) -> bool {
    match who {
        Who::Name => {
            !value.is_empty()
                && value.encode_utf16().count() <= 64
                && !value
                    .chars()
                    .any(|c| matches!(c, '\r' | '\n' | '\t' | '"' | '\\' | ';'))
        }
        Who::Steam64 => is_digits(value, 17, 17),
        Who::McName => {
            let n = value.chars().count();
            (1..=17).contains(&n)
                && value
                    .chars()
                    .all(|c| c == '.' || c == '_' || c.is_ascii_alphanumeric())
        }
        Who::PalworldId => {
            let digits = value.strip_prefix("steam_").unwrap_or(value);
            is_digits(digits, 17, 17)
        }
    }
}

fn is_digits(value: &str, min: usize, max: usize) -> bool {
    let n = value.len();
    (min..=max).contains(&n) && value.bytes().all(|b| b.is_ascii_digit())
}

/// Node's `reasonText`: line breaks, quotes, backslashes and semicolons become spaces, cut to 100 characters; `None` if empty.
pub fn reason_text(reason: &str) -> Option<String> {
    let cleaned: String = reason
        .chars()
        .map(|c| {
            if matches!(c, '\r' | '\n' | '"' | '\\' | ';') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let cut: String = cleaned.trim().chars().take(100).collect();
    (!cut.is_empty()).then_some(cut)
}

/// Whether a console reply means nothing happened (Node's `outcome`).
pub fn reply_means_nothing(game: &Game, reply: &str) -> bool {
    let text = reply.trim();
    let lower = text.to_lowercase();
    match game.nothing {
        Nothing::None => false,
        Nothing::Contains(words) => words.iter().any(|w| lower.contains(w)),
        Nothing::Starts(word) => lower.starts_with(word),
    }
}

// ---- console commands -----------------------------------------------------------

/// `" " + reason` when there is one, else nothing (the Node `${r ? \` ${r}\` : ""}` shape).
fn with_reason(reason: Option<&str>) -> String {
    reason.map(|r| format!(" {r}")).unwrap_or_default()
}

/// `" \"reason\""` when there is one, else nothing.
fn with_quoted(reason: Option<&str>) -> String {
    reason.map(|r| format!(" \"{r}\"")).unwrap_or_default()
}

/// The kick command of a game, if the game can kick.
pub fn kick_command(kind: &str, who: &str, reason: Option<&str>) -> Option<String> {
    Some(match kind {
        "minecraft" => format!("kick {who}{}", with_reason(reason)),
        "Palword" => format!("KickPlayer {who}"),
        "zomboid" => match reason {
            Some(r) => format!("kickuser \"{who}\" -r \"{r}\""),
            None => format!("kickuser \"{who}\""),
        },
        "rust" => format!("kick {who}{}", with_quoted(reason)),
        "ark" => format!("KickPlayer {who}"),
        "7days" => format!("kick {who}{}", with_quoted(reason)),
        _ => return None,
    })
}

/// The ban command of a game, if the game can ban.
pub fn ban_command(kind: &str, who: &str, reason: Option<&str>) -> Option<String> {
    Some(match kind {
        "minecraft" => format!("ban {who}{}", with_reason(reason)),
        "Palword" => format!("BanPlayer {who}"),
        "zomboid" => match reason {
            Some(r) => format!("banuser \"{who}\" -r \"{r}\""),
            None => format!("banuser \"{who}\""),
        },
        "rust" => format!("ban {who}{}", with_quoted(reason)),
        "ark" => format!("BanPlayer {who}"),
        "7days" => format!("ban add {who} 1 year{}", with_quoted(reason)),
        _ => return None,
    })
}

/// The unban command of a game, if the game can unban.
pub fn unban_command(kind: &str, who: &str) -> Option<String> {
    Some(match kind {
        "minecraft" => format!("pardon {who}"),
        "Palword" => format!("UnBanPlayer {who}"),
        "zomboid" => format!("unbanuser \"{who}\""),
        "rust" => format!("unban {who}"),
        "ark" => format!("UnbanPlayer {who}"),
        "7days" => format!("ban remove {who}"),
        _ => return None,
    })
}

/// The console text of a list command for one id.
pub fn list_command(cmd: Cmd, who: &str) -> String {
    match cmd {
        Cmd::Whitelist => format!("whitelist add {who}"),
        Cmd::WhitelistRemove => format!("whitelist remove {who}"),
        Cmd::Op => format!("op {who}"),
        Cmd::Deop => format!("deop {who}"),
        Cmd::MinecraftBan => format!("ban {who}"),
        Cmd::MinecraftPardon => format!("pardon {who}"),
        Cmd::ArkAllow => format!("AllowPlayerToJoinNoCheck {who}"),
        Cmd::ArkDisallow => format!("DisallowPlayerToJoinNoCheck {who}"),
        Cmd::ArkBan => format!("BanPlayer {who}"),
        Cmd::ArkUnban => format!("UnbanPlayer {who}"),
        Cmd::SevenAdmin => format!("admin add {who} 0"),
        Cmd::SevenAdminRemove => format!("admin remove {who}"),
        Cmd::SevenWhitelist => format!("whitelist add {who}"),
        Cmd::SevenWhitelistRemove => format!("whitelist remove {who}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_keep_out_separators_and_quotes() {
        assert!(valid_who("Steve", Who::Name));
        for bad in [
            "Steve\nstop",
            "Steve\r\nDoExit",
            "Steve\"",
            "Steve;stop",
            "",
            &"x".repeat(65),
        ] {
            assert!(!valid_who(bad, Who::Name), "{bad:?} should be refused");
        }
        assert!(valid_who(&"x".repeat(64), Who::Name));
    }

    #[test]
    fn minecraft_names_are_short_and_plain() {
        assert!(valid_who("Steve", Who::McName));
        assert!(valid_who("a.b_c", Who::McName));
        assert!(!valid_who("a b", Who::McName));
        assert!(!valid_who(&"x".repeat(18), Who::McName));
        assert!(!valid_who("", Who::McName));
    }

    #[test]
    fn steam_ids_are_seventeen_digits() {
        assert!(valid_who("76561198000000001", Who::Steam64));
        assert!(!valid_who("7656119800000000", Who::Steam64));
        assert!(!valid_who("765611980000000011", Who::Steam64));
        assert!(valid_who("steam_76561198000000001", Who::PalworldId));
        assert!(valid_who("76561198000000001", Who::PalworldId));
        assert!(!valid_who("steam_1", Who::PalworldId));
    }

    #[test]
    fn reasons_lose_separators_and_empty_is_none() {
        assert_eq!(reason_text("x\nstop").as_deref(), Some("x stop"));
        assert_eq!(reason_text("a;b").as_deref(), Some("a b"));
        assert_eq!(reason_text("   "), None);
        assert_eq!(
            reason_text(&"y".repeat(150)).map(|r| r.chars().count()),
            Some(100)
        );
    }

    #[test]
    fn minecraft_kick_and_ban_take_a_reason_only_when_given() {
        assert_eq!(
            kick_command("minecraft", "Steve", None).as_deref(),
            Some("kick Steve")
        );
        assert_eq!(
            kick_command("minecraft", "Steve", Some("griefing")).as_deref(),
            Some("kick Steve griefing")
        );
        assert_eq!(
            ban_command("minecraft", "Alex", None).as_deref(),
            Some("ban Alex")
        );
    }

    #[test]
    fn replies_that_mean_nothing_are_recognised() {
        let mc = game_of("minecraft").unwrap();
        assert!(reply_means_nothing(mc, "No player was found"));
        assert!(!reply_means_nothing(mc, "Kicked Steve: griefing"));
        let pw = game_of("Palword").unwrap();
        assert!(reply_means_nothing(pw, "Failed to Kick: 7656"));
        let ark = game_of("ark").unwrap();
        assert!(!reply_means_nothing(ark, "No player was found"));
    }

    #[test]
    fn games_without_a_console_report_no_kick() {
        let valheim = json!({ "type": "valheim", "rconPort": 1, "rconPassword": "x" });
        let caps = capabilities(&valheim);
        assert_eq!(caps["kick"], json!(false));
        assert!(caps["note"].as_str().unwrap().contains("restart"));
        let unknown = capabilities(&json!({ "type": "nope" }));
        assert_eq!(unknown["supported"], json!(false));
    }
}
