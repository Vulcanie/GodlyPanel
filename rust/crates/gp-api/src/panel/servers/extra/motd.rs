//! `GET` and `PUT /api/server/:serverName/motd` (Node's `services/motdService.js`): the message the game shows in the server
//! list or when players join. Each game keeps it in a different place, so each has a small reader and writer that change
//! only that value and leave the rest of the file alone. The patterns Node matches with regular expressions are scanned by
//! hand here, to the same rules.

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use gp_process::activity::{Activity, ActivityEvent};
use serde_json::{json, Map, Value};

use super::super::cfg::managed::{allowed_roots, file_error_response, read_managed, write_managed};
use super::access::{admin_and_server, name_of};
use super::removal::{fully_stopped, is_running};
use crate::ops_routes::adapters::activity_listener;
use crate::panel::PanelHost;
use crate::routes::{error_response, json_body, json_response, Caller};

const NOT_KNOWN: &str = "This server's settings file isn't known to the panel.";
const NOT_STARTED: &str =
    "The settings file doesn't exist yet. Start the server once so the game creates it.";
const MAX_UNITS: usize = 500;

/// The games with a message of the day.
#[derive(Clone, Copy)]
pub enum Game {
    Minecraft,
    Ark,
    Palworld,
    SevenDays,
}

/// A non-empty string field of the record.
fn non_empty(server: &Value, key: &str) -> Option<String> {
    server
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The game a record is, for the four that have a message of the day (Node's `templateOfServer(server)?.id`). ARK picks
/// its template by app id in Node; both ARK templates keep the message in the same place, so either answers here.
fn game_of(server: &Value) -> Option<Game> {
    match server
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "minecraft" => Some(Game::Minecraft),
        "7days" => Some(Game::SevenDays),
        "Palword" => Some(Game::Palworld),
        "ark" => Some(Game::Ark),
        _ => None,
    }
}

/// Lines as JavaScript's `split(/\r?\n/)` gives them: one `\r` before each `\n` goes.
fn js_lines(text: &str) -> Vec<String> {
    let parts: Vec<&str> = text.split('\n').collect();
    let last = parts.len().saturating_sub(1);
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            if i < last {
                part.strip_suffix('\r').unwrap_or(part).to_string()
            } else {
                part.to_string()
            }
        })
        .collect()
}

/// Node's `EOL`: CRLF when the file uses it, else LF.
fn eol_of(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Node's `value.replace(/\r?\n/g, " ")`.
fn newlines_to_spaces(value: &str) -> String {
    value.replace("\r\n", " ").replace('\n', " ")
}

/// A line of an ini file that sets `Message` (case-insensitive, leading spaces allowed).
fn is_message_line(line: &str) -> bool {
    let t = line.trim_start();
    t.len() >= 7
        && t.is_char_boundary(7)
        && t[..7].eq_ignore_ascii_case("message")
        && t[7..].trim_start().starts_with('=')
}

/// The `[name]` section as line indexes: its header, and the line where the next section starts (Node's `sectionRange`).
fn section_range(lines: &[String], name: &str) -> Option<(usize, usize)> {
    let wanted = format!("[{}]", name.to_lowercase());
    let start = lines
        .iter()
        .position(|l| l.trim().to_lowercase() == wanted)?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, l)| {
            let t = l.trim();
            t.len() >= 2 && t.starts_with('[') && t.ends_with(']')
        })
        .map_or(lines.len(), |(i, _)| i);
    Some((start, end))
}

/// Byte offsets of a match in the text: the whole match, and the value inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    start: usize,
    end: usize,
    value_start: usize,
    value_end: usize,
}

/// The start of each line of the text, as a regular expression's `^` in multiline mode sees them (after `\n` or `\r`).
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, c) in text.char_indices() {
        if c == '\n' || c == '\r' {
            starts.push(i + c.len_utf8());
        }
    }
    starts
}

/// `^motd\s*=(.*)$` in multiline mode: the first line that sets `motd`. The value stops at a line break.
fn minecraft_span(text: &str) -> Option<Span> {
    for start in line_starts(text) {
        let rest = &text[start..];
        let Some(after_key) = rest.strip_prefix("motd") else {
            continue;
        };
        let trimmed = after_key.trim_start_matches([' ', '\t']);
        let Some(after_eq) = trimmed.strip_prefix('=') else {
            continue;
        };
        let value_start = text.len() - after_eq.len();
        let value_len = after_eq.find(['\r', '\n']).unwrap_or(after_eq.len());
        return Some(Span {
            start,
            end: value_start + value_len,
            value_start,
            value_end: value_start + value_len,
        });
    }
    None
}

/// Node's `\uXXXX` decoding and `\n` unescaping for the value of a `motd` line.
fn minecraft_unescape(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let hex = tail
            .get(2..6)
            .filter(|h| tail.starts_with("\\u") && h.chars().all(|c| c.is_ascii_hexdigit()));
        if let Some(hex) = hex {
            let unit = u32::from_str_radix(hex, 16).unwrap_or(0xfffd);
            out.push(char::from_u32(unit).unwrap_or('\u{fffd}'));
            rest = &tail[6..];
        } else if let Some(after) = tail.strip_prefix("\\n") {
            out.push('\n');
            rest = after;
        } else {
            out.push('\\');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn minecraft_get(text: &str) -> String {
    minecraft_span(text)
        .map(|s| minecraft_unescape(&text[s.value_start..s.value_end]))
        .unwrap_or_default()
}

fn minecraft_set(text: &str, value: &str) -> String {
    // server.properties wants newlines as \n, and anything outside printable ASCII escaped one UTF-16 unit at a time.
    let flat = value.replace("\r\n", "\\n").replace('\n', "\\n");
    let mut encoded = String::new();
    for unit in flat.encode_utf16() {
        if (0x20..=0x7e).contains(&unit) {
            encoded.push(char::from(unit as u8));
        } else {
            encoded.push_str(&format!("\\u{unit:04x}"));
        }
    }
    let line = format!("motd={encoded}");
    match minecraft_span(text) {
        Some(span) => format!("{}{line}{}", &text[..span.start], &text[span.end..]),
        None => {
            let eol = eol_of(text);
            format!("{}{eol}{line}{eol}", text.trim_end())
        }
    }
}

fn ark_get(text: &str) -> String {
    let lines = js_lines(text);
    let Some((start, end)) = section_range(&lines, "MessageOfTheDay") else {
        return String::new();
    };
    lines[start + 1..end]
        .iter()
        .find(|l| is_message_line(l))
        .map(|l| l[l.find('=').map_or(0, |i| i + 1)..].to_string())
        .unwrap_or_default()
}

fn ark_set(text: &str, value: &str) -> String {
    let eol = eol_of(text);
    let mut lines = js_lines(text);
    let single = newlines_to_spaces(value);
    match section_range(&lines, "MessageOfTheDay") {
        None => {
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            lines.extend([
                String::new(),
                "[MessageOfTheDay]".to_string(),
                format!("Message={single}"),
                "Duration=20".to_string(),
                String::new(),
            ]);
            lines.join(eol)
        }
        Some((start, end)) => {
            match (start + 1..end).find(|&i| is_message_line(&lines[i])) {
                Some(i) => lines[i] = format!("Message={single}"),
                None => lines.insert(start + 1, format!("Message={single}")),
            }
            lines.join(eol)
        }
    }
}

/// `ServerDescription="((?:[^"\\]|\\.)*)"`: every place the text starts such a value, with the first one that closes.
fn palworld_span(text: &str) -> Option<Span> {
    const KEY: &str = "ServerDescription=\"";
    let mut from = 0;
    while let Some(found) = text[from..].find(KEY) {
        let value_start = from + found + KEY.len();
        let mut chars = text[value_start..].char_indices();
        let mut value_len = None;
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    value_len = Some(i);
                    break;
                }
                '\\' => match chars.next() {
                    Some((_, '\n' | '\r')) | None => break,
                    Some(_) => {}
                },
                _ => {}
            }
        }
        if let Some(len) = value_len {
            let value_end = value_start + len;
            return Some(Span {
                start: from + found,
                end: value_end + 1,
                value_start,
                value_end,
            });
        }
        from = value_start;
    }
    None
}

fn palworld_get(text: &str) -> String {
    palworld_span(text)
        .map(|s| text[s.value_start..s.value_end].replace("\\\"", "\""))
        .unwrap_or_default()
}

fn palworld_set(text: &str, value: &str) -> String {
    // Node replaces the first such value only, and only when the text has the key at all.
    let v = newlines_to_spaces(value).replace('"', "\\\"");
    match palworld_span(text) {
        Some(s) => format!(
            "{}ServerDescription=\"{v}\"{}",
            &text[..s.start],
            &text[s.end..]
        ),
        None => text.to_string(),
    }
}

/// `<property\s+name="ServerDescription"\s+value="([^"]*)"`, case-insensitive. The lowercase copy keeps the same offsets.
fn sevendays_span(text: &str) -> Option<Span> {
    let lower = text.to_ascii_lowercase();
    let is_space = |c: char| c.is_ascii_whitespace();
    let mut from = 0;
    while let Some(found) = lower[from..].find("<property") {
        let start = from + found;
        let after_tag = &lower[start + "<property".len()..];
        let after_ws = after_tag.trim_start_matches(is_space);
        if after_ws.len() < after_tag.len() {
            if let Some(after_name) = after_ws.strip_prefix("name=\"serverdescription\"") {
                let after_ws2 = after_name.trim_start_matches(is_space);
                if after_ws2.len() < after_name.len() {
                    if let Some(after_value) = after_ws2.strip_prefix("value=\"") {
                        let value_start = lower.len() - after_value.len();
                        if let Some(close) = after_value.find('"') {
                            return Some(Span {
                                start,
                                end: value_start + close + 1,
                                value_start,
                                value_end: value_start + close,
                            });
                        }
                    }
                }
            }
        }
        from = start + "<property".len();
    }
    None
}

fn sevendays_get(text: &str) -> String {
    sevendays_span(text)
        .map(|s| {
            text[s.value_start..s.value_end]
                .replace("&quot;", "\"")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&")
        })
        .unwrap_or_default()
}

fn sevendays_set(text: &str, value: &str) -> String {
    let v = newlines_to_spaces(value)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    if let Some(s) = sevendays_span(text) {
        return format!("{}{v}{}", &text[..s.value_start], &text[s.value_end..]);
    }
    let eol = eol_of(text);
    let line =
        format!("\t<property name=\"ServerDescription\" value=\"{v}\"/>{eol}</ServerSettings>");
    match text.to_ascii_lowercase().find("</serversettings>") {
        Some(at) => format!(
            "{}{line}{}",
            &text[..at],
            &text[at + "</ServerSettings>".len()..]
        ),
        None => text.to_string(),
    }
}

impl Game {
    fn label(self) -> &'static str {
        match self {
            Game::Minecraft => "Message of the day (shown in the server list)",
            Game::Ark => "Message of the day (shown when players join)",
            Game::Palworld | Game::SevenDays => "Server description (shown in the server list)",
        }
    }

    /// The settings file, or None when the panel does not know it (Node's `!file`: an empty path counts as unknown).
    fn file(self, server: &Value) -> Option<String> {
        // Node's `workingDir || installDir`.
        let base = non_empty(server, "workingDir").or_else(|| non_empty(server, "installDir"));
        let joined = |file: &str| {
            base.as_ref()
                .map(|dir| Path::new(dir).join(file).to_string_lossy().into_owned())
        };
        match self {
            Game::Minecraft => joined("server.properties"),
            Game::Ark => server
                .pointer("/configPaths/GameUserSettings.ini")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            Game::Palworld => non_empty(server, "configPath"),
            // Node's `configPath ?? join(...)`: only a missing or null value falls back to the default file.
            Game::SevenDays => match server.get("configPath") {
                Some(Value::String(text)) => (!text.is_empty()).then(|| text.clone()),
                Some(Value::Null) | None => joined("serverconfig.xml"),
                Some(_) => None,
            },
        }
    }

    /// The message as the file's text holds it.
    fn get(self, text: &str) -> String {
        match self {
            Game::Minecraft => minecraft_get(text),
            Game::Ark => ark_get(text),
            Game::Palworld => palworld_get(text),
            Game::SevenDays => sevendays_get(text),
        }
    }

    /// The file's text with the message changed.
    fn set(self, text: &str, value: &str) -> String {
        match self {
            Game::Minecraft => minecraft_set(text, value),
            Game::Ark => ark_set(text, value),
            Game::Palworld => palworld_set(text, value),
            Game::SevenDays => sevendays_set(text, value),
        }
    }
}

/// Node's `readMotd` as a JSON object, without the running flag.
fn read_motd(server: &Value, roots: &[String]) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(game) = game_of(server) else {
        out.insert("supported".into(), json!(false));
        return out;
    };
    out.insert("supported".into(), json!(true));
    out.insert("label".into(), json!(game.label()));
    let Some(file) = game.file(server) else {
        out.insert("value".into(), json!(""));
        out.insert("available".into(), json!(false));
        out.insert("reason".into(), json!(NOT_KNOWN));
        return out;
    };
    match read_managed(&file, roots) {
        Ok(text) => {
            out.insert("value".into(), json!(game.get(&text)));
            out.insert("available".into(), json!(true));
        }
        Err(_) => {
            out.insert("value".into(), json!(""));
            out.insert("available".into(), json!(false));
            out.insert("reason".into(), json!(NOT_STARTED));
        }
    }
    out
}

async fn roots_of(host: &PanelHost) -> Vec<String> {
    allowed_roots(
        &host.content.servers.all().await,
        &host.ops.config.document(),
    )
}

/// `GET /api/server/:serverName/motd`.
pub async fn show(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let roots = roots_of(&host).await;
    let mut out = read_motd(&server, &roots);
    out.insert("running".into(), json!(is_running(&host, &server).await));
    json_response(200, &Value::Object(out))
}

/// `PUT /api/server/:serverName/motd`: Node's `writeMotd`, then the new reading.
pub async fn update(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(game) = game_of(&server) else {
        return error_response(
            400,
            "This game has no message of the day the panel can change.",
            Some("unsupported"),
        );
    };
    let value = json_body(&body).get("value").cloned();
    let text = match value.as_ref().and_then(Value::as_str) {
        Some(text) if text.encode_utf16().count() <= MAX_UNITS => text.to_string(),
        _ => {
            return error_response(
                400,
                "The message must be text of 500 characters or fewer.",
                Some("bad_value"),
            )
        }
    };
    if !fully_stopped(&host, &server).await {
        return error_response(
            409,
            "Stop the server first: a running game writes its settings back when it stops and would undo this.",
            Some("server_running"),
        );
    }
    let Some(file) = game.file(&server) else {
        return error_response(400, NOT_KNOWN, Some("no_file"));
    };
    let roots = roots_of(&host).await;
    let current = match read_managed(&file, &roots) {
        Ok(current) => current,
        Err(_) => return error_response(400, NOT_STARTED, Some("no_file")),
    };
    let next = game.set(&current, &text);
    if next == current && game.get(&current) != text {
        return error_response(
            400,
            "That setting wasn't found in the file, so nothing was changed.",
            Some("not_found"),
        );
    }
    if let Err(err) = write_managed(&host, &file, &next, "message of the day", &roots).await {
        return file_error_response(err, "the settings file");
    }
    let server_name = name_of(&server);
    let activity = Activity::new(
        host.state
            .dirs
            .data_dir
            .join("state")
            .join("activity.jsonl"),
        Some(activity_listener(host.process.clone())),
    );
    activity.log(ActivityEvent {
        kind: "motd.changed".to_string(),
        server: Some(server_name.clone()),
        level: Default::default(),
        message: format!("Changed {server_name}'s message of the day."),
        data: None,
    });
    let roots = roots_of(&host).await;
    json_response(200, &Value::Object(read_motd(&server, &roots)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn minecraft_reads_and_writes_only_its_line() {
        let text = "server-port=25565\r\nmotd=Old \\u00e9 text\r\nmax-players=20\r\n";
        assert_eq!(minecraft_get(text), "Old \u{e9} text");
        let next = minecraft_set(text, "Hi\nthere \u{e9}");
        assert_eq!(
            next,
            "server-port=25565\r\nmotd=Hi\\nthere \\u00e9\r\nmax-players=20\r\n"
        );
        assert_eq!(minecraft_get(&next), "Hi\nthere \u{e9}");
    }

    #[test]
    fn minecraft_adds_the_line_when_missing() {
        assert_eq!(minecraft_set("a=1\n", "x"), "a=1\nmotd=x\n");
        assert_eq!(minecraft_set("a=1", "x"), "a=1\nmotd=x\n");
    }

    #[test]
    fn ark_writes_into_its_section_or_adds_one() {
        let added = ark_set("[ServerSettings]\nA=1\n", "Welcome");
        assert_eq!(
            added,
            "[ServerSettings]\nA=1\n\n[MessageOfTheDay]\nMessage=Welcome\nDuration=20\n"
        );
        assert_eq!(ark_get(&added), "Welcome");
        let changed = ark_set(&added, "Bye");
        assert_eq!(ark_get(&changed), "Bye");
        assert_eq!(changed.matches("Message=").count(), 1);
    }

    #[test]
    fn palworld_keeps_the_rest_of_the_file() {
        let text = "OptionSettings=(ServerDescription=\"old \\\"quoted\\\"\",Port=8211)";
        assert_eq!(palworld_get(text), "old \"quoted\"");
        let next = palworld_set(text, "new");
        assert_eq!(next, "OptionSettings=(ServerDescription=\"new\",Port=8211)");
        assert_eq!(palworld_set("Port=1", "x"), "Port=1");
    }

    #[test]
    fn sevendays_escapes_and_inserts() {
        let text = "<ServerSettings>\n</ServerSettings>";
        let added = sevendays_set(text, "A & <B>");
        assert_eq!(
            added,
            "<ServerSettings>\n\t<property name=\"ServerDescription\" value=\"A &amp; &lt;B&gt;\"/>\n</ServerSettings>"
        );
        assert_eq!(sevendays_get(&added), "A & <B>");
        let changed = sevendays_set(&added, "x");
        assert_eq!(sevendays_get(&changed), "x");
    }
}
