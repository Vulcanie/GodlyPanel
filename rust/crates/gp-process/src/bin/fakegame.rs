//! Stand-in game server for tests: the Rust port of `tests/helpers/fakeGame.js`.
//!
//! It answers Source RCON (Conan's habit of replying with the request id minus one unless
//! `--standard-rcon` is given), saves the world and exits on Shutdown/stop/DoExit, keeps a
//! world file and a game log under `<home>/ConanSandbox/Saved`, and lists the players named in
//! `<home>/players.txt`. It also has misbehaviours for tests: `--crash-after`, `--ignore-stop`,
//! `--slow-stop`, `--game-port`, `--spam-log`. `--lock-log` is accepted and does nothing.
//!
//! Std only. It never touches anything outside the folder it is given.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Shared settings and state for the whole process.
struct App {
    home: PathBuf,
    password: String,
    standard_rcon: bool,
    ignore_stop: bool,
    slow_stop: Duration,
    /// Set by the `hang` command: the RCON listener closes and no client gets answers any more.
    hung: AtomicBool,
}

impl App {
    fn saved(&self) -> PathBuf {
        self.home.join("ConanSandbox").join("Saved")
    }

    fn log(&self, line: &str) {
        let dir = self.saved().join("Logs");
        let _ = fs::create_dir_all(&dir);
        append(&dir.join("game.log"), &format!("{} {}\n", now_secs(), line));
    }

    fn append_world(&self, text: &str) {
        append(&self.saved().join("world.sav"), text);
    }

    fn players(&self) -> Vec<String> {
        fs::read_to_string(self.home.join("players.txt"))
            .map(|text| {
                text.lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// One entry of banned-players.json, whitelist.json or ops.json.
struct Entry {
    uuid: String,
    name: String,
    reason: Option<String>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let mut rcon_port: u16 = value(&args, "rcon")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut password = value(&args, "password").unwrap_or_else(|| "pw".to_string());
    let home = value(&args, "home")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    // With no RCON port given, take it (and the password) from Game.ini, as the Node script does.
    if rcon_port == 0 {
        let ini = home
            .join("ConanSandbox")
            .join("Saved")
            .join("Config")
            .join("WindowsServer")
            .join("Game.ini");
        if let Ok(text) = fs::read_to_string(ini) {
            if let Some(port) = ini_value(&text, "RconPort").and_then(|v| v.parse().ok()) {
                rcon_port = port;
            }
            if let Some(pw) = ini_value(&text, "RconPassword").filter(|v| !v.is_empty()) {
                password = pw;
            }
        }
    }

    let app = Arc::new(App {
        home: home.clone(),
        password,
        standard_rcon: has_flag(&args, "standard-rcon"),
        ignore_stop: has_flag(&args, "ignore-stop"),
        slow_stop: Duration::from_millis(
            value(&args, "slow-stop")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        ),
        hung: AtomicBool::new(false),
    });

    let _ = fs::create_dir_all(app.saved().join("Logs"));
    let world = app.saved().join("world.sav");
    if !world.exists() {
        let _ = fs::write(&world, "world v1\n");
    }
    app.log(&format!("server starting on rcon {rcon_port}"));

    let crash_after: u64 = value(&args, "crash-after")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if crash_after > 0 {
        let app = Arc::clone(&app);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(crash_after));
            app.log("crashing on purpose");
            std::process::exit(1);
        });
    }

    if let Some(port) = value(&args, "game-port").and_then(|v| v.parse::<u16>().ok()) {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => {
                // Accept and drop, so port-owner lookups can find this program.
                thread::spawn(move || for _conn in listener.incoming() {});
            }
            Err(e) => {
                eprintln!("fakegame: cannot listen on game port {port}: {e}");
                std::process::exit(1);
            }
        }
    }

    if has_flag(&args, "spam-log") {
        thread::spawn(|| {
            let mut n: u64 = 0;
            loop {
                n += 1;
                say(&format!("spam line {n}"));
                thread::sleep(Duration::from_millis(20));
            }
        });
    }

    if rcon_port != 0 {
        match TcpListener::bind(("127.0.0.1", rcon_port)) {
            Ok(listener) => {
                app.log("rcon listening");
                let app = Arc::clone(&app);
                thread::spawn(move || accept_loop(listener, app));
            }
            Err(e) => {
                eprintln!("fakegame: cannot listen on rcon port {rcon_port}: {e}");
                std::process::exit(1);
            }
        }
    }

    say("fakegame ready");
    loop {
        thread::sleep(Duration::from_secs(1));
    }
}

/// Accept RCON clients, one thread each, until `hang` closes the listener.
fn accept_loop(listener: TcpListener, app: Arc<App>) {
    let _ = listener.set_nonblocking(true);
    loop {
        if app.hung.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let app = Arc::clone(&app);
                thread::spawn(move || handle_client(stream, app));
            }
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
    // The listener is dropped here, so the port stops accepting connections.
}

fn handle_client(mut stream: TcpStream, app: Arc<App>) {
    let _ = stream.set_nonblocking(false);
    loop {
        let Ok((id, kind, body)) = read_packet(&mut stream) else {
            return;
        };
        if app.hung.load(Ordering::SeqCst) {
            return;
        }

        if kind == 3 {
            // Auth: the Node script answers success with the request id (standard) or 0, failure with -1.
            let auth_id = if body != app.password {
                -1
            } else if app.standard_rcon {
                id
            } else {
                0
            };
            send(&mut stream, auth_id, 2, "");
            continue;
        }

        app.log(&format!("rcon: {body}"));
        let reply_id = if app.standard_rcon {
            id
        } else {
            id.wrapping_sub(1)
        };

        if is_stop(&body) {
            if app.ignore_stop {
                send(&mut stream, reply_id, 2, "ok");
                continue;
            }
            let _ = stream.shutdown(Shutdown::Both);
            finish(&app);
        }
        if body == "crash" {
            app.log("crashing");
            std::process::exit(1);
        }
        if body == "hang" {
            app.log("hanging: no longer answering");
            app.hung.store(true, Ordering::SeqCst);
            return;
        }

        let mut reply = "ok".to_string();
        if is_save(&body) {
            app.append_world("saved on command\n");
        }
        if let Some(admin) = admin_command(&app, &body) {
            reply = admin;
        }
        if body.eq_ignore_ascii_case("listplayers") {
            reply = app
                .players()
                .iter()
                .enumerate()
                .map(|(i, p)| format!("{i}. {p}, {}", 1000 + i))
                .collect::<Vec<_>>()
                .join("\n");
        }
        send(&mut stream, reply_id, 2, &reply);
    }
}

/// Log the stop, wait for `--slow-stop`, save on exit, then exit (the Node script waits 150 ms
/// for the socket to flush before exiting).
fn finish(app: &App) -> ! {
    app.log("server stopping");
    thread::sleep(app.slow_stop);
    app.append_world("saved on exit\n");
    thread::sleep(Duration::from_millis(150));
    std::process::exit(0);
}

fn is_stop(body: &str) -> bool {
    ["shutdown", "stop", "doexit"]
        .iter()
        .any(|w| body.eq_ignore_ascii_case(w))
}

fn is_save(body: &str) -> bool {
    ["saveworld", "save-all flush", "save"]
        .iter()
        .any(|w| body.eq_ignore_ascii_case(w))
}

/// Read one Source RCON packet: little-endian i32 size, i32 id, i32 type, body, two NULs.
fn read_packet(stream: &mut TcpStream) -> io::Result<(i32, i32, String)> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let length = i32::from_le_bytes(len_buf);
    if !(10..=(1 << 20)).contains(&length) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad packet size",
        ));
    }
    let n = length as usize;
    let mut buf = vec![0u8; n];
    stream.read_exact(&mut buf)?;
    let id = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let kind = i32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let body = String::from_utf8_lossy(&buf[8..n - 2]).into_owned();
    Ok((id, kind, body))
}

fn packet(id: i32, kind: i32, body: &str) -> Vec<u8> {
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(14 + bytes.len());
    out.extend_from_slice(&(10 + bytes.len() as i32).to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(&[0, 0]);
    out
}

fn send(stream: &mut TcpStream, id: i32, kind: i32, body: &str) {
    let _ = stream.write_all(&packet(id, kind, body));
}

/// What a Minecraft server answers to its player-admin commands, and the files it keeps them in.
fn admin_command(app: &App, body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let (cmd, rest) = [
        "whitelist add",
        "whitelist remove",
        "kick",
        "ban",
        "pardon",
        "op",
        "deop",
    ]
    .iter()
    .find_map(|cmd| {
        let tail = lower.strip_prefix(cmd)?.strip_prefix(' ')?;
        Some((*cmd, &body[body.len() - tail.len()..]))
    })?;
    let (name, reason) = match rest.split_once(' ') {
        Some((name, reason)) => (name, Some(reason)),
        None => (rest, None),
    };
    if name.is_empty() {
        return None;
    }
    let reason = reason.filter(|r| !r.is_empty()).map(str::to_string);

    if cmd == "kick" {
        return Some(if app.players().iter().any(|p| p == name) {
            format!(
                "Kicked {name}{}",
                reason.map(|r| format!(": {r}")).unwrap_or_default()
            )
        } else {
            "No player was found".to_string()
        });
    }

    let file = match cmd {
        "ban" | "pardon" => "banned-players.json",
        "whitelist add" | "whitelist remove" => "whitelist.json",
        _ => "ops.json",
    };
    let path = app.home.join(file);
    let mut list = read_list(&path);
    let at = list.iter().position(|e| e.name == name);

    if matches!(cmd, "ban" | "whitelist add" | "op") {
        if at.is_some() {
            return Some("Nothing changed. That player is already on the list".to_string());
        }
        let is_ban = cmd == "ban";
        list.push(Entry {
            uuid: format!("00000000-0000-0000-0000-{:012}", list.len()),
            name: name.to_string(),
            reason: is_ban.then(|| reason.unwrap_or_else(|| "Banned by an operator.".to_string())),
        });
        write_list(&path, &list);
        return Some(if is_ban {
            format!("Banned {name}")
        } else {
            format!("Added {name}")
        });
    }

    match at {
        None => Some("Nothing changed. That player is not on the list".to_string()),
        Some(i) => {
            list.remove(i);
            write_list(&path, &list);
            Some(format!("Removed {name}"))
        }
    }
}

/// Read a list file written in the pretty-printed form this program (and the Node script) writes.
fn read_list(path: &Path) -> Vec<Entry> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.split('{')
        .skip(1)
        .filter_map(|obj| {
            Some(Entry {
                uuid: json_field(obj, "uuid").unwrap_or_default(),
                name: json_field(obj, "name")?,
                reason: json_field(obj, "reason"),
            })
        })
        .collect()
}

fn write_list(path: &Path, list: &[Entry]) {
    if list.is_empty() {
        let _ = fs::write(path, "[]");
        return;
    }
    let mut out = String::from("[\n");
    for (i, e) in list.iter().enumerate() {
        out.push_str(&format!(
            "  {{\n    \"uuid\": \"{}\",\n    \"name\": \"{}\"",
            json_escape(&e.uuid),
            json_escape(&e.name)
        ));
        if let Some(reason) = &e.reason {
            out.push_str(&format!(",\n    \"reason\": \"{}\"", json_escape(reason)));
        }
        out.push_str("\n  }");
        out.push_str(if i + 1 < list.len() { ",\n" } else { "\n" });
    }
    out.push(']');
    let _ = fs::write(path, out);
}

/// The string value of `"key": "..."` inside one JSON object's text.
fn json_field(obj: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let after = &obj[obj.find(&needle)? + needle.len()..];
    let after = after
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = after.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            _ => out.push(c),
        }
    }
    None
}

fn json_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The value of `Key = value` at the start of a line of an INI file.
fn ini_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let t = line.trim_start();
        let rest = t
            .get(..key.len())
            .filter(|head| head.eq_ignore_ascii_case(key))
            .map(|_| &t[key.len()..])?;
        Some(rest.trim_start().strip_prefix('=')?.trim().to_string())
    })
}

/// The argument after `--name`, if given.
fn value(args: &[String], name: &str) -> Option<String> {
    let flag = format!("--{name}");
    let i = args.iter().position(|a| *a == flag)?;
    args.get(i + 1).cloned()
}

fn has_flag(args: &[String], name: &str) -> bool {
    let flag = format!("--{name}");
    args.contains(&flag)
}

fn append(path: &Path, text: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(text.as_bytes());
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Print a line on stdout (the panel redirects it to its log) and flush. Ignores a closed pipe.
fn say(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}
