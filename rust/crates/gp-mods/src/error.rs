//! The one error type every mod call returns. `code()` is stable: callers and logs match on it, never on the message.

use std::fmt;

/// A refusal or failure from the mod code. `status` is the HTTP status the Node routes answer with.
#[derive(Debug, Clone, PartialEq)]
pub struct ModError {
    code: &'static str,
    status: u16,
    message: String,
    details: Option<serde_json::Value>,
}

impl ModError {
    /// A refusal with the given code and status (400 unless the code says otherwise).
    pub fn new(code: &'static str, status: u16, message: impl Into<String>) -> Self {
        Self {
            code,
            status,
            message: message.into(),
            details: None,
        }
    }

    /// A 400 refusal, the default in Node.
    pub fn bad(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 400, message)
    }

    /// Attaches plain data the caller may show, such as the files to choose between.
    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    /// The stable machine code, e.g. `already_installed`.
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The HTTP status to answer with.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The message for a person. Never carries an API key, a token or a local path.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The data attached with `with_details`, if any.
    pub fn details(&self) -> Option<&serde_json::Value> {
        self.details.as_ref()
    }

    /// The source is not one this build knows.
    pub(crate) fn unknown_source() -> Self {
        Self::bad("bad_source", "Unknown mod source.")
    }
}

impl fmt::Display for ModError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ModError {}
