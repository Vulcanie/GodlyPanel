//! Where the panel keeps its files. Resolved the same way as `src/server/paths.js`
//! and `src/server/config/secretsStore.js`.

use std::path::PathBuf;

/// The directories the panel reads and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    /// Config, users, servers, logs and state. `GHP_DATA_DIR`.
    pub data_dir: PathBuf,
    /// Where `secrets.json` lives. `GHP_SECRETS_DIR`, defaulting to the data dir.
    pub secrets_dir: PathBuf,
    /// A built UI to serve instead of the bundled one. `GHP_UI_DIR`, or `None` to use the default.
    pub ui_dir: Option<PathBuf>,
}

/// Where a built UI is found when `GHP_UI_DIR` is not set: beside the program (the installed layouts: `bin/godlyd` with
/// `app/ui/build` or `ui/build` next to `bin`), or in the working directory (a checkout).
fn default_ui_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
    {
        candidates.push(exe_dir.join("..").join("app").join("ui").join("build"));
        candidates.push(exe_dir.join("..").join("ui").join("build"));
        candidates.push(exe_dir.join("ui").join("build"));
    }
    candidates.push(PathBuf::from("ui").join("build"));
    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
}

impl DataDirs {
    /// Build the directories explicitly (tests, or callers that already resolved them).
    pub fn new(data_dir: PathBuf, secrets_dir: PathBuf, ui_dir: Option<PathBuf>) -> DataDirs {
        DataDirs {
            data_dir,
            secrets_dir,
            ui_dir,
        }
    }

    /// Resolve the directories from the environment.
    ///
    /// Data dir: `GHP_DATA_DIR`, else on Linux `$XDG_DATA_HOME/godlypanel` (or
    /// `~/.local/share/godlypanel`), else `data` under the working directory.
    /// Empty variables count as unset, as they do in the Node app.
    pub fn from_env() -> DataDirs {
        fn non_empty(name: &str) -> Option<PathBuf> {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        }

        let data_dir = non_empty("GHP_DATA_DIR")
            .or_else(|| {
                if cfg!(target_os = "linux") {
                    let base = non_empty("XDG_DATA_HOME").or_else(|| {
                        non_empty("HOME").map(|home| home.join(".local").join("share"))
                    })?;
                    Some(base.join("godlypanel"))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|dir| dir.join("data"))
                    .unwrap_or_else(|_| PathBuf::from("data"))
            });

        let secrets_dir = non_empty("GHP_SECRETS_DIR").unwrap_or_else(|| data_dir.clone());
        let ui_dir = non_empty("GHP_UI_DIR").or_else(default_ui_dir);

        DataDirs::new(data_dir, secrets_dir, ui_dir)
    }

    /// `<data>/config.json`.
    pub fn config_path(&self) -> PathBuf {
        self.data_dir.join("config.json")
    }

    /// `<data>/users.json`.
    pub fn users_path(&self) -> PathBuf {
        self.data_dir.join("users.json")
    }

    /// `<secrets>/secrets.json`.
    pub fn secrets_path(&self) -> PathBuf {
        self.secrets_dir.join("secrets.json")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::path::Path;

    #[test]
    fn helper_paths_hang_off_the_right_dirs() {
        let dirs = DataDirs::new(PathBuf::from("/data"), PathBuf::from("/secrets"), None);
        assert_eq!(dirs.config_path(), Path::new("/data").join("config.json"));
        assert_eq!(dirs.users_path(), Path::new("/data").join("users.json"));
        assert_eq!(
            dirs.secrets_path(),
            Path::new("/secrets").join("secrets.json")
        );
    }

    #[test]
    fn secrets_can_sit_apart_from_data() {
        let dirs = DataDirs::new(
            PathBuf::from("/data"),
            PathBuf::from("/hidden"),
            Some(PathBuf::from("/ui")),
        );
        assert!(dirs.secrets_path().starts_with("/hidden"));
        assert!(!dirs.secrets_path().starts_with("/data"));
        assert_eq!(dirs.ui_dir, Some(PathBuf::from("/ui")));
    }
}
