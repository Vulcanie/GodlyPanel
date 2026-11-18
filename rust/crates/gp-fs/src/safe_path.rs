//! `SafePath`: the only way to build a filesystem path from user input under a root.
//!
//! Name rules (from `safePath.js` and `fileManager.js` in the Node panel):
//! - Everywhere: NUL, control characters, a leading `/` or `\` (absolute and UNC), any colon (drive letters and
//!   alternate data streams), `..`, `.` and empty pieces (a single leading `.` is harmless), a name over 255 UTF-16
//!   units, a path over 1024 UTF-16 units, and a trailing dot or space (Windows strips them, so they would name
//!   something else).
//! - Windows only: the characters `<>"|?*`, and the device names CON, PRN, AUX, NUL, COM1-9 and LPT1-9 (with or
//!   without an extension). Linux allows these in names, so they are not refused there.
//! - Links: each existing component under the root is checked with `symlink_metadata`. A symbolic link, a junction
//!   or any other reparse point (Windows attribute 0x400) is refused, wherever it points, as Node does. The walk
//!   stops at the first missing component, so new names still resolve.
//!
//! Duplicate names are compared without case on Windows only (see [`names_collide`]).

use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

use crate::error::{is_missing, FsError, BAD_PATH_MSG};

/// Longest path a caller may send, in UTF-16 units (as JavaScript counts `string.length`).
pub const MAX_PATH_UNITS: usize = 1024;
/// Longest single name, in UTF-16 units.
pub const MAX_SEGMENT_UNITS: usize = 255;

/// A path under a root that has passed every rule above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafePath {
    root: PathBuf,
    parts: Vec<String>,
    abs: PathBuf,
}

impl SafePath {
    /// Checks `rel` against the name rules, then walks the existing part of it under `root`, refusing any link.
    /// An empty path, `"/"`, `"\\"` and `"."` name the root itself.
    pub fn resolve(root: &Path, rel: &str) -> Result<SafePath, FsError> {
        let parts = split_rel(rel)?;
        let mut current = root.to_path_buf();
        for part in &parts {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(md) => {
                    if is_link_like(&md) {
                        return Err(FsError::Outside);
                    }
                }
                Err(err) if is_missing(&err) => break,
                Err(err) => return Err(err.into()),
            }
        }
        let abs = parts
            .iter()
            .fold(root.to_path_buf(), |acc, part| acc.join(part));
        if !abs.starts_with(root) {
            return Err(FsError::Outside);
        }
        Ok(SafePath {
            root: root.to_path_buf(),
            parts,
            abs,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The absolute path, built only from the checked parts.
    pub fn abs(&self) -> &Path {
        &self.abs
    }

    pub fn into_abs(self) -> PathBuf {
        self.abs
    }

    /// The checked pieces below the root. Empty for the root itself.
    pub fn parts(&self) -> &[String] {
        &self.parts
    }

    pub fn is_root(&self) -> bool {
        self.parts.is_empty()
    }

    /// The last piece, or `None` for the root.
    pub fn name(&self) -> Option<&str> {
        self.parts.last().map(String::as_str)
    }

    /// The pieces joined with `/`, as the API reports paths.
    pub fn rel(&self) -> String {
        self.parts.join("/")
    }
}

/// Splits and checks a caller's path. See the module docs for the rules.
fn split_rel(rel: &str) -> Result<Vec<String>, FsError> {
    if utf16_len(rel) > MAX_PATH_UNITS || rel.contains('\0') {
        return Err(FsError::BadPath(BAD_PATH_MSG));
    }
    if rel == "/" || rel == "\\" {
        return Ok(Vec::new());
    }
    if rel.starts_with('/') || rel.starts_with('\\') || rel.contains(':') {
        return Err(FsError::Outside);
    }

    let mut segments: Vec<&str> = rel.split(is_separator).collect();
    // One separator at the end is harmless: it leaves an empty last piece, which is dropped.
    if segments.len() > 1 && segments.last() == Some(&"") {
        segments.pop();
    }
    if segments.len() == 1 && segments[0].is_empty() {
        return Ok(Vec::new());
    }

    let mut parts = Vec::with_capacity(segments.len());
    for (index, segment) in segments.iter().enumerate() {
        // A "." at the very start names the folder itself. Anywhere else it is refused, like "..", and empty pieces.
        if *segment == "." && index == 0 {
            continue;
        }
        if segment.is_empty() || *segment == "." || *segment == ".." {
            return Err(FsError::Outside);
        }
        check_segment(segment)?;
        parts.push((*segment).to_string());
    }
    Ok(parts)
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// One name: the rules that hold everywhere, then the Windows-only ones.
fn check_segment(segment: &str) -> Result<(), FsError> {
    let universal_bad = utf16_len(segment) > MAX_SEGMENT_UNITS
        || segment.ends_with('.')
        || segment.ends_with(' ')
        || segment.chars().any(|c| (c as u32) < 32);
    if universal_bad {
        return Err(FsError::Outside);
    }
    if cfg!(windows) {
        if segment
            .chars()
            .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return Err(FsError::Outside);
        }
        let stem = segment.split('.').next().unwrap_or("");
        if is_device_name(stem) {
            return Err(FsError::Outside);
        }
    }
    Ok(())
}

/// The Windows device names, matched case-insensitively against the part of a name before its first dot.
pub fn is_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            let bytes = upper.as_bytes();
            bytes.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && (b'1'..=b'9').contains(&bytes[3])
        }
    }
}

/// True when two names are the same entry on this platform. Windows folds case, so `A.txt` and `a.txt` collide
/// there. Linux treats them as two names.
pub fn names_collide(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// A symbolic link, a junction or another reparse point. Node refuses all of these under the root.
pub fn is_link_like(md: &Metadata) -> bool {
    md.file_type().is_symlink() || reparse_point(md)
}

#[cfg(windows)]
fn reparse_point(md: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn reparse_point(_md: &Metadata) -> bool {
    false
}

/// UTF-16 length, as JavaScript counts string length.
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn root() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    fn outside_code(rel: &str) -> bool {
        let dir = root();
        matches!(SafePath::resolve(dir.path(), rel), Err(FsError::Outside))
    }

    fn bad_path_code(rel: &str) -> bool {
        let dir = root();
        matches!(SafePath::resolve(dir.path(), rel), Err(FsError::BadPath(_)))
    }

    #[test]
    fn rejects_parent_segments_and_absolute_paths() {
        assert!(outside_code(".."));
        assert!(outside_code("../x"));
        assert!(outside_code("a/../../x"));
        assert!(outside_code("a\\..\\x"));
        assert!(outside_code("/etc/passwd"));
        assert!(outside_code("\\windows"));
        assert!(outside_code("\\\\server\\share"));
        assert!(outside_code("C:\\x"));
        assert!(outside_code("c:x"));
        assert!(outside_code("a//b"));
        assert!(outside_code("./../x"));
    }

    #[test]
    fn empty_and_root_names_resolve_to_the_root() {
        let dir = root();
        for rel in ["", "/", "\\", ".", "./", "./."] {
            let sp = SafePath::resolve(dir.path(), rel);
            if rel == "./." {
                // "./." leaves a "." in the middle, which is refused.
                assert!(sp.is_err(), "{rel:?} should be refused");
                continue;
            }
            let sp = sp.expect(rel);
            assert!(sp.is_root(), "{rel:?} should name the root");
            assert_eq!(sp.abs(), dir.path());
        }
    }

    #[test]
    fn leading_dot_is_harmless_and_trailing_separator_is_dropped() {
        let dir = root();
        let sp = SafePath::resolve(dir.path(), "./a/b/").expect("resolves");
        assert_eq!(sp.parts(), ["a", "b"]);
        assert_eq!(sp.rel(), "a/b");
        assert_eq!(sp.abs(), dir.path().join("a").join("b"));
    }

    #[test]
    fn nul_and_length_limits_are_bad_path() {
        assert!(bad_path_code("a\0b"));
        assert!(bad_path_code("\0"));
        let long_path = "a/".repeat(600);
        assert!(bad_path_code(&long_path));
        let long_name = "x".repeat(256);
        assert!(outside_code(&long_name));
    }

    #[test]
    fn name_length_counts_utf16_units() {
        let dir = root();
        // 127 emoji are 254 UTF-16 units, plus "a" makes 255.
        let fits = format!("{}a", "\u{1F600}".repeat(127));
        assert!(SafePath::resolve(dir.path(), &fits).is_ok());
        // 128 emoji are 256 units, one over.
        let too_long = "\u{1F600}".repeat(128);
        assert!(matches!(
            SafePath::resolve(dir.path(), &too_long),
            Err(FsError::Outside)
        ));
    }

    #[test]
    fn trailing_dot_or_space_is_refused_everywhere() {
        assert!(outside_code("file.txt."));
        assert!(outside_code("file.txt "));
        assert!(outside_code("dir./x"));
        assert!(outside_code("..."));
        assert!(outside_code("x/y "));
    }

    #[test]
    fn control_characters_and_colons_are_refused_everywhere() {
        assert!(outside_code("a\nb"));
        assert!(outside_code("a\tb"));
        assert!(outside_code("a\u{1}b"));
        assert!(outside_code("a.txt:stream"));
        assert!(outside_code("a.txt::$DATA"));
        assert!(outside_code("x:y/z"));
    }

    #[test]
    fn windows_only_characters_follow_the_platform() {
        for rel in ["a<b", "a>b", "a\"b", "a|b", "a?b", "a*b"] {
            if cfg!(windows) {
                assert!(outside_code(rel), "{rel:?} must be refused on Windows");
            } else {
                assert!(!outside_code(rel), "{rel:?} is a legal Linux name");
            }
        }
    }

    #[test]
    fn device_names_follow_the_platform() {
        for rel in [
            "CON",
            "con",
            "aux.txt",
            "NUL.tar.gz",
            "com1.log",
            "LPT9",
            "PRN",
            "x/CON/y",
        ] {
            if cfg!(windows) {
                assert!(outside_code(rel), "{rel:?} must be refused on Windows");
            } else {
                assert!(!outside_code(rel), "{rel:?} is a legal Linux name");
            }
        }
        // Near misses are never device names.
        for rel in ["COM0", "COM10", "CONIN", "console.txt", "lpt", "nul2x"] {
            assert!(!outside_code(rel), "{rel:?} is not a device name");
        }
    }

    #[test]
    fn device_name_detection() {
        assert!(is_device_name("CON"));
        assert!(is_device_name("lpt5"));
        assert!(is_device_name("Com9"));
        assert!(!is_device_name("COM"));
        assert!(!is_device_name("COM10"));
        assert!(!is_device_name("CONX"));
    }

    #[test]
    fn name_collision_is_case_blind_only_on_windows() {
        assert_eq!(names_collide("A.txt", "a.txt"), cfg!(windows));
        assert!(names_collide("same.txt", "same.txt"));
        assert!(!names_collide("a.txt", "b.txt"));
    }

    #[test]
    fn plain_names_under_the_root_are_fine() {
        let dir = root();
        let sp = SafePath::resolve(dir.path(), "world/level.dat").expect("resolves");
        assert_eq!(sp.name(), Some("level.dat"));
        assert_eq!(sp.abs(), dir.path().join("world").join("level.dat"));
        assert!(SafePath::resolve(dir.path(), "a.b.c").is_ok());
        // A leading dot inside a name is an ordinary name character, as on Node.
        assert!(SafePath::resolve(dir.path(), "..hidden").is_ok());
    }

    #[test]
    fn a_file_in_the_way_reads_as_missing() {
        let dir = root();
        fs::write(dir.path().join("f"), b"x").expect("write");
        // "f" is a file, so "f/child" cannot exist. The walk stops there and the path still resolves.
        let sp = SafePath::resolve(dir.path(), "f/child").expect("resolves");
        assert_eq!(sp.abs(), dir.path().join("f").join("child"));
    }
}
