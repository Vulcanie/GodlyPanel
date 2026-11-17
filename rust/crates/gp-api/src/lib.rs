//! HTTP surface of the GodlyPanel daemon: middleware, reverse proxy to the Node app, static UI.

pub mod lan_only;
pub mod same_origin;
pub mod security_headers;
