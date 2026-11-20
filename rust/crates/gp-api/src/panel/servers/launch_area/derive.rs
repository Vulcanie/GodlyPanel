//! Works out, from a server's start script, the program it ultimately runs, so the panel can start that program with no window
//! (Node's `services/batchLaunch.js`, `deriveLaunch`). A small, conservative reader of the batch lines start scripts use, not an
//! interpreter: anything it does not understand is refused, and the owner fills the launch details in by hand.
//!
//! The players area's window routes read the launch through `derive_launch`.

use std::path::{Component, Path, PathBuf};

use regex::{Regex, RegexBuilder};
use serde_json::{json, Map, Value};

/// How many scripts deep a start script may start another (Node's `MAX_DEPTH`).
const MAX_DEPTH: usize = 3;

/// The launch line as the script gives it, before it is stored.
#[derive(Clone, Debug)]
struct Launch {
    exe: String,
    args: String,
    cwd: PathBuf,
    priority: Option<&'static str>,
}

/// A file the script writes before it starts the program (Node's `files`).
#[derive(Debug)]
struct LaunchFile {
    path: PathBuf,
    text: String,
}

/// The result of a successful derivation: the launch record (as the server record stores it) and what a direct launch would skip.
pub(crate) struct Derived {
    pub launch: Value,
    pub skipped: Vec<String>,
}

/// Why a script cannot be reproduced: a line the reader refuses, or a file it could not read.
enum Failure {
    Unsupported(String),
    Read(String),
}

type Step<T> = Result<T, Failure>;

fn unsupported<T>(message: impl Into<String>) -> Step<T> {
    Err(Failure::Unsupported(message.into()))
}

/// Node's `state`: the variables set so far, what was skipped, the program found, and the files to write.
#[derive(Default)]
struct State {
    env: Vec<(String, String)>,
    skipped: Vec<String>,
    launch: Option<Launch>,
    files: Vec<LaunchFile>,
}

impl State {
    fn skip(&mut self, what: &str) {
        if !self.skipped.iter().any(|s| s == what) {
            self.skipped.push(what.to_string());
        }
    }

    fn var(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn set(&mut self, name: &str, value: String) {
        match self.env.iter_mut().find(|(key, _)| key == name) {
            Some(slot) => slot.1 = value,
            None => self.env.push((name.to_string(), value)),
        }
    }
}

/// Node's `deriveLaunch`: reads the start script and the program it starts. `Err` carries the reason in words for the owner.
pub(crate) fn derive_launch(script: &str, working_dir: Option<&str>) -> Result<Derived, String> {
    let script_path = PathBuf::from(script);
    if script.is_empty() || !script_path.exists() {
        return Err("The start script couldn't be found.".to_string());
    }
    let start = match working_dir.filter(|w| !w.is_empty()) {
        Some(dir) => normalise(Path::new(dir)),
        None => normalise(script_path.parent().unwrap_or(Path::new("."))),
    };
    let mut state = State::default();
    match parse_script(&script_path, &start, &mut state, 0) {
        Ok(()) => {}
        Err(Failure::Unsupported(message)) => {
            return Err(format!(
                "The script {message}, so it can't be reproduced automatically."
            ))
        }
        Err(Failure::Read(message)) => {
            return Err(format!("The script couldn't be read: {message}"))
        }
    }
    let Some(launch) = state.launch.clone() else {
        return Err("The script doesn't appear to start a program.".to_string());
    };
    let mut record = Map::new();
    record.insert("exe".into(), json!(launch.exe));
    record.insert("args".into(), json!(launch.args));
    record.insert("cwd".into(), json!(launch.cwd.display().to_string()));
    if let Some(priority) = launch.priority {
        record.insert("priority".into(), json!(priority));
    }
    if !state.env.is_empty() {
        let env: Map<String, Value> = state
            .env
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        record.insert("env".into(), Value::Object(env));
    }
    if !state.files.is_empty() {
        let files: Vec<Value> = state
            .files
            .iter()
            .map(|f| json!({ "path": f.path.display().to_string(), "text": f.text }))
            .collect();
        record.insert("files".into(), Value::Array(files));
    }
    Ok(Derived {
        launch: Value::Object(record),
        skipped: state.skipped,
    })
}

// ---- paths and text -----------------------------------------------------------------------------------------------

/// Node's `path.resolve` for an absolute or relative path: `.` and `..` are taken out lexically.
fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve(base: &Path, text: &str) -> PathBuf {
    let path = Path::new(text);
    if path.is_absolute() {
        normalise(path)
    } else {
        normalise(&base.join(path))
    }
}

/// Removes one pair of surrounding double quotes, as Node's `unquote` does.
fn unquote(text: &str) -> &str {
    text.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(text)
}

/// Node's `stripAt`: leading `@` signs (echo suppression) and the surrounding spaces go.
fn strip_at(line: &str) -> &str {
    line.trim_start_matches('@').trim()
}

/// Replaces every case-insensitive occurrence of a literal `pattern` with `with`.
fn replace_ci(text: &str, pattern: &str, with: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = pattern.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower.get(at..).and_then(|rest| rest.find(&needle)) {
        out.push_str(&text[at..at + found]);
        out.push_str(with);
        at += found + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

/// Node's `expand`: `%~dp0`, `%%` and `%VAR%` (from the script's own `set` lines, else the panel's environment).
fn expand(text: &str, state: &State, script_dir: &Path) -> Step<String> {
    let dir = format!("{}{}", script_dir.display(), std::path::MAIN_SEPARATOR);
    let mut out = replace_ci(text, "%~dp0%", &dir);
    out = replace_ci(&out, "%~dp0", &dir);
    out = replace_ci(&out, "%~f0", "");
    out = out.replace("%%", "%");
    let chars: Vec<char> = out.chars().collect();
    let mut result = String::with_capacity(out.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '%' && !chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == '%' && j > i + 1 {
                let name: String = chars[i + 1..j].iter().collect();
                result.push_str(&lookup(&name, state)?);
                i = j + 1;
                continue;
            }
        }
        result.push(chars[i]);
        i += 1;
    }
    Ok(result)
}

fn lookup(name: &str, state: &State) -> Step<String> {
    if let Some(value) = state.var(name) {
        return Ok(value.to_string());
    }
    if let Ok(value) = std::env::var(name).or_else(|_| std::env::var(name.to_uppercase())) {
        return Ok(value);
    }
    unsupported(format!("uses %{name}%, which isn't set in the script"))
}

/// `expand`, with the text itself when a variable is missing (Node's `safeExpand`).
fn safe_expand(text: &str, state: &State, script_dir: &Path) -> String {
    expand(text, state, script_dir).unwrap_or_else(|_| text.to_string())
}

/// One whitespace-separated token of a command line; `end` is the byte offset just past it.
#[derive(Debug, Clone)]
struct Token {
    raw: String,
    end: usize,
}

/// Splits a command line into tokens, keeping quoted runs whole (Node's `tokenize`).
fn tokenize(text: &str) -> Vec<Token> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].1.is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = chars[i].0;
        let mut quoted = false;
        while i < chars.len() && (quoted || !chars[i].1.is_whitespace()) {
            if chars[i].1 == '"' {
                quoted = !quoted;
            }
            i += 1;
        }
        let end = chars.get(i).map_or(text.len(), |(offset, _)| *offset);
        tokens.push(Token {
            raw: text[start..end].to_string(),
            end,
        });
    }
    tokens
}

/// Node's `resolveExecutable`: the program as named, with `.exe` added when it has no extension.
fn resolve_executable(name: &str, cwd: &Path) -> Step<String> {
    let candidate = resolve(cwd, name);
    let options = if candidate.extension().is_some() {
        vec![candidate.clone()]
    } else {
        let mut with_exe = candidate.clone().into_os_string();
        with_exe.push(".exe");
        vec![PathBuf::from(with_exe), candidate.clone()]
    };
    match options.into_iter().find(|p| p.is_file()) {
        Some(found) => Ok(found.display().to_string()),
        None => unsupported(format!("can't find the program \"{name}\"")),
    }
}

/// Refuses a command line that redirects or chains commands outside its quotes (Node's `assertPlainCommandLine`).
fn assert_plain(rest: &str) -> Step<()> {
    let mut quoted = false;
    for ch in rest.chars() {
        if ch == '"' {
            quoted = !quoted;
        } else if !quoted && "&|<>".contains(ch) {
            return unsupported("redirects or chains commands on the launch line");
        }
    }
    Ok(())
}

/// A case-insensitive pattern. The patterns are fixed literals in this file; the fallback can only match nothing.
fn re(pattern: &str) -> Regex {
    match RegexBuilder::new(pattern).case_insensitive(true).build() {
        Ok(regex) => regex,
        Err(_) => {
            Regex::new("$^").unwrap_or_else(|_| unreachable!("the empty-match pattern compiles"))
        }
    }
}

// ---- the script ---------------------------------------------------------------------------------------------------

const IGNORED: &[&str] = &[
    "echo", "echo.", "rem", "title", "color", "setlocal", "endlocal", "cls", "pause", "exit",
    "timeout", "mode", "chcp", "prompt", "@echo",
];

const PRIORITY_FLAGS: &[(&str, &str)] = &[
    ("/low", "low"),
    ("/belownormal", "belowNormal"),
    ("/normal", "normal"),
    ("/abovenormal", "aboveNormal"),
    ("/high", "high"),
    ("/realtime", "realtime"),
];

const START_PROCESS_PARAMS: &[&str] = &[
    "filepath",
    "argumentlist",
    "workingdirectory",
    "windowstyle",
];

fn parse_script(path: &Path, start_cwd: &Path, state: &mut State, depth: usize) -> Step<()> {
    if depth > MAX_DEPTH {
        return unsupported("starts scripts that start other scripts too deeply");
    }
    let script_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let raw = std::fs::read_to_string(path).map_err(|e| Failure::Read(e.to_string()))?;
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    // A caret at the end of a line continues it onto the next.
    let text = text.replace("^\r\n", "").replace("^\n", "");

    let mut cwd = start_cwd.to_path_buf();
    let mut dir_stack: Vec<PathBuf> = Vec::new();
    let mut block_depth = 0usize;
    let rem = re(r"^(rem|::)(\s|$)");
    let if_line = re(r"^if\b");
    let set_flag = re(r"^set\s+/[ap]");
    let set_prefix = re(r"^set\s+");
    let start_word = re(r"\bstart\b");
    let steamcmd = re(r"steamcmd(\.exe)?$");
    let powershell_line = re(r"^(powershell)(\.exe)?$");

    for original in text.split('\n') {
        let original = original.strip_suffix('\r').unwrap_or(original);
        let line = strip_at(original);
        if line.is_empty() {
            continue;
        }

        // A parenthesised if or for body is not run on the normal path, so it is skipped whole.
        if block_depth > 0 {
            if line.ends_with('(') {
                block_depth += 1;
            }
            if line.starts_with(')') {
                block_depth -= 1;
            }
            continue;
        }
        if rem.is_match(line) || line.starts_with(':') {
            if line.starts_with(':') && !line.starts_with("::") && !label_comment(line) {
                return unsupported("uses labels/goto");
            }
            continue;
        }
        if if_line.is_match(line) {
            if line.trim_end().ends_with('(') {
                block_depth = 1;
                continue;
            }
            if start_word.is_match(line) {
                return unsupported("starts the server conditionally");
            }
            continue; // A one-line if that is not a launch, such as "if errorlevel 1 exit /b".
        }

        let tokens = tokenize(line);
        let Some(first) = tokens.first() else {
            continue;
        };
        let command = first.raw.to_ascii_lowercase();

        // `echo|set /p="text" > file` writes a file the game needs (Steam's steam_appid.txt): carried along, written before launch.
        if let Some(written) = parse_echo_to_file(line, &cwd, state, &script_dir)? {
            state.files.push(written);
            continue;
        }
        if IGNORED.contains(&command.as_str()) || command.starts_with("echo") {
            if line.contains('>') {
                state.skip("a line that writes to a file");
            }
            continue;
        }

        if command == "set" {
            if set_flag.is_match(line) {
                return unsupported("computes or asks for a value with set /a or set /p");
            }
            let body = set_prefix.replace(line, "").to_string();
            let Some((name, value)) = split_assignment(&body) else {
                return unsupported("has a set command I can't read");
            };
            let value = expand(value, state, &script_dir)?;
            state.set(name.trim(), value);
            continue;
        }

        if command == "cd" || command == "chdir" || command == "pushd" {
            let target = change_directory_target(line);
            if command == "pushd" {
                dir_stack.push(cwd.clone());
            }
            let folder = expand(target.trim(), state, &script_dir)?;
            let next = resolve(&cwd, unquote(folder.trim()));
            // cmd reports a missing folder and carries on from where it was.
            if next.exists() {
                cwd = next;
            }
            continue;
        }
        if command == "popd" {
            if let Some(previous) = dir_stack.pop() {
                cwd = previous;
            }
            continue;
        }

        // Expanded first: a script calling "%STEAMCMD_PATH%" must not be taken for the server program.
        let expanded_first = unquote(&safe_expand(&first.raw, state, &script_dir)).to_string();
        if steamcmd.is_match(&expanded_first) {
            state.skip("the SteamCMD update check");
            continue;
        }

        if powershell_line.is_match(&command) {
            if state.launch.is_some() {
                return unsupported("starts more than one program");
            }
            let launch = parse_powershell(line, &cwd, state, &script_dir)?;
            state.launch = Some(launch);
            continue;
        }

        if command == "start" {
            if state.launch.is_some() {
                return unsupported("starts more than one program");
            }
            let launch = parse_start(line, &tokens, &cwd, state, &script_dir, depth)?;
            state.launch = Some(launch);
            continue;
        }

        // A bare program name, run in the foreground.
        if let Some(bare) = try_bare_program(&tokens, line, &cwd, state, &script_dir)? {
            if state.launch.is_some() {
                return unsupported("starts more than one program");
            }
            state.launch = Some(bare);
            continue;
        }

        return unsupported(format!(
            "uses \"{}\", which I can't safely reproduce",
            first.raw
        ));
    }
    Ok(())
}

/// A label line that is only a comment (`: text`) is not a jump target.
fn label_comment(line: &str) -> bool {
    line.strip_prefix(':')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

/// Splits `NAME=value` the way Node's pattern does: an optional opening quote, a name, and a value with one closing quote removed.
fn split_assignment(body: &str) -> Option<(&str, &str)> {
    let body = body.strip_prefix('"').unwrap_or(body);
    let eq = body.find('=')?;
    let name = &body[..eq];
    if name.is_empty() {
        return None;
    }
    let value = &body[eq + 1..];
    Some((name, value.strip_suffix('"').unwrap_or(value)))
}

/// The folder a cd line names: everything after the command, minus an optional `/d`.
fn change_directory_target(line: &str) -> &str {
    let Some(space) = line.find(char::is_whitespace) else {
        return line;
    };
    let rest = line[space..].trim_start();
    let starts_with_d = rest.len() >= 2 && rest[..2].eq_ignore_ascii_case("/d");
    if starts_with_d && rest.chars().nth(2).is_some_and(char::is_whitespace) {
        return rest[2..].trim_start();
    }
    rest
}

/// `echo|set /p="text" > file` as the script writes it (Node's `parseEchoToFile`). The closing quote must match the opening one.
fn parse_echo_to_file(
    line: &str,
    cwd: &Path,
    state: &State,
    script_dir: &Path,
) -> Step<Option<LaunchFile>> {
    let pattern = re(r#"^echo\s*\|\s*set\s+/p\s*=\s*"?([^">|&]*)"?\s*>\s*("?)([^">|&]+)("?)\s*$"#);
    let Some(caps) = pattern.captures(line) else {
        return Ok(None);
    };
    // The regex cannot repeat the opening quote, so the pair is checked here.
    if caps[2] != caps[4] {
        return Ok(None);
    }
    let target = expand(caps[3].trim(), state, script_dir)?;
    let path = resolve(cwd, unquote(&target));
    let text = expand(&caps[1], state, script_dir)?;
    Ok(Some(LaunchFile { path, text }))
}

/// `powershell -Command "Start-Process ..."`: a program, its arguments and folder in other clothes (Node's `parsePowerShellStart`).
fn parse_powershell(line: &str, cwd: &Path, state: &State, script_dir: &Path) -> Step<Launch> {
    let Some(caps) = re(r#"-Command\s+"(.*)"\s*$"#).captures(line) else {
        return unsupported("runs PowerShell in a form I can't read");
    };
    let inner = caps[1].to_string();
    let outside_quotes = re(r"'[^']*'").replace_all(&inner, "''").to_string();
    if !re(r"^\s*Start-Process\b").is_match(&inner) || outside_quotes.contains([';', '|', '&']) {
        return unsupported("runs PowerShell commands other than a single Start-Process");
    }
    for caps in re(r"\s-(\w+)").captures_iter(&outside_quotes) {
        let name = caps[1].to_ascii_lowercase();
        if !START_PROCESS_PARAMS.contains(&name.as_str()) {
            return unsupported(format!(
                "uses Start-Process -{}, which I can't reproduce",
                &caps[1]
            ));
        }
    }
    let param = |name: &str| -> Step<Option<String>> {
        match re(&format!(r"-{name}\s+'([^']*)'")).captures(&inner) {
            Some(found) => Ok(Some(expand(&found[1], state, script_dir)?)),
            None => Ok(None),
        }
    };
    let Some(file) = param("FilePath")? else {
        return unsupported("has a Start-Process with no program");
    };
    let launch_cwd = match param("WorkingDirectory")? {
        Some(dir) => resolve(cwd, &dir),
        None => cwd.to_path_buf(),
    };
    let args = param("ArgumentList")?.unwrap_or_default();
    assert_plain(&args)?;
    Ok(Launch {
        exe: resolve_executable(&file, &launch_cwd)?,
        args,
        cwd: launch_cwd,
        priority: None,
    })
}

/// `start [flags] ["title"] program args`, following a script that starts another script (Node's `parseStart`).
fn parse_start(
    line: &str,
    tokens: &[Token],
    cwd: &Path,
    state: &mut State,
    script_dir: &Path,
    depth: usize,
) -> Step<Launch> {
    let mut i = 1;
    let mut priority: Option<&'static str> = None;
    let mut launch_cwd = cwd.to_path_buf();

    // start's own flags; they may also follow the quoted window title.
    let read_flags = |i: &mut usize,
                      launch_cwd: &mut PathBuf,
                      priority: &mut Option<&'static str>,
                      state: &State|
     -> Step<()> {
        while *i < tokens.len() && tokens[*i].raw.starts_with('/') {
            let flag = tokens[*i].raw.to_ascii_lowercase();
            if flag == "/d" {
                let Some(next) = tokens.get(*i + 1) else {
                    return unsupported("has a start command with no program");
                };
                let folder = expand(&next.raw, state, script_dir)?;
                *launch_cwd = resolve(cwd, unquote(&folder));
                *i += 2;
                continue;
            }
            if let Some((_, name)) = PRIORITY_FLAGS.iter().find(|(f, _)| *f == flag) {
                *priority = Some(name);
            }
            if flag == "/wait" {
                return unsupported("waits for the server to exit (start /wait)");
            }
            *i += 1;
        }
        Ok(())
    };
    read_flags(&mut i, &mut launch_cwd, &mut priority, state)?;
    if i + 1 < tokens.len() && tokens[i].raw.starts_with('"') {
        i += 1;
        read_flags(&mut i, &mut launch_cwd, &mut priority, state)?;
    }
    let Some(exe_token) = tokens.get(i) else {
        return unsupported("has a start command with no program");
    };
    let exe_name = unquote(&expand(&exe_token.raw, state, script_dir)?).to_string();
    let rest = expand(line[exe_token.end..].trim(), state, script_dir)?;
    assert_plain(&rest)?;

    if re(r"\.(bat|cmd)$").is_match(&exe_name) {
        // A script that starts another script: its own start line is the real launch.
        let inner = resolve(&launch_cwd, &exe_name);
        if !inner.exists() {
            return unsupported(format!("can't find the script \"{exe_name}\""));
        }
        parse_script(&inner, &launch_cwd, state, depth + 1)?;
        let Some(nested) = state.launch.take() else {
            return unsupported(format!("\"{exe_name}\" doesn't start a program I can find"));
        };
        return Ok(Launch {
            priority: priority.or(nested.priority),
            ..nested
        });
    }

    Ok(Launch {
        exe: resolve_executable(&exe_name, &launch_cwd)?,
        args: rest,
        cwd: launch_cwd,
        priority,
    })
}

/// A bare program name on its own line (Node's `tryBareProgram`): `None` when the line is not a program.
fn try_bare_program(
    tokens: &[Token],
    line: &str,
    cwd: &Path,
    state: &State,
    script_dir: &Path,
) -> Step<Option<Launch>> {
    let Some(first) = tokens.first() else {
        return Ok(None);
    };
    let name = unquote(&expand(&first.raw, state, script_dir)?).to_string();
    let looks_like_program = name.contains(['\\', '/'])
        || name.to_ascii_lowercase().ends_with(".exe")
        || cwd.join(format!("{name}.exe")).exists();
    if !looks_like_program {
        return Ok(None);
    }
    let Ok(exe) = resolve_executable(&name, cwd) else {
        return Ok(None);
    };
    let rest = expand(line[first.end..].trim(), state, script_dir)?;
    assert_plain(&rest)?;
    Ok(Some(Launch {
        exe,
        args: rest,
        cwd: cwd.to_path_buf(),
        priority: None,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A folder with a program file and a start script that names it.
    fn folder_with(script: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("game.exe"), b"").unwrap();
        std::fs::write(dir.path().join("start.bat"), script).unwrap();
        dir
    }

    #[test]
    fn a_start_line_gives_the_program_and_its_arguments() {
        let dir = folder_with("@echo off\r\nstart /MIN \"x\" game.exe -port=1 -log\r\n");
        let script = dir.path().join("start.bat");
        let found = derive_launch(&script.display().to_string(), None).unwrap();
        assert!(found.launch["exe"].as_str().unwrap().ends_with("game.exe"));
        assert_eq!(found.launch["args"], "-port=1 -log");
        assert!(found.skipped.is_empty());
    }

    #[test]
    fn a_set_variable_is_expanded_into_the_arguments_and_kept() {
        let dir = folder_with("set PORT=2456\r\nstart game.exe -port=%PORT%\r\n");
        let script = dir.path().join("start.bat");
        let found = derive_launch(&script.display().to_string(), None).unwrap();
        assert_eq!(found.launch["args"], "-port=2456");
        assert_eq!(found.launch["env"]["PORT"], "2456");
    }

    #[test]
    fn a_goto_is_refused_in_node_words() {
        let dir = folder_with(":top\r\ngoto top\r\n");
        let script = dir.path().join("start.bat");
        let err = derive_launch(&script.display().to_string(), None)
            .err()
            .unwrap();
        assert_eq!(
            err,
            "The script uses labels/goto, so it can't be reproduced automatically."
        );
    }

    #[test]
    fn a_missing_script_is_refused() {
        let err = derive_launch("C:/definitely/not/here.bat", None)
            .err()
            .unwrap();
        assert_eq!(err, "The start script couldn't be found.");
    }

    #[test]
    fn the_steamcmd_check_is_skipped_and_reported() {
        let dir = folder_with("steamcmd +app_update 1 validate\r\nstart game.exe\r\n");
        let script = dir.path().join("start.bat");
        let found = derive_launch(&script.display().to_string(), None).unwrap();
        assert_eq!(found.skipped, vec!["the SteamCMD update check".to_string()]);
    }

    #[test]
    fn a_priority_flag_is_kept() {
        let dir = folder_with("start /high game.exe\r\n");
        let script = dir.path().join("start.bat");
        let found = derive_launch(&script.display().to_string(), None).unwrap();
        assert_eq!(found.launch["priority"], "high");
    }
}
