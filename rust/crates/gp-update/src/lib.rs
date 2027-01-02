//! Self-update (ADR-016 item 5): the signed manifest check (`manifest`), the request check that builds the plan (`request`),
//! and the swap-with-rollback that `gp-apply-update` runs (`apply`), which replaces `apply-update.ps1`.

pub mod apply;
#[cfg(unix)]
pub mod linux;
pub mod manifest;
pub mod request;
pub mod version;

/// The folder inside the panel's `updates` folder that the panel leaves a release in for the Linux system updater.
pub const INBOX: &str = "linux";
/// The file in the inbox whose appearance starts the updater.
pub const REQUEST: &str = "request";
/// The file in the updater's state folder that says one is installed; it holds the program folder it updates.
pub const READY: &str = "ready";
