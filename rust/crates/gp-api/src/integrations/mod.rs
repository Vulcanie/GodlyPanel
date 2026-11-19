//! The integrations owner (ADR-015, `GP_INTEGRATIONS_OWNER=rust`): the alert webhook, the audit feed, mail, the Discord status
//! message and update alerts, and the gateway bot, over the activity events the daemon writes and the ones Node forwards.

pub mod host;
pub mod internal;
pub mod ports;
pub mod status_post;

pub use host::IntegrationsHost;
