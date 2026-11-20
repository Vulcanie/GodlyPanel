//! The activity log's reads (Node's `recentActivity`, `allActivity`, `searchActivity` and `formatActivity` in `activityLog.js`): the
//! newest page for the Activity list, the whole log for search and export. The writers are `crate::audit` and the daemon's
//! `gp_process::activity`; both append to `state/activity.jsonl` and move it to `.1` past 2 MB.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{json, Map, Value};

use crate::routes::{js_string, truthy};

/// The newest page is read from the last megabyte of the log and the last half megabyte of the rotated one.
const TAIL_BYTES: u64 = 1024 * 1024;
const OLD_TAIL_BYTES: u64 = 512 * 1024;

/// A search, as the route reads it. Numbers are `Number(query value)`, so NaN when absent: the defaults apply, as Node's `||` does.
pub struct Search<'a> {
    pub text: &'a str,
    pub types: Option<&'a [String]>,
    pub levels: Option<&'a [String]>,
    pub server: Option<&'a str>,
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
    pub ascending: bool,
    pub limit: f64,
    pub offset: f64,
}

/// The log file under a data folder.
pub struct Log {
    path: PathBuf,
}

impl Log {
    pub fn new(data_dir: &Path) -> Log {
        Log {
            path: data_dir.join("state").join("activity.jsonl"),
        }
    }

    fn rotated(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(".1");
        PathBuf::from(name)
    }

    /// Newest first, the last `limit` (1 to 500) events the caller may see. `server` limits to one server; `types` to event-type
    /// prefixes. `can_see` leaves out the servers the caller may not look at, before the limit applies.
    pub fn recent(
        &self,
        server: Option<&str>,
        types: Option<&[String]>,
        limit: f64,
        can_see: &dyn Fn(&str) -> bool,
    ) -> Vec<Value> {
        let text = format!(
            "{}\n{}",
            read_tail(&self.path, TAIL_BYTES),
            read_tail(&self.rotated(), OLD_TAIL_BYTES)
        );
        let mut events = parse_lines(&text);
        events.sort_by_key(|a| std::cmp::Reverse(text_of(a, "t")));
        let keep = clamp(limit, 1.0, 500.0);
        events
            .into_iter()
            .filter(|e| server.is_none_or(|s| server_of(e) == Some(s)))
            .filter(|e| types.is_none_or(|ts| has_type(e, ts)))
            .filter(|e| server_of(e).is_none_or(can_see))
            .take(keep)
            .collect()
    }

    /// Everything the log still holds (both files), oldest first, filtered by time, server and kind. For export.
    pub fn all(
        &self,
        from: Option<&str>,
        to: Option<&str>,
        types: Option<&[String]>,
        server: Option<&str>,
    ) -> Vec<Value> {
        // A time that does not read gives NaN in Node, which excludes nothing; the open ends stand in for that.
        let start = from.and_then(parse_time).unwrap_or(f64::NEG_INFINITY);
        let end = to.and_then(parse_time).unwrap_or(f64::INFINITY);
        let text = format!("{}\n{}", read_all(&self.rotated()), read_all(&self.path));
        let mut events: Vec<Value> = parse_lines(&text)
            .into_iter()
            .filter(|e| {
                if let Some(ms) = parse_time(&text_of(e, "t")) {
                    if ms < start || ms > end {
                        return false;
                    }
                }
                server.is_none_or(|s| server_of(e) == Some(s))
                    && types.is_none_or(|ts| has_type(e, ts))
            })
            .collect();
        events.sort_by_key(|a| text_of(a, "t"));
        events
    }

    /// Search the whole log, a page at a time, with the servers and kinds it holds for the filter menus (Node's `searchActivity`).
    /// `can_see` leaves out the servers the caller may not look at; events about no server always stay.
    pub fn search(&self, query: &Search<'_>, can_see: &dyn Fn(&str) -> bool) -> Value {
        let visible: Vec<Value> = self
            .all(query.from, query.to, None, None)
            .into_iter()
            .filter(|e| server_of(e).is_none_or(can_see))
            .collect();

        let mut servers: Vec<String> = Vec::new();
        for name in visible.iter().filter_map(server_of) {
            if !servers.iter().any(|s| s == name) {
                servers.push(name.to_string());
            }
        }
        servers.sort_by(|a, b| {
            a.to_lowercase()
                .cmp(&b.to_lowercase())
                .then_with(|| b.cmp(a))
        });

        let mut kinds = Map::new();
        for e in &visible {
            let kind = text_of(e, "type");
            let count = kinds.get(&kind).and_then(Value::as_u64).unwrap_or(0);
            kinds.insert(kind, json!(count + 1));
        }

        let needle = query.text.trim().to_lowercase();
        let mut matches: Vec<Value> = visible
            .into_iter()
            .filter(|e| {
                query.server.is_none_or(|s| server_of(e) == Some(s))
                    && query.types.is_none_or(|ts| has_type(e, ts))
                    && query
                        .levels
                        .is_none_or(|ls| ls.iter().any(|l| *l == text_of(e, "level")))
                    && (needle.is_empty() || haystack(e).contains(&needle))
            })
            .collect();
        if !query.ascending {
            matches.reverse();
        }

        let total = matches.len();
        let skip = index(or_default(query.offset, 0.0).max(0.0));
        let take = clamp(or_default(query.limit, 150.0), 1.0, 500.0);
        let events: Vec<Value> = matches.into_iter().skip(skip).take(take).collect();
        json!({ "total": total, "events": events, "servers": servers, "types": kinds })
    }
}

/// Events as a CSV file (with a header row) or as JSON Lines, one event per line.
pub fn format(events: &[Value], jsonl: bool) -> String {
    if jsonl {
        let mut text = events
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        if !events.is_empty() {
            text.push('\n');
        }
        return text;
    }
    let mut rows: Vec<Vec<String>> =
        vec![["time", "level", "type", "server", "message", "details"]
            .iter()
            .map(|c| (*c).to_string())
            .collect()];
    for e in events {
        rows.push(vec![
            text_of(e, "t"),
            text_of(e, "level"),
            text_of(e, "type"),
            server_of(e).unwrap_or("").to_string(),
            text_of(e, "message"),
            data_text(e),
        ]);
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|c| csv_cell(c))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    format!("{}\r\n", lines.join("\r\n"))
}

/// A cell that starts like a formula is written with a quote in front, and a cell with a comma, quote or line break is quoted.
fn csv_cell(value: &str) -> String {
    let mut text = value.to_string();
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        text.insert(0, '\'');
    }
    if text.contains(['"', ',', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

/// The millisecond time of a date text, as `Date.parse` reads ISO text: with a zone, or local without one; a date alone is UTC.
pub fn parse_time(text: &str) -> Option<f64> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(t.timestamp_millis() as f64);
    }
    if let Ok(n) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f") {
        return Local
            .from_local_datetime(&n)
            .earliest()
            .map(|t| t.timestamp_millis() as f64);
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|n| Utc.from_utc_datetime(&n).timestamp_millis() as f64)
}

/// A date from a query value, kept only when it reads as a date (Node's `date()` helper in the route).
pub fn valid_date(value: Option<&str>) -> Option<&str> {
    value.filter(|v| !v.is_empty() && parse_time(v).is_some())
}

fn read_all(path: &Path) -> String {
    std::fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// The last `bytes` of a file. A read that starts mid-line drops that partial line.
fn read_tail(path: &Path, bytes: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    let length = size.min(bytes);
    if file.seek(SeekFrom::Start(size - length)).is_err() {
        return String::new();
    }
    let mut buffer = vec![0u8; usize::try_from(length).unwrap_or(0)];
    if file.read_exact(&mut buffer).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buffer).into_owned();
    if size > length {
        match text.find('\n') {
            Some(at) => text[at + 1..].to_string(),
            None => text,
        }
    } else {
        text
    }
}

/// The objects in a set of JSON lines; a line that does not parse is skipped.
fn parse_lines(text: &str) -> Vec<Value> {
    text.split('\n')
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(Value::is_object)
        .collect()
}

fn text_of(event: &Value, key: &str) -> String {
    js_string(event.get(key))
}

/// The server an event is about, when it is about one.
fn server_of(event: &Value) -> Option<&str> {
    event
        .get("server")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn has_type(event: &Value, prefixes: &[String]) -> bool {
    let kind = text_of(event, "type");
    prefixes.iter().any(|p| kind.starts_with(p.as_str()))
}

/// The details of an event as JSON text, or nothing when it has none.
fn data_text(event: &Value) -> String {
    match event.get("data") {
        Some(data) if truthy(Some(data)) => data.to_string(),
        _ => String::new(),
    }
}

fn haystack(event: &Value) -> String {
    format!(
        "{} {} {} {}",
        text_of(event, "message"),
        text_of(event, "type"),
        server_of(event).unwrap_or(""),
        data_text(event)
    )
    .to_lowercase()
}

/// Node's `Math.min(Math.max(low, value), high)`, truncated to a whole count.
fn clamp(value: f64, low: f64, high: f64) -> usize {
    index(value.max(low).min(high))
}

/// `value || fallback` for a number: NaN and zero take the fallback.
pub fn or_default(value: f64, fallback: f64) -> f64 {
    if value.is_nan() || value == 0.0 {
        fallback
    } else {
        value
    }
}

fn index(value: f64) -> usize {
    if value.is_nan() {
        0
    } else {
        value.trunc() as usize
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn write(dir: &Path, lines: &[Value]) -> Log {
        let log = Log::new(dir);
        std::fs::create_dir_all(dir.join("state")).unwrap();
        let text: String = lines.iter().map(|e| format!("{e}\n")).collect();
        std::fs::write(&log.path, text).unwrap();
        log
    }

    fn event(t: &str, kind: &str, server: Option<&str>, message: &str) -> Value {
        json!({ "t": t, "type": kind, "server": server, "level": "info", "message": message })
    }

    fn always(_: &str) -> bool {
        true
    }

    fn query(text: &str, ascending: bool) -> Search<'_> {
        Search {
            text,
            types: None,
            levels: None,
            server: None,
            from: None,
            to: None,
            ascending,
            limit: f64::NAN,
            offset: f64::NAN,
        }
    }

    #[test]
    fn the_newest_page_is_newest_first_and_limited() {
        let dir = tempfile::tempdir().unwrap();
        let log = write(
            dir.path(),
            &[
                event("2026-01-01T00:00:01.000Z", "a.one", None, "first"),
                event("2026-01-01T00:00:03.000Z", "a.three", None, "third"),
                event("2026-01-01T00:00:02.000Z", "a.two", None, "second"),
            ],
        );
        let page = log.recent(None, None, 2.0, &always);
        let messages: Vec<&str> = page.iter().filter_map(|e| e["message"].as_str()).collect();
        assert_eq!(messages, ["third", "second"]);
        assert_eq!(
            log.recent(None, None, 0.5, &always).len(),
            1,
            "at least one"
        );
    }

    #[test]
    fn the_newest_page_leaves_out_servers_the_caller_may_not_see() {
        let dir = tempfile::tempdir().unwrap();
        let log = write(
            dir.path(),
            &[
                event("2026-01-01T00:00:01.000Z", "server.x", Some("A"), "a"),
                event("2026-01-01T00:00:02.000Z", "server.x", Some("B"), "b"),
                event("2026-01-01T00:00:03.000Z", "panel.x", None, "none"),
            ],
        );
        let only_a = |name: &str| name == "A";
        let page = log.recent(None, None, 100.0, &only_a);
        assert_eq!(page.len(), 2);
        assert!(page
            .iter()
            .all(|e| e["server"].is_null() || e["server"] == "A"));
    }

    #[test]
    fn a_search_filters_orders_and_counts_like_node() {
        let dir = tempfile::tempdir().unwrap();
        let log = write(
            dir.path(),
            &[
                event(
                    "2026-01-01T00:00:01.000Z",
                    "backup.completed",
                    Some("Alpha"),
                    "Backup of Alpha finished.",
                ),
                event(
                    "2026-01-01T00:00:02.000Z",
                    "backup.failed",
                    Some("Beta"),
                    "Disk is full.",
                ),
                event(
                    "2026-01-01T00:00:03.000Z",
                    "auth.failed",
                    None,
                    "A sign-in failed.",
                ),
            ],
        );
        let all = log.search(&query("", false), &always);
        assert_eq!(all["total"], 3);
        assert_eq!(all["events"][0]["message"], "A sign-in failed.");
        assert_eq!(all["servers"], json!(["Alpha", "Beta"]));
        assert_eq!(all["types"]["backup.failed"], 1);

        let asc = log.search(&query("", true), &always);
        assert_eq!(asc["events"][0]["message"], "Backup of Alpha finished.");

        let found = log.search(&query("DISK is", false), &always);
        assert_eq!(found["total"], 1, "case does not matter");

        let kinds = ["backup.".to_string()];
        let filtered = Search {
            types: Some(&kinds[..]),
            ..query("", false)
        };
        assert_eq!(log.search(&filtered, &always)["total"], 2);

        let none: [String; 0] = [];
        let nothing = Search {
            types: Some(&none[..]),
            ..query("", false)
        };
        assert_eq!(
            log.search(&nothing, &always)["total"],
            0,
            "an empty kind list matches nothing"
        );
    }

    #[test]
    fn a_search_pages_and_says_how_many_there_are() {
        let dir = tempfile::tempdir().unwrap();
        let lines: Vec<Value> = (0..5)
            .map(|i| {
                event(
                    &format!("2026-01-01T00:00:0{i}.000Z"),
                    "a.b",
                    None,
                    &format!("m{i}"),
                )
            })
            .collect();
        let log = write(dir.path(), &lines);
        let page = Search {
            text: "",
            types: None,
            levels: None,
            server: None,
            from: None,
            to: None,
            ascending: true,
            limit: 2.0,
            offset: 3.0,
        };
        let result = log.search(&page, &always);
        assert_eq!(result["total"], 5);
        let got: Vec<&str> = result["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["message"].as_str())
            .collect();
        assert_eq!(got, ["m3", "m4"]);
    }

    #[test]
    fn an_export_is_csv_with_a_header_and_quoted_cells() {
        let events = vec![json!({
            "t": "2026-01-01T00:00:00.000Z", "type": "x.y", "server": null, "level": "info",
            "message": "=cmd, \"quoted\"", "data": { "k": 1 }
        })];
        let text = format(&events, false);
        assert_eq!(
            text,
            "time,level,type,server,message,details\r\n2026-01-01T00:00:00.000Z,info,x.y,,\"'=cmd, \"\"quoted\"\"\",\"{\"\"k\"\":1}\"\r\n"
        );
        assert_eq!(
            format(&[], false),
            "time,level,type,server,message,details\r\n"
        );
    }

    #[test]
    fn an_export_as_json_lines_ends_with_a_newline_only_when_there_is_one() {
        let events =
            vec![json!({"t": "x", "type": "a", "server": null, "level": "info", "message": "m"})];
        assert_eq!(
            format(&events, true),
            "{\"t\":\"x\",\"type\":\"a\",\"server\":null,\"level\":\"info\",\"message\":\"m\"}\n"
        );
        assert_eq!(format(&[], true), "");
    }

    #[test]
    fn dates_read_as_javascript_reads_them() {
        assert_eq!(parse_time("1970-01-01T00:00:01.000Z"), Some(1000.0));
        assert_eq!(parse_time("1970-01-02"), Some(86_400_000.0));
        assert_eq!(parse_time("not a date"), None);
        assert_eq!(valid_date(Some("")), None);
        assert_eq!(valid_date(Some("1970-01-01")), Some("1970-01-01"));
    }

    #[test]
    fn a_number_that_is_missing_or_zero_takes_the_fallback() {
        assert_eq!(or_default(f64::NAN, 100.0), 100.0);
        assert_eq!(or_default(0.0, 100.0), 100.0);
        assert_eq!(or_default(7.0, 100.0), 7.0);
        assert_eq!(clamp(900.0, 1.0, 500.0), 500);
        assert_eq!(clamp(-3.0, 1.0, 500.0), 1);
    }

    #[test]
    fn a_tail_read_drops_the_partial_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.txt");
        std::fs::write(&path, "abcdef\nghi\n").unwrap();
        assert_eq!(read_tail(&path, 6), "ghi\n");
        assert_eq!(read_tail(&path, 100), "abcdef\nghi\n");
        assert_eq!(read_tail(&dir.path().join("missing"), 6), "");
    }
}
