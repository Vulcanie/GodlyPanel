//! The error type for every file manager operation. Each variant has the stable `code()` and HTTP `status()`
//! that the Node file manager uses, and a `Display` message that is safe to show a caller.

use std::fmt;
use std::io;

pub const OUTSIDE_MSG: &str = "That path is outside this server's folder.";
pub const NOT_FOUND_MSG: &str = "Nothing is there.";
pub const EXISTS_MSG: &str = "Something is already there with that name.";
pub const PARENT_MISSING_MSG: &str = "The folder it would go in doesn't exist.";
pub const NOT_A_FILE_MSG: &str = "That isn't a file.";
pub const NOT_A_DIR_MSG: &str = "That isn't a folder.";
pub const NOT_TEXT_MSG: &str = "That file isn't text, so it can't be opened or changed here.";
pub const PROTECTED_MSG: &str =
    "The panel keeps that item for itself, so it can't be changed here.";
pub const BAD_PATH_MSG: &str = "That path isn't valid.";
pub const NO_FOLDER_MSG: &str = "This server has no folder to browse.";
pub const IO_MSG: &str = "That file operation failed.";
pub const TRASH_GONE_MSG: &str = "That item is no longer in the trash.";
pub const BAD_TRASH_ID_MSG: &str = "That trash item isn't valid.";

/// A refusal or failure from the file manager.
///
/// `Io` carries the underlying error for logging, but its `Display` is the generic Node message, because a raw
/// OS error text holds absolute paths and must not reach a caller.
#[derive(Debug)]
pub enum FsError {
    /// The path leaves the folder, names a drive, share, alternate stream or link, or has a name Windows refuses.
    Outside,
    /// The path is malformed. The message says which rule (the Node messages are kept).
    BadPath(&'static str),
    /// The server's folder is missing or is not a directory.
    NoFolder,
    /// Nothing is at the path. The message says whether it was the trash.
    NotFound(&'static str),
    /// Something is already at the target.
    Exists,
    /// A panel-owned item (trash, settings file, backup) that cannot be changed here.
    Protected,
    /// The file holds a NUL byte in its first 8 KiB, so it is not text.
    Binary,
    /// A file to read is over the cap.
    FileTooBig {
        size: u64,
        max: u64,
    },
    /// Text to save is over the cap.
    TextTooBig {
        size: u64,
        max: u64,
    },
    NotAFile,
    NotADir,
    ParentMissing,
    BadTrashId,
    Io(io::Error),
}

impl FsError {
    /// The stable code, identical to the Node `code` field where Node has one.
    pub fn code(&self) -> &'static str {
        match self {
            FsError::Outside => "outside",
            FsError::BadPath(_) => "bad_path",
            FsError::NoFolder => "no_folder",
            FsError::NotFound(_) => "not_found",
            FsError::Exists => "exists",
            FsError::Protected => "protected",
            FsError::Binary => "binary",
            FsError::FileTooBig { .. } | FsError::TextTooBig { .. } => "too_big",
            FsError::NotAFile => "not_a_file",
            FsError::NotADir => "not_a_dir",
            FsError::ParentMissing => "parent_missing",
            FsError::BadTrashId => "bad_trash_id",
            FsError::Io(_) => "io",
        }
    }

    /// The HTTP status Node answers with for this refusal. Failures that are not refusals are 500.
    pub fn status(&self) -> u16 {
        match self {
            FsError::Outside
            | FsError::BadPath(_)
            | FsError::NotAFile
            | FsError::NotADir
            | FsError::BadTrashId => 400,
            FsError::NoFolder | FsError::NotFound(_) => 404,
            FsError::Exists | FsError::ParentMissing => 409,
            FsError::Protected => 403,
            FsError::Binary => 415,
            FsError::FileTooBig { .. } | FsError::TextTooBig { .. } => 413,
            FsError::Io(_) => 500,
        }
    }
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FsError::Outside => f.write_str(OUTSIDE_MSG),
            FsError::BadPath(msg) | FsError::NotFound(msg) => f.write_str(msg),
            FsError::NoFolder => f.write_str(NO_FOLDER_MSG),
            FsError::Exists => f.write_str(EXISTS_MSG),
            FsError::Protected => f.write_str(PROTECTED_MSG),
            FsError::Binary => f.write_str(NOT_TEXT_MSG),
            FsError::FileTooBig { size, max } => write!(
                f,
                "This file is {} MB, and the most that opens here is {} MB.",
                mb(*size),
                mb(*max)
            ),
            FsError::TextTooBig { size, max } => write!(
                f,
                "That text is {} MB, and the most that can be saved here is {} MB.",
                mb(*size),
                mb(*max)
            ),
            FsError::NotAFile => f.write_str(NOT_A_FILE_MSG),
            FsError::NotADir => f.write_str(NOT_A_DIR_MSG),
            FsError::ParentMissing => f.write_str(PARENT_MISSING_MSG),
            FsError::BadTrashId => f.write_str(BAD_TRASH_ID_MSG),
            FsError::Io(_) => f.write_str(IO_MSG),
        }
    }
}

impl std::error::Error for FsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FsError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for FsError {
    fn from(err: io::Error) -> Self {
        FsError::Io(err)
    }
}

/// Megabytes to one decimal place, as the Node messages print them.
fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_048_576.0)
}

/// True when an I/O error means "nothing is there": a missing name, or a path that runs through a file.
pub(crate) fn is_missing(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || not_a_directory(err)
}

/// ENOTDIR on Unix: a component of the path is a file.
#[cfg(unix)]
fn not_a_directory(err: &io::Error) -> bool {
    err.raw_os_error() == Some(20)
}

#[cfg(not(unix))]
fn not_a_directory(_err: &io::Error) -> bool {
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_statuses_match_node() {
        assert_eq!(FsError::Outside.code(), "outside");
        assert_eq!(FsError::Outside.status(), 400);
        assert_eq!(FsError::NotFound(NOT_FOUND_MSG).code(), "not_found");
        assert_eq!(FsError::NotFound(NOT_FOUND_MSG).status(), 404);
        assert_eq!(FsError::Exists.status(), 409);
        assert_eq!(FsError::Protected.status(), 403);
        assert_eq!(FsError::Binary.status(), 415);
        assert_eq!(FsError::FileTooBig { size: 1, max: 1 }.status(), 413);
        assert_eq!(FsError::TextTooBig { size: 1, max: 1 }.code(), "too_big");
        assert_eq!(FsError::ParentMissing.status(), 409);
        assert_eq!(FsError::BadTrashId.code(), "bad_trash_id");
        assert_eq!(FsError::Io(io::Error::other("x")).status(), 500);
    }

    #[test]
    fn messages_match_node_text() {
        assert_eq!(
            FsError::Outside.to_string(),
            "That path is outside this server's folder."
        );
        assert_eq!(
            FsError::NotFound(TRASH_GONE_MSG).to_string(),
            "That item is no longer in the trash."
        );
        assert_eq!(
            FsError::FileTooBig {
                size: 3 * 1024 * 1024,
                max: 2 * 1024 * 1024
            }
            .to_string(),
            "This file is 3.0 MB, and the most that opens here is 2.0 MB."
        );
        assert_eq!(
            FsError::TextTooBig {
                size: 2_621_440,
                max: 2 * 1024 * 1024
            }
            .to_string(),
            "That text is 2.5 MB, and the most that can be saved here is 2.0 MB."
        );
    }

    #[test]
    fn io_detail_is_hidden_from_display() {
        let err = FsError::Io(io::Error::other("C:\\secret\\path failed"));
        assert_eq!(err.to_string(), "That file operation failed.");
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn missing_detection() {
        assert!(is_missing(&io::Error::from(io::ErrorKind::NotFound)));
        assert!(!is_missing(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
    }
}
