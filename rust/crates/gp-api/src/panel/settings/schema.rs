//! The panel's `config.json` schema, ported from Node's `configSchema.js`: the defaults, the field table the settings screen
//! shows, and the coercion that merges and clamps a stored document. Key order follows Node's objects because the JSON is
//! shown and written as it is.

use std::path::Path;

use serde_json::{json, Map, Value};

/// The schema version this build writes.
pub const CURRENT_SCHEMA_VERSION: i64 = 1;

/// How a field is validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Bool,
    Str,
    Enum,
    StrArray,
    IntArray,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Int => "int",
            Kind::Bool => "bool",
            Kind::Str => "string",
            Kind::Enum => "enum",
            Kind::StrArray => "stringArray",
            Kind::IntArray => "intArray",
        }
    }
}

/// One setting: where it lives, how it is checked and what the settings screen says about it.
#[derive(Clone, Debug)]
pub struct Spec {
    pub path: &'static str,
    pub kind: Kind,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub values: &'static [&'static str],
    /// The public address field: the value is cleaned to a host name or an IP address.
    pub normalize: bool,
    pub restart: bool,
    pub label: &'static str,
    pub help: Option<&'static str>,
}

fn field(path: &'static str, kind: Kind, label: &'static str) -> Spec {
    Spec {
        path,
        kind,
        min: None,
        max: None,
        values: &[],
        normalize: false,
        restart: false,
        label,
        help: None,
    }
}

impl Spec {
    fn range(mut self, min: i64, max: i64) -> Spec {
        self.min = Some(min);
        self.max = Some(max);
        self
    }
    fn one_of(mut self, values: &'static [&'static str]) -> Spec {
        self.values = values;
        self
    }
    fn restart(mut self) -> Spec {
        self.restart = true;
        self
    }
    fn help(mut self, help: &'static str) -> Spec {
        self.help = Some(help);
        self
    }
    fn address(mut self) -> Spec {
        self.normalize = true;
        self
    }

    /// The JSON the settings screen gets: the keys in Node's order (the `normalize` function is not sent).
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("path".into(), json!(self.path));
        out.insert("type".into(), json!(self.kind.name()));
        if let Some(min) = self.min {
            out.insert("min".into(), json!(min));
        }
        if let Some(max) = self.max {
            out.insert("max".into(), json!(max));
        }
        if !self.values.is_empty() {
            out.insert("values".into(), json!(self.values));
        }
        out.insert("restart".into(), json!(self.restart));
        out.insert("label".into(), json!(self.label));
        if let Some(help) = self.help {
            out.insert("help".into(), json!(help));
        }
        Value::Object(out)
    }
}

/// Node's `FIELD_SPECS`, in Node's order.
pub fn field_specs() -> Vec<Spec> {
    vec![
        field("http.port", Kind::Int, "Web port")
            .range(1024, 65535)
            .restart()
            .help("The port the panel is served on. Changing this restarts the API."),
        field("http.bindAll", Kind::Bool, "Allow access from your network")
            .restart()
            .help("Off means only this computer can open the panel."),
        field("network.publicAddress", Kind::Str, "Public address of this PC")
            .address()
            .help("Your public IP address (or a domain name that points at it). Each server's address is shown as this plus its game port, for example 203.0.113.9:7777, on the dashboard and in Discord. Leave blank to show nothing of the kind."),
        field("network.allowCgnat", Kind::Bool, "Allow mesh VPN addresses")
            .help("Tailscale and ZeroTier use the 100.64.0.0/10 range. Turn off to allow only ordinary local addresses."),
        field("network.allowLinkLocal", Kind::Bool, "Allow link-local addresses")
            .help("Used when two machines are connected directly with no router."),
        field("network.extraAllowedCidrs", Kind::StrArray, "Additional allowed networks")
            .help("Extra IP ranges to accept, e.g. 10.8.0.0/24 for a VPN."),
        field("network.extraAllowedHosts", Kind::StrArray, "Additional allowed names")
            .help("Names you type in the address bar to reach the panel, besides its IP address and the computer's own name — e.g. a name your router gives it."),
        field("paths.serversRoot", Kind::Str, "Server install folder")
            .help("Where new game servers are installed. Blank uses a folder inside your data directory."),
        field("paths.steamCmdPath", Kind::Str, "SteamCMD location")
            .help("Blank downloads and manages SteamCMD automatically."),
        field("paths.jcmdPath", Kind::Str, "jcmd location")
            .help("Part of a JDK; used for Minecraft heap stats. Blank uses jcmd from PATH."),
        field("portAllocation.gameStart", Kind::Int, "Game ports start at")
            .range(1024, 65535)
            .help("A new server's game port, the port after it and its query port are kept together, starting here. Only affects servers created from now on."),
        field("portAllocation.gameStep", Kind::Int, "Game ports move by")
            .range(-1000, 1000)
            .help("How far the next server's game ports are from the last one. Use a negative number to count down. 0 is treated as 1."),
        field("portAllocation.rconStart", Kind::Int, "RCON ports start at")
            .range(1024, 65535)
            .help("A new server's RCON (and telnet) port starts here."),
        field("portAllocation.rconStep", Kind::Int, "RCON ports move by")
            .range(-1000, 1000)
            .help("How far the next RCON port is from the last one. Use a negative number to count down. 0 is treated as 1."),
        field("portAllocation.reservedPorts", Kind::IntArray, "Reserved ports")
            .help("Ports that should never be suggested for a new server."),
        field("polling.serversMs", Kind::Int, "Server status interval (ms)").range(2000, 120000),
        field("polling.systemStatsMs", Kind::Int, "System stats interval (ms)").range(2000, 120000),
        field("polling.serverStatsMs", Kind::Int, "Per-server CPU/RAM interval (ms)").range(5000, 300000),
        field("polling.buildCheckMs", Kind::Int, "Steam update check interval (ms)").range(60000, 86400000),
        field("polling.uploadSweepMs", Kind::Int, "Abandoned upload cleanup interval (ms)").range(300000, 86400000),
        field("polling.enableServerStats", Kind::Bool, "Collect per-server CPU/RAM")
            .help("The heaviest recurring check. Turn off on a low-powered machine."),
        field("polling.enableHeapStats", Kind::Bool, "Collect Minecraft heap usage")
            .help("Needs a JDK installed. Ignored if jcmd isn't available."),
        field("polling.enableBuildCheck", Kind::Bool, "Check Steam for game updates")
            .help("When on, servers with auto-update enabled will update and restart themselves."),
        field("storage.quotaBytes", Kind::Int, "Storage limit (bytes)")
            .range(0, 9_007_199_254_740_991)
            .help("0 means no limit. Applies to your servers and app data combined."),
        field("storage.enforce", Kind::Enum, "When the limit is reached")
            .one_of(&["off", "warn", "block"])
            .help("Warn shows it on the dashboard. Block also refuses new installs. Starting a server is never blocked."),
        field("storage.scanIntervalMs", Kind::Int, "Storage recheck interval (ms)").range(300000, 86400000),
        field("storage.scanConcurrency", Kind::Int, "Folders scanned at once").range(1, 8),
        field("servers.defaultRconPasswordMode", Kind::Enum, "RCON password for new servers")
            .one_of(&["generate", "fixed"])
            .help("Generate a unique random password per server, or reuse one you set."),
        field("servers.defaultWindowMode", Kind::Enum, "Server windows")
            .one_of(&["minimized", "hidden", "windowless"])
            .help("minimized: a taskbar entry per server. hidden: hidden as soon as it opens. windowless: launched directly with no window. Each server can override this."),
        field("discord.enabled", Kind::Bool, "Post status to Discord"),
        field("discord.adminRoleId", Kind::Str, "Discord admin role mention"),
        field("discord.botEnabled", Kind::Bool, "Discord bot (slash commands)")
            .help("Lets people in your Discord server see servers with /servers, /status and /players, and lets the admin role start, stop, restart and back them up."),
        field("discord.botApplicationId", Kind::Str, "Discord bot application ID")
            .help("From the Discord developer portal: your application's General Information page."),
        field("discord.botGuildId", Kind::Str, "Discord server (guild) ID")
            .help("Turn on Developer Mode in Discord, then right-click your server and choose Copy Server ID. The bot only answers there."),
        field("backups.dir", Kind::Str, "Backup folder")
            .help("Where backups are stored. Blank uses a folder inside your data directory. Put it on another drive to survive a disk failure."),
        field("backups.format", Kind::Enum, "Backup file format")
            .one_of(&["zip", "zstd", "xz"])
            .help("zip opens anywhere. zstd and xz are smaller, but only this panel and modern tools open them. Existing backups are never changed."),
        field("backups.level", Kind::Enum, "How hard to compress backups")
            .one_of(&["fast", "balanced", "max"])
            .help("fast makes them quickly and a little larger. max makes them smallest and takes longest."),
        field("backups.keepCount", Kind::Int, "Scheduled backups to keep")
            .range(1, 500)
            .help("Per server. Older scheduled backups are deleted; ones you made by hand never are."),
        field("backups.keepDays", Kind::Int, "Delete scheduled backups older than (days)")
            .range(0, 3650)
            .help("0 keeps them until the count above pushes them out."),
        field("backups.keepDaily", Kind::Int, "Keep one backup per day for this many days")
            .range(0, 3650)
            .help("Set any of daily/weekly/monthly above 0 to keep a spread of scheduled backups instead of 'keep the newest N'. Then 'Scheduled backups to keep' and the age limit are ignored."),
        field("backups.keepWeekly", Kind::Int, "Keep one backup per week for this many weeks")
            .range(0, 3650)
            .help("Weeks start on Monday (UTC). See the daily setting for how these combine."),
        field("backups.keepMonthly", Kind::Int, "Keep one backup per month for this many months")
            .range(0, 3650)
            .help("Months are counted in UTC. See the daily setting for how these combine."),
        field("backups.keepManual", Kind::Int, "Manual backups to keep")
            .range(0, 500)
            .help("0 never removes a backup you made by hand. Above 0, the oldest manual backups beyond this many are deleted."),
        field("backups.skipUnchanged", Kind::Bool, "Skip a scheduled backup when nothing has changed")
            .help("Saves space and wear when a server sits idle. A backup you ask for by hand is always made."),
        field("backups.beforeUpdate", Kind::Bool, "Back up before updating a game")
            .help("Takes a backup of the server's save folders after it has been stopped and before the game files are updated. If that backup fails the update is not run."),
        field("gameUpdates.healthTimeoutMin", Kind::Int, "Wait for a server to come back after an update (minutes)")
            .range(1, 120)
            .help("After an update-and-reboot the panel waits this long for the server to report online. If it doesn't, the update is marked failed, you're told, and you can roll back from the Update panel."),
        field("backups.minFreeGB", Kind::Int, "Refuse backups below this much free space (GB)")
            .range(0, 100000)
            .help("A backup that would leave the drive with less than this is not started."),
        field("startup.openAtLogin", Kind::Bool, "Start GodlyPanel when I sign in to Windows"),
        field("startup.startHidden", Kind::Bool, "Start in the tray, without opening the window"),
        field("startup.autoStartDelaySec", Kind::Int, "Delay between starting servers at launch (seconds)")
            .range(0, 600)
            .help("For servers set to start with the panel."),
        field("metrics.enabled", Kind::Bool, "Keep a history of CPU, memory and players")
            .help("One reading every few seconds, stored as one point a minute for a week and one an hour for three months. It is a few megabytes at most."),
        field("metrics.sampleSec", Kind::Int, "Seconds between readings").range(5, 600),
        field("updates.check", Kind::Bool, "Check for new versions of GodlyPanel")
            .help("Asks GitHub's public releases list, every few hours. Nothing about you or your servers is sent. It never installs anything."),
        field("updates.includePrereleases", Kind::Bool, "Include pre-release (alpha/beta) versions"),
        field("updates.repo", Kind::Str, "Where releases are published").help("owner/name on GitHub."),
        field("notifications.desktop", Kind::Bool, "Show Windows notifications"),
        field("notifications.events", Kind::StrArray, "Events to tell you about")
            .help("Event names, one per line. See the list on this page for what is available."),
        field("notifications.destinationStaleHours", Kind::Int, "Warn when a backup hasn't reached its off-site destination after (hours, 0 = never)")
            .range(0, 8760)
            .help("A backup this old that still isn't copied to a destination (it is unreachable, full, or its key was revoked) triggers a warning, repeated once a day, and another when it catches up."),
        field("notifications.diskLowGB", Kind::Int, "Warn when a drive has less free space than (GB)")
            .range(0, 100000)
            .help("0 turns the low-space warning off."),
        field("notifications.email.enabled", Kind::Bool, "Send email"),
        field("notifications.email.host", Kind::Str, "Mail server"),
        field("notifications.email.port", Kind::Int, "Mail server port").range(1, 65535),
        field("notifications.email.secure", Kind::Bool, "Use TLS from the start (port 465)"),
        field("notifications.email.user", Kind::Str, "Mail account name"),
        field("notifications.email.from", Kind::Str, "Send from"),
        field("notifications.email.to", Kind::Str, "Send to"),
        field("recovery.graceSec", Kind::Int, "Seconds down before it counts as a crash").range(10, 3600),
        field("recovery.maxRestarts", Kind::Int, "Automatic restarts before giving up")
            .range(1, 50)
            .help("Within the window below. Stops a server that crashes on every start from restarting forever."),
        field("recovery.windowMin", Kind::Int, "Window for counting restarts (minutes)").range(1, 1440),
        field("recovery.startupGraceMin", Kind::Int, "Minutes a restarted server gets to come online").range(1, 120),
    ]
}

/// Node's `DEFAULTS`, in Node's key order.
pub fn defaults() -> Value {
    json!({
        "schemaVersion": CURRENT_SCHEMA_VERSION,
        "http": { "port": 8765, "bindAll": true },
        "network": {
            "publicAddress": "",
            "allowCgnat": true,
            "allowLinkLocal": true,
            "extraAllowedCidrs": [],
            "extraAllowedHosts": []
        },
        "paths": { "serversRoot": "", "steamCmdPath": "", "jcmdPath": "" },
        "portAllocation": {
            "gameStart": 8000,
            "gameStep": 3,
            "rconStart": 26000,
            "rconStep": -1,
            "reservedPorts": []
        },
        "polling": {
            "serversMs": 7500,
            "systemStatsMs": 10000,
            "serverStatsMs": 15000,
            "buildCheckMs": 900000,
            "uploadSweepMs": 3600000,
            "enableServerStats": true,
            "enableHeapStats": true,
            "enableBuildCheck": false
        },
        "storage": {
            "quotaBytes": 0,
            "enforce": "warn",
            "scanIntervalMs": 3600000,
            "scanConcurrency": 2
        },
        "servers": { "defaultRconPasswordMode": "generate", "defaultWindowMode": "hidden" },
        "discord": {
            "enabled": false,
            "adminRoleId": "",
            "botEnabled": false,
            "botApplicationId": "",
            "botGuildId": ""
        },
        "backups": {
            "dir": "",
            "format": "zip",
            "level": "balanced",
            "keepCount": 10,
            "keepDays": 0,
            "keepDaily": 0,
            "keepWeekly": 0,
            "keepMonthly": 0,
            "keepManual": 0,
            "skipUnchanged": true,
            "beforeUpdate": true,
            "minFreeGB": 2
        },
        "gameUpdates": { "healthTimeoutMin": 10 },
        "startup": { "openAtLogin": false, "startHidden": true, "autoStartDelaySec": 20 },
        "metrics": { "enabled": true, "sampleSec": 30 },
        "updates": {
            "check": true,
            "includePrereleases": true,
            "repo": "Vulcanie/GodlyPanel"
        },
        "notifications": {
            "desktop": true,
            "events": [
                "server.crashed",
                "server.gave_up",
                "server.unresponsive",
                "server.restart_failed",
                "server.start_failed",
                "backup.failed",
                "backup.restore_failed",
                "backup.restart_failed",
                "schedule.failed",
                "disk.low",
                "panel.update_available",
                "panel.update_failed",
                "update.failed"
            ],
            "diskLowGB": 10,
            "destinationStaleHours": 24,
            "email": {
                "enabled": false,
                "host": "",
                "port": 587,
                "secure": false,
                "from": "",
                "to": "",
                "user": ""
            }
        },
        "recovery": {
            "graceSec": 45,
            "maxRestarts": 3,
            "windowMin": 15,
            "startupGraceMin": 10
        }
    })
}

/// The value at a dotted path, or `None` when a part above it is missing or not an object.
pub fn get_at<'a>(obj: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut cur = obj;
    for key in dotted.split('.') {
        cur = cur.as_object()?.get(key)?;
    }
    Some(cur)
}

/// Sets the value at a dotted path, creating the objects above it where they are missing.
pub fn set_at(root: &mut Value, dotted: &str, value: Value) {
    let keys: Vec<&str> = dotted.split('.').collect();
    let Some((last, parents)) = keys.split_last() else {
        return;
    };
    let mut cur = root;
    for key in parents {
        let Some(map) = cur.as_object_mut() else {
            return;
        };
        let slot = map.entry((*key).to_string()).or_insert_with(|| json!({}));
        if !matches!(slot, Value::Object(_) | Value::Array(_)) {
            *slot = json!({});
        }
        cur = slot;
    }
    if let Some(map) = cur.as_object_mut() {
        map.insert((*last).to_string(), value);
    }
}

/// JavaScript's `Number(value)` for the values a JSON document can hold.
pub fn js_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let text = s.trim();
            if text.is_empty() {
                0.0
            } else {
                text.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [only] => js_number(only),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

/// JavaScript's `String(value)` for a JSON value, as a template literal shows it.
pub fn js_text(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), |f| format!("{f}")),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_text(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JavaScript's `Math.round`: halves go up.
fn js_round(n: f64) -> f64 {
    (n + 0.5).floor()
}

/// A whole number as a JSON number (an integer when it is one).
pub fn whole_json(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        json!(n as i64)
    } else {
        Value::from(n)
    }
}

/// Node's `normalisePublicAddress`: the host in whatever was typed, `""` for nothing, `None` when it is not an address.
pub fn normalise_public_address(text: &str) -> Option<String> {
    let mut value = text.trim().to_lowercase();
    if value.is_empty() {
        return Some(String::new());
    }
    if let Some(index) = value.find("://") {
        let scheme = &value[..index];
        let valid_scheme = scheme.starts_with(|c: char| c.is_ascii_lowercase())
            && scheme.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '.' | '-')
            });
        if valid_scheme {
            value = value[index + 3..].to_string();
        }
    }
    if let Some(index) = value.find(['/', '?', '#']) {
        value.truncate(index);
    }
    if let Some(index) = value.rfind(':') {
        let port = &value[index + 1..];
        if (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit()) {
            value.truncate(index);
        }
    }
    if is_ipv4(&value) {
        return value
            .split('.')
            .all(|part| part.parse::<u32>().is_ok_and(|n| n <= 255))
            .then_some(value);
    }
    is_hostname(&value).then_some(value)
}

fn is_ipv4(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Node's HOSTNAME pattern: dot-separated labels, the last one starting with a letter and at least two characters.
fn is_hostname(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = value.split('.').collect();
    let Some((last, rest)) = labels.split_last() else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let label_ok = |label: &str| {
        let bytes = label.as_bytes();
        (1..=63).contains(&bytes.len())
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    };
    rest.iter().all(|label| label_ok(label))
        && last.len() >= 2
        && last.as_bytes()[0].is_ascii_alphabetic()
        && label_ok(last)
}

/// Merges a stored document over the defaults and coerces every known field into range (Node's `coerceConfig`). Out-of-range
/// numbers are clamped rather than refused, and each reason is returned as an issue. Unknown keys are kept.
pub fn coerce(raw: Option<&Value>) -> (Value, Vec<String>) {
    let mut issues = Vec::new();
    let mut config = defaults();
    if let Some(Value::Object(raw)) = raw {
        for (key, value) in raw {
            if key == "__proto__" {
                continue;
            }
            let mergeable = value.is_object() && config.get(key).is_some_and(Value::is_object);
            if mergeable {
                if let (Some(target), Some(source)) = (
                    config.get_mut(key).and_then(Value::as_object_mut),
                    value.as_object(),
                ) {
                    for (k, v) in source {
                        target.insert(k.clone(), v.clone());
                    }
                }
            } else if let Some(map) = config.as_object_mut() {
                map.insert(key.clone(), value.clone());
            }
        }
    }

    let known = defaults();
    for spec in field_specs() {
        let fallback = get_at(&known, spec.path).cloned().unwrap_or(Value::Null);
        let value = match get_at(&config, spec.path) {
            None | Some(Value::Null) => {
                set_at(&mut config, spec.path, fallback);
                continue;
            }
            Some(value) => value.clone(),
        };
        let stored = match spec.kind {
            Kind::Int => {
                let mut n = js_number(&value);
                if !n.is_finite() {
                    issues.push(format!(
                        "{}: \"{}\" is not a number — using {}.",
                        spec.path,
                        js_text(&value),
                        js_text(&fallback)
                    ));
                    n = js_number(&fallback);
                }
                n = js_round(n);
                if let Some(min) = spec.min.filter(|min| n < *min as f64) {
                    issues.push(format!(
                        "{}: {} is below the minimum — clamped to {}.",
                        spec.path,
                        js_text(&whole_json(n)),
                        min
                    ));
                    n = min as f64;
                }
                if let Some(max) = spec.max.filter(|max| n > *max as f64) {
                    issues.push(format!(
                        "{}: {} is above the maximum — clamped to {}.",
                        spec.path,
                        js_text(&whole_json(n)),
                        max
                    ));
                    n = max as f64;
                }
                whole_json(n)
            }
            Kind::Bool => Value::Bool(crate::routes::truthy(Some(&value))),
            Kind::Str => {
                if spec.normalize {
                    match normalise_public_address(&js_text(&value)) {
                        Some(cleaned) => json!(cleaned),
                        None => {
                            issues.push(format!(
                                "{}: \"{}\" is not a valid address — using {}.",
                                spec.path,
                                js_text(&value),
                                fallback
                            ));
                            fallback
                        }
                    }
                } else {
                    json!(js_text(&value))
                }
            }
            Kind::Enum => {
                let listed = value
                    .as_str()
                    .is_some_and(|text| spec.values.contains(&text));
                if listed {
                    value
                } else {
                    issues.push(format!(
                        "{}: \"{}\" is not one of {} — using {}.",
                        spec.path,
                        js_text(&value),
                        spec.values.join(", "),
                        js_text(&fallback)
                    ));
                    fallback
                }
            }
            Kind::StrArray => {
                let items = list_or_empty(&value, spec.path, &mut issues);
                json!(items
                    .iter()
                    .map(|item| js_text(item).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>())
            }
            Kind::IntArray => {
                let items = list_or_empty(&value, spec.path, &mut issues);
                json!(items
                    .iter()
                    .map(|item| js_number(item))
                    .filter(|n| n.is_finite())
                    .map(|n| whole_json(js_round(n)))
                    .collect::<Vec<_>>())
            }
        };
        set_at(&mut config, spec.path, stored);
    }

    set_at(&mut config, "schemaVersion", json!(CURRENT_SCHEMA_VERSION));
    (config, issues)
}

fn list_or_empty<'a>(value: &'a Value, path: &str, issues: &mut Vec<String>) -> Vec<&'a Value> {
    match value.as_array() {
        Some(items) => items.iter().collect(),
        None => {
            issues.push(format!("{path}: expected a list — using an empty one."));
            Vec::new()
        }
    }
}

/// The settings paths whose value differs between two documents, in schema order.
pub fn changed_paths(before: &Value, after: &Value) -> Vec<&'static str> {
    field_specs()
        .iter()
        .map(|spec| spec.path)
        .filter(|path| get_at(before, path) != get_at(after, path))
        .collect()
}

/// The changed paths that the running API can't pick up live.
pub fn restart_required(changed: &[&'static str]) -> Vec<&'static str> {
    let restart: Vec<&'static str> = field_specs()
        .iter()
        .filter(|spec| spec.restart)
        .map(|spec| spec.path)
        .collect();
    changed
        .iter()
        .copied()
        .filter(|path| restart.contains(path))
        .collect()
}

/// The config as the daemon uses it: the empty path fields filled in against the data folder (Node's `withResolvedPaths`).
pub fn resolved(config: &Value, data_dir: &Path) -> Value {
    let mut out = config.clone();
    let steamcmd_exe = if cfg!(windows) {
        "steamcmd.exe"
    } else {
        "steamcmd.sh"
    };
    let fills = [
        ("paths.serversRoot", data_dir.join("servers")),
        (
            "paths.steamCmdPath",
            data_dir.join("tools").join("steamcmd").join(steamcmd_exe),
        ),
        ("backups.dir", data_dir.join("backups")),
    ];
    for (dotted, fallback) in fills {
        let value = get_at(config, dotted)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| fallback.to_string_lossy().into_owned(), str::to_string);
        set_at(&mut out, dotted, json!(value));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn defaults_are_coerced_without_issues() {
        let (config, issues) = coerce(None);
        assert!(issues.is_empty());
        assert_eq!(config, defaults());
    }

    #[test]
    fn out_of_range_numbers_are_clamped_and_reported() {
        let (config, issues) = coerce(Some(&json!({ "http": { "port": 5 } })));
        assert_eq!(config["http"]["port"], json!(1024));
        assert_eq!(
            issues,
            vec!["http.port: 5 is below the minimum — clamped to 1024.".to_string()]
        );
    }

    #[test]
    fn numbers_are_rounded_and_text_numbers_read() {
        let (config, issues) = coerce(Some(&json!({ "recovery": { "graceSec": "30.6" } })));
        assert_eq!(config["recovery"]["graceSec"], json!(31));
        assert!(issues.is_empty());
    }

    #[test]
    fn bad_number_falls_back_with_issue() {
        let (config, issues) = coerce(Some(&json!({ "recovery": { "graceSec": "soon" } })));
        assert_eq!(config["recovery"]["graceSec"], json!(45));
        assert_eq!(
            issues,
            vec!["recovery.graceSec: \"soon\" is not a number — using 45.".to_string()]
        );
    }

    #[test]
    fn enum_outside_its_values_uses_the_default() {
        let (config, issues) = coerce(Some(&json!({ "backups": { "format": "rar" } })));
        assert_eq!(config["backups"]["format"], json!("zip"));
        assert_eq!(
            issues,
            vec!["backups.format: \"rar\" is not one of zip, zstd, xz — using zip.".to_string()]
        );
    }

    #[test]
    fn lists_are_trimmed_and_non_lists_reset() {
        let (config, issues) = coerce(Some(&json!({
            "network": { "extraAllowedCidrs": [" 10.0.0.0/8 ", "", 7] },
            "portAllocation": { "reservedPorts": "8000" }
        })));
        assert_eq!(
            config["network"]["extraAllowedCidrs"],
            json!(["10.0.0.0/8", "7"])
        );
        assert_eq!(config["portAllocation"]["reservedPorts"], json!([]));
        assert_eq!(
            issues,
            vec!["portAllocation.reservedPorts: expected a list — using an empty one.".to_string()]
        );
    }

    #[test]
    fn public_address_keeps_only_the_host() {
        assert_eq!(
            normalise_public_address(" HTTP://50.82.40.142:8765/ "),
            Some("50.82.40.142".into())
        );
        assert_eq!(
            normalise_public_address("Play.Example.com "),
            Some("play.example.com".into())
        );
        assert_eq!(normalise_public_address(""), Some(String::new()));
        assert_eq!(normalise_public_address("999.1.1.1"), None);
        assert_eq!(normalise_public_address("not an address"), None);
        let (config, issues) = coerce(Some(&json!({ "network": { "publicAddress": "bad host" } })));
        assert_eq!(config["network"]["publicAddress"], json!(""));
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn unknown_keys_are_kept_and_proto_is_ignored() {
        let raw: Value = serde_json::from_str(
            r#"{ "futureThing": { "a": 1 }, "__proto__": { "x": 1 }, "http": { "extra": true } }"#,
        )
        .unwrap();
        let (config, _) = coerce(Some(&raw));
        assert_eq!(config["futureThing"]["a"], json!(1));
        assert_eq!(config["http"]["extra"], json!(true));
        assert!(config.get("__proto__").is_none());
    }

    #[test]
    fn changes_and_restarts() {
        let before = defaults();
        let mut after = defaults();
        after["http"]["port"] = json!(9000);
        after["recovery"]["graceSec"] = json!(60);
        let changed = changed_paths(&before, &after);
        assert_eq!(changed, vec!["http.port", "recovery.graceSec"]);
        assert_eq!(restart_required(&changed), vec!["http.port"]);
    }

    #[test]
    fn resolved_paths_fill_the_blanks() {
        let dir = Path::new("C:\\data");
        let out = resolved(&defaults(), dir);
        assert_eq!(
            out["paths"]["serversRoot"],
            json!(dir.join("servers").to_string_lossy())
        );
        assert_eq!(
            out["backups"]["dir"],
            json!(dir.join("backups").to_string_lossy())
        );
        assert_eq!(out["paths"]["jcmdPath"], json!(""));
    }

    #[test]
    fn field_json_keeps_node_key_order() {
        let specs = field_specs();
        let port = specs[0].to_json();
        let keys: Vec<&str> = port
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            ["path", "type", "min", "max", "restart", "label", "help"]
        );
        let mode = specs
            .iter()
            .find(|s| s.path == "storage.enforce")
            .unwrap()
            .to_json();
        let keys: Vec<&str> = mode
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["path", "type", "values", "restart", "label", "help"]);
    }
}
