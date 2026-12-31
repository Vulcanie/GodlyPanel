//! Pure classification rules: launcher names, panel-owned paths, text sniffing and the size caps.
//! Nothing here touches the disk.

use crate::error::FsError;

/// Extensions a server or the panel can start as code. Only an administrator may save these through the file
/// manager. `.jar` is deliberately absent: mods are jars.
pub const LAUNCHER_EXTENSIONS: &[&str] = &[
    ".bat", ".cmd", ".ps1", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".exe", ".com", ".scr", ".msi",
    ".lnk", ".dll", ".sh", ".so",
];

/// The trash folder at the top of a server's folder.
pub const TRASH_FOLDER: &str = ".godlypanel-trash";
/// The per-server settings file the panel writes.
pub const SETTINGS_FILE: &str = ".godlypanel-server.json";
/// How many leading bytes are looked at to tell text from binary.
pub const SNIFF_BYTES: usize = 8 * 1024;
/// The largest text that is read or saved, in bytes.
pub const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;

/// True when a name, or the last piece of a path, ends in a launcher extension. Trailing dots and spaces are
/// dropped first, since Windows drops them, so `run.bat.` is still a batch file. Letter case does not matter.
pub fn is_launcher_name(name: &str) -> bool {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let trimmed = last.trim_end_matches(['.', ' ']).to_lowercase();
    match trimmed.rfind('.') {
        Some(dot) => LAUNCHER_EXTENSIONS.contains(&&trimmed[dot..]),
        None => false,
    }
}

/// True for the panel's own items: any piece named the trash folder, the settings file as the last piece, or any
/// name ending `.bak`. They can be seen and read but not changed through the file manager.
pub fn is_protected_path(rel: &str) -> bool {
    let parts: Vec<String> = rel
        .split(['/', '\\'])
        .filter(|piece| !piece.is_empty())
        .map(str::to_lowercase)
        .collect();
    let last = match parts.last() {
        Some(last) => last.as_str(),
        None => return false,
    };
    if parts.iter().any(|piece| piece.as_str() == TRASH_FOLDER) {
        return true;
    }
    last == SETTINGS_FILE || last.ends_with(".bak")
}

/// A file is binary when its leading bytes hold a NUL. Text files do not, and this is how an editor tells them apart.
pub fn looks_binary(prefix: &[u8]) -> bool {
    prefix.contains(&0)
}

/// Refuses a file to read that is over the 2 MiB cap.
pub fn check_read_size(size: u64) -> Result<(), FsError> {
    if size > MAX_TEXT_BYTES {
        return Err(FsError::FileTooBig {
            size,
            max: MAX_TEXT_BYTES,
        });
    }
    Ok(())
}

/// Refuses text to save that is over the 2 MiB cap.
pub fn check_write_size(bytes: u64) -> Result<(), FsError> {
    if bytes > MAX_TEXT_BYTES {
        return Err(FsError::TextTooBig {
            size: bytes,
            max: MAX_TEXT_BYTES,
        });
    }
    Ok(())
}

/// Whether a file of `size` bytes, whose leading bytes are `sniff`, may be opened as text. Size is checked first, as
/// Node does.
pub fn classify_for_read(size: u64, sniff: &[u8]) -> Result<(), FsError> {
    check_read_size(size)?;
    if looks_binary(sniff) {
        return Err(FsError::Binary);
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn launcher_extensions_are_caught_in_any_case() {
        for name in [
            "run.bat",
            "RUN.BAT",
            "start.Cmd",
            "tool.ps1",
            "x.vbs",
            "x.vbe",
            "x.js",
            "x.jse",
            "x.wsf",
            "x.exe",
            "x.com",
            "x.scr",
            "x.msi",
            "x.lnk",
            "x.dll",
        ] {
            assert!(is_launcher_name(name), "{name}");
        }
    }

    #[test]
    fn launcher_check_ignores_trailing_dots_and_spaces_and_folders() {
        assert!(is_launcher_name("run.bat."));
        assert!(is_launcher_name("run.bat  "));
        assert!(is_launcher_name("sub/folder/start.cmd"));
        assert!(is_launcher_name("sub\\start.cmd"));
        assert!(is_launcher_name(".bat"));
    }

    /// On Linux a shell script and a shared library are code a server loads.
    #[test]
    fn linux_programs_are_launchers_too() {
        for name in ["run.sh", "RUN.SH", "linux64/steamclient.so"] {
            assert!(is_launcher_name(name), "{name}");
        }
    }

    #[test]
    fn non_launchers_pass() {
        assert!(!is_launcher_name("server.jar"));
        assert!(!is_launcher_name("readme.txt"));
        assert!(!is_launcher_name("batfile"));
        assert!(!is_launcher_name("run.bat/readme"));
        assert!(!is_launcher_name("archive.zip"));
        assert!(!is_launcher_name(""));
    }

    #[test]
    fn protected_paths() {
        assert!(is_protected_path(".godlypanel-trash"));
        assert!(is_protected_path(".GodlyPanel-Trash/x/data"));
        assert!(is_protected_path("world/.godlypanel-trash"));
        assert!(is_protected_path(".godlypanel-server.json"));
        assert!(is_protected_path("config/server.properties.bak"));
        assert!(is_protected_path("a.BAK"));
        assert!(!is_protected_path("world/level.dat"));
        assert!(!is_protected_path("godlypanel-server.json"));
        assert!(!is_protected_path(""));
        assert!(!is_protected_path("/"));
        // The settings file only counts as the last piece.
        assert!(!is_protected_path(".godlypanel-server.json/child"));
    }

    #[test]
    fn binary_sniff() {
        assert!(looks_binary(b"ab\0cd"));
        assert!(!looks_binary(b"plain text\n"));
        assert!(!looks_binary(b""));
    }

    #[test]
    fn size_caps_are_inclusive_at_two_mib() {
        assert!(check_read_size(MAX_TEXT_BYTES).is_ok());
        assert!(matches!(
            check_read_size(MAX_TEXT_BYTES + 1),
            Err(FsError::FileTooBig { .. })
        ));
        assert!(check_write_size(MAX_TEXT_BYTES).is_ok());
        assert!(matches!(
            check_write_size(MAX_TEXT_BYTES + 1),
            Err(FsError::TextTooBig { .. })
        ));
    }

    #[test]
    fn read_classification_checks_size_before_binary() {
        assert!(classify_for_read(10, b"text").is_ok());
        assert!(matches!(
            classify_for_read(10, b"a\0"),
            Err(FsError::Binary)
        ));
        assert!(matches!(
            classify_for_read(MAX_TEXT_BYTES + 1, b"a\0"),
            Err(FsError::FileTooBig { .. })
        ));
    }
}
