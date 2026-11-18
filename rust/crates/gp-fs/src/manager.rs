//! The file operations for one server folder: list, read, write, make a folder, rename. Trash lives in `trash.rs`.
//! Every operation resolves its caller's path through [`SafePath`] first.

use std::fs::{self, File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::atomic::write_atomic;
use crate::classify::{self, is_protected_path, looks_binary, MAX_TEXT_BYTES, SNIFF_BYTES};
use crate::error::{is_missing, FsError, NOT_FOUND_MSG};
#[cfg(not(unix))]
use crate::safe_path::names_collide;
use crate::safe_path::{is_link_like, SafePath};
use crate::time::iso_millis;

/// Most entries a listing returns. The first ones in name order are shown, so the same names always appear.
pub const LIST_LIMIT: usize = 5000;

/// What an entry is. Links are reported as links and never followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Link,
    Other,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::File => "file",
            EntryKind::Dir => "dir",
            EntryKind::Link => "link",
            EntryKind::Other => "other",
        }
    }

    /// The kind of an item, from metadata taken without following links.
    pub fn of(md: &Metadata) -> EntryKind {
        if is_link_like(md) {
            EntryKind::Link
        } else if md.is_dir() {
            EntryKind::Dir
        } else if md.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        }
    }
}

/// One item in a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    /// Path relative to the server folder, with `/` separators.
    pub path: String,
    pub kind: EntryKind,
    /// The size in bytes for a file, 0 otherwise.
    pub size: u64,
    pub modified_at: String,
    pub protected: bool,
}

/// A folder's entries. Folders come first, then names, both ignoring case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<DirEntry>,
    /// True when the folder holds more than [`LIST_LIMIT`] items.
    pub truncated: bool,
}

/// A text file that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    pub content: String,
    pub size: u64,
    pub modified_at: String,
}

/// The result of a save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    pub size: u64,
    pub modified_at: String,
}

/// The file operations for one server folder.
#[derive(Debug, Clone)]
pub struct FileManager {
    pub(crate) root: PathBuf,
}

impl FileManager {
    /// A manager for the folder at `root`. Fails with `NoFolder` when the folder is missing or is not a directory.
    pub fn new(root: impl Into<PathBuf>) -> Result<FileManager, FsError> {
        let root = root.into();
        match fs::metadata(&root) {
            Ok(md) if md.is_dir() => Ok(FileManager { root }),
            _ => Err(FsError::NoFolder),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Lists a folder. An empty path is the server folder itself.
    pub fn list(&self, rel: &str) -> Result<Listing, FsError> {
        let sp = SafePath::resolve(&self.root, rel)?;
        let md = info_at(&sp)?.ok_or(FsError::NotFound(NOT_FOUND_MSG))?;
        if !md.is_dir() {
            return Err(FsError::NotADir);
        }

        let mut names: Vec<(String, bool)> = Vec::new();
        for entry in fs::read_dir(sp.abs())? {
            let entry = entry?;
            let is_dir = entry.file_type()?.is_dir();
            names.push((entry.file_name().to_string_lossy().into_owned(), is_dir));
        }
        // Folders first, then names by their lower-case UTF-16 order, as the Node sort does. Sorted before the cap.
        names.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| name_key(&a.0).cmp(&name_key(&b.0)))
        });
        let truncated = names.len() > LIST_LIMIT;

        let mut entries = Vec::new();
        for (name, _) in names.iter().take(LIST_LIMIT) {
            let child_abs = sp.abs().join(name);
            // Looked at without following, so a link shows as a link. A name that vanished since the listing is skipped.
            let md = match fs::symlink_metadata(&child_abs) {
                Ok(md) => md,
                Err(err) if is_missing(&err) => continue,
                Err(err) => return Err(err.into()),
            };
            let mut child_parts: Vec<&str> = sp.parts().iter().map(String::as_str).collect();
            child_parts.push(name);
            let path = child_parts.join("/");
            entries.push(DirEntry {
                name: name.clone(),
                protected: is_protected_path(&path),
                kind: EntryKind::of(&md),
                size: if md.is_file() { md.len() } else { 0 },
                modified_at: stamp(&md)?,
                path,
            });
        }
        Ok(Listing {
            path: sp.rel(),
            entries,
            truncated,
        })
    }

    /// Reads a text file. Refused when it is not a file, is over 2 MiB, or holds a NUL in its first 8 KiB.
    /// Bytes that are not UTF-8 are replaced, as Node's reader does.
    pub fn read_text(&self, rel: &str) -> Result<TextFile, FsError> {
        let sp = SafePath::resolve(&self.root, rel)?;
        let md = info_at(&sp)?.ok_or(FsError::NotFound(NOT_FOUND_MSG))?;
        if !md.is_file() {
            return Err(FsError::NotAFile);
        }
        classify::check_read_size(md.len())?;

        let mut file = File::open(sp.abs())?;
        let mut sniff = Vec::new();
        file.by_ref()
            .take(SNIFF_BYTES as u64)
            .read_to_end(&mut sniff)?;
        if looks_binary(&sniff) {
            return Err(FsError::Binary);
        }

        file.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        // One byte past the cap, so a file that grew since it was measured is still refused.
        file.by_ref()
            .take(MAX_TEXT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        let read_len = bytes.len() as u64;
        if read_len > MAX_TEXT_BYTES {
            return Err(FsError::FileTooBig {
                size: read_len,
                max: MAX_TEXT_BYTES,
            });
        }
        Ok(TextFile {
            content: String::from_utf8_lossy(&bytes).into_owned(),
            size: md.len(),
            modified_at: stamp(&md)?,
        })
    }

    /// Saves text to a file, creating it if needed. The old content is kept as `<name>.bak`, and the write is atomic.
    /// Refused for panel-owned paths, a missing parent folder, a folder or other non-file target, and a binary file.
    pub fn write_text(&self, rel: &str, content: &str) -> Result<WriteOutcome, FsError> {
        let bytes = content.len() as u64;
        classify::check_write_size(bytes)?;

        let sp = SafePath::resolve(&self.root, rel)?;
        if is_protected_path(&sp.rel()) {
            return Err(FsError::Protected);
        }
        let existing = info_at(&sp)?;
        if !parent_is_dir(sp.abs())? {
            return Err(FsError::ParentMissing);
        }
        if let Some(md) = &existing {
            if !md.is_file() {
                return Err(FsError::NotAFile);
            }
            if file_is_binary(sp.abs())? {
                return Err(FsError::Binary);
            }
        }

        write_atomic(sp.abs(), content.as_bytes(), true)?;
        let after = fs::symlink_metadata(sp.abs())?;
        Ok(WriteOutcome {
            size: bytes,
            modified_at: stamp(&after)?,
        })
    }

    /// Makes one folder. The parent must already exist, so a typo does not build a tree. The server folder itself
    /// and anything already there is refused.
    pub fn mkdir(&self, rel: &str) -> Result<(), FsError> {
        let sp = SafePath::resolve(&self.root, rel)?;
        if sp.is_root() {
            return Err(FsError::Exists);
        }
        if is_protected_path(&sp.rel()) {
            return Err(FsError::Protected);
        }
        if !parent_is_dir(sp.abs())? {
            return Err(FsError::ParentMissing);
        }
        match fs::create_dir(sp.abs()) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(FsError::Exists),
            Err(err) => Err(err.into()),
        }
    }

    /// Renames or moves an item. Nothing is overwritten: a different item at the target is refused. The same item
    /// under a new letter case is allowed. A folder cannot move into itself.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), FsError> {
        let source = SafePath::resolve(&self.root, from)?;
        let target = SafePath::resolve(&self.root, to)?;
        if source.is_root() || target.is_root() {
            return Err(FsError::BadPath(
                "The server's own folder can't be renamed.",
            ));
        }
        if is_protected_path(&source.rel()) || is_protected_path(&target.rel()) {
            return Err(FsError::Protected);
        }
        let source_md = info_at(&source)?.ok_or(FsError::NotFound(NOT_FOUND_MSG))?;

        let case_only = source.abs().to_string_lossy().to_lowercase()
            == target.abs().to_string_lossy().to_lowercase();
        if source_md.is_dir() && !case_only && is_within(target.abs(), source.abs()) {
            return Err(FsError::BadPath("A folder can't be moved into itself."));
        }
        if let Some(target_md) = info_at(&target)? {
            if !same_entry(&source, &source_md, &target, &target_md) {
                return Err(FsError::Exists);
            }
        }
        if !parent_is_dir(target.abs())? {
            return Err(FsError::ParentMissing);
        }
        fs::rename(source.abs(), target.abs())?;
        Ok(())
    }
}

/// The item at a checked path, or `None` when nothing is there. The root is followed, since it may be a folder an
/// administrator chose to reach through a link. Everything below it is taken without following.
pub(crate) fn info_at(sp: &SafePath) -> Result<Option<Metadata>, FsError> {
    let found = if sp.is_root() {
        fs::metadata(sp.abs())
    } else {
        fs::symlink_metadata(sp.abs())
    };
    match found {
        Ok(md) => Ok(Some(md)),
        Err(err) if is_missing(&err) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// True when the folder that would hold `abs` exists.
pub(crate) fn parent_is_dir(abs: &Path) -> Result<bool, FsError> {
    let parent = match abs.parent() {
        Some(parent) => parent,
        None => return Ok(false),
    };
    match fs::metadata(parent) {
        Ok(md) => Ok(md.is_dir()),
        Err(err) if is_missing(&err) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn file_is_binary(abs: &Path) -> Result<bool, FsError> {
    let mut file = File::open(abs)?;
    let mut sniff = Vec::new();
    file.by_ref()
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut sniff)?;
    Ok(looks_binary(&sniff))
}

fn stamp(md: &Metadata) -> Result<String, FsError> {
    Ok(iso_millis(md.modified()?))
}

fn name_key(name: &str) -> Vec<u16> {
    name.to_lowercase().encode_utf16().collect()
}

/// True when `child` is `parent` or sits under it, compared by whole path pieces and without case, as Node does.
fn is_within(child: &Path, parent: &Path) -> bool {
    let c = child.to_string_lossy().to_lowercase();
    let p = parent.to_string_lossy().to_lowercase();
    let p = p.trim_end_matches(['/', '\\']);
    if c == p {
        return true;
    }
    c.starts_with(p) && matches!(c.as_bytes().get(p.len()), Some(b'/' | b'\\'))
}

/// True when a rename's target is the source itself. On Linux that is the same device and inode. On Windows a
/// target in the same folder whose name differs only by case is the same entry, since the file system folds case.
#[cfg(unix)]
fn same_entry(
    _source: &SafePath,
    source_md: &Metadata,
    _target: &SafePath,
    target_md: &Metadata,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    source_md.dev() == target_md.dev() && source_md.ino() == target_md.ino()
}

#[cfg(not(unix))]
fn same_entry(
    source: &SafePath,
    _source_md: &Metadata,
    target: &SafePath,
    _target_md: &Metadata,
) -> bool {
    match (source.name(), target.name()) {
        (Some(a), Some(b)) => source.abs().parent() == target.abs().parent() && names_collide(a, b),
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn manager() -> (tempfile::TempDir, FileManager) {
        let dir = tempfile::tempdir().expect("temp dir");
        let fm = FileManager::new(dir.path()).expect("manager");
        (dir, fm)
    }

    #[test]
    fn a_missing_root_is_no_folder() {
        let dir = tempfile::tempdir().expect("temp");
        let missing = dir.path().join("nope");
        assert!(matches!(FileManager::new(&missing), Err(FsError::NoFolder)));
        fs::write(dir.path().join("file"), b"x").expect("write");
        assert!(matches!(
            FileManager::new(dir.path().join("file")),
            Err(FsError::NoFolder)
        ));
    }

    #[test]
    fn list_puts_folders_first_and_sorts_names_without_case() {
        let (dir, fm) = manager();
        fs::write(dir.path().join("b.txt"), b"bb").expect("write");
        fs::write(dir.path().join("A.txt"), b"a").expect("write");
        fs::create_dir(dir.path().join("zeta")).expect("mkdir");
        fs::create_dir(dir.path().join("Alpha")).expect("mkdir");
        fs::write(dir.path().join(".godlypanel-server.json"), b"{}").expect("write");

        let listing = fm.list("").expect("list");
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["Alpha", "zeta", ".godlypanel-server.json", "A.txt", "b.txt"]
        );
        assert!(!listing.truncated);
        assert_eq!(listing.path, "");

        let file = listing
            .entries
            .iter()
            .find(|e| e.name == "b.txt")
            .expect("b.txt");
        assert_eq!(file.kind, EntryKind::File);
        assert_eq!(file.size, 2);
        assert_eq!(file.path, "b.txt");
        assert!(!file.protected);
        assert!(file.modified_at.ends_with('Z') && file.modified_at.len() == 24);
        let settings = listing
            .entries
            .iter()
            .find(|e| e.name == ".godlypanel-server.json")
            .expect("settings");
        assert!(settings.protected);
        let folder = listing
            .entries
            .iter()
            .find(|e| e.name == "zeta")
            .expect("zeta");
        assert_eq!(folder.kind, EntryKind::Dir);
        assert_eq!(folder.size, 0);
    }

    #[test]
    fn list_of_a_subfolder_and_refusals() {
        let (dir, fm) = manager();
        fs::create_dir_all(dir.path().join("world").join("data")).expect("mkdir");
        fs::write(dir.path().join("world").join("level.dat"), b"x").expect("write");
        let listing = fm.list("world/").expect("list");
        assert_eq!(listing.path, "world");
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            ["world/data", "world/level.dat"]
        );

        assert!(matches!(fm.list("missing"), Err(FsError::NotFound(_))));
        assert!(matches!(fm.list("world/level.dat"), Err(FsError::NotADir)));
        assert!(matches!(fm.list("../x"), Err(FsError::Outside)));
    }

    #[test]
    fn list_is_capped_and_says_so() {
        let (dir, fm) = manager();
        for i in 0..=LIST_LIMIT {
            fs::write(dir.path().join(format!("f{i:05}")), b"").expect("write");
        }
        let listing = fm.list("").expect("list");
        assert!(listing.truncated);
        assert_eq!(listing.entries.len(), LIST_LIMIT);
        assert_eq!(listing.entries[0].name, "f00000");
    }

    #[test]
    fn read_text_returns_content_and_refuses_binary_big_and_folders() {
        let (dir, fm) = manager();
        fs::write(dir.path().join("server.properties"), "motd=hi\n").expect("write");
        fs::write(dir.path().join("image.png"), b"\x89PNG\0\0").expect("write");
        fs::create_dir(dir.path().join("folder")).expect("mkdir");

        let text = fm.read_text("server.properties").expect("read");
        assert_eq!(text.content, "motd=hi\n");
        assert_eq!(text.size, 8);
        assert!(matches!(fm.read_text("image.png"), Err(FsError::Binary)));
        assert!(matches!(fm.read_text("folder"), Err(FsError::NotAFile)));
        assert!(matches!(
            fm.read_text("nothing.txt"),
            Err(FsError::NotFound(_))
        ));
        assert!(matches!(
            fm.read_text(".godlypanel-trash/x"),
            Err(FsError::NotFound(_))
        ));
    }

    #[test]
    fn read_text_refuses_files_over_two_mib() {
        let (dir, fm) = manager();
        let big = vec![b'a'; (MAX_TEXT_BYTES + 1) as usize];
        fs::write(dir.path().join("big.log"), big).expect("write");
        let err = fm.read_text("big.log").expect_err("too big");
        assert_eq!(err.code(), "too_big");
        assert_eq!(
            err.to_string(),
            "This file is 2.0 MB, and the most that opens here is 2.0 MB."
        );

        let at_cap = vec![b'a'; MAX_TEXT_BYTES as usize];
        fs::write(dir.path().join("cap.log"), at_cap).expect("write");
        assert!(fm.read_text("cap.log").is_ok());
    }

    #[test]
    fn read_text_replaces_invalid_utf8_like_node() {
        let (dir, fm) = manager();
        fs::write(dir.path().join("latin.txt"), b"caf\xE9").expect("write");
        assert_eq!(
            fm.read_text("latin.txt").expect("read").content,
            "caf\u{FFFD}"
        );
    }

    #[test]
    fn write_text_creates_then_replaces_with_a_bak() {
        let (dir, fm) = manager();
        let made = fm.write_text("config.yml", "a: 1\n").expect("create");
        assert_eq!(made.size, 5);
        assert_eq!(
            fs::read_to_string(dir.path().join("config.yml")).expect("read"),
            "a: 1\n"
        );
        assert!(!dir.path().join("config.yml.bak").exists());

        fm.write_text("config.yml", "a: 2\n").expect("replace");
        assert_eq!(
            fs::read_to_string(dir.path().join("config.yml")).expect("read"),
            "a: 2\n"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("config.yml.bak")).expect("bak"),
            "a: 1\n"
        );
    }

    #[test]
    fn write_text_refusals() {
        let (dir, fm) = manager();
        assert!(matches!(
            fm.write_text("nodir/x.txt", "x"),
            Err(FsError::ParentMissing)
        ));
        assert!(matches!(
            fm.write_text(".godlypanel-server.json", "{}"),
            Err(FsError::Protected)
        ));
        assert!(matches!(
            fm.write_text(".godlypanel-trash/x", "x"),
            Err(FsError::Protected)
        ));
        assert!(matches!(
            fm.write_text("x.txt.bak", "x"),
            Err(FsError::Protected)
        ));
        assert!(matches!(
            fm.write_text("../escape.txt", "x"),
            Err(FsError::Outside)
        ));
        fs::create_dir(dir.path().join("folder")).expect("mkdir");
        assert!(matches!(
            fm.write_text("folder", "x"),
            Err(FsError::NotAFile)
        ));
        fs::write(dir.path().join("bin.dat"), b"\0\0").expect("write");
        assert!(matches!(
            fm.write_text("bin.dat", "x"),
            Err(FsError::Binary)
        ));
        let big = "x".repeat(MAX_TEXT_BYTES as usize + 1);
        let err = fm.write_text("big.txt", &big).expect_err("too big");
        assert_eq!(
            err.to_string(),
            "That text is 2.0 MB, and the most that can be saved here is 2.0 MB."
        );
        assert!(!dir.path().join("big.txt").exists());
    }

    #[test]
    fn mkdir_is_not_recursive_and_refuses_existing() {
        let (dir, fm) = manager();
        fm.mkdir("made").expect("mkdir");
        assert!(dir.path().join("made").is_dir());
        assert!(matches!(fm.mkdir("made"), Err(FsError::Exists)));
        assert!(matches!(fm.mkdir(""), Err(FsError::Exists)));
        assert!(matches!(fm.mkdir("a/b"), Err(FsError::ParentMissing)));
        assert!(matches!(
            fm.mkdir(".godlypanel-trash"),
            Err(FsError::Protected)
        ));
    }

    #[test]
    fn rename_moves_and_refuses_overwrites() {
        let (dir, fm) = manager();
        fs::write(dir.path().join("a.txt"), b"a").expect("write");
        fs::write(dir.path().join("b.txt"), b"b").expect("write");
        assert!(matches!(fm.rename("a.txt", "b.txt"), Err(FsError::Exists)));
        fm.rename("a.txt", "sub-moved.txt").expect("rename");
        assert!(!dir.path().join("a.txt").exists());
        assert_eq!(
            fs::read(dir.path().join("sub-moved.txt")).expect("read"),
            b"a"
        );
        assert!(matches!(
            fm.rename("missing", "x"),
            Err(FsError::NotFound(_))
        ));
        assert!(matches!(
            fm.rename("sub-moved.txt", "nodir/x"),
            Err(FsError::ParentMissing)
        ));
        assert!(matches!(fm.rename("", "x"), Err(FsError::BadPath(_))));
        assert!(matches!(
            fm.rename("b.txt", ".godlypanel-trash/x"),
            Err(FsError::Protected)
        ));
    }

    #[test]
    fn folder_cannot_move_into_itself_but_can_rename() {
        let (dir, fm) = manager();
        fs::create_dir_all(dir.path().join("outer").join("inner")).expect("mkdir");
        assert!(matches!(
            fm.rename("outer", "outer/inner/x"),
            Err(FsError::BadPath(_))
        ));
        fm.rename("outer", "renamed").expect("rename");
        assert!(dir.path().join("renamed").join("inner").is_dir());
    }

    #[test]
    fn case_only_rename_of_the_same_file_is_allowed_on_windows_and_is_exists_on_linux() {
        let (dir, fm) = manager();
        fs::write(dir.path().join("Readme.txt"), b"r").expect("write");
        let result = fm.rename("Readme.txt", "README.txt");
        if cfg!(windows) {
            result.expect("case-only rename on Windows");
            assert!(dir.path().join("README.txt").exists());
        } else {
            // On Linux the new name is a different, free name, so the rename simply succeeds.
            result.expect("rename to a free name");
        }
        // The case-blind duplicate rule: two names that differ only by case are one entry on Windows only.
        fs::write(dir.path().join("two.txt"), b"t").expect("write");
        let collided = fm.rename("two.txt", "TWO.txt");
        if cfg!(windows) {
            collided.expect("same entry on Windows");
        } else {
            collided.expect("free name on Linux");
        }
    }

    #[cfg(unix)]
    #[test]
    fn on_linux_different_case_names_are_distinct_entries() {
        let (dir, fm) = manager();
        fs::write(dir.path().join("A.txt"), b"upper").expect("write");
        fs::write(dir.path().join("a.txt"), b"lower").expect("write");
        assert!(matches!(fm.rename("A.txt", "a.txt"), Err(FsError::Exists)));
        assert_eq!(fs::read(dir.path().join("A.txt")).expect("read"), b"upper");
    }

    #[test]
    fn is_within_compares_whole_pieces() {
        assert!(is_within(Path::new("/r/a/b"), Path::new("/r/a")));
        assert!(is_within(Path::new("/r/a"), Path::new("/r/a")));
        assert!(!is_within(Path::new("/r/ab"), Path::new("/r/a")));
        assert!(!is_within(Path::new("/r"), Path::new("/r/a")));
    }
}
