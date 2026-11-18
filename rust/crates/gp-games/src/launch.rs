//! The `launch` object a server entry carries (written by the Node app when a pack game is created).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// A file the old start script wrote before the program ran (Steam's `steam_appid.txt`, say).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct LaunchFile {
    pub path: String,
    pub text: String,
}

/// How to start a server's program. Unknown keys in the entry are ignored; they belong to Node until S5.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Launch {
    pub exe: String,
    /// The Windows argument line, as one string.
    pub args: Option<String>,
    /// The argument list used on Linux and by the start-script fallback.
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub files: Vec<LaunchFile>,
    pub priority: Option<String>,
    pub from_pack: bool,
}

impl Launch {
    /// The folder the program runs in: `cwd`, else the program's own folder.
    pub fn working_dir(&self) -> PathBuf {
        match self.cwd.as_deref().filter(|c| !c.is_empty()) {
            Some(cwd) => PathBuf::from(cwd),
            None => Path::new(&self.exe)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
        }
    }

    /// Why this launch cannot run, in words for the person, or `None` when it can. Same wording as the Node app.
    pub fn problem(&self) -> Option<String> {
        if self.exe.is_empty() {
            return Some("No program has been set for this server.".to_string());
        }
        if !Path::new(&self.exe).exists() {
            return Some(format!("The program \"{}\" doesn't exist.", self.exe));
        }
        if let Some(cwd) = self.cwd.as_deref().filter(|c| !c.is_empty()) {
            if !Path::new(cwd).exists() {
                return Some(format!("The folder \"{cwd}\" doesn't exist."));
            }
        }
        None
    }

    /// Write the files the program expects, but only inside its own folder and only when the content differs.
    /// Errors are ignored: the program may still start, and its own log will say what is wrong.
    pub fn write_script_files(&self) {
        let folder = normalize(&absolute(&self.working_dir()));
        for file in &self.files {
            let target = absolute(Path::new(&file.path));
            if !normalize(&target).starts_with(&folder) {
                continue;
            }
            if std::fs::read_to_string(&target).is_ok_and(|now| now == file.text) {
                continue;
            }
            let _ = std::fs::write(&target, &file.text);
        }
    }
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

/// Lexically clean the path (`.` and `..`), fold case on Windows, and end it with a separator so a prefix match is a folder match.
fn normalize(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for c in path.components() {
        use std::path::Component::*;
        match c {
            CurDir => {}
            ParentDir => {
                parts.pop();
            }
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    let mut text = parts.join(std::path::MAIN_SEPARATOR_STR);
    if cfg!(windows) {
        text = text.to_lowercase();
    }
    text.push(std::path::MAIN_SEPARATOR);
    text
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn reads_the_entry_shape_and_ignores_unknown_keys() {
        let json = r#"{"fromPack":true,"exe":"C:/g/Server.exe","args":"-a -b","cwd":"C:/g",
            "env":{"X":"1"},"files":[{"path":"C:/g/steam_appid.txt","text":"123"}],"priority":"high","other":5}"#;
        let l: Launch = serde_json::from_str(json).unwrap();
        assert!(l.from_pack);
        assert_eq!(l.args.as_deref(), Some("-a -b"));
        assert_eq!(l.env["X"], "1");
        assert_eq!(l.files.len(), 1);
        assert_eq!(l.priority.as_deref(), Some("high"));
    }

    #[test]
    fn problem_wording_matches_node() {
        assert_eq!(
            Launch::default().problem().unwrap(),
            "No program has been set for this server."
        );
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        let l = Launch {
            exe: exe.to_string_lossy().into_owned(),
            ..Launch::default()
        };
        assert!(l.problem().unwrap().ends_with("doesn't exist."));
        std::fs::write(&exe, b"x").unwrap();
        assert_eq!(l.problem(), None);
        let l = Launch {
            cwd: Some(dir.path().join("nope").to_string_lossy().into_owned()),
            ..l
        };
        assert!(l.problem().unwrap().starts_with("The folder"));
    }

    #[test]
    fn script_files_stay_inside_the_programs_folder() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        let inside = dir.path().join("steam_appid.txt");
        let outside = dir.path().parent().unwrap().join("escape-test.txt");
        let l = Launch {
            exe: exe.to_string_lossy().into_owned(),
            files: vec![
                LaunchFile {
                    path: inside.to_string_lossy().into_owned(),
                    text: "480".into(),
                },
                LaunchFile {
                    path: outside.to_string_lossy().into_owned(),
                    text: "no".into(),
                },
                LaunchFile {
                    path: dir
                        .path()
                        .join("..")
                        .join("escape-test2.txt")
                        .to_string_lossy()
                        .into_owned(),
                    text: "no".into(),
                },
            ],
            ..Launch::default()
        };
        l.write_script_files();
        assert_eq!(std::fs::read_to_string(&inside).unwrap(), "480");
        assert!(!outside.exists());
        assert!(!dir
            .path()
            .parent()
            .unwrap()
            .join("escape-test2.txt")
            .exists());
    }
}
