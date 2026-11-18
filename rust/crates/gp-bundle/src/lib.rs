//! Server bundles (`.gpserver`): export and import, ported from the Node panel's `serverBundle.js` and `bundleImport.js`.
//!
//! A bundle is a zip. Its entries are the server's files, with this PC's paths replaced by tokens and (unless the export
//! asks to keep them) passwords replaced by tokens, plus a manifest named `.godlypanel-bundle.json`. Node and this crate
//! read and write the same format.
//!
//! * [`export`] writes a bundle for a server described by an [`ExportSpec`].
//! * [`inspect`] reads a bundle's manifest and entry list, without extracting anything.
//! * [`import`] makes a new server from a bundle, as an [`ImportPlan`] says.
//!
//! The crate reads and writes no server store. The caller passes in what it reads, and stores what it gets back.
//!
//! Deviations from the Node panel, all deliberate:
//! * Only zip bundles are read. Node can write tar.zst and tar.xz bundles when the backup format is changed; this crate
//!   refuses them as not a bundle, because their manifest cannot be read without extracting them.
//! * Export always writes zip. The Node backup format setting is not read here.
//! * With passwords left out, every text file is scrubbed, not only the few the record names. A text file of 1 MiB or
//!   more is left out and listed in [`ExportReport::skipped_unscrubbed`] rather than copied with its passwords.
//! * Import measures the real size of each file (by reading it) for the room check, rather than trusting the sizes the
//!   archive declares.
//! * Import fills tokens in every text file the manifest's `scrubbed` list names, as well as in the record's own files.
//! * Import does not change the ports in the files itself. [`ImportReport::port_changes`] lists them for the caller.
//! * Import does not start a game download or add schedules, mod entries or options to a store. The report carries them.

mod error;
mod export;
mod import;
mod inspect;
mod model;
mod text;
mod util;

pub use error::BundleError;
pub use export::{export, ExportOptions, ExportReport, ExportSpec, FolderSpec};
pub use import::{import, ImportLimits, ImportPlan, ImportProgress, ImportReport, PortPolicy};
pub use inspect::{inspect, BundleEntry, BundleInfo};
pub use model::{
    Catalog, GameInfo, Include, Manifest, BUNDLE_VERSION, DEFAULT_MANIFEST_BYTES,
    DEFAULT_MAX_ENTRIES, MANIFEST_NAME, MARKER_NAME, TEXT_LIMIT,
};
pub use util::FreeSpace;
