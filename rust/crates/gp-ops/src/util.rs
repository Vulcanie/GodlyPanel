//! Helpers shared by the modules: times written the way JavaScript writes them, and numbers
//! printed the way `JSON.stringify` prints them.

use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

/// `Date.prototype.toISOString` form, for example `2026-11-18T20:52:00.000Z`.
pub fn iso_from_ms(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// The current time as an ISO string.
pub fn iso_now() -> String {
    iso_from_ms(ms_now())
}

/// Parses an ISO 8601 time with an offset. `None` when it does not parse (JS `Date.parse` gives NaN).
pub fn parse_iso_ms(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|d| d.timestamp_millis())
}

/// Epoch milliseconds of a system time (negative before 1970).
pub fn ms_of(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// Epoch milliseconds now.
pub fn ms_now() -> i64 {
    ms_of(SystemTime::now())
}

/// Same as JavaScript's `Math.round` (halves go up, also for negatives).
pub fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// A number as `JSON.stringify` writes it: whole values have no decimal point.
pub fn json_number(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9.0e15 {
        Value::from(x as i64)
    } else {
        serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
    }
}
