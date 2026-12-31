//! The start script of a pack server: written when the server is made, and read back when its launch options are saved,
//! so the stored launch starts the server with what the script says.

use crate::render::quote_arg;

/// One argument for a `.bat` line: like a Windows command line, plus quotes around a value holding cmd's own operators.
fn bat_arg(arg: &str) -> String {
    let operators = arg.contains(['&', '|', '<', '>', '^']);
    if !operators || arg.contains('"') || arg.contains(char::is_whitespace) {
        return quote_arg(arg);
    }
    match arg.split_once('=') {
        Some((key, value)) if key.starts_with('-') => format!("{key}=\"{value}\""),
        _ => format!("\"{arg}\""),
    }
}

/// The script. `exe` is relative to `cwd`, which is relative to the script's own folder; both may use `/`.
pub fn start_script(
    title: &str,
    exe: &str,
    cwd: &str,
    env: &[(String, String)],
    argv: &[String],
) -> String {
    let title: String = title
        .chars()
        .filter(|c| !c.is_control() && !"\"%&|<>^!".contains(*c))
        .collect();
    let mut exe = exe.replace('/', "\\");
    if exe.contains(char::is_whitespace) {
        exe = format!("\"{exe}\"");
    }
    let mut lines = vec![
        "@echo off".to_string(),
        format!("cd /d \"%~dp0{}\"", cwd.replace('/', "\\")),
    ];
    for (key, value) in env {
        let value = value.replace('"', "").replace('%', "%%");
        lines.push(format!("set \"{key}={value}\""));
    }
    let args: String = argv
        .iter()
        .map(|a| format!(" {}", bat_arg(a).replace('%', "%%")))
        .collect();
    lines.push(format!("start /MIN \"{}\" {exe}{args}", title.trim()));
    lines.push(String::new());
    lines.join("\r\n")
}

/// The arguments on the script's line that starts `exe` (a path or a name), or `None` when there is no such line.
pub fn script_args(script: &str, exe: &str) -> Option<String> {
    let name = exe.rsplit(['/', '\\']).next().unwrap_or(exe);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    if stem.is_empty() {
        return None;
    }
    let stem = stem.to_ascii_lowercase();
    script.lines().find_map(|line| {
        let mut line = line.trim().trim_start_matches('@');
        let lower = line.to_ascii_lowercase();
        if ["rem ", "::", "echo ", "set ", "cd "]
            .iter()
            .any(|word| lower.starts_with(word))
        {
            return None;
        }
        // `start /MIN "title" program`: the title may well mention the program, so it is stepped over.
        if lower.starts_with("start ") {
            line = line[6..].trim_start();
            while line.starts_with('/') {
                line = line
                    .split_once(' ')
                    .map_or("", |(_, rest)| rest.trim_start());
            }
            if let Some(quoted) = line.strip_prefix('"') {
                line = quoted.split_once('"').map_or("", |(_, rest)| rest);
            }
        }
        let lower = line.to_ascii_lowercase();
        lower.match_indices(&stem).find_map(|(at, _)| {
            let before = lower[..at].chars().next_back();
            if before.is_some_and(|c| !c.is_whitespace() && !"\"\\/".contains(c)) {
                return None;
            }
            let mut end = at + stem.len();
            if lower[end..].starts_with('.') {
                end += lower[end..]
                    .find(|c: char| c.is_whitespace() || c == '"')
                    .unwrap_or(lower.len() - end);
            }
            let rest = &line[end..];
            if !rest.is_empty() && !rest.starts_with(|c: char| c.is_whitespace() || c == '"') {
                return None;
            }
            let rest = rest.strip_prefix('"').unwrap_or(rest);
            Some(rest.trim().replace("%%", "%"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_back_the_arguments_it_writes() {
        let argv = ["-name", "My World", "-motd", "50% off", "-x=a&b"].map(String::from);
        let text = start_script("java \"box\"", "jre/bin/java.exe", "", &[], &argv);
        assert!(text.contains("start /MIN \"java box\" jre\\bin\\java.exe -name \"My World\""));
        assert_eq!(
            script_args(&text, "C:\\x\\jre\\bin\\java.exe").as_deref(),
            Some("-name \"My World\" -motd \"50% off\" -x=\"a&b\"")
        );
    }

    #[test]
    fn says_so_when_no_line_starts_the_program() {
        let text = "@echo off\r\nrem server.exe -a\r\nstart /MIN \"server\" other.exe -a\r\n";
        assert_eq!(script_args(text, "/srv/server.exe"), None);
        assert_eq!(
            script_args("\"server.exe\"\r\n", "server.exe").as_deref(),
            Some("")
        );
    }
}
