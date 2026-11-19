//! The error type: a stable code (the API's `code` field) and a message for the user.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsError {
    pub code: &'static str,
    pub message: String,
}

impl OpsError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for OpsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OpsError {}
