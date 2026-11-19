//! The schedule model: task shape, validation and due times. A port of
//! `src/server/services/schedule.js`. Times are the PC's local time, so every
//! calculation that depends on the clock goes through a [`Zone`].

use chrono::{
    DateTime, Datelike, Days, Local, LocalResult, NaiveDate, NaiveDateTime, SecondsFormat,
    TimeDelta, TimeZone, Utc,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Error;

/// Node's `KINDS`, in Node's order, as the 400 message lists them.
const KIND_NAMES: &str = "backup, restart, update, command, announce";
const MIN_INTERVAL_MINUTES: i64 = 5;
const MAX_INTERVAL_MINUTES: i64 = 60 * 24 * 30;
const MAX_SERVERS: usize = 50;
const MAX_NAME_UNITS: usize = 80;
const MAX_COMMAND_UNITS: usize = 500;
const MAX_MESSAGES: usize = 30;
const MAX_MESSAGE_UNITS: usize = 200;
const DEFAULT_WARN_MINUTES: [u32; 3] = [10, 5, 1];

/// What a task does.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Backup,
    Restart,
    Update,
    Command,
    Announce,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Kind> {
        match text {
            "backup" => Some(Kind::Backup),
            "restart" => Some(Kind::Restart),
            "update" => Some(Kind::Update),
            "command" => Some(Kind::Command),
            "announce" => Some(Kind::Announce),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Backup => "backup",
            Kind::Restart => "restart",
            Kind::Update => "update",
            Kind::Command => "command",
            Kind::Announce => "announce",
        }
    }
}

/// When a task is due. Stored as Node writes it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum When {
    /// `days` is `None` for any day, else sorted unique numbers 0 (Sunday) to 6.
    Daily { time: String, days: Option<Vec<u8>> },
    Interval {
        #[serde(rename = "everyMinutes")]
        every_minutes: u32,
    },
    /// An ISO timestamp in UTC.
    Once { at: String },
}

/// Per-kind settings. Only the fields the kind uses are written.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warn_minutes: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<String>>,
}

/// A stored task. Unknown keys are kept, so a newer file survives a save.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub servers: Vec<String>,
    pub when: When,
    pub options: Options,
    #[serde(default)]
    pub enabled: bool,
    pub created_at: String,
    #[serde(default)]
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub last_status: Option<String>,
    #[serde(default)]
    pub last_message: Option<String>,
    /// The announce rotation index, set by the runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_message: Option<u32>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A task after validation: what the UI sends, cleaned. Field order is Node's.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Clean {
    pub kind: Kind,
    pub name: String,
    pub servers: Vec<String>,
    pub when: When,
    pub options: Options,
    pub enabled: bool,
}

impl Task {
    /// A new task from a validated input, as `addTask` builds it.
    pub fn from_clean(id: String, clean: Clean, created_at: String) -> Task {
        Task {
            id,
            kind: clean.kind,
            name: clean.name,
            servers: clean.servers,
            when: clean.when,
            options: clean.options,
            enabled: clean.enabled,
            created_at,
            last_run_at: None,
            last_status: None,
            last_message: None,
            next_message: None,
            extra: Map::new(),
        }
    }
}

/// Where a local time lands on the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalResolution {
    /// The time exists once.
    Exists(i64),
    /// The time is skipped (clocks went forward). Holds the first valid instant after it.
    Gap(i64),
    /// The time happens twice (clocks went back). Holds the first occurrence.
    Ambiguous(i64),
}

impl LocalResolution {
    /// The instant to use: the gap's next valid instant, or the first occurrence.
    pub fn ms(self) -> i64 {
        match self {
            LocalResolution::Exists(ms)
            | LocalResolution::Gap(ms)
            | LocalResolution::Ambiguous(ms) => ms,
        }
    }
}

/// Converts between epoch milliseconds and the local wall clock.
pub trait Zone: Send + Sync {
    fn local_from_ms(&self, ms: i64) -> NaiveDateTime;
    fn ms_from_local(&self, local: NaiveDateTime) -> LocalResolution;
}

/// A chrono time zone: the machine's (`Local`) or a fixed one in tests.
#[derive(Clone, Copy, Debug)]
pub struct ChronoZone<Tz>(pub Tz);

impl<Tz> Zone for ChronoZone<Tz>
where
    Tz: TimeZone + Send + Sync,
    Tz::Offset: Send + Sync,
{
    fn local_from_ms(&self, ms: i64) -> NaiveDateTime {
        DateTime::<Utc>::from_timestamp_millis(ms).map_or(NaiveDateTime::MIN, |utc| {
            utc.with_timezone(&self.0).naive_local()
        })
    }

    fn ms_from_local(&self, local: NaiveDateTime) -> LocalResolution {
        match self.0.from_local_datetime(&local) {
            LocalResult::Single(dt) => LocalResolution::Exists(dt.timestamp_millis()),
            LocalResult::Ambiguous(first, _) => {
                LocalResolution::Ambiguous(first.timestamp_millis())
            }
            LocalResult::None => {
                // Walk forward a minute at a time to the first instant that exists.
                let mut probe = local;
                for _ in 0..(24 * 60) {
                    probe += TimeDelta::minutes(1);
                    match self.0.from_local_datetime(&probe) {
                        LocalResult::Single(dt) => {
                            return LocalResolution::Gap(dt.timestamp_millis())
                        }
                        LocalResult::Ambiguous(first, _) => {
                            return LocalResolution::Gap(first.timestamp_millis())
                        }
                        LocalResult::None => {}
                    }
                }
                LocalResolution::Gap(local.and_utc().timestamp_millis())
            }
        }
    }
}

/// The machine's own time zone.
pub type SystemZone = ChronoZone<Local>;

pub fn system_zone() -> SystemZone {
    ChronoZone(Local)
}

/// What to do with an enabled task right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not due yet.
    Wait,
    /// Due, and not long overdue.
    Run,
    /// Due long ago (the panel was off): skipped, not run late.
    Skip,
}

/// `HH:MM` with a two-digit hour 00 to 23 and minute 00 to 59 (Node's `TIME`).
pub fn parse_hhmm(text: &str) -> Option<(u32, u32)> {
    let bytes = text.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    let digits = |a: u8, b: u8| -> Option<u32> {
        (a.is_ascii_digit() && b.is_ascii_digit())
            .then(|| u32::from(a - b'0') * 10 + u32::from(b - b'0'))
    };
    let hh = digits(bytes[0], bytes[1]).filter(|h| *h <= 23)?;
    let mm = digits(bytes[3], bytes[4]).filter(|m| *m <= 59)?;
    Some((hh, mm))
}

/// The first local `HH:MM` strictly after `after_ms`, on one of `days` (0 = Sunday),
/// or on any day when `days` is `None`. Searches today plus eight days.
///
/// A time that does not exist on its day (clocks went forward) runs at the first
/// valid instant after it. An ambiguous time (clocks went back) resolves to its
/// first occurrence.
pub fn next_daily(time: &str, days: Option<&[u8]>, after_ms: i64, zone: &dyn Zone) -> Option<i64> {
    let (hh, mm) = parse_hhmm(time)?;
    let today = zone.local_from_ms(after_ms).date();
    for offset in 0..=8u64 {
        let date = today.checked_add_days(Days::new(offset))?;
        let local = date.and_hms_opt(hh, mm, 0)?;
        let ms = zone.ms_from_local(local).ms();
        if ms <= after_ms {
            continue;
        }
        if let Some(days) = days {
            let weekday = zone.local_from_ms(ms).weekday().num_days_from_sunday();
            if !days.contains(&(weekday as u8)) {
                continue;
            }
        }
        return Some(ms);
    }
    None
}

/// Epoch milliseconds of an ISO timestamp, or `None` if it does not parse.
pub fn parse_iso_ms(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Parses a timestamp the way `Date.parse` does for the forms this panel writes:
/// RFC 3339, a local date-time without an offset, or a bare date (UTC).
pub fn parse_js_date(text: &str, zone: &dyn Zone) -> Option<i64> {
    if let Some(ms) = parse_iso_ms(text) {
        return Some(ms);
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(local) = NaiveDateTime::parse_from_str(text, format) {
            return Some(zone.ms_from_local(local).ms());
        }
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
}

/// An ISO timestamp with milliseconds and a `Z`, as `Date.toISOString` writes it.
pub fn iso_from_ms(ms: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// When this task is next due, as epoch ms, counted from the later of when it was
/// made and when it last ran. `None` means never again.
///
/// The value is a float on purpose: a stored time that does not parse is `NaN` and
/// compares as it does in Node, so the task runs at once.
pub fn due_at(task: &Task, zone: &dyn Zone) -> Option<f64> {
    let created = parse_iso_ms(&task.created_at).map_or(0.0, |ms| ms as f64);
    let base = match task.last_run_at.as_deref() {
        None | Some("") => created,
        Some(last) => match parse_iso_ms(last) {
            Some(ms) => created.max(ms as f64),
            None => f64::NAN,
        },
    };
    match &task.when {
        When::Daily { time, days } => {
            if base.is_nan() {
                // Node's date maths gives NaN on any day, so only "any day" has an answer.
                return days.is_none().then_some(f64::NAN);
            }
            next_daily(time, days.as_deref(), base as i64, zone).map(|ms| ms as f64)
        }
        When::Interval { every_minutes } => Some(base + f64::from(*every_minutes) * 60_000.0),
        When::Once { at } => {
            if task.last_run_at.as_deref().is_some_and(|s| !s.is_empty()) {
                None
            } else {
                Some(parse_iso_ms(at).map_or(f64::NAN, |ms| ms as f64))
            }
        }
    }
}

/// What to do with an enabled task at `now`: run when due, skip when it was due
/// more than `catch_up_ms` ago, otherwise wait.
pub fn decide(task: &Task, now: i64, catch_up_ms: i64, zone: &dyn Zone) -> Verdict {
    let now = now as f64;
    match due_at(task, zone) {
        None => Verdict::Wait,
        Some(due) if due > now => Verdict::Wait,
        Some(due) if now - due > catch_up_ms as f64 => Verdict::Skip,
        Some(_) => Verdict::Run,
    }
}

/// Validates a task as the UI sends it. `known_servers` are the names that exist.
/// Every refusal is an [`Error::Invalid`], which the API answers with status 400.
pub fn validate_task(
    input: &Value,
    known_servers: &[String],
    zone: &dyn Zone,
) -> Result<Clean, Error> {
    if !matches!(input, Value::Object(_) | Value::Array(_)) {
        return Err(invalid("A schedule is required."));
    }

    let kind = field(input, "kind")
        .as_str()
        .and_then(Kind::parse)
        .ok_or_else(|| invalid(format!("kind must be one of {KIND_NAMES}.")))?;

    let servers_in = match field(input, "servers") {
        Value::Array(list) if !list.is_empty() => list,
        _ => return Err(invalid("Choose at least one server.")),
    };
    if servers_in.len() > MAX_SERVERS {
        return Err(invalid("That is too many servers for one schedule."));
    }
    let mut servers = Vec::with_capacity(servers_in.len());
    for item in servers_in {
        match item.as_str() {
            Some(name) if known_servers.iter().any(|known| known == name) => {
                servers.push(name.to_string())
            }
            _ => {
                return Err(invalid(format!(
                    "There is no server called \"{}\".",
                    js_string(item)
                )))
            }
        }
    }

    let when = clean_when(field(input, "when"), zone)?;

    let given = field(input, "options");
    let mut options = Options::default();
    match kind {
        Kind::Restart | Kind::Update => {
            let warn = match field(given, "warnMinutes") {
                Value::Null => DEFAULT_WARN_MINUTES.to_vec(),
                Value::Array(list) => list
                    .iter()
                    .map(|item| {
                        js_int(item)
                            .and_then(|n| u32::try_from(n).ok())
                            .filter(|n| (1..=120).contains(n))
                    })
                    .collect::<Option<Vec<u32>>>()
                    .ok_or_else(|| invalid("Warning times must be whole minutes from 1 to 120."))?,
                _ => {
                    return Err(invalid(
                        "Warning times must be whole minutes from 1 to 120.",
                    ))
                }
            };
            let mut warn = unique(warn);
            warn.sort_by(|a, b| b.cmp(a));
            options.warn_minutes = Some(warn);
        }
        Kind::Backup => {
            let mode = field(given, "mode");
            if !mode.is_null() {
                match mode.as_str() {
                    Some(text @ ("stop" | "live")) => options.mode = Some(text.to_string()),
                    _ => return Err(invalid("Backup mode must be \"stop\" or \"live\".")),
                }
            }
        }
        Kind::Command => {
            let command = js_string(field(given, "command")).trim().to_string();
            if command.is_empty() {
                return Err(invalid("Enter the command to send."));
            }
            if utf16_len(&command) > MAX_COMMAND_UNITS {
                return Err(invalid("That command is too long."));
            }
            options.command = Some(command);
        }
        Kind::Announce => {
            let messages: Vec<String> = match field(given, "messages") {
                Value::Array(list) => list
                    .iter()
                    .map(|item| js_string(item).trim().to_string())
                    .filter(|text| !text.is_empty())
                    .collect(),
                _ => Vec::new(),
            };
            if messages.is_empty() {
                return Err(invalid("Enter at least one message."));
            }
            if messages.len() > MAX_MESSAGES {
                return Err(invalid("That is too many messages for one schedule."));
            }
            if messages.iter().any(|m| utf16_len(m) > MAX_MESSAGE_UNITS) {
                return Err(invalid("Keep each message under 200 characters."));
            }
            // A line break would end the console command early and run the rest as another.
            if messages.iter().any(|m| m.contains(['\r', '\n'])) {
                return Err(invalid("A message has to be a single line."));
            }
            options.messages = Some(messages);
        }
    }

    let name = utf16_prefix(js_string(field(input, "name")).trim(), MAX_NAME_UNITS);
    Ok(Clean {
        kind,
        name,
        servers: unique(servers),
        when,
        options,
        enabled: !matches!(field(input, "enabled"), Value::Bool(false)),
    })
}

fn clean_when(when: &Value, zone: &dyn Zone) -> Result<When, Error> {
    match field(when, "type").as_str() {
        Some("daily") => {
            let time = field(when, "time")
                .as_str()
                .filter(|text| parse_hhmm(text).is_some())
                .ok_or_else(|| invalid("Time must look like 04:30."))?;
            let days = match field(when, "days") {
                Value::Null => None,
                Value::Array(list) => {
                    let mut numbers = Vec::with_capacity(list.len());
                    for item in list {
                        match js_int(item) {
                            Some(n) if (0..=6).contains(&n) => numbers.push(n as u8),
                            _ => {
                                return Err(invalid(
                                    "Days must be numbers from 0 (Sunday) to 6 (Saturday).",
                                ))
                            }
                        }
                    }
                    let mut numbers = unique(numbers);
                    numbers.sort_unstable();
                    if numbers.is_empty() {
                        return Err(invalid("Choose at least one day."));
                    }
                    (numbers.len() != 7).then_some(numbers)
                }
                _ => {
                    return Err(invalid(
                        "Days must be numbers from 0 (Sunday) to 6 (Saturday).",
                    ))
                }
            };
            Ok(When::Daily {
                time: time.to_string(),
                days,
            })
        }
        Some("interval") => {
            let every = js_int(field(when, "everyMinutes"))
                .filter(|n| (MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(n))
                .ok_or_else(|| {
                    invalid(format!(
                        "Repeat every {MIN_INTERVAL_MINUTES} minutes to 30 days."
                    ))
                })?;
            Ok(When::Interval {
                every_minutes: every as u32,
            })
        }
        Some("once") => {
            let ms = field(when, "at")
                .as_str()
                .and_then(|text| parse_js_date(text, zone))
                .ok_or_else(|| invalid("Choose a date and time."))?;
            let at = iso_from_ms(ms).ok_or_else(|| invalid("Choose a date and time."))?;
            Ok(When::Once { at })
        }
        _ => Err(invalid(
            "when.type must be \"daily\", \"interval\" or \"once\".",
        )),
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

/// Reads `input[key]` as JavaScript would: anything that is not an object gives `null`.
pub fn field<'a>(input: &'a Value, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    input.get(key).unwrap_or(&NULL)
}

/// An integer as `Number.isInteger` sees it.
pub fn js_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|f| f.is_finite() && f.fract() == 0.0)
                .map(|f| f as i64)
        }),
        _ => None,
    }
}

/// `String(value ?? "")`: what JavaScript makes of a value taken from JSON.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => match js_int(value) {
            Some(n) => n.to_string(),
            None => number.as_f64().map_or_else(String::new, |f| f.to_string()),
        },
        Value::Array(list) => list
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Length in UTF-16 code units, as JavaScript's `string.length` counts.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The first `max_units` UTF-16 code units of `text`, as `string.slice(0, max)`.
/// A character that would be cut in half is left out.
pub fn utf16_prefix(text: &str, max_units: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for ch in text.chars() {
        let width = ch.len_utf16();
        if used + width > max_units {
            break;
        }
        used += width;
        out.push(ch);
    }
    out
}

/// Drops repeats, keeping the first of each (JavaScript's `new Set`).
fn unique<T: PartialEq>(items: Vec<T>) -> Vec<T> {
    let mut out: Vec<T> = Vec::with_capacity(items.len());
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn hhmm_needs_two_digits_and_a_real_clock_time() {
        assert_eq!(parse_hhmm("04:30"), Some((4, 30)));
        assert_eq!(parse_hhmm("23:59"), Some((23, 59)));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("4:30"), None);
        assert_eq!(parse_hhmm("04:60"), None);
        assert_eq!(parse_hhmm("04-30"), None);
        assert_eq!(parse_hhmm("٠4:30"), None);
    }

    #[test]
    fn utf16_counts_like_javascript() {
        assert_eq!(utf16_len("a😀"), 3);
        assert_eq!(utf16_prefix("a😀b", 2), "a");
        assert_eq!(utf16_prefix("a😀b", 3), "a😀");
    }

    #[test]
    fn js_string_matches_string_coercion() {
        assert_eq!(js_string(&Value::Null), "");
        assert_eq!(js_string(&serde_json::json!(5)), "5");
        assert_eq!(js_string(&serde_json::json!(1.0)), "1");
        assert_eq!(js_string(&serde_json::json!([1, null, "x"])), "1,,x");
        assert_eq!(js_string(&serde_json::json!({})), "[object Object]");
    }
}
