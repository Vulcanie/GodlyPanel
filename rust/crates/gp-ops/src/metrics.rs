//! History of how busy the PC and each server are (Node's metrics.js).
//!
//! One point a minute (the average over that minute; players also keep their peak) and one point an
//! hour after that. Points are JSON lines in `state/metrics/`, one file per key and per kind. Minute
//! points are kept seven days and hourly points ninety, trimmed every 500 writes per key.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use crate::util::{js_round, json_number};

pub const MINUTE_MS: i64 = 60_000;
pub const HOUR_MS: i64 = 3_600_000;
const MINUTE_KEEP_MS: i64 = 7 * 24 * HOUR_MS;
const HOUR_KEEP_MS: i64 = 90 * 24 * HOUR_MS;
const TRIM_EVERY: u64 = 500;
const MAX_POINTS: f64 = 600.0;

/// The chart ranges and their spans in milliseconds.
pub const RANGES: [(&str, i64); 6] = [
    ("1h", HOUR_MS),
    ("6h", 6 * HOUR_MS),
    ("24h", 24 * HOUR_MS),
    ("7d", 7 * 24 * HOUR_MS),
    ("30d", 30 * 24 * HOUR_MS),
    ("90d", 90 * 24 * HOUR_MS),
];

/// The span of a range. An unknown range is 24 hours.
pub fn range_span(range: &str) -> i64 {
    RANGES
        .iter()
        .find(|(name, _)| *name == range)
        .map_or(24 * HOUR_MS, |(_, ms)| *ms)
}

/// File name for a key: runs of characters other than letters, digits, `.`, `_` and `-` become one `_`,
/// then `-` and the first 8 hex digits of the key's UTF-8 bytes, then `.hourly` when hourly, then `.jsonl`.
pub fn file_name(key: &str, hourly: bool) -> String {
    let mut name = String::new();
    let mut in_run = false;
    for c in key.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            name.push(c);
            in_run = false;
        } else if !in_run {
            name.push('_');
            in_run = true;
        }
    }
    let hex: String = key
        .as_bytes()
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect();
    let suffix = if hourly { ".hourly" } else { "" };
    format!("{name}-{hex}{suffix}.jsonl")
}

#[derive(Debug, Clone)]
struct Field {
    name: String,
    count: u64,
    sum: f64,
    max: f64,
}

/// The readings taken during one minute (or hour) for one key. Each field has its own count, so a
/// reading that could not be taken is left out of the average.
#[derive(Debug, Clone)]
struct Acc {
    slot: i64,
    fields: Vec<Field>,
}

impl Acc {
    fn new(slot: i64) -> Self {
        Self {
            slot,
            fields: Vec::new(),
        }
    }

    fn add(&mut self, values: &[(&str, f64)]) {
        for (name, value) in values {
            if !value.is_finite() {
                continue;
            }
            let index = match self.fields.iter().position(|f| f.name == *name) {
                Some(index) => index,
                None => {
                    self.fields.push(Field {
                        name: (*name).to_string(),
                        count: 0,
                        sum: 0.0,
                        max: f64::NEG_INFINITY,
                    });
                    self.fields.len() - 1
                }
            };
            let field = &mut self.fields[index];
            field.count += 1;
            field.sum += value;
            field.max = field.max.max(*value);
        }
    }

    /// The point for this slot: averages to one decimal, and `playersMax` when players were seen.
    fn to_point(&self, slot_ms: i64) -> Map<String, Value> {
        let mut point = Map::new();
        point.insert("t".to_string(), Value::from(self.slot * slot_ms));
        for field in &self.fields {
            let average = js_round(field.sum / field.count as f64 * 10.0) / 10.0;
            point.insert(field.name.clone(), json_number(average));
        }
        if let Some(players) = self.fields.iter().find(|f| f.name == "players") {
            point.insert("playersMax".to_string(), json_number(players.max));
        }
        point
    }
}

/// The values an hourly accumulator takes from a finished minute point: every average, with the minute's
/// peak standing in for `players`.
fn minute_values(point: &Map<String, Value>) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for (name, value) in point {
        if name == "t" || name == "playersMax" {
            continue;
        }
        if let Some(v) = value.as_f64() {
            out.push((name.clone(), v));
        }
    }
    if let Some(peak) = point.get("playersMax").and_then(Value::as_f64) {
        match out.iter_mut().find(|(n, _)| n == "players") {
            Some(entry) => entry.1 = peak,
            None => out.push(("players".to_string(), peak)),
        }
    }
    out
}

#[derive(Debug, Default)]
struct State {
    minute: HashMap<String, Acc>,
    hour: HashMap<String, Acc>,
    writes: HashMap<String, u64>,
}

/// A chart series: `{range, bucketMs, points}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Series {
    pub range: String,
    pub bucket_ms: i64,
    pub points: Vec<Value>,
}

/// The metrics store for one data folder.
pub struct Metrics {
    dir: PathBuf,
    state: Mutex<State>,
}

impl Metrics {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("state").join("metrics"),
            state: Mutex::new(State::default()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, key: &str, hourly: bool) -> PathBuf {
        self.dir.join(file_name(key, hourly))
    }

    /// Records readings for `key` (`system`, or `server:<name>`) at time `now`. A reading that is not a
    /// finite number is left out.
    pub async fn add_sample(&self, key: &str, values: &[(&str, f64)], now: i64) -> io::Result<()> {
        let slot = now.div_euclid(MINUTE_MS);
        let mut state = self.state.lock().await;
        let open_slot = state.minute.get(key).map(|a| a.slot);
        if open_slot.is_some_and(|s| s != slot) {
            if let Some(acc) = state.minute.remove(key) {
                self.flush_minute(&mut state, key, &acc, now).await?;
            }
        }
        state
            .minute
            .entry(key.to_string())
            .or_insert_with(|| Acc::new(slot))
            .add(values);
        Ok(())
    }

    async fn flush_minute(
        &self,
        state: &mut State,
        key: &str,
        acc: &Acc,
        now: i64,
    ) -> io::Result<()> {
        let point = acc.to_point(MINUTE_MS);
        self.append(&self.file(key, false), &point).await?;

        let hour_slot = acc.slot.div_euclid(MINUTE_MS_PER_HOUR);
        let mut hour = match state.hour.remove(key) {
            Some(open) if open.slot == hour_slot => open,
            Some(open) => {
                self.append(&self.file(key, true), &open.to_point(HOUR_MS))
                    .await?;
                Acc::new(hour_slot)
            }
            None => Acc::new(hour_slot),
        };
        hour.add(
            &minute_values(&point)
                .iter()
                .map(|(n, v)| (n.as_str(), *v))
                .collect::<Vec<_>>(),
        );
        state.hour.insert(key.to_string(), hour);

        let writes = {
            let count = state.writes.entry(key.to_string()).or_insert(0);
            *count += 1;
            *count
        };
        if writes % TRIM_EVERY == 0 {
            self.trim(&self.file(key, false), now - MINUTE_KEEP_MS)
                .await;
            self.trim(&self.file(key, true), now - HOUR_KEEP_MS).await;
        }
        Ok(())
    }

    async fn append(&self, file: &Path, point: &Map<String, Value>) -> io::Result<()> {
        tokio::fs::create_dir_all(&self.dir).await?;
        let mut line = serde_json::to_string(point).map_err(io::Error::other)?;
        line.push('\n');
        let mut handle = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .await?;
        handle.write_all(line.as_bytes()).await
    }

    /// Drops points older than `cutoff`, and any line that is not a point. Rewrites only when something went.
    async fn trim(&self, file: &Path, cutoff: i64) {
        let Ok(bytes) = tokio::fs::read(file).await else {
            return;
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
        let kept: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .and_then(|v| v.get("t").and_then(Value::as_f64))
                    .is_some_and(|t| t >= cutoff as f64)
            })
            .collect();
        if kept.len() != lines.len() {
            let mut out = kept.join("\n");
            out.push('\n');
            let _ = tokio::fs::write(file, out).await;
        }
    }

    /// Writes what has been collected for each key's current minute, so a reader sees it.
    pub async fn flush_all(&self, now: i64) -> io::Result<()> {
        let mut state = self.state.lock().await;
        let keys: Vec<String> = state.minute.keys().cloned().collect();
        for key in keys {
            if let Some(acc) = state.minute.remove(&key) {
                self.flush_minute(&mut state, &key, &acc, now).await?;
            }
        }
        Ok(())
    }

    /// Removes a key's history and anything still collected for it (a server was deleted).
    pub async fn forget(&self, key: &str) {
        {
            let mut state = self.state.lock().await;
            state.minute.remove(key);
            state.hour.remove(key);
        }
        for hourly in [false, true] {
            let _ = tokio::fs::remove_file(self.file(key, hourly)).await;
        }
    }

    /// Points in a file at or after `since`. Lines that are not points are skipped.
    async fn read_points(&self, file: &Path, since: i64) -> Vec<Value> {
        let Ok(bytes) = tokio::fs::read(file).await else {
            return Vec::new();
        };
        String::from_utf8_lossy(&bytes)
            .split('\n')
            .filter(|l| !l.is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| {
                v.get("t")
                    .and_then(Value::as_f64)
                    .is_some_and(|t| t >= since as f64)
            })
            .collect()
    }

    /// A series for a chart. Ranges up to seven days come from the minute file, longer ones from the
    /// hourly file. Either is averaged down to about 600 points at most.
    pub async fn read_series(&self, key: &str, range: &str, now: i64) -> io::Result<Series> {
        self.flush_all(now).await?;
        let span = range_span(range);
        let since = now - span;
        let hourly = span > MINUTE_KEEP_MS;
        let points = self.read_points(&self.file(key, hourly), since).await;
        let step = if hourly { HOUR_MS } else { MINUTE_MS };
        let bucket = ((span as f64 / MAX_POINTS / step as f64).ceil() as i64 * step).max(step);
        let points = if bucket > step {
            bucketize(&points, bucket)
        } else {
            points
        };
        Ok(Series {
            range: range.to_string(),
            bucket_ms: bucket,
            points,
        })
    }

    /// Every minute point of a key in the last `span_ms`, unbucketed (for statistics).
    pub async fn read_minutes(&self, key: &str, span_ms: i64, now: i64) -> io::Result<Vec<Value>> {
        self.flush_all(now).await?;
        Ok(self
            .read_points(&self.file(key, false), now - span_ms)
            .await)
    }
}

const MINUTE_MS_PER_HOUR: i64 = HOUR_MS / MINUTE_MS;

#[derive(Debug, Clone)]
struct BucketField {
    name: String,
    sum: f64,
    max: f64,
}

#[derive(Debug, Default)]
struct Bucket {
    n: u64,
    fields: Vec<BucketField>,
}

/// Averages points into buckets of `bucket_ms`. `playersMax` keeps its peak. Points without a numeric
/// `t` are ignored. Pure.
pub fn bucketize(points: &[Value], bucket_ms: i64) -> Vec<Value> {
    let mut buckets: BTreeMap<i64, Bucket> = BTreeMap::new();
    for point in points {
        let Some(t) = point.get("t").and_then(Value::as_f64) else {
            continue;
        };
        let slot = (t / bucket_ms as f64).floor() as i64;
        let bucket = buckets.entry(slot).or_default();
        bucket.n += 1;
        let Some(object) = point.as_object() else {
            continue;
        };
        for (name, value) in object {
            if name == "t" {
                continue;
            }
            let Some(v) = value.as_f64() else {
                continue;
            };
            match bucket.fields.iter_mut().find(|f| f.name == *name) {
                Some(field) => {
                    field.sum += v;
                    field.max = field.max.max(v);
                }
                None => bucket.fields.push(BucketField {
                    name: name.clone(),
                    sum: v,
                    max: v,
                }),
            }
        }
    }
    buckets
        .into_iter()
        .map(|(slot, bucket)| {
            let mut point = Map::new();
            point.insert("t".to_string(), Value::from(slot * bucket_ms));
            for field in bucket.fields {
                let value = if field.name == "playersMax" {
                    field.max
                } else {
                    js_round(field.sum / bucket.n as f64 * 10.0) / 10.0
                };
                point.insert(field.name, json_number(value));
            }
            Value::Object(point)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    const MIN: i64 = MINUTE_MS;

    fn base() -> i64 {
        // Aligned to a minute, a fixed point in time.
        1_700_000_000_000_i64.div_euclid(MIN) * MIN
    }

    #[test]
    fn file_names_match_nodes_rule() {
        let name = file_name("server:Ark Island", false);
        assert!(name.starts_with("server_Ark_Island-"), "{name}");
        assert!(name.ends_with(".jsonl") && !name.contains("hourly"));
        assert_eq!(file_name("system", true), "system-73797374.hourly.jsonl");
        assert_eq!(file_name("abc", false), "abc-616263.jsonl");
    }

    #[tokio::test]
    async fn averages_inside_a_minute_and_keeps_the_peak_players() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Metrics::new(tmp.path());
        let t0 = base();
        m.add_sample(
            "server:A",
            &[("cpu", 10.0), ("ramMB", 1000.0), ("players", 2.0)],
            t0 + 1000,
        )
        .await
        .unwrap();
        m.add_sample(
            "server:A",
            &[("cpu", 30.0), ("ramMB", 2000.0), ("players", 6.0)],
            t0 + 31_000,
        )
        .await
        .unwrap();
        m.add_sample(
            "server:A",
            &[("cpu", 50.0), ("ramMB", 3000.0), ("players", 4.0)],
            t0 + MIN,
        )
        .await
        .unwrap();
        m.flush_all(t0 + MIN).await.unwrap();
        let minutes = m
            .read_minutes("server:A", 4 * HOUR_MS, t0 + MIN)
            .await
            .unwrap();
        assert_eq!(minutes.len(), 2);
        assert_eq!(
            minutes[0],
            json!({"t": t0, "cpu": 20, "ramMB": 1500, "players": 4, "playersMax": 6})
        );
        assert_eq!(minutes[1]["cpu"], json!(50));
    }

    #[tokio::test]
    async fn a_missing_reading_is_left_out_not_counted_as_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Metrics::new(tmp.path());
        let t0 = base();
        m.add_sample(
            "server:C",
            &[("cpu", 10.0), ("ramMB", 1000.0), ("players", 2.0)],
            t0 + 1000,
        )
        .await
        .unwrap();
        m.add_sample("server:C", &[("players", 4.0)], t0 + 21_000)
            .await
            .unwrap();
        m.add_sample(
            "server:C",
            &[("cpu", 30.0), ("ramMB", 3000.0), ("players", 6.0)],
            t0 + 41_000,
        )
        .await
        .unwrap();
        m.add_sample("server:C", &[("players", 3.0)], t0 + MIN + 1000)
            .await
            .unwrap();
        m.add_sample("server:C", &[("cpu", 1.0)], t0 + 2 * MIN)
            .await
            .unwrap();
        m.flush_all(t0 + 2 * MIN).await.unwrap();
        let points = m
            .read_minutes("server:C", 4 * HOUR_MS, t0 + 2 * MIN)
            .await
            .unwrap();
        assert_eq!(
            points[0],
            json!({"t": t0, "cpu": 20, "ramMB": 2000, "players": 4, "playersMax": 6}),
            "two memory readings average to 2000, not 1333"
        );
        assert!(points[1].get("ramMB").is_none());
        assert_eq!(points[1]["players"], json!(3));
    }

    #[tokio::test]
    async fn a_day_is_averaged_into_a_few_hundred_points_and_is_in_time_order() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Metrics::new(tmp.path());
        let t0 = base();
        let now = t0 + 3 * HOUR_MS;
        for minute in 2..130 {
            let value = (minute % 10) as f64;
            let players = (minute % 4) as f64;
            m.add_sample(
                "server:B",
                &[("cpu", value), ("players", players)],
                t0 + minute * MIN,
            )
            .await
            .unwrap();
        }
        let day = m.read_series("server:B", "24h", now).await.unwrap();
        assert!(
            (40..=600).contains(&day.points.len()),
            "{} points",
            day.points.len()
        );
        assert!(day
            .points
            .windows(2)
            .all(|w| w[1]["t"].as_i64() > w[0]["t"].as_i64()));
        let hour = m.read_series("server:B", "1h", now).await.unwrap();
        assert!(
            hour.points.len() < day.points.len(),
            "a shorter range has fewer points"
        );
        assert_eq!(day.range, "24h");
    }

    #[test]
    fn an_unknown_range_falls_back_to_a_day() {
        assert_eq!(range_span("bogus"), range_span("24h"));
        assert_eq!(range_span("7d"), 7 * 24 * HOUR_MS);
    }

    #[tokio::test]
    async fn an_hourly_point_is_written_once_the_hour_is_over() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Metrics::new(tmp.path());
        let t0 = base();
        for minute in 0..130 {
            m.add_sample("server:H", &[("cpu", 5.0)], t0 + minute * MIN)
                .await
                .unwrap();
        }
        m.flush_all(t0 + 130 * MIN).await.unwrap();
        let text = std::fs::read_to_string(m.file("server:H", true)).unwrap();
        assert!(
            !text.trim().is_empty(),
            "hourly file has at least one point"
        );
        let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first["cpu"], json!(5));
    }

    #[tokio::test]
    async fn trim_runs_every_500_writes_and_drops_old_minute_points() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Metrics::new(tmp.path());
        let t0 = base();
        let now = t0 + 600 * MIN;
        std::fs::create_dir_all(m.dir()).unwrap();
        let old = t0 - 8 * 24 * HOUR_MS;
        let recent = now - HOUR_MS;
        std::fs::write(
            m.file("server:T", false),
            format!("{{\"t\":{old},\"cpu\":1}}\n{{\"t\":{recent},\"cpu\":2}}\n"),
        )
        .unwrap();
        for minute in 0..=501 {
            m.add_sample("server:T", &[("cpu", 3.0)], now - (501 - minute) * MIN)
                .await
                .unwrap();
        }
        m.flush_all(now).await.unwrap();
        let text = std::fs::read_to_string(m.file("server:T", false)).unwrap();
        assert!(
            !text.contains(&format!("\"t\":{old}")),
            "eight-day-old point trimmed"
        );
        assert!(
            text.contains(&format!("\"t\":{recent}")),
            "recent point kept"
        );
    }

    #[tokio::test]
    async fn forgetting_removes_the_history() {
        let tmp = tempfile::tempdir().unwrap();
        let m = Metrics::new(tmp.path());
        let t0 = base();
        m.add_sample("server:A", &[("cpu", 1.0)], t0).await.unwrap();
        m.add_sample("server:A", &[("cpu", 1.0)], t0 + MIN)
            .await
            .unwrap();
        m.flush_all(t0 + MIN).await.unwrap();
        assert!(!m
            .read_minutes("server:A", 4 * HOUR_MS, t0 + MIN)
            .await
            .unwrap()
            .is_empty());
        m.forget("server:A").await;
        assert!(m
            .read_minutes("server:A", 4 * HOUR_MS, t0 + MIN)
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn bucketize_keeps_the_peak_of_players_max() {
        let pts: Vec<Value> = (0..10_000)
            .map(|i| json!({"t": i * MIN, "cpu": i % 100, "players": i % 7, "playersMax": i % 7}))
            .collect();
        let b = bucketize(&pts, 30 * MIN);
        assert!(b.len() <= 10_000 / 30 + 1);
        assert_eq!(b[0]["cpu"], json!(14.5));
        assert_eq!(b[0]["playersMax"], json!(6), "the peak survives averaging");
    }

    #[test]
    fn bucketize_ignores_points_without_a_time() {
        let pts = vec![json!({"cpu": 4}), json!({"t": 0, "cpu": 2})];
        let b = bucketize(&pts, MIN);
        assert_eq!(b, vec![json!({"t": 0, "cpu": 2})]);
    }
}
