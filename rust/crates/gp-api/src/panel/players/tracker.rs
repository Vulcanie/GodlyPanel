//! Who is on each server, and who has been (Node's `playerTracker.js`). The poller already learns the list of players every few
//! seconds; this watches it change and keeps a record of people joining and leaving, so there is an answer to "who was on last
//! night?". One small JSON Lines file per server in `state/players`, trimmed as it grows. What it knows is only what the game
//! reports: names, not accounts.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::PanelHost;
use crate::routes::js_string;

/// A file over this size is cut to its newer half on the next write.
const MAX_BYTES: u64 = 512 * 1024;
/// A single failed poll isn't everyone leaving.
const MISSES_BEFORE_OFFLINE: u32 = 2;
/// How often the tracker looks at every server's players.
const INTERVAL: Duration = Duration::from_secs(5);
/// The most recent events the page lists.
const RECENT: usize = 100;
/// The most people the page lists.
const PEOPLE: usize = 200;

/// What the tracker knows about one server right now: who is on, since when, and the misses in a row.
#[derive(Default)]
struct Live {
    /// Insertion order is the order they were seen in, as Node's `Map` keeps it.
    players: Vec<(String, i64)>,
    misses: u32,
    seeded: bool,
}

/// The player tracker: the live state and the folder its files are in.
pub struct Tracker {
    dir: PathBuf,
    live: Mutex<HashMap<String, Live>>,
}

impl Tracker {
    /// A tracker over the folder its files go in.
    pub fn new(dir: PathBuf) -> Tracker {
        Tracker {
            dir,
            live: Mutex::new(HashMap::new()),
        }
    }

    /// Feeds in one server's latest poll (Node's `noteServerPlayers`).
    pub fn note(&self, name: &str, online: bool, player_list: &[String], now: i64) {
        let Ok(mut live) = self.live.lock() else {
            return;
        };
        let state = live.entry(name.to_string()).or_default();
        if !online {
            state.misses += 1;
            if state.misses >= MISSES_BEFORE_OFFLINE && !state.players.is_empty() {
                let events: Vec<Value> = state
                    .players
                    .iter()
                    .map(|(player, _)| {
                        json!({ "t": iso(now), "type": "leave", "name": player, "reason": "server went offline" })
                    })
                    .collect();
                state.players.clear();
                self.append(name, &events);
            }
            return;
        }
        state.misses = 0;

        // Names only: an entry that isn't a name is left out, and each name counts once.
        let mut current: Vec<&str> = Vec::new();
        for player in player_list {
            if !player.trim().is_empty() && !current.contains(&player.as_str()) {
                current.push(player);
            }
        }
        let mut events = Vec::new();
        for player in &current {
            if !state.players.iter().any(|(p, _)| p.as_str() == *player) {
                state.players.push(((*player).to_string(), now));
                if state.seeded {
                    events.push(json!({ "t": iso(now), "type": "join", "name": player }));
                }
            }
        }
        let gone: Vec<String> = state
            .players
            .iter()
            .filter(|(p, _)| !current.contains(&p.as_str()))
            .map(|(p, _)| p.clone())
            .collect();
        for player in &gone {
            state.players.retain(|(p, _)| p != player);
            events.push(json!({ "t": iso(now), "type": "leave", "name": player }));
        }
        state.seeded = true;
        drop(live);
        self.append(name, &events);
    }

    /// Node's `playersFor`: who is on now, the last events (newest first), and the people who have been.
    pub fn players_for(&self, name: &str) -> Value {
        let now = now_ms();
        let online_now: Vec<(String, i64)> = self
            .live
            .lock()
            .ok()
            .and_then(|live| live.get(name).map(|s| s.players.clone()))
            .unwrap_or_default();
        let events = self.read_events(name);
        let mut online: Vec<(String, i64)> = online_now.clone();
        online.sort_by(|a, b| {
            a.0.to_lowercase()
                .cmp(&b.0.to_lowercase())
                .then(a.0.cmp(&b.0))
        });
        let online_rows: Vec<Value> = online
            .iter()
            .map(|(player, since)| json!({ "name": player, "since": iso(*since) }))
            .collect();
        let start = events.len().saturating_sub(RECENT);
        let recent: Vec<Value> = events[start..].iter().rev().cloned().collect();
        let mut people = summarise(&events, &online_now, now);
        people.truncate(PEOPLE);
        json!({ "online": online_rows, "recent": recent, "people": people })
    }

    /// Forgets a server: its live state and its file (Node's `forgetPlayers`, when a server is removed).
    pub fn forget(&self, name: &str) {
        if let Ok(mut live) = self.live.lock() {
            live.remove(name);
        }
        let _ = std::fs::remove_file(self.file_for(name));
    }

    fn file_for(&self, name: &str) -> PathBuf {
        self.dir.join(file_name(name))
    }

    /// Appends events to a server's file, cutting it to its newer half first when it has grown too large.
    fn append(&self, name: &str, events: &[Value]) {
        if events.is_empty() {
            return;
        }
        let file = self.file_for(name);
        let result = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&self.dir)?;
            if std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0) > MAX_BYTES {
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                let lines: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
                let kept = lines[lines.len() / 2..].join("\n");
                std::fs::write(&file, format!("{kept}\n"))?;
            }
            let mut out = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&file)?;
            let lines: Vec<String> = events
                .iter()
                .map(|e| serde_json::to_string(e).unwrap_or_default())
                .collect();
            out.write_all(format!("{}\n", lines.join("\n")).as_bytes())
        })();
        if let Err(err) = result {
            tracing::warn!(error = %err, "[players] Could not record");
        }
    }

    /// The events of a server's file. Any line that isn't JSON makes the whole file read as empty, as Node's parse does.
    fn read_events(&self, name: &str) -> Vec<Value> {
        let Ok(text) = std::fs::read_to_string(self.file_for(name)) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        for line in text.split('\n').filter(|l| !l.is_empty()) {
            match serde_json::from_str::<Value>(line) {
                Ok(event) => events.push(event),
                Err(_) => return Vec::new(),
            }
        }
        events.retain(|e| js_string(e.get("name")) != "[object Object]");
        events
    }
}

/// The file name of a server's events: its name with runs of other characters as `-`, then a short hash of the name.
fn file_name(name: &str) -> String {
    let mut slug = String::new();
    let mut in_run = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            in_run = false;
        } else if !in_run {
            slug.push('-');
            in_run = true;
        }
    }
    let slug: String = slug.chars().take(40).collect();
    let digest = sha1_hex(name.as_bytes());
    format!("{slug}-{}.jsonl", &digest[..6])
}

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    Sha1::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn iso(ms: i64) -> String {
    gp_auth::users::iso_from_millis(ms)
}

fn now_ms() -> i64 {
    crate::identity::now_ms()
}

/// Date.parse of an ISO time, in milliseconds (zero when it can't be read).
fn parse_ms(text: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}

/// One person's row: joins and leaves folded together (Node's `summarise`).
struct Person {
    name: String,
    sessions: i64,
    first: Option<String>,
    last: Option<String>,
    joined: Option<i64>,
    total_ms: i64,
    online: bool,
}

/// Folds join and leave events into one row per person, with the people online now counted in (Node's `summarise`).
fn summarise(events: &[Value], online: &[(String, i64)], now: i64) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut people: HashMap<String, Person> = HashMap::new();
    for e in events {
        let name = js_string(e.get("name"));
        let t = js_string(e.get("t"));
        let at = parse_ms(&t);
        let kind = js_string(e.get("type"));
        let p = person(&mut order, &mut people, &name);
        p.first.get_or_insert(t.clone());
        p.last = Some(t);
        if kind == "join" {
            p.sessions += 1;
            p.joined = Some(at);
        } else if kind == "leave" {
            if let Some(joined) = p.joined {
                p.total_ms += at - joined;
                p.joined = None;
            }
        }
    }
    for (name, since) in online {
        let p = person(&mut order, &mut people, name);
        p.first.get_or_insert(iso(*since));
        p.last = Some(iso(now));
        let from = p.joined.unwrap_or(*since);
        p.total_ms += now - from;
        p.joined = None;
        p.online = true;
    }
    let mut rows: Vec<Person> = order.iter().filter_map(|n| people.remove(n)).collect();
    rows.sort_by(|a, b| b.last.cmp(&a.last));
    rows.iter()
        .map(|p| {
            json!({
                "name": p.name,
                "sessions": p.sessions,
                "firstSeen": p.first,
                "lastSeen": p.last,
                "online": p.online,
                "totalMinutes": (p.total_ms as f64 / 60_000.0).round() as i64,
            })
        })
        .collect()
}

/// Keeps the tracker fed: every few seconds each server's latest poll is noted (Node's `noteServerPlayers` from the poller).
pub fn spawn(host: Arc<PanelHost>, tracker: Arc<Tracker>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(INTERVAL).await;
            for server in host.content.servers.all().await {
                let name = js_string(server.get("name"));
                let status = host.process.poller.status(&name);
                let online = status.as_ref().is_some_and(|s| s.online);
                let list = status.map(|s| s.player_list).unwrap_or_default();
                tracker.note(&name, online, &list, now_ms());
            }
        }
    });
}

/// The row of one person, made the first time the name is seen (Node's `row`).
fn person<'a>(
    order: &mut Vec<String>,
    people: &'a mut HashMap<String, Person>,
    name: &str,
) -> &'a mut Person {
    if !people.contains_key(name) {
        order.push(name.to_string());
    }
    people.entry(name.to_string()).or_insert_with(|| Person {
        name: name.to_string(),
        sessions: 0,
        first: None,
        last: None,
        joined: None,
        total_ms: 0,
        online: false,
    })
}
