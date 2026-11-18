//! The one error type. The codes are the Node panel's `BundleError` codes, so a caller maps them the same way.

use std::fmt;

/// A refused or failed bundle operation.
///
/// [`code`](Self::code) is stable and is the code the Node panel gives the same failure. [`status`](Self::status) is the
/// HTTP status Node uses for it. The message is for people and may change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleError {
    code: &'static str,
    status: u16,
    message: String,
}

impl BundleError {
    pub(crate) fn new(code: &'static str, status: u16, message: impl Into<String>) -> Self {
        Self {
            code,
            status,
            message: message.into(),
        }
    }

    /// A refusal with the default status of 400.
    pub(crate) fn bad(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 400, message)
    }

    /// The stable code, such as `not_a_bundle` or `name_taken`.
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The HTTP status Node uses for this failure.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The message, worded the way the Node panel words it.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BundleError {}

/// A file-system failure, under the code the calling operation maps it to.
pub(crate) fn io_error(code: &'static str, err: std::io::Error) -> BundleError {
    BundleError::new(code, 500, format!("file error: {err}"))
}
