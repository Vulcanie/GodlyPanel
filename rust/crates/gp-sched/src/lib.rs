//! Scheduled tasks (ADR-014): the schedule model, the `schedules.json` store and
//! the runner. Time goes through [`schedule::Zone`] and [`runner::Clock`], so the
//! tests use fixed zones and a fake clock.

pub mod runner;
pub mod schedule;
pub mod store;

/// Why a schedule call failed.
#[derive(Debug)]
pub enum Error {
    /// The input is not a valid schedule. The API answers 400 with this message.
    Invalid(String),
    /// The schedules file could not be read or written.
    Store(gp_core::error::Error),
}

impl Error {
    /// The HTTP status the API uses for this error.
    pub fn status(&self) -> u16 {
        match self {
            Error::Invalid(_) => 400,
            Error::Store(_) => 500,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(message) => f.write_str(message),
            Error::Store(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<gp_core::error::Error> for Error {
    fn from(err: gp_core::error::Error) -> Error {
        Error::Store(err)
    }
}
