//! The file manager core: safe paths, atomic writes, trash and file operations.
//!
//! This is the Rust port of the Node file manager (`src/server/services/fileManager.js`) and its path
//! rules (`src/server/util/safePath.js`, `src/server/routes/files.js`). Nothing here is wired to a route yet.
//!
//! Every filesystem path built from user input goes through [`SafePath::resolve`]. [`FileManager`] only
//! ever joins caller text onto its root through that function.

pub mod atomic;
pub mod classify;
pub mod error;
pub mod manager;
pub mod meta;
pub mod safe_path;
pub mod time;
pub mod trash;

pub use error::FsError;
pub use manager::{DirEntry, EntryKind, FileManager, Listing, TextFile, WriteOutcome, LIST_LIMIT};
pub use meta::TrashMeta;
pub use safe_path::SafePath;
pub use trash::TrashItem;
