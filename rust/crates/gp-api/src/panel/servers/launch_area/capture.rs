//! Copies a server's launch out of the program that is running it (Node's `services/launchCapture.js`), for servers whose start
//! script cannot be read: when the server runs, the operating system knows how it was started. The process is found the way the
//! stats matcher finds it (Node's `findMatches`), or else by the program that listens on the server's own ports.

use std::path::Path;

use gp_platform::{list_processes, port_owners};
use regex::Regex;
use serde_json::{json, Value};

/// One running program in the shape the matcher reads (Node's Windows CIM names, with the `.exe` already taken off the name).
#[derive(Debug, Clone)]
pub(crate) struct Running {
    pub pid: u32,
    pub name: String,
    pub exe: String,
    pub command_line: String,
}

/// Node's `captureLaunch`: the launch read from the running program, with the notes the owner should see, or the reason it failed.
pub(crate) fn capture_launch(server: &Value) -> Value {
    let processes = running_programs();
    let mut matches: Vec<Running> = find_matches(server, &processes)
        .into_iter()
        .filter(|p| !p.exe.is_empty() && !p.command_line.is_empty())
        .collect();

    // Not recognised by name or command line (a Minecraft server the panel made, for one): the program on the server's own ports.
    if matches.is_empty() {
        let ports: Vec<u16> = ["rconPort", "port", "queryPort"]
            .iter()
            .filter_map(|key| server.get(*key).and_then(Value::as_u64))
            .filter_map(|p| u16::try_from(p).ok())
            .collect();
        let owners = port_owners(&ports);
        matches = processes
            .iter()
            .filter(|p| owners.contains(&p.pid) && !p.exe.is_empty() && !p.command_line.is_empty())
            .cloned()
            .collect();
    }

    let Some(first) = matches.first() else {
        return json!({
            "ok": false,
            "reason": "That server isn't running (or couldn't be recognised), so there's nothing to copy. Start it the way you normally do, then try again.",
        });
    };
    let exe = first.exe.clone();
    let args = arguments_of(&first.command_line, &exe);
    let mut notes: Vec<String> = Vec::new();
    if matches.len() > 1 {
        notes.push(format!(
            "{} processes matched; the first was used.",
            matches.len()
        ));
    }
    // ServerPackCreator's start.ps1 rewrites user_jvm_args.txt from variables.txt on every start.
    if args.to_ascii_lowercase().contains("@user_jvm_args.txt") {
        notes.push(
            "This uses user_jvm_args.txt as it is now. Your start script rewrites that file from variables.txt each time it runs, so in No window mode a change to the memory settings in variables.txt won't apply until you edit user_jvm_args.txt too.".to_string(),
        );
    }
    notes.push("Environment variables your start script sets aren't visible from outside, so they aren't copied.".to_string());

    let cwd = match server
        .get("workingDir")
        .and_then(Value::as_str)
        .filter(|w| !w.is_empty())
    {
        Some(dir) => dir.to_string(),
        None => Path::new(&exe)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    };
    json!({
        "ok": true,
        "launch": { "exe": exe, "args": args, "cwd": cwd },
        "notes": notes,
    })
}

/// Every running program. A list that cannot be read is empty, so nothing is taken for a match.
fn running_programs() -> Vec<Running> {
    list_processes()
        .into_iter()
        .filter(|p| !p.name.is_empty())
        .map(|p| Running {
            pid: p.pid,
            name: strip_suffix_ci(&p.name, ".exe").to_string(),
            exe: p.exe.map(|e| e.display().to_string()).unwrap_or_default(),
            command_line: p.command_line.unwrap_or_default(),
        })
        .collect()
}

/// Node's `argumentsOf`: everything after the program name on a command line.
pub(crate) fn arguments_of(command_line: &str, exe: &str) -> String {
    let line = command_line.trim();
    if let Some(rest) = line.strip_prefix('"') {
        return match rest.find('"') {
            Some(close) => rest[close + 1..].trim().to_string(),
            None => String::new(),
        };
    }
    // Unquoted: the full path (which may contain spaces) or, failing that, a bare name.
    if !exe.is_empty() {
        if let Some(head) = line.get(..exe.len()) {
            if head.eq_ignore_ascii_case(exe) {
                return line[exe.len()..].trim().to_string();
            }
        }
    }
    match line.find(char::is_whitespace) {
        Some(space) => line[space..].trim().to_string(),
        None => String::new(),
    }
}

/// Node's `findMatches` for the processes this module needs: a Minecraft server's java, an ARK map's program, or the program
/// named in the server's record. The listening-port rule of the stats matcher needs listening ports this list does not carry.
pub(crate) fn find_matches(server: &Value, processes: &[Running]) -> Vec<Running> {
    let kind = server
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "minecraft" {
        return processes
            .iter()
            .filter(|p| minecraft_match(server, p))
            .cloned()
            .collect();
    }
    if kind == "ark" {
        return processes
            .iter()
            .filter(|p| ark_match(server, p))
            .cloned()
            .collect();
    }
    let process_name = server
        .get("processName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if process_name.is_empty() {
        return Vec::new();
    }
    let base = strip_suffix_ci(process_name, ".exe").to_ascii_lowercase();
    processes
        .iter()
        .filter(|p| strip_hash(&p.name).eq_ignore_ascii_case(&base))
        .cloned()
        .collect()
}

/// Node's `isMatchForMinecraft`: a Java program running this server's `server.jar`, told apart by the loader version in its folder.
fn minecraft_match(server: &Value, proc_: &Running) -> bool {
    let cmd = proc_.command_line.as_str();
    let cmd_lower = cmd.to_ascii_lowercase();
    let is_java = proc_.name.to_ascii_lowercase().contains("java");
    if !is_java
        || !(cmd_lower.contains("server.jar") || cmd_lower.contains("fabric-server-launcher"))
    {
        return false;
    }
    if cmd_lower.contains("fabric-server-launcher") {
        // Fabric packs use their own launcher jar: the server's own start script is the one that names it.
        return server
            .get("startScriptPath")
            .and_then(Value::as_str)
            .and_then(|path| std::fs::read_to_string(path).ok())
            .is_some_and(|text| text.to_ascii_lowercase().contains("fabric-server-launcher"));
    }
    match modloader_version(server) {
        Some(version) => cmd.contains(&format!("--installer {version}")),
        None => false,
    }
}

/// The loader version the server's own `variables.txt` names (Node's `readNeoForgeLoaderVersion`).
fn modloader_version(server: &Value) -> Option<String> {
    let dir = server
        .get("workingDir")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())?;
    let text = std::fs::read_to_string(Path::new(dir).join("variables.txt")).ok()?;
    text.lines()
        .find_map(|line| {
            line.strip_prefix("MODLOADER_VERSION=")
                .filter(|v| !v.is_empty())
        })
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Node's `isMatchForArk`: an ARK program whose command line carries this map's RCON port.
fn ark_match(server: &Value, proc_: &Running) -> bool {
    let name_ok = Regex::new(r"(?i)^(ArkAscendedServer|ShooterGameServer)(#\d+)?$")
        .is_ok_and(|r| r.is_match(&proc_.name));
    if !name_ok {
        return false;
    }
    let port = match server.get("rconPort") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => return false,
    };
    proc_.command_line.contains(&format!("-RCONPort={port}"))
}

/// A name without a trailing `#n` (the counter the performance class adds to duplicates).
fn strip_hash(name: &str) -> &str {
    match name.rfind('#') {
        Some(at)
            if !name[at + 1..].is_empty() && name[at + 1..].bytes().all(|b| b.is_ascii_digit()) =>
        {
            &name[..at]
        }
        _ => name,
    }
}

fn strip_suffix_ci<'a>(text: &'a str, suffix: &str) -> &'a str {
    match text.get(text.len().saturating_sub(suffix.len())..) {
        Some(tail) if tail.eq_ignore_ascii_case(suffix) => &text[..text.len() - suffix.len()],
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_follow_a_quoted_program() {
        assert_eq!(
            arguments_of(
                "\"C:\\Games\\a b\\srv.exe\" -log -port=1",
                "C:\\Games\\a b\\srv.exe"
            ),
            "-log -port=1"
        );
        assert_eq!(arguments_of("\"unterminated", "x"), "");
    }

    #[test]
    fn arguments_follow_an_unquoted_path_or_name() {
        assert_eq!(
            arguments_of("C:\\srv\\x.exe  -a -b", "C:\\srv\\x.exe"),
            "-a -b"
        );
        assert_eq!(arguments_of("x.exe -a", ""), "-a");
        assert_eq!(arguments_of("x.exe", ""), "");
    }

    #[test]
    fn a_named_process_matches_with_its_duplicate_counter() {
        let server = json!({ "type": "valheim", "processName": "valheim_server.exe" });
        let procs = vec![
            Running {
                pid: 1,
                name: "valheim_server#1".into(),
                exe: "x".into(),
                command_line: "x".into(),
            },
            Running {
                pid: 2,
                name: "other".into(),
                exe: "y".into(),
                command_line: "y".into(),
            },
        ];
        let found = find_matches(&server, &procs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, 1);
    }

    #[test]
    fn an_ark_map_is_told_apart_by_its_rcon_port() {
        let server = json!({ "type": "ark", "rconPort": 27025 });
        let procs = vec![
            Running {
                pid: 1,
                name: "ArkAscendedServer".into(),
                exe: "x".into(),
                command_line: "a -RCONPort=27025".into(),
            },
            Running {
                pid: 2,
                name: "ArkAscendedServer".into(),
                exe: "x".into(),
                command_line: "a -RCONPort=27026".into(),
            },
        ];
        let found = find_matches(&server, &procs);
        assert_eq!(found.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![1]);
    }
}
