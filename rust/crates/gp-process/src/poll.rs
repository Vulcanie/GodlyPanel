//! The status board: how each server's status is worked out, kept and announced (port of `services/pollingService.js`), and the
//! resource figures for the running programs (`services/serverResourceStats.js`).
//!
//! [`probe`] answers one question for one server: poll it by its `method` (`rcon`, `gamedig` or `process`) within 8 s, and when that
//! fails say offline with the reason. [`Poller`] keeps the answers, tells subscribers when a server's online flag, player count,
//! player list or session name changes, and runs a cycle over every server.
//!
//! Not ported here: the Discord and webhook alerts, the player history (`playerTracker.js`), the window hook for a server that came
//! online by itself, the port a start script names when the entry has none (`scriptPorts.js`), the join address and session label
//! (`serverAddresses.js`; the entry does not carry those fields yet), the Minecraft heap reading (`jcmd`), and the GS4 and Bedrock
//! ways of asking a Minecraft server (only its Server List Ping is asked).

use std::collections::HashMap;
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gp_platform::Sample;
use gp_protocols::{a2s, palworld, slp, QueryState};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio::sync::{broadcast, Mutex as AsyncMutex, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tracing::{info, warn};

use crate::control::Engine;
use crate::entry::ServerEntry;
use crate::now_ms;
use crate::ownership::{find_in, keep_port};
use crate::state::{roots_of, shared_snapshot, ProcessSnapshot};
use crate::store::lock;

/// Node's budget for one server's poll.
const POLL_TIMEOUT: Duration = Duration::from_secs(8);
/// Node's check that an RCON port accepts a connection before the RCON handshake is tried.
const RCON_PRECHECK: Duration = Duration::from_millis(1500);
/// Node's RCON budget, for the connect and for the command.
const RCON_TIMEOUT: Duration = Duration::from_secs(5);
/// Node's gamedig socket timeout, and the budget for the whole query.
const GAMEDIG_SOCKET: Duration = Duration::from_secs(4);
const GAMEDIG_TIMEOUT: Duration = Duration::from_secs(6);
/// Servers polled at once. Node polls them all together; a bound keeps a long list from opening a flood of connections.
const POLL_CONCURRENCY: usize = 8;
/// How old a resource reading may be before a request samples again. Sampling takes about a second.
const RESOURCE_MAX_AGE: Duration = Duration::from_secs(5);
/// Changes a subscriber may fall behind by before it misses some.
const CHANGE_BUFFER: usize = 256;
/// Where a server is asked when its entry names no host.
const LOCALHOST: &str = "127.0.0.1";
/// How much of a Valheim log is read: the tail, as Node reads it.
const VALHEIM_TAIL_BYTES: u64 = 256 * 1024;

/// What the panel knows about one server. The keys are Node's status object's (camelCase, `type` for the game kind, `maxplayers`
/// in lower case), so the route can return it as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// The game kind (`minecraft`, `valheim`, ...).
    #[serde(rename = "type")]
    pub kind: String,
    /// The port players connect to, when the entry has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub online: bool,
    pub player_count: u32,
    /// The names of the players that are known. A game may count players it does not name.
    pub player_list: Vec<String>,
    /// The most players the server allows, when its query said.
    #[serde(rename = "maxplayers", skip_serializing_if = "Option::is_none")]
    pub max_players: Option<u32>,
    /// How long the poll took, in milliseconds, when it was measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ping: Option<u32>,
    /// The name the game gave itself in its query.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// Why the last poll failed. Absent when it did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When this status was worked out, in milliseconds since the epoch. Zero when the server has not been checked yet.
    pub last_checked: u64,
}

impl Status {
    /// The status of a server nothing has checked yet: offline, as Node seeds it, with the fields the entry gives.
    fn unchecked(entry: &ServerEntry) -> Status {
        Status {
            kind: entry.kind.clone(),
            port: entry.port,
            ..Status::default()
        }
    }
}

/// A change a subscriber hears about: the server's new status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusChange {
    pub name: String,
    pub status: Status,
}

/// CPU and memory of one server's programs, as the dashboard shows them.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceStat {
    pub name: String,
    pub running: bool,
    /// Percent of the whole machine, rounded to one decimal place.
    pub cpu_percent: f64,
    #[serde(rename = "ramMB")]
    pub ram_mb: u64,
}

impl ResourceStat {
    fn not_running(name: &str) -> ResourceStat {
        ResourceStat {
            name: name.to_string(),
            running: false,
            cpu_percent: 0.0,
            ram_mb: 0,
        }
    }
}

/// What one poll learned. The defaults are the offline answer (Node's `offline(base)`): no players, no ping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Reading {
    online: bool,
    player_count: u32,
    player_list: Vec<String>,
    max_players: Option<u32>,
    ping: Option<u32>,
    session_name: Option<String>,
}

/// Polls one server now and says what it is. Nothing is stored: [`Poller`] keeps the answer, and this is what it keeps.
///
/// A poll that fails, or is over its 8 s budget, is offline with no players and the reason in `error`. Node does the same: a failed
/// poll does not keep the last player list.
pub async fn probe(engine: &Engine, entry: &ServerEntry, snapshot: &ProcessSnapshot) -> Status {
    let outcome =
        match tokio::time::timeout(POLL_TIMEOUT, poll_method(engine, entry, snapshot)).await {
            Ok(result) => result,
            Err(_elapsed) => Err("poll timed out".to_string()),
        };
    let (reading, error) = match outcome {
        Ok(reading) => (reading, None),
        Err(message) => (Reading::default(), Some(message)),
    };
    Status {
        kind: entry.kind.clone(),
        port: entry.port,
        online: reading.online,
        player_count: reading.player_count,
        player_list: reading.player_list,
        max_players: reading.max_players,
        ping: reading.ping,
        session_name: reading.session_name,
        error,
        last_checked: now_ms(),
    }
}

async fn poll_method(
    engine: &Engine,
    entry: &ServerEntry,
    snapshot: &ProcessSnapshot,
) -> Result<Reading, String> {
    match entry.method.as_deref() {
        Some("rcon") => poll_rcon(engine, entry).await,
        Some("gamedig") => poll_gamedig(engine, entry).await,
        Some("process") => poll_process(entry, snapshot).await,
        // No method, or one this engine does not know: offline (Node has no poller for it either).
        _ => Ok(Reading::default()),
    }
}

fn host_of(entry: &ServerEntry) -> String {
    entry
        .host
        .as_deref()
        .filter(|h| !h.is_empty())
        .unwrap_or(LOCALHOST)
        .to_string()
}

/// Node's `checkPort`: a TCP connect within `within`. RCON is TCP, so a closed port is answered without a slower handshake.
async fn reachable(host: &str, port: u16, within: Duration) -> bool {
    matches!(
        tokio::time::timeout(within, TcpStream::connect((host, port))).await,
        Ok(Ok(_))
    )
}

fn elapsed_ms(since: Instant) -> u32 {
    u32::try_from(since.elapsed().as_millis()).unwrap_or(u32::MAX)
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Node's `pollRcon`: the server is online when its RCON answers the game's player command, and its players are the names that
/// command lists. An RCON port that does not accept a connection is offline without an error.
async fn poll_rcon(engine: &Engine, entry: &ServerEntry) -> Result<Reading, String> {
    let Some(port) = entry.rcon_port else {
        return Ok(Reading::default());
    };
    if !reachable(&host_of(entry), port, RCON_PRECHECK).await {
        return Ok(Reading::default());
    }
    let profile = engine.profiles.for_type(&entry.kind);
    let started = Instant::now();
    let text = match tokio::time::timeout(
        RCON_TIMEOUT,
        engine.send_rcon_command(entry, &profile.players_command),
    )
    .await
    {
        Ok(Ok(text)) => text,
        Ok(Err(error)) => return Err(error.message),
        Err(_elapsed) => return Err("RCON send timed out".to_string()),
    };
    let players = profile.players_parse.parse(&text);
    Ok(Reading {
        online: true,
        player_count: count(players.len()),
        player_list: players,
        ping: Some(elapsed_ms(started)),
        ..Reading::default()
    })
}

/// Node's `pollGamedig`. The three gamedig families this crate answers stand in for the library: Valve's A2S (Icarus, Conan
/// Exiles, Valheim, Enshrouded, 7 Days to Die), Palworld's REST API and Minecraft's Server List Ping. Any other protocol is an
/// error, as gamedig would give one.
/// The port a status query goes to: the entry's own query port, else the game port (Valheim: the one above it).
fn query_port_of(protocol: &str, query: Option<u16>, game: Option<u16>) -> Option<u16> {
    query.or_else(|| match protocol {
        "valheim" => game.and_then(|port| port.checked_add(1)),
        _ => game,
    })
}

async fn poll_gamedig(engine: &Engine, entry: &ServerEntry) -> Result<Reading, String> {
    let protocol = entry
        .query_protocol
        .as_deref()
        .filter(|p| !p.is_empty())
        .unwrap_or(&entry.kind);
    let port = query_port_of(protocol, entry.query_port, entry.port)
        .ok_or_else(|| "no query port or game port is set".to_string())?;
    let host = host_of(entry);
    let password = entry.rcon_password.clone().unwrap_or_default();
    let state = match protocol {
        "palworld" => timed(palworld::query(&host, port, &password, GAMEDIG_SOCKET)).await,
        "minecraft" => timed(slp::query(&host, port, GAMEDIG_SOCKET)).await,
        "icarus" | "conanexiles" | "valheim" | "enshrouded" | "sdtd" => {
            timed(a2s::query(&host, port, GAMEDIG_SOCKET)).await
        }
        other => return Err(format!("no status query for {other}")),
    }?;

    let mut names = named(&state.players);
    // Valheim counts its players but leaves every name blank: its log has them.
    let wants_log = engine.profiles.for_type(&entry.kind).names_from_log;
    if wants_log && state.player_count > 0 && count(names.len()) < state.player_count {
        names = valheim_names(
            entry,
            usize::try_from(state.player_count).unwrap_or(usize::MAX),
        )
        .await;
    }
    Ok(Reading {
        online: true,
        player_count: state.player_count,
        player_list: names,
        max_players: Some(state.max_players),
        ping: Some(state.ping_ms),
        session_name: non_empty(state),
    })
}

/// Runs one gamedig-style query inside the query budget.
async fn timed<F>(query: F) -> Result<QueryState, String>
where
    F: Future<Output = io::Result<QueryState>>,
{
    match tokio::time::timeout(GAMEDIG_TIMEOUT, query).await {
        Ok(Ok(state)) => Ok(state),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_elapsed) => Err("gamedig query timed out".to_string()),
    }
}

/// The names a query gave, without the blank ones (Node's `playerNames`).
fn named(players: &[String]) -> Vec<String> {
    players
        .iter()
        .filter(|p| !p.trim().is_empty())
        .cloned()
        .collect()
}

/// The game's name from its query, when it gave one.
fn non_empty(state: QueryState) -> Option<String> {
    (!state.name.is_empty()).then_some(state.name)
}

/// Node's `pollProcess`: the server is up while a program with its image name runs from inside one of its folders. A listing that
/// could not be taken is offline, as Node's `checkProcess` answers it.
async fn poll_process(entry: &ServerEntry, snapshot: &ProcessSnapshot) -> Result<Reading, String> {
    let Some(name) = entry
        .process_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    else {
        return Ok(Reading::default());
    };
    let Some(all) = snapshot.listing().await else {
        return Ok(Reading::default());
    };
    let found = keep_port(find_in(name, &roots_of(entry), all.as_slice()), entry);
    Ok(Reading {
        online: !found.owned.is_empty(),
        ..Reading::default()
    })
}

/// The names on a Valheim server, from its log, the most recent `max` of them. The log is `valheim_server.log` in the working
/// folder, or in the install folder when there is none. Empty when there is no log.
async fn valheim_names(entry: &ServerEntry, max: usize) -> Vec<String> {
    let Some(path) = valheim_log_path(entry) else {
        return Vec::new();
    };
    match tokio::task::spawn_blocking(move || read_tail(&path, VALHEIM_TAIL_BYTES)).await {
        Ok(Ok(text)) => last_n(connected_from_log(&text), max),
        _ => Vec::new(),
    }
}

fn valheim_log_path(entry: &ServerEntry) -> Option<PathBuf> {
    let folder = entry
        .working_dir
        .as_deref()
        .filter(|d| !d.is_empty())
        .or(entry.install_dir.as_deref().filter(|d| !d.is_empty()))?;
    Some(Path::new(folder).join("valheim_server.log"))
}

/// The last `max` bytes of a file, as text. An error when the path is not a file or cannot be read.
fn read_tail(path: &Path, max: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a file"));
    }
    file.seek(SeekFrom::Start(meta.len().saturating_sub(max)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn last_n(mut names: Vec<String>, max: usize) -> Vec<String> {
    let skip = names.len().saturating_sub(max);
    names.split_off(skip)
}

/// The text after the first `marker` on a line, up to the next whitespace, when there is one.
fn token_after<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let rest = &line[line.find(marker)? + marker.len()..];
    let token = rest.split(char::is_whitespace).next()?;
    (!token.is_empty()).then_some(token)
}

/// A line that says a character was seen: `Got character ZDOID from <name> : <x>:<y>`, with the name and the two numbers.
fn zdoid_line(line: &str) -> Option<(&str, &str, &str)> {
    const MARKER: &str = "Got character ZDOID from ";
    let text = line.trim_end();
    let rest = &text[text.find(MARKER)? + MARKER.len()..];
    // The last " : " is the separator: the numbers after it are the whole tail, so no name can hide one.
    let split = rest.rfind(" : ")?;
    let name = &rest[..split];
    if name.is_empty() {
        return None;
    }
    let (x, y) = rest[split + 3..].split_once(':')?;
    (is_integer(x) && is_integer(y)).then_some((name, x, y))
}

fn is_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Who is connected, according to a stretch of a Valheim log, oldest arrival first (Node's `connectedFromLog`).
///
/// A character gets the connection that was open when it was first seen; a respawn does not open a new one. A character seen at
/// 0:0 has just died and is still connected, so that line is ignored. A "Closing socket" line removes the characters that came in
/// on that connection.
pub fn connected_from_log(text: &str) -> Vec<String> {
    // Character name and the connection it arrived on, in arrival order.
    let mut names: Vec<(String, Option<String>)> = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if let Some(id) = token_after(line, "Got handshake from client ") {
            current = Some(id.to_string());
        } else if let Some((name, x, y)) = zdoid_line(line) {
            if x == "0" && y == "0" {
                continue;
            }
            if !names.iter().any(|(seen, _)| seen == name) {
                names.push((name.to_string(), current.clone()));
            }
        } else if let Some(id) = token_after(line, "Closing socket ") {
            names.retain(|(_, connection)| connection.as_deref() != Some(id));
        }
    }
    names.into_iter().map(|(name, _)| name).collect()
}

/// A program's image name without a `.exe` and without a `#n` suffix (WMI adds those to a duplicate's name), as Node compares them.
fn image_base(name: &str) -> &str {
    let without_suffix = match name.rfind('#') {
        Some(i) if i + 1 < name.len() && name[i + 1..].bytes().all(|b| b.is_ascii_digit()) => {
            &name[..i]
        }
        _ => name,
    };
    without_exe(without_suffix)
}

fn without_exe(name: &str) -> &str {
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(tail) if name.len() >= 4 && tail.eq_ignore_ascii_case(".exe") => &name[..cut],
        _ => name,
    }
}

fn starts_with_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn contains_ci(text: &str, needle: &str) -> bool {
    text.to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

/// The programs that are this server's, out of one process listing (Node's `findMatches`).
///
/// A Minecraft server is found by a Java program listening on one of its ports first. Failing that, by its command line: a
/// Fabric server by its launcher, and others by the loader version in their `variables.txt`. ARK's programs share their names, so
/// they are told apart by their `-RCONPort=`. Anything else is found by its program name.
fn matching<'a>(entry: &ServerEntry, samples: &'a [Sample]) -> Vec<&'a Sample> {
    if entry.kind.starts_with("minecraft") {
        let by_port: Vec<&Sample> = samples
            .iter()
            .filter(|s| java_on_own_port(entry, s))
            .collect();
        if !by_port.is_empty() {
            return by_port;
        }
    }
    if entry.kind == "minecraft" {
        return samples
            .iter()
            .filter(|s| minecraft_match(entry, s))
            .collect();
    }
    if entry.kind == "ark" {
        return samples.iter().filter(|s| ark_match(entry, s)).collect();
    }
    match entry.process_name.as_deref().filter(|n| !n.is_empty()) {
        Some(process) => samples
            .iter()
            .filter(|s| image_base(process.trim()).eq_ignore_ascii_case(image_base(&s.name)))
            .collect(),
        None => Vec::new(),
    }
}

fn java_on_own_port(entry: &ServerEntry, sample: &Sample) -> bool {
    starts_with_ci(&sample.name, "java")
        && [entry.port, entry.rcon_port]
            .into_iter()
            .flatten()
            .any(|port| sample.listening_ports.contains(&port))
}

fn minecraft_match(entry: &ServerEntry, sample: &Sample) -> bool {
    let cmd = sample.command_line.as_deref().unwrap_or("");
    let is_server = contains_ci(cmd, "server.jar") || contains_ci(cmd, "fabric-server-launcher");
    if !contains_ci(&sample.name, "java") || !is_server {
        return false;
    }
    if contains_ci(cmd, "fabric-server-launcher") {
        return is_fabric(entry);
    }
    loader_version(entry).is_some_and(|version| cmd.contains(&format!("--installer {version}")))
}

/// Whether the server's start script launches a Fabric server.
fn is_fabric(entry: &ServerEntry) -> bool {
    entry
        .start_script_path
        .as_deref()
        .filter(|p| !p.is_empty())
        .and_then(|p| fs::read_to_string(p).ok())
        .is_some_and(|text| contains_ci(&text, "fabric-server-launcher"))
}

/// The loader version the server's `variables.txt` names (`MODLOADER_VERSION=`), when it does.
fn loader_version(entry: &ServerEntry) -> Option<String> {
    let folder = entry.working_dir.as_deref().filter(|d| !d.is_empty())?;
    let text = fs::read_to_string(Path::new(folder).join("variables.txt")).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("MODLOADER_VERSION="))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn ark_match(entry: &ServerEntry, sample: &Sample) -> bool {
    let base = image_base(&sample.name);
    let is_ark = base.eq_ignore_ascii_case("ArkAscendedServer")
        || base.eq_ignore_ascii_case("ShooterGameServer");
    let cmd = sample.command_line.as_deref().unwrap_or("");
    is_ark
        && entry
            .rcon_port
            .is_some_and(|port| cmd.contains(&format!("-RCONPort={port}")))
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// One server's resource figures, from every process that is its own (summed, as Node sums them).
fn measure(entry: &ServerEntry, samples: &[Sample]) -> ResourceStat {
    let mine = matching(entry, samples);
    if mine.is_empty() {
        return ResourceStat::not_running(&entry.name);
    }
    let cpu: f64 = mine.iter().map(|s| s.cpu_percent).sum();
    let ram: f64 = mine.iter().map(|s| s.ram_mb).sum();
    ResourceStat {
        name: entry.name.clone(),
        running: true,
        cpu_percent: round1(cpu),
        ram_mb: ram.round().max(0.0) as u64,
    }
}

/// Did a server's reading change in a way subscribers hear about? Its online flag, player count, player list or session name
/// (Node's `diffAndBroadcast`).
fn changed(previous: &Status, current: &Status) -> bool {
    previous.online != current.online
        || previous.player_count != current.player_count
        || previous.session_name != current.session_name
        || previous.player_list != current.player_list
}

/// Logs a failing server once per reason, not once per cycle (Node's `noteProblem` and `clearProblem`).
fn note_problem(board: &mut Board, name: &str, error: Option<&str>) {
    match error {
        Some(message) => {
            if board.problems.get(name).map(String::as_str) != Some(message) {
                warn!("[poll] {name}: {message}");
                board.problems.insert(name.to_string(), message.to_string());
            }
        }
        None => {
            board.problems.remove(name);
        }
    }
}

#[derive(Default)]
struct Board {
    statuses: HashMap<String, Status>,
    /// The problem last logged for each server.
    problems: HashMap<String, String>,
    resources: HashMap<String, ResourceStat>,
    resources_at: Option<Instant>,
}

/// The status board for every server: the latest status of each, the change feed, and the resource figures.
///
/// Built on the engine's server list, so a server that is added appears at once (offline until it is polled), and one that is
/// deleted is dropped from the board the next time it is read.
pub struct Poller {
    engine: Arc<Engine>,
    board: Mutex<Board>,
    /// Held for the length of a cycle; a cycle that finds it held does nothing.
    cycle: AsyncMutex<()>,
    /// Held while resources are sampled, so requests that arrive together share one sample.
    sampling: AsyncMutex<()>,
    changes: broadcast::Sender<StatusChange>,
}

impl Poller {
    pub fn new(engine: Arc<Engine>) -> Poller {
        let (changes, _) = broadcast::channel(CHANGE_BUFFER);
        Poller {
            engine,
            board: Mutex::new(Board::default()),
            cycle: AsyncMutex::new(()),
            sampling: AsyncMutex::new(()),
            changes,
        }
    }

    /// Hears about every status change. A server's first reading is always a change, as Node pushes its first result.
    pub fn subscribe(&self) -> broadcast::Receiver<StatusChange> {
        self.changes.subscribe()
    }

    /// The latest status of a server, or `None` when there is no such server.
    pub fn status(&self, name: &str) -> Option<Status> {
        let entry = self.engine.servers.get(name)?;
        let board = lock(&self.board);
        Some(
            board
                .statuses
                .get(name)
                .cloned()
                .unwrap_or_else(|| Status::unchecked(&entry)),
        )
    }

    /// The latest status of every server. Statuses of servers that no longer exist are dropped from the board.
    pub fn all(&self) -> HashMap<String, Status> {
        let entries = self.engine.servers.all();
        let mut board = lock(&self.board);
        let live = |name: &String| entries.iter().any(|e| &e.name == name);
        board.statuses.retain(|name, _| live(name));
        board.problems.retain(|name, _| live(name));
        board.resources.retain(|name, _| live(name));
        entries
            .iter()
            .map(|entry| {
                let status = board
                    .statuses
                    .get(&entry.name)
                    .cloned()
                    .unwrap_or_else(|| Status::unchecked(entry));
                (entry.name.clone(), status)
            })
            .collect()
    }

    /// Polls one server now and returns its fresh status (Node's `pollServerNow`). A change is announced at once. `None` when
    /// there is no such server.
    pub async fn poll_now(&self, name: &str) -> Option<Status> {
        let entry = self.engine.servers.get(name)?;
        let status = probe(&self.engine, &entry, shared_snapshot()).await;
        self.store(&entry.name, status)
    }

    /// One cycle over every server, up to `POLL_CONCURRENCY` at a time (Node's `pollServers`). A cycle that starts while another
    /// is still running does nothing.
    pub async fn poll_all(&self) {
        let Ok(_cycle) = self.cycle.try_lock() else {
            warn!("[poll] Previous cycle still running - skipping this tick.");
            return;
        };
        let entries = self.engine.servers.all();
        let gate = Arc::new(Semaphore::new(POLL_CONCURRENCY));
        let mut polls = JoinSet::new();
        for entry in entries.iter().cloned() {
            let engine = Arc::clone(&self.engine);
            let gate = Arc::clone(&gate);
            polls.spawn(async move {
                let _permit = gate.acquire_owned().await;
                let status = probe(&engine, &entry, shared_snapshot()).await;
                (entry.name, status)
            });
        }
        while let Some(done) = polls.join_next().await {
            match done {
                Ok((name, status)) => {
                    self.store(&name, status);
                }
                Err(error) => warn!("[poll] a poll task failed: {error}"),
            }
        }
    }

    /// Runs a cycle, then another every `interval`, until the handle is aborted. A cycle always finishes before the next one is
    /// counted, so cycles never overlap.
    pub fn spawn_loop(self: Arc<Self>, interval: Duration) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                self.poll_all().await;
                tokio::time::sleep(interval).await;
            }
        })
    }

    /// The latest resource figures for a server. The last sample is used while it is younger than `RESOURCE_MAX_AGE`; otherwise
    /// the programs are sampled again first (about a second). `None` when there is no such server.
    pub async fn resources(&self, name: &str) -> Option<ResourceStat> {
        self.engine.servers.get(name)?;
        if !self.resources_fresh() {
            let _sampling = self.sampling.lock().await;
            if !self.resources_fresh() {
                self.sample().await;
            }
        }
        let board = lock(&self.board);
        Some(
            board
                .resources
                .get(name)
                .cloned()
                .unwrap_or_else(|| ResourceStat::not_running(name)),
        )
    }

    fn resources_fresh(&self) -> bool {
        lock(&self.board)
            .resources_at
            .is_some_and(|at| at.elapsed() <= RESOURCE_MAX_AGE)
    }

    async fn sample(&self) {
        let samples = tokio::task::spawn_blocking(gp_platform::sample_processes)
            .await
            .unwrap_or_default();
        let entries = self.engine.servers.all();
        let stats: HashMap<String, ResourceStat> = entries
            .iter()
            .map(|entry| (entry.name.clone(), measure(entry, &samples)))
            .collect();
        let mut board = lock(&self.board);
        board.resources = stats;
        board.resources_at = Some(Instant::now());
    }

    /// Keeps a reading if its server still exists, logs a change of online flag, and announces a change to subscribers. Returns the
    /// status kept, or `None` when the server was deleted while it was being polled (Node does not write those back either).
    fn store(&self, name: &str, status: Status) -> Option<Status> {
        self.engine.servers.get(name)?;
        let news = {
            let mut board = lock(&self.board);
            let previous = board.statuses.insert(name.to_string(), status.clone());
            note_problem(&mut board, name, status.error.as_deref());
            match previous {
                Some(previous) => {
                    if previous.online != status.online {
                        info!(
                            "[poll] {name} is now {}.",
                            if status.online { "online" } else { "offline" }
                        );
                    }
                    changed(&previous, &status)
                }
                None => true,
            }
        };
        if news {
            // Nobody listening is not an error: the change simply has nowhere to go.
            let _ = self.changes.send(StatusChange {
                name: name.to_string(),
                status: status.clone(),
            });
        }
        Some(status)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::control::Tuning;
    use crate::state::test_support::{engine_in, entry, own_folder, own_program, write_servers};
    use serde_json::json;
    use std::net::TcpListener;

    const ABSENT: &str = "gp-definitely-not-running-xyz.exe";

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn sample(name: &str, cpu: f64, ram: f64, cmd: Option<&str>, ports: &[u16]) -> Sample {
        Sample {
            pid: 1,
            name: name.to_string(),
            cpu_percent: cpu,
            ram_mb: ram,
            command_line: cmd.map(str::to_string),
            listening_ports: ports.to_vec(),
        }
    }

    #[test]
    fn a_status_has_nodes_keys_and_leaves_out_what_is_unknown() {
        let status = Status {
            kind: "minecraft".into(),
            port: Some(25565),
            online: true,
            player_count: 2,
            player_list: vec!["Ann".into()],
            max_players: Some(20),
            ping: Some(12),
            session_name: None,
            error: None,
            last_checked: 5,
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["type"], "minecraft");
        assert_eq!(value["port"], 25565);
        assert_eq!(value["online"], true);
        assert_eq!(value["playerCount"], 2);
        assert_eq!(value["playerList"][0], "Ann");
        assert_eq!(value["maxplayers"], 20);
        assert_eq!(value["ping"], 12);
        assert_eq!(value["lastChecked"], 5);
        assert!(value.get("sessionName").is_none());
        assert!(value.get("error").is_none());

        let failed = Status {
            error: Some("boom".into()),
            ..Status::default()
        };
        assert_eq!(serde_json::to_value(&failed).unwrap()["error"], "boom");
    }

    #[test]
    fn a_resource_stat_uses_the_dashboard_keys() {
        let stat = ResourceStat {
            name: "A".into(),
            running: true,
            cpu_percent: 3.2,
            ram_mb: 512,
        };
        let value = serde_json::to_value(&stat).unwrap();
        assert_eq!(value["cpuPercent"], 3.2);
        assert_eq!(value["ramMB"], 512);
    }

    /// Valheim answers status queries on the port above its game port (the Node app's gamedig added that itself).
    #[test]
    fn valheim_is_queried_one_port_above_the_game_port() {
        assert_eq!(query_port_of("valheim", None, Some(8042)), Some(8043));
        assert_eq!(query_port_of("valheim", Some(9000), Some(8042)), Some(9000));
        assert_eq!(query_port_of("icarus", None, Some(8042)), Some(8042));
        assert_eq!(query_port_of("valheim", None, None), None);
    }

    #[test]
    fn valheim_names_follow_the_connections_in_the_log() {
        let log = "\
Got handshake from client 11
Got character ZDOID from Alice : 100:200
Got handshake from client 12
Got character ZDOID from Bob : 0:0
Got character ZDOID from Bob : 300:400
Got handshake from client 13
Got character ZDOID from Carol : 5:6
Closing socket 11
Got character ZDOID from Dan : -1:-2
";
        assert_eq!(connected_from_log(log), ["Bob", "Carol", "Dan"]);
    }

    #[test]
    fn a_respawn_keeps_the_first_connection_and_a_name_with_a_separator_is_whole() {
        let respawn = "Got handshake from client 1\nGot character ZDOID from Eve : 1:1\nGot handshake from client 2\nGot character ZDOID from Eve : 2:2\nClosing socket 2\n";
        assert_eq!(connected_from_log(respawn), ["Eve"]);

        let separator = "Got handshake from client 1\nGot character ZDOID from A : B : 3:4\n";
        assert_eq!(connected_from_log(separator), ["A : B"]);

        let damaged = "Got handshake from client 1\nGot character ZDOID from X : 1:x\nGot character ZDOID from : 1:1\n";
        assert!(connected_from_log(damaged).is_empty());
    }

    #[tokio::test]
    async fn valheim_names_come_from_the_end_of_the_working_folder_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = "Got handshake from client 1\nGot character ZDOID from A : 1:1\nGot handshake from client 2\nGot character ZDOID from B : 1:1\nGot handshake from client 3\nGot character ZDOID from C : 1:1\n";
        std::fs::write(dir.path().join("valheim_server.log"), log).unwrap();
        let folder = dir.path().to_string_lossy().into_owned();
        let with_working = entry(json!({ "name": "V", "type": "valheim", "workingDir": folder }));
        assert_eq!(valheim_names(&with_working, 2).await, ["B", "C"]);
        assert_eq!(valheim_names(&with_working, 9).await, ["A", "B", "C"]);

        let with_install = entry(json!({ "name": "V", "type": "valheim", "installDir": folder }));
        assert_eq!(valheim_names(&with_install, 1).await, ["C"]);

        let no_log = entry(
            json!({ "name": "V", "type": "valheim", "workingDir": folder.clone() + "/nowhere" }),
        );
        assert!(valheim_names(&no_log, 3).await.is_empty());
    }

    #[test]
    fn the_ark_and_minecraft_programs_are_told_apart_the_way_node_does() {
        let ark = entry(json!({ "name": "Ark", "type": "ark", "rconPort": 27020 }));
        let samples = vec![
            sample(
                "ArkAscendedServer.exe",
                1.0,
                100.0,
                Some("ArkAscendedServer.exe Map -RCONPort=27020"),
                &[],
            ),
            sample(
                "ArkAscendedServer.exe",
                1.0,
                100.0,
                Some("ArkAscendedServer.exe Map -RCONPort=27021"),
                &[],
            ),
            sample(
                "ShooterGameServer#2",
                0.5,
                50.0,
                Some("x -RCONPort=27020"),
                &[],
            ),
            sample("other.exe", 9.0, 9.0, Some("-RCONPort=27020"), &[]),
        ];
        assert_eq!(matching(&ark, &samples).len(), 2);

        let mc = entry(json!({ "name": "Mc", "type": "minecraft", "port": 25565 }));
        let samples = vec![
            sample("java", 2.0, 900.0, Some("java -jar other.jar"), &[25565]),
            sample("javaw", 1.0, 100.0, Some("java -jar server.jar"), &[25566]),
        ];
        let found = matching(&mc, &samples);
        assert_eq!(found.len(), 1);
        assert!((found[0].cpu_percent - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_minecraft_server_without_a_port_match_is_found_by_its_loader_version() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("variables.txt"),
            "MODLOADER=neoforge\nMODLOADER_VERSION=47.1.3\n",
        )
        .unwrap();
        let mc = entry(json!({
            "name": "Mc", "type": "minecraft", "workingDir": dir.path().to_string_lossy()
        }));
        let samples = vec![
            sample(
                "java",
                1.0,
                1.0,
                Some("java -jar server.jar --installer 47.1.3 nogui"),
                &[],
            ),
            sample(
                "java",
                1.0,
                1.0,
                Some("java -jar server.jar --installer 47.1.4 nogui"),
                &[],
            ),
        ];
        assert_eq!(matching(&mc, &samples).len(), 1);
    }

    #[test]
    fn a_process_server_is_found_by_its_name_ignoring_case_and_duplicate_suffixes() {
        let valheim =
            entry(json!({ "name": "V", "type": "valheim", "processName": "Valheim.exe" }));
        let samples = vec![
            sample("valheim", 1.0, 10.0, None, &[]),
            sample("valheim_server.exe", 1.0, 10.0, None, &[]),
            sample("Valheim#2", 1.0, 10.0, None, &[]),
        ];
        assert_eq!(matching(&valheim, &samples).len(), 2);
        let nameless = entry(json!({ "name": "N", "type": "valheim" }));
        assert!(matching(&nameless, &samples).is_empty());
    }

    #[test]
    fn a_server_measures_the_sum_of_its_programs_rounded() {
        let ark = entry(json!({ "name": "Ark", "type": "ark", "rconPort": 27020 }));
        let samples = vec![
            sample(
                "ArkAscendedServer.exe",
                1.0,
                100.4,
                Some("-RCONPort=27020"),
                &[],
            ),
            sample(
                "ArkAscendedServer.exe",
                2.2,
                200.4,
                Some("-RCONPort=27020"),
                &[],
            ),
        ];
        let stat = measure(&ark, &samples);
        assert!(stat.running);
        assert_eq!(stat.name, "Ark");
        assert!((stat.cpu_percent - 3.2).abs() < 1e-9);
        assert_eq!(stat.ram_mb, 301);

        let idle = measure(&ark, &[]);
        assert_eq!(idle, ResourceStat::not_running("Ark"));
    }

    #[test]
    fn a_change_is_a_change_of_online_count_names_or_session() {
        let base = Status {
            online: true,
            player_count: 1,
            player_list: vec!["A".into()],
            ..Status::default()
        };
        assert!(!changed(&base, &base.clone()));
        let names = Status {
            player_list: vec!["B".into()],
            ..base.clone()
        };
        assert!(changed(&base, &names));
        let count = Status {
            player_count: 2,
            ..base.clone()
        };
        assert!(changed(&base, &count));
        let offline = Status {
            online: false,
            ..base.clone()
        };
        assert!(changed(&base, &offline));
        let session = Status {
            session_name: Some("S".into()),
            ..base.clone()
        };
        assert!(changed(&base, &session));
        let ping = Status {
            ping: Some(99),
            ..base.clone()
        };
        assert!(!changed(&base, &ping), "a new ping alone is not news");
    }

    #[test]
    fn a_failing_poll_says_so_once_per_reason() {
        let mut board = Board::default();
        note_problem(&mut board, "A", Some("down"));
        note_problem(&mut board, "A", Some("down"));
        assert_eq!(board.problems.get("A").map(String::as_str), Some("down"));
        note_problem(&mut board, "A", None);
        assert!(!board.problems.contains_key("A"));
    }

    #[tokio::test]
    async fn a_poll_that_cannot_be_asked_says_why() {
        let root = tempfile::tempdir().unwrap();
        let engine = engine_in(root.path());
        let snapshot = ProcessSnapshot::new();

        let no_port = entry(json!({ "name": "Q", "type": "valheim", "method": "gamedig" }));
        let status = probe(&engine, &no_port, &snapshot).await;
        assert!(!status.online);
        assert_eq!(
            status.error.as_deref(),
            Some("no query port or game port is set")
        );

        let unknown =
            entry(json!({ "name": "U", "type": "nope", "method": "gamedig", "port": 1234 }));
        let status = probe(&engine, &unknown, &snapshot).await;
        assert_eq!(status.error.as_deref(), Some("no status query for nope"));

        let no_method = entry(json!({ "name": "M", "type": "conan" }));
        let status = probe(&engine, &no_method, &snapshot).await;
        assert!(!status.online);
        assert!(status.error.is_none());

        let no_rcon = entry(json!({ "name": "R", "type": "conan", "method": "rcon" }));
        let status = probe(&engine, &no_rcon, &snapshot).await;
        assert!(!status.online && status.error.is_none());
    }

    #[tokio::test]
    async fn a_process_poll_is_online_for_its_own_program_only() {
        let root = tempfile::tempdir().unwrap();
        let engine = engine_in(root.path());
        let snapshot = ProcessSnapshot::new();
        let me = own_program();
        let mine = entry(json!({
            "name": "Mine", "type": "conan", "method": "process", "processName": me.name,
            "installDir": own_folder().to_string_lossy(),
        }));
        let status = probe(&engine, &mine, &snapshot).await;
        assert!(status.online, "{status:?}");
        assert_eq!(status.port, None);

        let absent = entry(json!({
            "name": "Absent", "type": "conan", "method": "process", "processName": ABSENT,
            "installDir": own_folder().to_string_lossy(),
        }));
        assert!(!probe(&engine, &absent, &snapshot).await.online);
    }

    #[tokio::test]
    async fn a_failed_poll_drops_the_last_player_list() {
        let root = tempfile::tempdir().unwrap();
        write_servers(
            root.path(),
            json!([{ "name": "Q", "type": "valheim", "method": "gamedig" }]),
        );
        let poller = Poller::new(Arc::new(engine_in(root.path())));
        let before = Status {
            online: true,
            player_count: 2,
            player_list: vec!["Ann".into(), "Ben".into()],
            ..Status::default()
        };
        poller.store("Q", before);
        let status = poller.poll_now("Q").await.unwrap();
        assert!(!status.online);
        assert_eq!(status.player_count, 0);
        assert!(status.player_list.is_empty());
        assert!(status.error.is_some());
    }

    #[tokio::test]
    async fn the_board_knows_the_servers_that_exist_and_drops_the_rest() {
        let root = tempfile::tempdir().unwrap();
        write_servers(
            root.path(),
            json!([
                { "name": "One", "type": "conan", "port": 2456, "method": "process", "processName": ABSENT },
                { "name": "Two", "type": "conan", "method": "process", "processName": ABSENT }
            ]),
        );
        let poller = Poller::new(Arc::new(engine_in(root.path())));
        assert!(poller.status("Three").is_none());
        let unchecked = poller.status("One").unwrap();
        assert!(!unchecked.online);
        assert_eq!(unchecked.last_checked, 0, "not checked yet");
        assert_eq!(unchecked.port, Some(2456));

        poller.poll_all().await;
        let all = poller.all();
        assert_eq!(all.len(), 2);
        assert!(all
            .values()
            .all(|s| !s.online && s.error.is_none() && s.last_checked > 0));

        write_servers(root.path(), json!([{ "name": "Two", "type": "conan" }]));
        let all = poller.all();
        assert_eq!(all.keys().collect::<Vec<_>>(), [&"Two".to_string()]);
        assert!(poller.status("One").is_none());
    }

    #[tokio::test]
    async fn the_first_reading_is_announced_and_an_unchanged_one_is_not() {
        let root = tempfile::tempdir().unwrap();
        write_servers(
            root.path(),
            json!([{ "name": "One", "type": "conan", "method": "process", "processName": ABSENT }]),
        );
        let poller = Poller::new(Arc::new(engine_in(root.path())));
        let mut changes = poller.subscribe();

        poller.poll_now("One").await.unwrap();
        let first = changes.try_recv().expect("the first reading is announced");
        assert_eq!(first.name, "One");
        assert!(!first.status.online);

        poller.poll_now("One").await.unwrap();
        assert!(changes.try_recv().is_err(), "the same reading is not news");
    }

    #[tokio::test]
    async fn resources_are_known_for_servers_that_exist_only() {
        let root = tempfile::tempdir().unwrap();
        write_servers(
            root.path(),
            json!([{ "name": "One", "type": "conan", "processName": ABSENT }]),
        );
        let poller = Poller::new(Arc::new(engine_in(root.path())));
        assert!(poller.resources("Nope").await.is_none());
        let stat = poller.resources("One").await.unwrap();
        assert_eq!(stat, ResourceStat::not_running("One"));
    }

    /// The fake game the lifecycle tests run, found next to this test binary (cargo builds it for the package's tests).
    fn fakegame_exe() -> PathBuf {
        let image = if cfg!(windows) {
            "fakegame.exe"
        } else {
            "fakegame"
        };
        // The test binary sits in a deps or build folder under target/<profile>, where the bin is built beside it.
        let me = std::env::current_exe().expect("the test binary has a path");
        let exe = me
            .ancestors()
            .map(|folder| folder.join(image))
            .find(|candidate| candidate.is_file())
            .unwrap_or_else(|| me.parent().unwrap_or(&me).join(image));
        assert!(
            exe.exists(),
            "build the fakegame binary first: {}",
            exe.display()
        );
        exe
    }

    struct Fake {
        root: tempfile::TempDir,
        engine: Arc<Engine>,
        port: u16,
        entry: ServerEntry,
    }

    impl Fake {
        fn new() -> Fake {
            let root = tempfile::tempdir().unwrap();
            let image = if cfg!(windows) {
                "fakegame.exe"
            } else {
                "fakegame"
            };
            let dir = root.path().join("fake");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(fakegame_exe(), dir.join(image)).unwrap();
            std::fs::write(dir.join("players.txt"), "Alice\nBob\n").unwrap();
            let port = free_port();
            let folder = dir.to_string_lossy().into_owned();
            let spec = json!({
                "name": "Fake", "type": "conan", "method": "rcon",
                "rconPort": port, "rconPassword": "pw", "processName": image,
                "installDir": folder,
                "launch": {
                    "exe": dir.join(image).to_string_lossy(),
                    "argv": ["--home", folder, "--rcon", port.to_string()],
                    "cwd": folder,
                },
            });
            write_servers(root.path(), json!([spec.clone()]));
            let server = entry(spec);
            let mut engine = engine_in(root.path());
            engine.default_window_mode = Arc::new(|| "windowless".to_string());
            engine.tuning = Tuning {
                early_exit_window: Duration::from_millis(1500),
                poll: Duration::from_millis(100),
                save_settle: Duration::from_millis(50),
                rcon_stop_timeout: Duration::from_secs(3),
                rcon_command_timeout: Duration::from_secs(3),
                telnet_timeout: Duration::from_secs(1),
                telnet_settle: Duration::from_millis(50),
                grace_override: Some(Duration::from_secs(2)),
                script_window: Duration::from_millis(1500),
            };
            Fake {
                root,
                engine: Arc::new(engine),
                port,
                entry: server,
            }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            // Whatever a failed test left running must not outlive it.
            let root = self.root.path().to_string_lossy().into_owned();
            let image = if cfg!(windows) {
                "fakegame.exe"
            } else {
                "fakegame"
            };
            for p in gp_platform::find_by_name(image) {
                if p.exe
                    .as_ref()
                    .is_some_and(|e| e.to_string_lossy().starts_with(&root))
                {
                    gp_platform::kill_tree(p.pid);
                }
            }
        }
    }

    async fn wait_for_port(port: u16) -> bool {
        let end = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < end {
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[tokio::test]
    async fn rcon_polling_follows_a_fake_game_from_start_to_stop() {
        let fx = Fake::new();
        let poller = Poller::new(Arc::clone(&fx.engine));
        let mut changes = poller.subscribe();

        let first = poller.poll_now("Fake").await.expect("a known server");
        assert!(!first.online, "{first:?}");
        let announced = changes.try_recv().expect("the first reading is announced");
        assert!(!announced.status.online);

        fx.engine.start(&fx.entry).await.unwrap();
        assert!(wait_for_port(fx.port).await, "the fake game never listened");
        let up = poller.poll_now("Fake").await.unwrap();
        assert!(up.online, "{up:?}");
        assert_eq!(up.player_list, ["Alice", "Bob"]);
        assert_eq!(up.player_count, 2);
        assert!(up.ping.is_some());
        let change = changes.try_recv().expect("coming online is announced");
        assert!(change.status.online);

        poller.poll_now("Fake").await.unwrap();
        assert!(changes.try_recv().is_err(), "the same reading is not news");

        fx.engine.stop(&fx.entry).await.unwrap();
        let mut went_offline = None;
        for _ in 0..100 {
            let status = poller.poll_now("Fake").await.unwrap();
            if !status.online {
                went_offline = Some(status);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let down = went_offline.expect("the fake game went offline");
        assert!(down.player_list.is_empty() && down.player_count == 0);
        let mut last = None;
        while let Ok(change) = changes.try_recv() {
            last = Some(change);
        }
        assert!(!last.expect("going offline is announced").status.online);
    }
}
