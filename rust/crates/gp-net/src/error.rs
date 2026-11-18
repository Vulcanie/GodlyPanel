//! The one error type every call returns. `code()` is stable: callers and logs match on it, not on the message.

use std::fmt;

/// Why a guarded request or download failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// The URL is not one the client can parse or request.
    InvalidUrl(String),
    /// The scheme is not https (or http in loopback test mode).
    BlockedScheme(String),
    /// The URL carries a user name or password, or a port the client does not allow.
    BlockedUrl(String),
    /// The host is not on the allow-list.
    BlockedHost(String),
    /// A name or literal resolved to an address in a refused range.
    BlockedAddress(String),
    /// The name could not be resolved to any address.
    DnsFailed(String),
    /// More redirects than the client follows.
    TooManyRedirects,
    /// A redirect came back with no usable Location header.
    BadRedirect,
    /// The body is larger than the cap, from Content-Length or as it streamed.
    TooLarge { limit: u64 },
    /// The downloaded bytes do not match the checksum the caller gave.
    ChecksumMismatch { algorithm: &'static str },
    /// The caller gave an option the client can't use (a malformed checksum, a bad header).
    BadOption(String),
    /// The server answered with a status that is not a success, after any retries.
    HttpStatus(u16),
    /// The connection could not be made (refused, reset, connect timeout). Retried before it is returned.
    Connect(String),
    /// A read or the total time limit ran out.
    Timeout,
    /// The body could not be read or decoded as JSON.
    Body(String),
    /// Writing or renaming the destination file failed.
    Io(String),
    /// The HTTP client could not be built from the client settings.
    Build(String),
    /// Any other transport failure.
    Transport(String),
}

impl NetError {
    /// The stable machine code for this failure. Never changes once published.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "invalid_url",
            Self::BlockedScheme(_) => "blocked_scheme",
            Self::BlockedUrl(_) => "blocked_url",
            Self::BlockedHost(_) => "blocked_host",
            Self::BlockedAddress(_) => "blocked_address",
            Self::DnsFailed(_) => "dns_failed",
            Self::TooManyRedirects => "too_many_redirects",
            Self::BadRedirect => "bad_redirect",
            Self::TooLarge { .. } => "too_large",
            Self::ChecksumMismatch { .. } => "checksum_mismatch",
            Self::BadOption(_) => "bad_option",
            Self::HttpStatus(_) => "http_status",
            Self::Connect(_) => "connect_failed",
            Self::Timeout => "timeout",
            Self::Body(_) => "bad_body",
            Self::Io(_) => "io",
            Self::Build(_) => "client_build_failed",
            Self::Transport(_) => "transport",
        }
    }

    /// The HTTP status, for `HttpStatus` failures.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::HttpStatus(s) => Some(*s),
            _ => None,
        }
    }

    /// True when the same request may succeed if it is sent again.
    pub(crate) fn is_retryable(&self) -> bool {
        matches!(self, Self::Connect(_))
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(u) => write!(f, "not a valid address: {u}"),
            Self::BlockedScheme(s) => write!(f, "scheme {s} is not allowed"),
            Self::BlockedUrl(why) => write!(f, "address refused: {why}"),
            Self::BlockedHost(h) => write!(f, "host {h} is not on the allow-list"),
            Self::BlockedAddress(ip) => write!(f, "address {ip} is not a public address"),
            Self::DnsFailed(h) => write!(f, "could not resolve {h}"),
            Self::TooManyRedirects => write!(f, "too many redirects"),
            Self::BadRedirect => write!(f, "redirect without a usable location"),
            Self::TooLarge { limit } => write!(f, "response is larger than the {limit}-byte limit"),
            Self::ChecksumMismatch { algorithm } => {
                write!(f, "downloaded file does not match its {algorithm} checksum")
            }
            Self::BadOption(why) => write!(f, "bad request option: {why}"),
            Self::HttpStatus(s) => write!(f, "server answered HTTP {s}"),
            Self::Connect(why) => write!(f, "could not connect: {why}"),
            Self::Timeout => write!(f, "the request timed out"),
            Self::Body(why) => write!(f, "could not read the response: {why}"),
            Self::Io(why) => write!(f, "file error: {why}"),
            Self::Build(why) => write!(f, "could not build the HTTP client: {why}"),
            Self::Transport(why) => write!(f, "request failed: {why}"),
        }
    }
}

impl std::error::Error for NetError {}
