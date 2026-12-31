//! The status post (Node's `buildServerDashboard` in `pollingService.js`): a pure function of the statuses the caller has, so the
//! same numbers give the same text. The caller supplies the time of day as Node's `toLocaleTimeString()` would show it.

use crate::bot::{js_trim, role_mention};

/// The whole machine's memory and processor (Node's `latestStats`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemStats {
    pub used_mem_mb: f64,
    pub total_mem_mb: f64,
    pub used_mem_percent: f64,
    pub cpu_percent: f64,
}

/// A server's Java heap, present only when the game reports one (Node's `heapMaxMB` is set).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeapStats {
    pub used_mb: f64,
    pub max_mb: f64,
    pub percent: f64,
}

/// One server's resource use (an entry of Node's `latestServerStats`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerStats {
    pub name: String,
    pub running: bool,
    pub cpu_percent: f64,
    pub ram_mb: f64,
    pub heap: Option<HeapStats>,
}

/// The parts of a server's status the dashboard shows. Empty strings stand for JavaScript's falsy values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerLine {
    pub online: bool,
    /// The game type (`minecraft` gets the heap line).
    pub kind: String,
    /// The address, or the game's own name for the session.
    pub session: String,
    pub session_name: String,
    pub join_address: String,
    pub server_password: String,
}

/// What the status post is built from.
pub struct Dashboard<'a> {
    pub system: Option<SystemStats>,
    pub stats: &'a [ServerStats],
    /// In the order the panel lists the servers.
    pub statuses: &'a [(String, ServerLine)],
    /// The admin role as saved (a mention or a bare id); empty when none is set.
    pub admin_role_id: &'a str,
    /// The time of day, as shown in "Last updated".
    pub now: &'a str,
}

/// Node's `buildServerDashboard`: the post text, trimmed.
pub fn build_server_dashboard(d: &Dashboard) -> String {
    let mut msg = String::from("**Server Status Dashboard**\n\n");

    if let Some(sys) = &d.system {
        let used_gb = to_fixed1(sys.used_mem_mb / 1024.0);
        let total_gb = to_fixed1(sys.total_mem_mb / 1024.0);
        msg.push_str("\u{1f5a5}\u{fe0f} **System**\n");
        msg.push_str(&format!(
            "RAM `{}` {}% ({used_gb}/{total_gb} GB)\n",
            text_bar(sys.used_mem_percent),
            sys.used_mem_percent
        ));
        msg.push_str(&format!(
            "CPU `{}` {}%\n\n",
            text_bar(sys.cpu_percent),
            sys.cpu_percent
        ));
    }

    // Object.fromEntries keeps the last entry for a name.
    let stat_for = |name: &str| d.stats.iter().rev().find(|s| s.name == name);

    for (name, _) in d.statuses.iter().filter(|(_, s)| !s.online) {
        msg.push_str(&format!("\u{1f534} **{name}** \u{2014} offline\n"));
    }
    for (name, s) in d.statuses.iter().filter(|(_, s)| s.online) {
        msg.push_str(&format!("\u{1f7e2} **{name}**\n"));
        // The session is the game's name for the server; the address is the public address and game port.
        let shown_session =
            first_non_empty(&[s.session.as_str(), s.session_name.as_str()]).unwrap_or("N/A");
        msg.push_str(&format!("\u{2022} Session: `{shown_session}`\n"));
        // The address goes on its own line only when the session is something else.
        if !s.join_address.is_empty() && !s.session.is_empty() && s.session != s.join_address {
            msg.push_str(&format!("\u{2022} Address: `{}`\n", s.join_address));
        }
        let password = if s.server_password.is_empty() {
            "None"
        } else {
            &s.server_password
        };
        msg.push_str(&format!("\u{2022} Password: `{password}`\n"));

        if let Some(stat) = stat_for(name).filter(|stat| stat.running) {
            let ram_gb = to_fixed1(stat.ram_mb / 1024.0);
            msg.push_str(&format!(
                "\u{2022} CPU/RAM: `{}%` / `{ram_gb} GB`\n",
                stat.cpu_percent
            ));
            if let (true, Some(heap)) = (s.kind == "minecraft", &stat.heap) {
                let used_gb = to_fixed1(heap.used_mb / 1024.0);
                let max_gb = to_fixed1(heap.max_mb / 1024.0);
                msg.push_str(&format!(
                    "\u{2022} Heap `{}` {}% ({used_gb}/{max_gb} GB)\n",
                    text_bar(heap.percent),
                    heap.percent
                ));
            }
        }
    }

    msg.push_str(&format!("\n_Last updated: {}_", d.now));
    // The mention is optional: when no role is set, nothing is added.
    if !d.admin_role_id.is_empty() {
        msg.push('\n');
        msg.push_str(&role_mention(d.admin_role_id));
    }
    js_trim(&msg).to_string()
}

fn first_non_empty<'a>(values: &[&'a str]) -> Option<&'a str> {
    values.iter().copied().find(|v| !v.is_empty())
}

/// Node's `textBar`: ten cells, filled in proportion to the percentage (clamped to 0 to 100).
pub(crate) fn text_bar(percent: f64) -> String {
    let filled = (((percent.clamp(0.0, 100.0)) / 100.0) * 10.0).round() as usize;
    format!(
        "{}{}",
        "\u{2588}".repeat(filled),
        "\u{2591}".repeat(10 - filled)
    )
}

/// JavaScript's `toFixed(1)`: the exact value rounded to one decimal, ties going up (away from zero for the sign).
pub(crate) fn to_fixed1(value: f64) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            "NaN".to_string()
        } else {
            "Infinity".to_string()
        };
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // Enough digits to see the rounding digit exactly: a double's decimal expansion is finite.
    let exact = format!("{:.60}", value.abs());
    let (whole, fraction) = exact.split_once('.').unwrap_or((exact.as_str(), "0"));
    let whole: u128 = whole.parse().unwrap_or(0);
    let digits = fraction.as_bytes();
    let first = u128::from(digits.first().copied().unwrap_or(b'0').saturating_sub(b'0'));
    let second = digits.get(1).copied().unwrap_or(b'0');
    let mut tenths = whole * 10 + first;
    if second >= b'5' {
        tenths += 1;
    }
    format!("{sign}{}.{}", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(session: &str, session_name: &str, join: &str) -> ServerLine {
        ServerLine {
            online: true,
            session: session.into(),
            session_name: session_name.into(),
            join_address: join.into(),
            server_password: "pw".into(),
            ..ServerLine::default()
        }
    }

    fn post(statuses: &[(&str, ServerLine)], admin: &str) -> String {
        let owned: Vec<(String, ServerLine)> = statuses
            .iter()
            .map(|(n, s)| (n.to_string(), s.clone()))
            .collect();
        build_server_dashboard(&Dashboard {
            system: None,
            stats: &[],
            statuses: &owned,
            admin_role_id: admin,
            now: "9:41:00 AM",
        })
    }

    #[test]
    fn shows_the_session_which_is_the_address_unless_one_was_set() {
        let text = post(
            &[("BMC6", on("203.0.113.10:8030", "", "203.0.113.10:8030"))],
            "",
        );
        assert!(text.contains("\u{2022} Session: `203.0.113.10:8030`"));
        assert!(!text.contains("Address:"), "not said twice");
    }

    #[test]
    fn shows_a_session_that_was_set_with_the_address_on_its_own_line() {
        let text = post(
            &[(
                "Ark-Ragnarok",
                on("Ragnarok, PvE", "GodlyRagnarok", "203.0.113.10:7790"),
            )],
            "",
        );
        assert!(text.contains("\u{2022} Session: `Ragnarok, PvE`"));
        assert!(text.contains("\u{2022} Address: `203.0.113.10:7790`"));
    }

    #[test]
    fn falls_back_on_the_games_name_for_a_server_with_no_address_then_n_a() {
        let named = post(&[("A", on("", "Just A Name", ""))], "");
        assert!(named.contains("\u{2022} Session: `Just A Name`"));
        let none = post(&[("Plain", on("", "", ""))], "");
        assert!(none.contains("\u{2022} Session: `N/A`"));
        assert!(!none.contains("Address:"));
    }

    #[test]
    fn an_offline_server_is_listed_as_offline_and_its_address_is_not_shown() {
        let down = ServerLine {
            online: false,
            join_address: "203.0.113.10:1".into(),
            ..ServerLine::default()
        };
        let text = post(&[("Down", down)], "");
        assert!(text.contains("\u{1f534} **Down** \u{2014} offline"));
        assert!(!text.contains("203.0.113.10"));
    }

    #[test]
    fn offline_servers_come_before_online_ones_in_the_post() {
        let down = ServerLine {
            online: false,
            ..ServerLine::default()
        };
        let text = post(&[("Up", on("", "", "")), ("Down", down)], "");
        let offline_at = text.find("Down").unwrap_or(usize::MAX);
        let online_at = text.find("Up").unwrap_or(0);
        assert!(offline_at < online_at, "{text}");
    }

    #[test]
    fn the_password_shows_none_when_there_is_none() {
        let open = ServerLine {
            online: true,
            ..ServerLine::default()
        };
        assert!(post(&[("Open", open)], "").contains("\u{2022} Password: `None`"));
        assert!(post(&[("Locked", on("", "", ""))], "").contains("\u{2022} Password: `pw`"));
    }

    #[test]
    fn the_system_line_has_the_bars_and_gigabytes_to_one_decimal() {
        let sys = SystemStats {
            used_mem_mb: 1280.0,
            total_mem_mb: 4096.0,
            used_mem_percent: 31.0,
            cpu_percent: 45.0,
        };
        let text = build_server_dashboard(&Dashboard {
            system: Some(sys),
            stats: &[],
            statuses: &[],
            admin_role_id: "",
            now: "t",
        });
        assert!(text.starts_with("**Server Status Dashboard**\n\n\u{1f5a5}\u{fe0f} **System**\n"));
        // 1280 MB is 1.25 GB: JavaScript's toFixed(1) rounds that tie up.
        assert!(text.contains("RAM `\u{2588}\u{2588}\u{2588}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}` 31% (1.3/4.0 GB)"), "{text}");
        assert!(text.contains("CPU `\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}` 45%"));
    }

    #[test]
    fn a_running_server_shows_its_cpu_ram_and_for_minecraft_its_heap() {
        let stat = ServerStats {
            name: "MC".into(),
            running: true,
            cpu_percent: 12.5,
            ram_mb: 2048.0,
            heap: Some(HeapStats {
                used_mb: 1024.0,
                max_mb: 3072.0,
                percent: 33.0,
            }),
        };
        let mine = ServerLine {
            online: true,
            kind: "minecraft".into(),
            session: "1.2.3.4:25565".into(),
            ..ServerLine::default()
        };
        let text = build_server_dashboard(&Dashboard {
            system: None,
            stats: std::slice::from_ref(&stat),
            statuses: &[("MC".to_string(), mine.clone())],
            admin_role_id: "",
            now: "t",
        });
        assert!(text.contains("\u{2022} CPU/RAM: `12.5%` / `2.0 GB`"));
        assert!(text.contains("\u{2022} Heap `\u{2588}\u{2588}\u{2588}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}` 33% (1.0/3.0 GB)"));

        let other_game = ServerLine {
            kind: "valheim".into(),
            ..mine
        };
        let text = build_server_dashboard(&Dashboard {
            system: None,
            stats: std::slice::from_ref(&stat),
            statuses: &[("MC".to_string(), other_game)],
            admin_role_id: "",
            now: "t",
        });
        assert!(text.contains("CPU/RAM"));
        assert!(!text.contains("Heap"), "only Minecraft has a heap line");
    }

    #[test]
    fn a_stopped_server_has_no_resource_line() {
        let stat = ServerStats {
            name: "A".into(),
            running: false,
            cpu_percent: 1.0,
            ram_mb: 1.0,
            heap: None,
        };
        let text = build_server_dashboard(&Dashboard {
            system: None,
            stats: std::slice::from_ref(&stat),
            statuses: &[("A".to_string(), on("", "", ""))],
            admin_role_id: "",
            now: "t",
        });
        assert!(!text.contains("CPU/RAM"));
    }

    #[test]
    fn the_latest_stat_for_a_name_wins() {
        let old = ServerStats {
            name: "A".into(),
            running: true,
            cpu_percent: 1.0,
            ram_mb: 1024.0,
            heap: None,
        };
        let new = ServerStats {
            name: "A".into(),
            running: true,
            cpu_percent: 9.0,
            ram_mb: 1024.0,
            heap: None,
        };
        let stats = [old, new];
        let text = build_server_dashboard(&Dashboard {
            system: None,
            stats: &stats,
            statuses: &[("A".to_string(), on("", "", ""))],
            admin_role_id: "",
            now: "t",
        });
        assert!(text.contains("`9%`"));
    }

    #[test]
    fn the_time_and_the_role_mention_close_the_post_and_nothing_is_left_dangling() {
        let text = post(&[("A", on("", "", ""))], "");
        assert!(text.ends_with("_Last updated: 9:41:00 AM_"), "{text}");
        let pinged = post(&[("A", on("", "", ""))], "<@&777>");
        assert!(
            pinged.ends_with("_Last updated: 9:41:00 AM_\n<@&777>"),
            "{pinged}"
        );
        let bare = post(&[("A", on("", "", ""))], "777");
        assert!(bare.ends_with("\n<@&777>"));
        let no_digits = post(&[("A", on("", "", ""))], "none");
        assert!(
            no_digits.ends_with("_Last updated: 9:41:00 AM_"),
            "a role with no digits adds nothing"
        );
    }

    #[test]
    fn text_bars_round_like_math_round() {
        assert_eq!(text_bar(0.0), "\u{2591}".repeat(10));
        assert_eq!(
            text_bar(45.0),
            "\u{2588}".repeat(5) + &"\u{2591}".repeat(5),
            "4.5 cells rounds up"
        );
        assert_eq!(text_bar(100.0), "\u{2588}".repeat(10));
        assert_eq!(text_bar(250.0), "\u{2588}".repeat(10), "clamped");
        assert_eq!(text_bar(-5.0), "\u{2591}".repeat(10), "clamped");
    }

    #[test]
    fn to_fixed1_matches_javascript_including_ties() {
        assert_eq!(to_fixed1(1.25), "1.3");
        assert_eq!(to_fixed1(0.25), "0.3");
        assert_eq!(to_fixed1(2.0), "2.0");
        assert_eq!(to_fixed1(0.04), "0.0");
        assert_eq!(
            to_fixed1(0.05),
            "0.1",
            "0.05 is just above the tie in binary"
        );
        assert_eq!(to_fixed1(1.0 / 3.0), "0.3");
        assert_eq!(to_fixed1(-1.25), "-1.3");
        assert_eq!(
            to_fixed1(-0.04),
            "-0.0",
            "JavaScript keeps the sign of a negative that rounds to zero"
        );
        assert_eq!(to_fixed1(4096.0 / 1024.0), "4.0");
        assert_eq!(to_fixed1(f64::NAN), "NaN");
    }
}
