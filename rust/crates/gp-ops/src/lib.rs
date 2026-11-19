//! Ops for the panel (ADR-014, item 9): storage usage, metrics history and sampling, log listing,
//! reading and search, and the low-disk check.
//!
//! The library holds no global state and reads no config. Callers pass folders and settings in.
//! Functions that touch the disk with `std::fs` are blocking: call them from `spawn_blocking`.

pub mod disks;
pub mod error;
pub mod logs;
pub mod metrics;
pub mod sampler;
pub mod storage;
pub mod util;

pub use error::OpsError;
