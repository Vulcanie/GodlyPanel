//! Player statistics worked out from the per-minute history (Node's `playerStats.js` and `computeStats`): the busiest moment, the
//! average crowd, when people play (a grid of weekday by hour), and a line per day. Times are the PC's local time.

use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::response::Response;
use chrono::{Datelike, Local, TimeZone, Timelike};
use serde_json::{json, Value};

use super::{answer, PlayersHost};
use crate::routes::{js_string, Caller};

const MINUTE_MS: f64 = 60_000.0;
const HOUR_MS: f64 = 3_600_000.0;

/// `GET /api/server/:serverName/player-stats?days=`: the statistics for the last 1 to 90 days.
pub async fn show(
    State(p): State<Arc<PlayersHost>>,
    caller: Caller,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let identity = match super::require_operator(&p, &caller) {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let server = match super::server_of(&p, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    if let Err(refused) =
        super::require_permission(&p, &identity, &super::name_of(&server), "server.players")
    {
        return refused;
    }
    let days = days_of(days_param(query.as_deref()).as_deref());
    let stats = stats_for(&p, &super::name_of(&server), days, now_ms()).await;
    answer(Ok(stats), "Reading the statistics")
}

/// Node's `Math.min(90, Math.max(1, Number(req.query.days) || 7))`.
fn days_of(raw: Option<&str>) -> f64 {
    let n = match raw {
        None => f64::NAN,
        Some(text) => {
            let t = text.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
    };
    let n = if n.is_nan() || n == 0.0 { 7.0 } else { n };
    n.clamp(1.0, 90.0)
}

fn now_ms() -> i64 {
    crate::identity::now_ms()
}

/// Node's `statsFor`: the statistics of a server over `days` days, and the ten people who played most in that time.
async fn stats_for(p: &PlayersHost, server: &str, days: f64, now: i64) -> Value {
    let metrics = &p.panel.ops.runtime.metrics;
    let key = format!("server:{server}");
    let span_ms = days * 24.0 * HOUR_MS;
    let (points, step_ms) = if days <= 7.0 {
        let points = metrics
            .read_minutes(&key, span_ms as i64, now)
            .await
            .unwrap_or_default();
        (points, MINUTE_MS)
    } else {
        let range = if days <= 30.0 { "30d" } else { "90d" };
        match metrics.read_series(&key, range, now).await {
            Ok(series) => (series.points, series.bucket_ms as f64),
            Err(_) => (Vec::new(), HOUR_MS),
        }
    };
    let mut out = compute_stats(&points, step_ms);
    let since = now as f64 - span_ms;
    let mut people: Vec<Value> = p.tracker.players_for(server)["people"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|person| {
            let last = js_string(person.get("lastSeen"));
            chrono::DateTime::parse_from_rfc3339(&last)
                .map(|d| d.timestamp_millis() as f64 >= since)
                .unwrap_or(false)
        })
        .collect();
    people.sort_by(|a, b| {
        b["totalMinutes"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["totalMinutes"].as_i64().unwrap_or(0))
    });
    let top: Vec<Value> = people
        .iter()
        .take(10)
        .map(|person| {
            json!({
                "name": person["name"],
                "minutes": person["totalMinutes"],
                "sessions": person["sessions"],
                "lastSeen": person["lastSeen"],
            })
        })
        .collect();
    // Node's `{ days, ...stats, topPlayers }`: the days first, then the figures.
    let mut merged = serde_json::Map::new();
    merged.insert("days".into(), json!(days));
    if let Value::Object(map) = &mut out {
        for (k, v) in std::mem::take(map) {
            merged.insert(k, v);
        }
    }
    merged.insert("topPlayers".into(), Value::Array(top));
    Value::Object(merged)
}

/// Node's `computeStats`: the figures over a series of points, each standing for `step_ms`.
pub fn compute_stats(points: &[Value], step_ms: f64) -> Value {
    if points.is_empty() {
        return json!({
            "peak": { "players": 0, "at": null },
            "averagePlayers": 0,
            "averageWhileUp": 0,
            "uptimePercent": null,
            "playerHours": 0,
            "hours": null,
            "daily": [],
            "samples": 0,
        });
    }
    let mut peak_players = 0.0_f64;
    let mut peak_at = Value::Null;
    let mut player_sum = 0.0;
    let mut up_sum = 0.0;
    let mut up_n = 0u32;
    let mut up_time = 0u32;
    let mut up_player_sum = 0.0;
    let mut grid = vec![vec![(0.0_f64, 0u32); 24]; 7];
    let mut days: Vec<(String, f64, f64, u32, u32)> = Vec::new(); // date, peak, player minutes, up points, points
    let mut player_hours = 0.0;

    for point in points {
        let t = point.get("t").and_then(Value::as_i64).unwrap_or(0);
        let players = point.get("players").and_then(Value::as_f64).unwrap_or(0.0);
        let peak = point
            .get("playersMax")
            .and_then(Value::as_f64)
            .unwrap_or(players);
        if peak > peak_players {
            peak_players = peak;
            peak_at = json!(gp_auth::users::iso_from_millis(t));
        }
        player_sum += players;
        let up = point.get("up").and_then(Value::as_f64);
        if let Some(u) = up {
            up_sum += u;
            up_n += 1;
        }
        let up_or_one = up.unwrap_or(1.0);
        if up_or_one >= 0.5 {
            up_player_sum += players;
            up_time += 1;
        }
        player_hours += players * step_ms / HOUR_MS;
        if let Some(local) = Local.timestamp_millis_opt(t).single() {
            let cell =
                &mut grid[local.weekday().num_days_from_sunday() as usize][local.hour() as usize];
            cell.0 += players;
            cell.1 += 1;
            let date = format!(
                "{:04}-{:02}-{:02}",
                local.year(),
                local.month(),
                local.day()
            );
            let index = match days.iter().position(|d| d.0 == date) {
                Some(i) => i,
                None => {
                    days.push((date, 0.0, 0.0, 0, 0));
                    days.len() - 1
                }
            };
            let day = &mut days[index];
            day.1 = day.1.max(peak);
            day.2 += players * step_ms / MINUTE_MS;
            day.4 += 1;
            if up_or_one >= 0.5 {
                day.3 += 1;
            }
        }
    }

    let n = points.len() as f64;
    let average_players = round_to(player_sum / n, 100.0);
    let average_while_up = if up_time > 0 {
        round_to(up_player_sum / f64::from(up_time), 100.0)
    } else {
        0.0
    };
    let uptime_percent = if up_n > 0 {
        js_num(percent(up_sum / f64::from(up_n)))
    } else {
        Value::Null
    };
    let hours: Vec<Value> = grid
        .iter()
        .map(|row| {
            Value::Array(
                row.iter()
                    .map(|(sum, count)| {
                        if *count > 0 {
                            js_num(round_to(sum / f64::from(*count), 100.0))
                        } else {
                            Value::Null
                        }
                    })
                    .collect(),
            )
        })
        .collect();
    days.sort_by(|a, b| a.0.cmp(&b.0));
    let daily: Vec<Value> = days
        .iter()
        .map(|(date, peak, minutes, up_points, count)| {
            json!({
                "date": date,
                "peak": peak,
                "playerMinutes": minutes.round() as i64,
                "uptimePercent": js_num(percent(f64::from(*up_points) / f64::from(*count))),
            })
        })
        .collect();
    json!({
        "peak": { "players": js_num(peak_players), "at": peak_at },
        "averagePlayers": js_num(average_players),
        "averageWhileUp": js_num(average_while_up),
        "uptimePercent": uptime_percent,
        "playerHours": js_num(round_to(player_hours, 10.0)),
        "hours": hours,
        "daily": daily,
        "samples": points.len(),
    })
}

/// `Math.round(x * scale) / scale`, for the figures the page shows.
fn round_to(x: f64, scale: f64) -> f64 {
    (x * scale).round() / scale
}

/// A percentage from a fraction, rounded to one decimal place (Node's `Math.round(x * 1000) / 10`).
fn percent(fraction: f64) -> f64 {
    (fraction * 1000.0).round() / 10.0
}

/// A figure as JavaScript writes it: a whole number without a decimal point.
fn js_num(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9.0e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

/// The `days` value of a query string, if it has one (the value is a plain number, so no decoding is needed).
fn days_param(query: Option<&str>) -> Option<String> {
    query?
        .split('&')
        .find_map(|pair| pair.strip_prefix("days="))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_series_gives_the_empty_figures() {
        let got = compute_stats(&[], MINUTE_MS);
        assert_eq!(got["samples"], json!(0));
        assert_eq!(got["hours"], Value::Null);
        assert_eq!(got["daily"], json!([]));
    }

    #[test]
    fn average_and_peak_come_from_the_points() {
        let points = vec![
            json!({ "t": 1_700_000_000_000_i64, "players": 2, "playersMax": 3, "up": 1.0 }),
            json!({ "t": 1_700_000_060_000_i64, "players": 4, "up": 1.0 }),
        ];
        let got = compute_stats(&points, MINUTE_MS);
        assert_eq!(got["averagePlayers"], json!(3));
        assert_eq!(got["peak"]["players"], json!(4));
        assert_eq!(got["samples"], json!(2));
        assert_eq!(got["uptimePercent"], json!(100));
    }

    #[test]
    fn days_are_clamped_and_default_to_seven() {
        assert_eq!(days_of(None), 7.0);
        assert_eq!(days_of(Some("")), 7.0);
        assert_eq!(days_of(Some("0")), 7.0);
        assert_eq!(days_of(Some("200")), 90.0);
        assert_eq!(days_of(Some("3")), 3.0);
    }
}
