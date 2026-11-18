use std::error::Error;
use std::fmt;
use std::io;

/// Everything that can go wrong reading, checking or writing an archive. [`ArchiveError::code`] is stable and
/// meant for callers that map errors to API responses or logs; the Display text is for people.
#[derive(Debug)]
pub enum ArchiveError {
    Io(io::Error),
    UnknownFormat,
    Unsupported(String),
    Corrupt(String),
    UnsafeName { name: String, reason: &'static str },
    SpecialEntry { name: String, kind: &'static str },
    Encrypted { name: String },
    TooManyEntries { limit: u64 },
    TotalTooLarge { limit: u64 },
    FileTooLarge { name: String, limit: u64 },
    RatioExceeded { name: String },
    AlreadyExists { name: String },
    Duplicate { name: String },
    Conflict { name: String },
    LinkInPath { name: String },
    InvalidSource(String),
}

impl ArchiveError {
    /// A stable identifier for the error kind. Codes never change once published.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::UnknownFormat => "unknown_format",
            Self::Unsupported(_) => "unsupported",
            Self::Corrupt(_) => "corrupt",
            Self::UnsafeName { .. } => "unsafe_name",
            Self::SpecialEntry { .. } => "special_entry",
            Self::Encrypted { .. } => "encrypted",
            Self::TooManyEntries { .. } => "too_many_entries",
            Self::TotalTooLarge { .. } => "total_too_large",
            Self::FileTooLarge { .. } => "file_too_large",
            Self::RatioExceeded { .. } => "ratio_exceeded",
            Self::AlreadyExists { .. } => "already_exists",
            Self::Duplicate { .. } => "duplicate_entry",
            Self::Conflict { .. } => "name_conflict",
            Self::LinkInPath { .. } => "link_in_path",
            Self::InvalidSource(_) => "invalid_source",
        }
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "file error: {e}"),
            Self::UnknownFormat => write!(f, "the file is not a zip or tar archive"),
            Self::Unsupported(what) => write!(f, "not supported: {what}"),
            Self::Corrupt(what) => write!(f, "the archive is damaged or malformed: {what}"),
            Self::UnsafeName { name, reason } => {
                write!(f, "entry \"{name}\" is refused ({reason})")
            }
            Self::SpecialEntry { name, kind } => {
                write!(f, "entry \"{name}\" is a {kind}, which is refused")
            }
            Self::Encrypted { name } => {
                write!(f, "entry \"{name}\" is encrypted, which is refused")
            }
            Self::TooManyEntries { limit } => {
                write!(f, "the archive holds more than {limit} entries")
            }
            Self::TotalTooLarge { limit } => {
                write!(f, "the archive would unpack to more than {limit} bytes")
            }
            Self::FileTooLarge { name, limit } => {
                write!(f, "entry \"{name}\" is larger than {limit} bytes")
            }
            Self::RatioExceeded { name } => {
                write!(f, "entry \"{name}\" compresses too well to be genuine")
            }
            Self::AlreadyExists { name } => {
                write!(f, "\"{name}\" already exists and would be overwritten")
            }
            Self::Duplicate { name } => write!(f, "the archive holds \"{name}\" more than once"),
            Self::Conflict { name } => write!(
                f,
                "\"{name}\" clashes with another entry or an existing item"
            ),
            Self::LinkInPath { name } => write!(f, "\"{name}\" would be written through a link"),
            Self::InvalidSource(what) => write!(f, "invalid source: {what}"),
        }
    }
}

impl Error for ArchiveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for ArchiveError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<zip::result::ZipError> for ArchiveError {
    fn from(e: zip::result::ZipError) -> Self {
        use zip::result::ZipError;
        match e {
            ZipError::Io(e) => Self::Io(e),
            ZipError::InvalidArchive(what) => Self::Corrupt(what.into_owned()),
            ZipError::UnsupportedArchive(what) => Self::Unsupported(what.to_owned()),
            ZipError::InvalidPassword => Self::Encrypted {
                name: String::new(),
            },
            other => Self::Corrupt(other.to_string()),
        }
    }
}
