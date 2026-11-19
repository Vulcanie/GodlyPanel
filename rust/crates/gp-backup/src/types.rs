//! The small vocabulary shared by every part of the backup code. The text forms are the ones in the Node app's records.

use std::fmt;

/// Archive format. Text form is what `archiveFormat` holds in a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Zip,
    Zstd,
    Xz,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Zip, Format::Zstd, Format::Xz];

    /// `"zip"`, `"zstd"`, `"xz"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::Zstd => "zstd",
            Format::Xz => "xz",
        }
    }

    pub fn parse(text: &str) -> Option<Format> {
        match text {
            "zip" => Some(Format::Zip),
            "zstd" => Some(Format::Zstd),
            "xz" => Some(Format::Xz),
            _ => None,
        }
    }

    /// File extension including the dot: `.zip`, `.tar.zst`, `.tar.xz`. The order of [`Format::ALL`] is the order Node looks for an id's archive.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Zip => ".zip",
            Format::Zstd => ".tar.zst",
            Format::Xz => ".tar.xz",
        }
    }
}

/// Compression level. Zip 1/6/9, zstd 3/9/19, xz 1/6/9 for fast/balanced/max.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    Fast,
    Balanced,
    Max,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Fast => "fast",
            Level::Balanced => "balanced",
            Level::Max => "max",
        }
    }

    pub fn parse(text: &str) -> Option<Level> {
        match text {
            "fast" => Some(Level::Fast),
            "balanced" => Some(Level::Balanced),
            "max" => Some(Level::Max),
            _ => None,
        }
    }

    pub fn number(self, format: Format) -> i32 {
        match (format, self) {
            (Format::Zip | Format::Xz, Level::Fast) => 1,
            (Format::Zip | Format::Xz, Level::Balanced) => 6,
            (Format::Zip | Format::Xz, Level::Max) => 9,
            (Format::Zstd, Level::Fast) => 3,
            (Format::Zstd, Level::Balanced) => 9,
            (Format::Zstd, Level::Max) => 19,
        }
    }
}

/// What a backup is for. `Unknown` is a backup with no record beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Manual,
    Scheduled,
    PreRestore,
    PreUpdate,
    Unknown,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Manual => "manual",
            Kind::Scheduled => "scheduled",
            Kind::PreRestore => "pre-restore",
            Kind::PreUpdate => "pre-update",
            Kind::Unknown => "unknown",
        }
    }

    pub fn parse(text: &str) -> Kind {
        match text {
            "manual" => Kind::Manual,
            "scheduled" => Kind::Scheduled,
            "pre-restore" => Kind::PreRestore,
            "pre-update" => Kind::PreUpdate,
            _ => Kind::Unknown,
        }
    }

    /// `pre-restore` and `pre-update`: the newest three of each are always kept.
    pub fn is_safety(self) -> bool {
        matches!(self, Kind::PreRestore | Kind::PreUpdate)
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error with the stable `code` the HTTP layer returns, and the status Node returned for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupError {
    pub code: &'static str,
    pub status: u16,
    pub message: String,
}

impl BackupError {
    pub fn new(code: &'static str, status: u16, message: impl Into<String>) -> Self {
        Self {
            code,
            status,
            message: message.into(),
        }
    }

    /// Status 400, as Node's `BackupError` defaults to.
    pub fn bad(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 400, message)
    }
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BackupError {}
