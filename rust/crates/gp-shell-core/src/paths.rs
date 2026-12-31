//! Where the shell's files live (ADR-016 item 7, and `electron/main/paths.cjs` on Windows).
//!
//! Every input comes in through [`Env`]. Nothing here reads the process, so the tests cover both
//! platforms on any machine. The only disk access is making and probing folders.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The platform whose rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
}

impl Platform {
    /// The platform this binary was built for. Anything that is not Windows follows the Linux rules.
    pub fn current() -> Platform {
        if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }
}

/// Everything path resolution may look at.
#[derive(Debug, Clone)]
pub struct Env {
    pub platform: Platform,
    /// Command-line arguments after the program name.
    pub args: Vec<String>,
    /// Environment variables (`GHP_DATA_DIR`, `APPDATA`, `XDG_DATA_HOME`, ...).
    pub vars: BTreeMap<String, String>,
    /// The running program.
    pub exe_path: PathBuf,
    /// The working directory, used to make relative paths absolute.
    pub cwd: PathBuf,
    /// True when running as a system service (`godlystack --service`): Linux only.
    pub service: bool,
}

impl Env {
    /// Read the real process. The only place in this module that touches process state.
    pub fn from_process() -> Env {
        Env {
            platform: Platform::current(),
            args: std::env::args_os()
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
            vars: std::env::vars().collect(),
            exe_path: std::env::current_exe().unwrap_or_default(),
            cwd: std::env::current_dir().unwrap_or_default(),
            service: false,
        }
    }

    /// A non-empty environment variable.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// The folder the executable is in.
    pub fn exe_dir(&self) -> PathBuf {
        self.exe_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.cwd.clone())
    }

    fn home(&self) -> Option<PathBuf> {
        self.var("HOME")
            .or_else(|| self.var("USERPROFILE"))
            .map(PathBuf::from)
    }

    /// `--name=value` or `--name value`; the first one wins.
    fn arg_value(&self, name: &str) -> Option<String> {
        let flag = format!("--{name}");
        let prefix = format!("--{name}=");
        let mut args = self.args.iter();
        while let Some(arg) = args.next() {
            if let Some(rest) = arg.strip_prefix(&prefix) {
                if !rest.is_empty() {
                    return Some(rest.to_string());
                }
            } else if arg == &flag {
                if let Some(value) = args.next() {
                    if !value.is_empty() {
                        return Some(value.clone());
                    }
                }
            }
        }
        None
    }

    fn absolute(&self, raw: &str) -> PathBuf {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            self.cwd.join(path)
        }
    }
}

/// The data folder and how it was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir {
    pub dir: PathBuf,
    /// Beside the executable (the portable zip layout).
    pub portable: bool,
    /// Portable was wanted but the folder could not be written, so the profile folder is used.
    pub fell_back: bool,
    /// Chosen by hand: `--data-dir` or `GHP_DATA_DIR`.
    pub explicit: bool,
}

/// Resolve the data folder. `--data-dir`, then `GHP_DATA_DIR`, then the platform rule.
pub fn resolve_data_dir(env: &Env) -> DataDir {
    if let Some(dir) = explicit_data_dir(env) {
        return DataDir {
            dir,
            portable: false,
            fell_back: false,
            explicit: true,
        };
    }
    match env.platform {
        Platform::Windows => resolve_windows_data(env),
        Platform::Linux => DataDir {
            dir: linux_data_dir(env),
            portable: false,
            fell_back: false,
            explicit: false,
        },
    }
}

fn explicit_data_dir(env: &Env) -> Option<PathBuf> {
    env.arg_value("data-dir")
        .or_else(|| env.var("GHP_DATA_DIR").map(str::to_string))
        .map(|raw| env.absolute(&raw))
}

fn resolve_windows_data(env: &Env) -> DataDir {
    let beside = env.exe_dir().join("data");
    let wants_portable = beside.exists() || beside.join("portable.txt").exists();
    if wants_portable && is_writable(&beside) {
        return DataDir {
            dir: beside,
            portable: true,
            fell_back: false,
            explicit: false,
        };
    }
    DataDir {
        dir: windows_profile_dir(env),
        portable: false,
        fell_back: wants_portable,
        explicit: false,
    }
}

fn windows_profile_dir(env: &Env) -> PathBuf {
    let app_data = env
        .var("APPDATA")
        .map(PathBuf::from)
        .or_else(|| env.home().map(|h| h.join("AppData").join("Roaming")))
        .unwrap_or_else(|| env.exe_dir());
    app_data.join("GodlyPanel")
}

fn linux_data_dir(env: &Env) -> PathBuf {
    if env.service {
        return PathBuf::from("/var/lib/godlypanel");
    }
    let base = env
        .var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env.home().map(|h| h.join(".local").join("share")));
    match base {
        Some(base) => base.join("godlypanel"),
        None => env.cwd.join("data"),
    }
}

/// Where `secrets.json` goes, or `None` to keep it in the data folder.
///
/// Windows: a hidden `.godlypanel-secrets` beside the data folder, used when it exists or can be
/// made. Linux: `/etc/godlypanel` for the service, else `$XDG_CONFIG_HOME/godlypanel`.
/// A folder chosen by hand always gives `None`.
pub fn resolve_secrets_dir(env: &Env, data: &DataDir) -> Option<PathBuf> {
    if data.explicit {
        return None;
    }
    match env.platform {
        Platform::Windows => {
            let dir = data.dir.parent()?.join(".godlypanel-secrets");
            if dir.exists() || is_writable(&dir) {
                Some(dir)
            } else {
                None
            }
        }
        Platform::Linux => {
            if env.service {
                return Some(PathBuf::from("/etc/godlypanel"));
            }
            let base = env
                .var("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| env.home().map(|h| h.join(".config")))?;
            Some(base.join("godlypanel"))
        }
    }
}

/// The folder with the bundled resources. `GHP_RESOURCE_ROOT` wins; else `resources` beside the executable; else, for an
/// installed payload (`bin/` next to `app/`), the folder above the executable's.
pub fn resolve_resource_root(env: &Env) -> PathBuf {
    if let Some(root) = env.var("GHP_RESOURCE_ROOT") {
        return PathBuf::from(root);
    }
    let exe_dir = env.exe_dir();
    let beside = exe_dir.join("resources");
    match exe_dir.parent() {
        Some(payload) if !beside.is_dir() && payload.join("app").join("games").is_dir() => {
            payload.to_path_buf()
        }
        _ => beside,
    }
}

/// True when the folder exists (or can be made) and a probe file can be written in it.
fn is_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-probe");
    if fs::write(&probe, b"").is_err() {
        return false;
    }
    fs::remove_file(&probe).is_ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn resource_root_of_an_installed_payload_is_the_folder_above_bin() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("app/games")).unwrap();
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        let env = env(
            Platform::Linux,
            &root.path().join("bin/godlystack"),
            &[],
            &[],
        );
        assert_eq!(resolve_resource_root(&env), root.path());
    }

    fn env(platform: Platform, exe: &Path, args: &[&str], vars: &[(&str, &str)]) -> Env {
        Env {
            platform,
            args: args.iter().map(|s| s.to_string()).collect(),
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            exe_path: exe.to_path_buf(),
            cwd: PathBuf::from("/work"),
            service: false,
        }
    }

    #[test]
    fn flag_wins_over_env_in_both_forms() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("GodlyPanel.exe");
        let flag = dir.path().join("flag");
        let flag_text = flag.to_string_lossy().into_owned();
        let eq = format!("--data-dir={flag_text}");
        let e = env(
            Platform::Windows,
            &exe,
            &[eq.as_str()],
            &[("GHP_DATA_DIR", "/from/env")],
        );
        let d = resolve_data_dir(&e);
        assert_eq!(d.dir, flag);
        assert!(d.explicit);
        assert!(!d.portable && !d.fell_back);

        let e = env(
            Platform::Linux,
            &exe,
            &["--data-dir", flag_text.as_str()],
            &[],
        );
        assert_eq!(resolve_data_dir(&e).dir, flag);
    }

    #[test]
    fn env_var_is_explicit_and_relative_paths_are_made_absolute() {
        let e = env(
            Platform::Linux,
            Path::new("/opt/gp/godlystack"),
            &[],
            &[("GHP_DATA_DIR", "state")],
        );
        let d = resolve_data_dir(&e);
        assert_eq!(d.dir, PathBuf::from("/work").join("state"));
        assert!(d.explicit);
        assert_eq!(resolve_secrets_dir(&e, &d), None);
    }

    #[test]
    fn empty_flag_value_is_ignored() {
        let e = env(
            Platform::Linux,
            Path::new("/opt/gp/godlystack"),
            &["--data-dir="],
            &[("XDG_DATA_HOME", "/home/u/.local/share")],
        );
        let d = resolve_data_dir(&e);
        assert!(!d.explicit);
        assert_eq!(d.dir, PathBuf::from("/home/u/.local/share/godlypanel"));
    }

    #[test]
    fn windows_portable_folder_beside_exe_when_present_and_writable() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("GodlyPanel.exe");
        let beside = root.path().join("data");
        fs::create_dir_all(&beside).unwrap();
        let e = env(Platform::Windows, &exe, &[], &[("APPDATA", "/roaming")]);
        let d = resolve_data_dir(&e);
        assert_eq!(d.dir, beside);
        assert!(d.portable);
        assert!(!d.fell_back);
        assert!(!d.explicit);
        let secrets = resolve_secrets_dir(&e, &d).unwrap();
        assert_eq!(secrets, root.path().join(".godlypanel-secrets"));
        assert!(secrets.exists());
    }

    #[test]
    fn windows_portable_marker_file_alone_is_enough() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("GodlyPanel.exe");
        let beside = root.path().join("data");
        fs::create_dir_all(&beside).unwrap();
        fs::write(beside.join("portable.txt"), "").unwrap();
        let e = env(Platform::Windows, &exe, &[], &[]);
        let d = resolve_data_dir(&e);
        assert!(d.portable);
        assert_eq!(d.dir, beside);
    }

    #[test]
    fn windows_falls_back_to_appdata_when_portable_folder_is_not_writable() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("GodlyPanel.exe");
        // A file where the folder should be cannot be written into.
        fs::write(root.path().join("data"), "not a folder").unwrap();
        let e = env(Platform::Windows, &exe, &[], &[("APPDATA", "/roaming")]);
        let d = resolve_data_dir(&e);
        assert!(d.fell_back);
        assert!(!d.portable);
        assert_eq!(d.dir, PathBuf::from("/roaming").join("GodlyPanel"));
    }

    #[test]
    fn windows_without_portable_folder_uses_appdata_and_no_fallback_flag() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("GodlyPanel.exe");
        let e = env(Platform::Windows, &exe, &[], &[("APPDATA", "/roaming")]);
        let d = resolve_data_dir(&e);
        assert!(!d.fell_back && !d.portable && !d.explicit);
        assert_eq!(d.dir, PathBuf::from("/roaming").join("GodlyPanel"));
    }

    #[test]
    fn windows_secrets_existing_folder_is_always_used() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("GodlyPanel");
        let secrets = root.path().join(".godlypanel-secrets");
        fs::create_dir_all(&secrets).unwrap();
        let e = env(
            Platform::Windows,
            &root.path().join("x.exe"),
            &[],
            &[("APPDATA", root.path().to_str().unwrap())],
        );
        let d = DataDir {
            dir: data,
            portable: false,
            fell_back: false,
            explicit: false,
        };
        assert_eq!(resolve_secrets_dir(&e, &d), Some(secrets));
    }

    #[test]
    fn windows_secrets_none_when_parent_is_not_writable() {
        let root = tempfile::tempdir().unwrap();
        // The parent is a file, so the secrets folder beside the data folder cannot be made.
        let parent = root.path().join("blocked");
        fs::write(&parent, "x").unwrap();
        let d = DataDir {
            dir: parent.join("GodlyPanel"),
            portable: false,
            fell_back: false,
            explicit: false,
        };
        let e = env(Platform::Windows, &root.path().join("x.exe"), &[], &[]);
        assert_eq!(resolve_secrets_dir(&e, &d), None);
    }

    #[test]
    fn linux_user_paths_follow_xdg_then_home() {
        let exe = Path::new("/usr/bin/godlystack");
        let e = env(Platform::Linux, exe, &[], &[("HOME", "/home/u")]);
        let d = resolve_data_dir(&e);
        assert_eq!(d.dir, PathBuf::from("/home/u/.local/share/godlypanel"));
        assert!(!d.portable && !d.fell_back && !d.explicit);
        assert_eq!(
            resolve_secrets_dir(&e, &d),
            Some(PathBuf::from("/home/u/.config/godlypanel"))
        );

        let e = env(
            Platform::Linux,
            exe,
            &[],
            &[
                ("HOME", "/home/u"),
                ("XDG_DATA_HOME", "/data/x"),
                ("XDG_CONFIG_HOME", "/conf/x"),
            ],
        );
        let d = resolve_data_dir(&e);
        assert_eq!(d.dir, PathBuf::from("/data/x/godlypanel"));
        assert_eq!(
            resolve_secrets_dir(&e, &d),
            Some(PathBuf::from("/conf/x/godlypanel"))
        );
    }

    #[test]
    fn linux_service_uses_system_folders() {
        let mut e = env(
            Platform::Linux,
            Path::new("/usr/bin/godlystack"),
            &[],
            &[("XDG_DATA_HOME", "/data/x")],
        );
        e.service = true;
        let d = resolve_data_dir(&e);
        assert_eq!(d.dir, PathBuf::from("/var/lib/godlypanel"));
        assert_eq!(
            resolve_secrets_dir(&e, &d),
            Some(PathBuf::from("/etc/godlypanel"))
        );
    }

    #[test]
    fn linux_without_home_falls_back_to_cwd_data() {
        let e = env(Platform::Linux, Path::new("/usr/bin/godlystack"), &[], &[]);
        assert_eq!(resolve_data_dir(&e).dir, PathBuf::from("/work/data"));
    }

    #[test]
    fn resource_root_env_wins_else_beside_exe() {
        let e = env(Platform::Linux, Path::new("/usr/bin/godlystack"), &[], &[]);
        assert_eq!(
            resolve_resource_root(&e),
            PathBuf::from("/usr/bin/resources")
        );
        let e = env(
            Platform::Linux,
            Path::new("/usr/bin/godlystack"),
            &[],
            &[("GHP_RESOURCE_ROOT", "/usr/share/godlypanel/resources")],
        );
        assert_eq!(
            resolve_resource_root(&e),
            PathBuf::from("/usr/share/godlypanel/resources")
        );
    }

    #[test]
    fn arg_value_handles_missing_value_at_end() {
        let e = env(Platform::Linux, Path::new("/x/y"), &["--data-dir"], &[]);
        assert_eq!(e.arg_value("data-dir"), None);
    }
}
