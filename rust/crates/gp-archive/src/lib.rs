//! Reading and writing zip and tar archives with every entry checked before anything is written.
//!
//! * [`detect`] identifies a file by its magic bytes, never by its name.
//! * [`inspect`] lists entries without writing anything.
//! * [`extract`] validates the whole archive first (names, link and device entries, counts, declared
//!   sizes, existing targets, links in the destination path). Only then does it write, and it counts
//!   the bytes it actually produces against the same limits. Any failure removes what was written.
//! * [`create_zip`] writes a zip64 archive with UTF-8 names and never follows links.
//!
//! Supported reads: zip, tar, tar.gz and tar.zst. tar.xz is detected but refused, because no pure
//! Rust streaming xz decoder is wired in yet.

mod create;
mod detect;
mod error;
mod extract;
mod fsutil;
mod names;
mod read;

pub use create::{create_zip, ZipOptions, ZipReport};
pub use detect::{detect, Format};
pub use error::ArchiveError;
pub use extract::{extract, ExtractReport, Limits};
pub use names::{decode_legacy_name, validate_entry_name};
pub use read::{inspect, EntryInfo, EntryKind};
