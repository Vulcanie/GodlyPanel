//! The one guarded HTTPS client: no automatic redirects, checked addresses, size caps, checksums, backoff.
//!
//! Every outbound request the panel makes goes through [`Client`]. Each hop of a request is checked the same way: the
//! scheme must be https, the host must match the allow-list when one is set, and every address the host resolves to
//! must be public. The checked addresses are pinned to the connection, so a second DNS answer can't redirect it.
//! Redirects are followed by this crate, one checked hop at a time, up to five.

#![forbid(unsafe_code)]

mod client;
mod download;
mod error;
mod guard;

pub use client::{Client, ClientBuilder};
pub use download::{DownloadOpts, Downloaded};
pub use error::NetError;
pub use guard::{is_blocked_address, ResolveFuture, Resolver, SystemResolver};
