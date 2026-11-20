//! `godlyctl`: a small command line helper for the GodlyPanel data folder.

use std::io::{BufRead, Write};

mod migrate;

use gp_core::config::Config;
use gp_core::paths::DataDirs;

const USAGE: &str = "\
usage: godlyctl <command>

commands:
  version         print the godlyctl version
  config check    check config.json and print the resolved settings
  hash-password   read a password on stdin, print its bcrypt hash
  migrate         one-time data folder migration for 1.0 (add --dry-run to preview)
  help            show this message
";

/// Run one invocation. `args` leaves out the program name. Returns the process exit code.
///
/// `env` reads environment variables (injected so tests stay hermetic); `out` and `err` take the output.
pub fn run(
    args: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["help" | "--help" | "-h"] => {
            let _ = out.write_all(USAGE.as_bytes());
            0
        }
        ["version" | "--version"] => {
            let _ = writeln!(out, "godlyctl {}", env!("CARGO_PKG_VERSION"));
            0
        }
        ["config", "check"] => config_check(&DataDirs::from_env(), env, out, err),
        ["hash-password"] => hash_password(input, out, err),
        ["migrate"] => migrate::run(&DataDirs::from_env(), false, out, err),
        ["migrate", "--dry-run"] => migrate::run(&DataDirs::from_env(), true, out, err),
        _ => {
            let _ = writeln!(err, "godlyctl: unknown command: {}", args.join(" "));
            let _ = err.write_all(USAGE.as_bytes());
            2
        }
    }
}

/// Reads one line from `input` (the password) and prints its bcrypt hash, in the form the Node app stores.
fn hash_password(input: &mut dyn BufRead, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut line = String::new();
    if input.read_line(&mut line).is_err() {
        let _ = writeln!(err, "godlyctl: could not read the password");
        return 1;
    }
    let password = line.trim_end_matches(['\r', '\n']);
    if password.is_empty() {
        let _ = writeln!(err, "godlyctl: give the password on stdin");
        return 2;
    }
    if let Some(problem) = gp_auth::password::problem(password, "") {
        let _ = writeln!(err, "godlyctl: {problem}");
        return 1;
    }
    match gp_auth::password::hash(password) {
        Ok(hash) => {
            let _ = writeln!(out, "{hash}");
            0
        }
        Err(message) => {
            let _ = writeln!(err, "godlyctl: {message}");
            1
        }
    }
}

/// Load `config.json` from `dirs` and print what the panel would resolve. Exit 1 when the config is broken.
fn config_check(
    dirs: &DataDirs,
    env: &dyn Fn(&str) -> Option<String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let path = dirs.config_path();
    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(error) => {
            let _ = writeln!(err, "godlyctl: config check failed: {error}");
            return 1;
        }
    };
    let port = config.effective_port(env("GHP_PORT").as_deref());
    let note = if path.is_file() {
        ""
    } else {
        " (not created yet; defaults apply)"
    };
    let _ = writeln!(out, "data dir:    {}", dirs.data_dir.display());
    let _ = writeln!(out, "secrets dir: {}", dirs.secrets_dir.display());
    let _ = writeln!(out, "config file: {}{note}", path.display());
    let _ = writeln!(out, "port:        {port}");
    let _ = writeln!(out, "bindAll:     {}", config.http.bind_all);
    let _ = writeln!(out, "config OK");
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = |name: &str| std::env::var(name).ok();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let stdin = std::io::stdin();
    let code = run(
        &args,
        &env,
        &mut stdin.lock(),
        &mut stdout.lock(),
        &mut stderr.lock(),
    );
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn invoke(args: &[&str], env: &dyn Fn(&str) -> Option<String>) -> (i32, String, String) {
        invoke_with(args, env, "")
    }

    fn invoke_with(
        args: &[&str],
        env: &dyn Fn(&str) -> Option<String>,
        stdin: &str,
    ) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(&args, env, &mut stdin.as_bytes(), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn dirs_with_config(config: Option<&str>) -> (tempfile::TempDir, DataDirs) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        if let Some(text) = config {
            std::fs::write(data.join("config.json"), text).unwrap();
        }
        let dirs = DataDirs::new(data, dir.path().join("secrets"), None);
        (dir, dirs)
    }

    #[test]
    fn version_prints_the_crate_version() {
        let (code, out, err) = invoke(&["version"], &no_env);
        assert_eq!(code, 0);
        assert_eq!(out, format!("godlyctl {}\n", env!("CARGO_PKG_VERSION")));
        assert!(err.is_empty());
    }

    #[test]
    fn help_and_no_args_print_usage() {
        for args in [&[][..], &["help"][..]] {
            let (code, out, err) = invoke(args, &no_env);
            assert_eq!(code, 0);
            assert!(out.starts_with("usage: godlyctl"));
            assert!(out.contains("hash-password   read a password"));
            assert!(err.is_empty());
        }
    }

    #[test]
    fn unknown_command_is_usage_on_stderr_with_exit_2() {
        let (code, out, err) = invoke(&["frobnicate"], &no_env);
        assert_eq!(code, 2);
        assert!(out.is_empty());
        assert!(err.contains("unknown command: frobnicate"));
        assert!(err.contains("usage: godlyctl"));
    }

    #[test]
    fn hash_password_prints_a_hash_the_store_accepts() {
        let (code, out, err) = invoke_with(&["hash-password"], &no_env, "correct horse battery\n");
        assert_eq!(code, 0, "{err}");
        let hash = out.trim();
        assert!(hash.starts_with("$2"));
        assert!(gp_auth::password::verify("correct horse battery", hash));

        let (code, out, _) = invoke_with(&["hash-password"], &no_env, "\n");
        assert_eq!((code, out.as_str()), (2, ""));
        let (code, _, err) = invoke_with(&["hash-password"], &no_env, "short\n");
        assert_eq!(code, 1);
        assert!(!err.is_empty());
    }

    #[test]
    fn config_check_reports_a_good_config() {
        let (_guard, dirs) = dirs_with_config(Some(r#"{"http":{"port":9000,"bindAll":false}}"#));
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = config_check(&dirs, &no_env, &mut out, &mut err);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(code, 0);
        assert!(out.contains("port:        9000"));
        assert!(out.contains("bindAll:     false"));
        assert!(out.contains("config OK"));
        assert!(err.is_empty());
    }

    #[test]
    fn config_check_lets_ghp_port_win() {
        let (_guard, dirs) = dirs_with_config(Some(r#"{"http":{"port":9000}}"#));
        let env = |name: &str| (name == "GHP_PORT").then(|| "9100".to_string());
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(config_check(&dirs, &env, &mut out, &mut err), 0);
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("port:        9100"));
    }

    #[test]
    fn config_check_without_a_file_uses_defaults() {
        let (_guard, dirs) = dirs_with_config(None);
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(config_check(&dirs, &no_env, &mut out, &mut err), 0);
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("port:        8765"));
        assert!(out.contains("defaults apply"));
    }

    #[test]
    fn config_check_fails_on_a_broken_config() {
        let (_guard, dirs) = dirs_with_config(Some("{ not json"));
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = config_check(&dirs, &no_env, &mut out, &mut err);
        let err = String::from_utf8(err).unwrap();
        assert_eq!(code, 1);
        assert!(err.contains("config check failed"));
        assert!(err.contains("invalid JSON"));
        assert!(out.is_empty());
    }
}
