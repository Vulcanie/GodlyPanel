//! Error types shared by the panel crates.

use std::fmt;
use std::path::{Path, PathBuf};

/// A failure while reading, writing or parsing panel data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A file operation failed: what went wrong, and the file it went wrong on.
    Io(String, PathBuf),
    /// A file held text that is not valid JSON, or JSON of the wrong shape.
    Json(String),
    /// A configuration problem, described for the user.
    Config(String),
}

impl Error {
    /// Wrap a `std::io::Error` raised while touching `path`.
    pub fn io(err: std::io::Error, path: &Path) -> Error {
        Error::Io(err.to_string(), path.to_path_buf())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(message, path) => write!(f, "{message} ({})", path.display()),
            Error::Json(message) => write!(f, "invalid JSON: {message}"),
            Error::Config(message) => write!(f, "configuration error: {message}"),
        }
    }
}

impl std::error::Error for Error {}

/// An error answered to an API client. Serialises to the panel's error body shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> ApiError {
        ApiError {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    /// The response body: `{"error": message, "code": code}`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "error": self.message, "code": self.code })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn api_error_body_shape() {
        let err = ApiError::new(404, "not_found", "No such server");
        assert_eq!(err.status, 404);
        let body = err.to_json();
        assert_eq!(body["error"], "No such server");
        assert_eq!(body["code"], "not_found");
        let keys: Vec<&str> = body
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["error", "code"]);
    }

    #[test]
    fn display_messages() {
        let io = Error::Io("denied".into(), PathBuf::from("/x/config.json"));
        assert!(io.to_string().contains("denied"));
        assert!(io.to_string().contains("config.json"));
        assert!(Error::Json("eof".into()).to_string().contains("eof"));
        assert!(Error::Config("bad".into()).to_string().contains("bad"));
    }
}
