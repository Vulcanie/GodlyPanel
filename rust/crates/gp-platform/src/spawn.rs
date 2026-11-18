//! Starting a server's program so that it outlives the panel and writes to its log.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// What it takes to start one server program.
pub struct SpawnSpec<'a> {
    pub exe: &'a str,
    /// One argument line, as the game's own docs write it. Windows passes it to the program exactly as written
    /// (Node's windowsVerbatimArguments). Linux splits it like a shell would when `argv` is empty.
    pub args_line: Option<&'a str>,
    /// An argument list. Preferred on Linux; on Windows only used when there is no `args_line`.
    pub argv: &'a [String],
    pub cwd: &'a Path,
    /// Added to the panel's own environment.
    pub env: &'a BTreeMap<String, String>,
    /// `low`, `belowNormal`, `normal`, `aboveNormal`, `high` or `realtime`, as the launch recipe says. Unknown values are ignored.
    pub priority: Option<&'a str>,
    /// Where standard output and error go. Opened by the caller (append mode) so the caller owns rotation.
    pub log: File,
}

/// Start the program with no window, no input, and output to the log. The returned child is not tied to the panel:
/// it does not stop when the panel does (Windows: its own process group, no console window; Linux: its own process group).
pub fn spawn_server(spec: SpawnSpec<'_>) -> io::Result<Child> {
    let SpawnSpec { log, .. } = &spec;
    let mut cmd = build_command(&spec);
    cmd.current_dir(spec.cwd)
        .envs(spec.env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log.try_clone()?));
    configure_platform(&mut cmd, &spec);
    cmd.spawn()
}

/// The command to run. On Linux a priority is applied by running the program through `nice`, which replaces itself with the
/// program (same process id), since changing priority from outside needs unsafe or a system call we do not use.
#[cfg(unix)]
fn build_command(spec: &SpawnSpec<'_>) -> Command {
    let nice = match spec.priority {
        Some("low") => Some(19),
        Some("belowNormal") => Some(10),
        Some("aboveNormal") => Some(-5),
        Some("high") => Some(-10),
        Some("realtime") => Some(-20),
        _ => None,
    };
    match nice {
        Some(n) => {
            let mut c = Command::new("nice");
            c.args(["-n", &n.to_string(), "--", spec.exe]);
            c
        }
        None => Command::new(spec.exe),
    }
}

#[cfg(windows)]
fn build_command(spec: &SpawnSpec<'_>) -> Command {
    Command::new(spec.exe)
}

#[cfg(windows)]
fn configure_platform(cmd: &mut Command, spec: &SpawnSpec<'_>) {
    use std::os::windows::process::CommandExt;
    // No console window, and a process group of its own so a Ctrl+C aimed at the panel does not reach the game.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    // The priority class is part of the creation flags on Windows.
    let class: u32 = match spec.priority {
        Some("low") => 0x0000_0040,
        Some("belowNormal") => 0x0000_4000,
        Some("aboveNormal") => 0x0000_8000,
        Some("high") => 0x0000_0080,
        Some("realtime") => 0x0000_0100,
        _ => 0,
    };
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | class);
    match spec.args_line.filter(|l| !l.trim().is_empty()) {
        // Rust would otherwise re-quote each piece, which changes what the game sees for things like -Key="a b".
        Some(line) => {
            cmd.raw_arg(line);
        }
        None => {
            cmd.args(spec.argv);
        }
    }
}

#[cfg(unix)]
fn configure_platform(cmd: &mut Command, spec: &SpawnSpec<'_>) {
    use std::os::unix::process::CommandExt;
    // Its own process group: Ctrl+C in the terminal that runs the panel does not reach the game, and a stop signal to
    // the group reaches a launcher script's children too.
    cmd.process_group(0);
    if spec.argv.is_empty() {
        cmd.args(tokenize_args(spec.args_line.unwrap_or("")));
    } else {
        cmd.args(spec.argv);
    }
}

/// Split a command-line string into arguments, honouring double and single quotes (what a shell does, minus expansion).
pub fn tokenize_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    // `has` is true once an argument started, so an empty quoted pair ("") still yields an empty argument.
    let mut has = false;
    for ch in text.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                has = true;
            }
            None if ch.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                has = false;
            }
            None => {
                cur.push(ch);
                has = true;
            }
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn tokenizes_like_the_node_helper() {
        assert_eq!(tokenize_args("-a  -b"), vec!["-a", "-b"]);
        assert_eq!(
            tokenize_args(r#"-Name="My Server" 'x y' ''"#),
            vec!["-Name=My Server", "x y", ""]
        );
        assert!(tokenize_args("   ").is_empty());
    }

    #[test]
    fn starts_a_program_and_captures_its_output_in_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("out.log");
        let log = File::create(&log_path).unwrap();
        let env = BTreeMap::from([("GP_TEST_VALUE".to_string(), "hello".to_string())]);
        #[cfg(windows)]
        let (exe, line, argv): (&str, Option<&str>, Vec<String>) =
            ("cmd", Some(r#"/d /c echo %GP_TEST_VALUE%"#), Vec::new());
        #[cfg(unix)]
        let (exe, line, argv): (&str, Option<&str>, Vec<String>) = (
            "sh",
            None,
            vec!["-c".to_string(), "echo $GP_TEST_VALUE".to_string()],
        );
        let mut child = spawn_server(SpawnSpec {
            exe,
            args_line: line,
            argv: &argv,
            priority: None,
            cwd: dir.path(),
            env: &env,
            log,
        })
        .unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(&log_path).unwrap().trim(), "hello");
    }
}
