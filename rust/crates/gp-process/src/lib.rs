//! The process engine: everything about running game servers (ADR-012, stage S4).

pub mod control;
pub mod entry;
pub mod intent;
pub mod logs;
pub mod ops;
pub mod ownership;
pub mod pids;
pub mod store;

/// Milliseconds since the epoch, as the Node app's `Date.now()`.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
