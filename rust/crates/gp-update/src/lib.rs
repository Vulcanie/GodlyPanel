//! Self-update (ADR-016 item 5): the signed manifest check (`manifest`), the request check that builds the plan (`request`),
//! and the swap-with-rollback that `gp-apply-update` runs (`apply`), which replaces `apply-update.ps1`.

pub mod apply;
pub mod manifest;
pub mod request;
