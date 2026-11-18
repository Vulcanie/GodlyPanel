//! The trash: `<server>/.godlypanel-trash/<id>/data/<original path>` with a `meta.json` beside `data`. The id is
//! the time in milliseconds, a dash, and six hex digits, which is the layout Node writes, so both read the same
//! folder.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::classify::{is_protected_path, TRASH_FOLDER};
use crate::error::{is_missing, FsError, NOT_FOUND_MSG, TRASH_GONE_MSG};
use crate::manager::{info_at, EntryKind, FileManager};
use crate::meta::TrashMeta;
use crate::safe_path::{is_link_like, SafePath};
use crate::time::iso_millis;

const META_FILE: &str = "meta.json";
const DATA_FOLDER: &str = "data";

/// One item in the trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashItem {
    pub id: String,
    pub original_path: String,
    pub deleted_at: String,
    /// `file`, `dir`, `link` or `other`.
    pub kind: String,
}

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

impl FileManager {
    /// Moves an item into the trash and returns its id. The record is written before the item moves, and a folder
    /// that could not be completed is removed again. The server folder itself cannot be trashed.
    pub fn move_to_trash(&self, rel: &str) -> Result<String, FsError> {
        let sp = SafePath::resolve(&self.root, rel)?;
        if sp.is_root() {
            return Err(FsError::BadPath(
                "The server's own folder can't be moved to the trash.",
            ));
        }
        if is_protected_path(&sp.rel()) {
            return Err(FsError::Protected);
        }
        let md = info_at(&sp)?.ok_or(FsError::NotFound(NOT_FOUND_MSG))?;

        let trash_root = SafePath::resolve(&self.root, TRASH_FOLDER)?;
        fs::create_dir_all(trash_root.abs())?;
        let (id, trash_dir) = claim_trash_dir(trash_root.abs())?;

        let meta = TrashMeta {
            original_path: sp.rel(),
            deleted_at: iso_millis(SystemTime::now()),
            kind: EntryKind::of(&md).as_str().to_string(),
        };
        match stage_into_trash(&trash_dir, sp.abs(), sp.parts(), &meta) {
            Ok(()) => Ok(id),
            Err(err) => {
                let _ = remove_tree_no_follow(&trash_dir);
                Err(err)
            }
        }
    }

    /// The trash items that can be read, newest first. Anything in the folder that is not a trash id, or whose
    /// record is damaged, is left out.
    pub fn list_trash(&self) -> Result<Vec<TrashItem>, FsError> {
        let trash_root = SafePath::resolve(&self.root, TRASH_FOLDER)?;
        let names = match read_names(trash_root.abs())? {
            Some(names) => names,
            None => return Ok(Vec::new()),
        };
        let mut items: Vec<TrashItem> = names
            .iter()
            .filter(|name| is_trash_id(name))
            .filter_map(|name| read_item(&trash_root.abs().join(name), name))
            .collect();
        items.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(items)
    }

    /// Puts a trash item back where it was and returns its path. Nothing is overwritten. Folders that were removed
    /// since are made again, along the checked path only.
    pub fn restore_from_trash(&self, id: &str) -> Result<String, FsError> {
        if !is_trash_id(id) {
            return Err(FsError::BadTrashId);
        }
        let trash_dir = SafePath::resolve(&self.root, &format!("{TRASH_FOLDER}/{id}"))?;
        let item = read_item(trash_dir.abs(), id).ok_or(FsError::NotFound(TRASH_GONE_MSG))?;

        // The record is data, not something to trust: its path is checked exactly as a caller's path would be.
        let dest = SafePath::resolve(&self.root, &item.original_path)?;
        if dest.is_root() {
            return Err(FsError::BadPath(
                "That trash item has no place to go back to.",
            ));
        }
        if is_protected_path(&dest.rel()) {
            return Err(FsError::Protected);
        }
        let source = dest
            .parts()
            .iter()
            .fold(trash_dir.abs().join(DATA_FOLDER), |acc, part| {
                acc.join(part)
            });
        match fs::symlink_metadata(&source) {
            Ok(_) => {}
            Err(err) if is_missing(&err) => return Err(FsError::NotFound(TRASH_GONE_MSG)),
            Err(err) => return Err(err.into()),
        }
        if fs::symlink_metadata(dest.abs()).is_ok() {
            return Err(FsError::Exists);
        }

        if let Some(parent) = dest.abs().parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&source, dest.abs())?;
        remove_tree_no_follow(trash_dir.abs())?;
        Ok(dest.rel())
    }

    /// Empties the trash items whose id time is at least `older_than` ago, and returns how many were removed. A zero
    /// age empties everything. Stray folders and items that cannot be removed now are skipped.
    pub fn purge_trash(&self, older_than: Duration) -> Result<usize, FsError> {
        let trash_root = SafePath::resolve(&self.root, TRASH_FOLDER)?;
        let names = match read_names(trash_root.abs())? {
            Some(names) => names,
            None => return Ok(0),
        };
        let now_ms = now_millis();
        let cutoff = now_ms.saturating_sub(older_than.as_millis());
        let mut removed = 0;
        for name in names {
            if !is_trash_id(&name) {
                continue;
            }
            let ms: u128 = match name[..13].parse() {
                Ok(ms) => ms,
                Err(_) => continue,
            };
            if ms > cutoff {
                continue;
            }
            // Checked again per item, so a link planted in the trash is refused rather than followed.
            let item = match SafePath::resolve(&self.root, &format!("{TRASH_FOLDER}/{name}")) {
                Ok(item) => item,
                Err(_) => continue,
            };
            let md = match fs::symlink_metadata(item.abs()) {
                Ok(md) => md,
                Err(_) => continue,
            };
            if !md.is_dir() || is_link_like(&md) {
                continue;
            }
            if remove_tree_no_follow(item.abs()).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// True for the id shape `^\d{13}-[0-9a-f]{6}$`.
pub fn is_trash_id(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 20
        && bytes[13] == b'-'
        && bytes[..13].iter().all(|c| c.is_ascii_digit())
        && bytes[14..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn new_trash_id() -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(SEQUENCE.fetch_add(1, Ordering::Relaxed));
    hasher.write_u128(now_millis());
    let hex = format!("{:06x}", hasher.finish() & 0xff_ffff);
    format!("{:013}-{hex}", now_millis() % 10_000_000_000_000)
}

/// Makes a new trash folder with a fresh id. A name already taken is tried again with another id.
fn claim_trash_dir(trash_root: &Path) -> Result<(String, std::path::PathBuf), FsError> {
    for _ in 0..16 {
        let id = new_trash_id();
        let dir = trash_root.join(&id);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(io::Error::new(ErrorKind::AlreadyExists, "no free trash id").into())
}

/// Writes the record, then moves the item into `<trash>/data/<parts>`.
fn stage_into_trash(
    trash_dir: &Path,
    source: &Path,
    parts: &[String],
    meta: &TrashMeta,
) -> Result<(), FsError> {
    let dest = parts
        .iter()
        .fold(trash_dir.join(DATA_FOLDER), |acc, part| acc.join(part));
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(trash_dir.join(META_FILE), meta.to_json())?;
    fs::rename(source, &dest)?;
    Ok(())
}

/// A trash item's record, or `None` when the folder is not a real folder or the record is missing or damaged.
fn read_item(dir: &Path, id: &str) -> Option<TrashItem> {
    let md = fs::symlink_metadata(dir).ok()?;
    if !md.is_dir() || is_link_like(&md) {
        return None;
    }
    let text = fs::read(dir.join(META_FILE)).ok()?;
    let meta = TrashMeta::from_json(&String::from_utf8_lossy(&text))?;
    Some(TrashItem {
        id: id.to_string(),
        original_path: meta.original_path,
        deleted_at: meta.deleted_at,
        kind: meta.kind,
    })
}

/// The names in a folder, or `None` when the folder is not there.
fn read_names(dir: &Path) -> Result<Option<Vec<String>>, FsError> {
    let reader = match fs::read_dir(dir) {
        Ok(reader) => reader,
        Err(err) if is_missing(&err) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let mut names = Vec::new();
    for entry in reader {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    Ok(Some(names))
}

/// Removes a tree without following links. A link or junction is removed as a link, so nothing it points at is ever
/// deleted. Windows removes a junction with `rmdir` and a file link with `unlink`, so both are tried.
pub(crate) fn remove_tree_no_follow(path: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    if is_link_like(&md) {
        return fs::remove_file(path).or_else(|_| fs::remove_dir(path));
    }
    if md.is_dir() {
        for entry in fs::read_dir(path)? {
            remove_tree_no_follow(&entry?.path())?;
        }
        return fs::remove_dir(path);
    }
    fs::remove_file(path)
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
    fn trash_id_shape() {
        assert!(is_trash_id("1700000000000-00ff1a"));
        assert!(!is_trash_id("1700000000000-00FF1A"));
        assert!(!is_trash_id("170000000000-00ff1a"));
        assert!(!is_trash_id("1700000000000_00ff1a"));
        assert!(!is_trash_id("1700000000000-00ff1g"));
        assert!(!is_trash_id("1700000000000-00ff1a "));
        assert!(!is_trash_id("x"));
    }

    #[test]
    fn delete_moves_the_item_and_records_where_it_came_from() {
        let (dir, fm) = manager();
        fs::create_dir_all(dir.path().join("world").join("region")).expect("mkdir");
        fs::write(
            dir.path().join("world").join("region").join("r.0.0.mca"),
            b"data",
        )
        .expect("write");

        let id = fm.move_to_trash("world/region").expect("trash");
        assert!(is_trash_id(&id));
        assert!(!dir.path().join("world").join("region").exists());
        let data = dir
            .path()
            .join(TRASH_FOLDER)
            .join(&id)
            .join(DATA_FOLDER)
            .join("world")
            .join("region")
            .join("r.0.0.mca");
        assert_eq!(fs::read(data).expect("moved"), b"data");

        let meta = fs::read_to_string(dir.path().join(TRASH_FOLDER).join(&id).join(META_FILE))
            .expect("meta");
        assert!(meta.starts_with("{\"originalPath\":\"world/region\",\"deletedAt\":\""));
        assert!(meta.ends_with("\",\"type\":\"dir\"}"));
    }

    #[test]
    fn trash_refusals() {
        let (dir, fm) = manager();
        assert!(matches!(fm.move_to_trash(""), Err(FsError::BadPath(_))));
        assert!(matches!(
            fm.move_to_trash(TRASH_FOLDER),
            Err(FsError::Protected)
        ));
        assert!(matches!(
            fm.move_to_trash("missing.txt"),
            Err(FsError::NotFound(_))
        ));
        assert!(matches!(fm.move_to_trash("../x"), Err(FsError::Outside)));
        fs::write(dir.path().join("settings.bak"), b"x").expect("write");
        assert!(matches!(
            fm.move_to_trash("settings.bak"),
            Err(FsError::Protected)
        ));
    }

    #[test]
    fn list_is_newest_first_and_skips_strays() {
        let (dir, fm) = manager();
        let trash = dir.path().join(TRASH_FOLDER);
        fs::create_dir_all(&trash).expect("mkdir");
        for (id, original) in [
            ("1700000000000-aaaaaa", "old.txt"),
            ("1800000000000-bbbbbb", "new.txt"),
        ] {
            let item = trash.join(id);
            fs::create_dir_all(item.join(DATA_FOLDER)).expect("mkdir");
            let meta = TrashMeta {
                original_path: original.into(),
                deleted_at: "2026-01-01T00:00:00.000Z".into(),
                kind: "file".into(),
            };
            fs::write(item.join(META_FILE), meta.to_json()).expect("meta");
        }
        // A stray folder, a damaged record and a loose file are all left out.
        fs::create_dir_all(trash.join("stray")).expect("mkdir");
        fs::create_dir_all(trash.join("1900000000000-cccccc")).expect("mkdir");
        fs::write(
            trash.join("1900000000000-cccccc").join(META_FILE),
            b"{broken",
        )
        .expect("meta");
        fs::write(trash.join("loose.txt"), b"x").expect("write");

        let items = fm.list_trash().expect("list");
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["1800000000000-bbbbbb", "1700000000000-aaaaaa"]);
        assert_eq!(items[0].original_path, "new.txt");
        assert_eq!(items[0].kind, "file");
    }

    #[test]
    fn list_without_a_trash_folder_is_empty() {
        let (_dir, fm) = manager();
        assert!(fm.list_trash().expect("list").is_empty());
    }

    #[test]
    fn restore_puts_the_item_back_and_clears_the_trash_item() {
        let (dir, fm) = manager();
        fs::create_dir_all(dir.path().join("cfg")).expect("mkdir");
        fs::write(dir.path().join("cfg").join("a.yml"), b"a").expect("write");
        let id = fm.move_to_trash("cfg/a.yml").expect("trash");

        let path = fm.restore_from_trash(&id).expect("restore");
        assert_eq!(path, "cfg/a.yml");
        assert_eq!(
            fs::read(dir.path().join("cfg").join("a.yml")).expect("back"),
            b"a"
        );
        assert!(!dir.path().join(TRASH_FOLDER).join(&id).exists());
    }

    #[test]
    fn restore_refusals() {
        let (dir, fm) = manager();
        assert!(matches!(
            fm.restore_from_trash("../etc"),
            Err(FsError::BadTrashId)
        ));
        assert!(matches!(
            fm.restore_from_trash("1700000000000-000000"),
            Err(FsError::NotFound(_))
        ));

        fs::write(dir.path().join("keep.txt"), b"k").expect("write");
        let id = fm.move_to_trash("keep.txt").expect("trash");
        fs::write(dir.path().join("keep.txt"), b"new").expect("recreate");
        assert!(matches!(fm.restore_from_trash(&id), Err(FsError::Exists)));
        assert_eq!(fs::read(dir.path().join("keep.txt")).expect("read"), b"new");
    }

    #[test]
    fn restore_refuses_a_record_that_points_at_a_protected_or_outside_path() {
        let (dir, fm) = manager();
        let trash = dir.path().join(TRASH_FOLDER);
        let id = "1700000000000-123456";
        let item = trash.join(id);
        fs::create_dir_all(item.join(DATA_FOLDER)).expect("mkdir");
        fs::write(item.join(DATA_FOLDER).join("x"), b"x").expect("write");
        let write_meta = |original: &str| {
            let meta = TrashMeta {
                original_path: original.into(),
                deleted_at: "t".into(),
                kind: "file".into(),
            };
            fs::write(item.join(META_FILE), meta.to_json()).expect("meta");
        };
        write_meta("../escape.txt");
        assert!(matches!(fm.restore_from_trash(id), Err(FsError::Outside)));
        write_meta(".godlypanel-server.json");
        assert!(matches!(fm.restore_from_trash(id), Err(FsError::Protected)));
        write_meta("");
        assert!(matches!(
            fm.restore_from_trash(id),
            Err(FsError::BadPath(_))
        ));
        assert!(!dir.path().join("escape.txt").exists());
    }

    #[test]
    fn restore_recreates_missing_parent_folders() {
        let (dir, fm) = manager();
        fs::create_dir_all(dir.path().join("deep").join("tree")).expect("mkdir");
        fs::write(dir.path().join("deep").join("tree").join("f.txt"), b"f").expect("write");
        let id = fm.move_to_trash("deep").expect("trash");
        assert_eq!(fm.restore_from_trash(&id).expect("restore"), "deep");
        assert_eq!(
            fs::read(dir.path().join("deep").join("tree").join("f.txt")).expect("read"),
            b"f"
        );
    }

    #[test]
    fn purge_by_age_and_everything() {
        let (dir, fm) = manager();
        let trash = dir.path().join(TRASH_FOLDER);
        fs::create_dir_all(trash.join("1000000000000-aaaaaa")).expect("mkdir");
        fs::create_dir_all(trash.join("1000000000001-bbbbbb")).expect("mkdir");
        fs::create_dir_all(trash.join("stray")).expect("mkdir");

        // Older than a week removes only the two very old items (2001), not the stray folder.
        let week = Duration::from_secs(7 * 24 * 3600);
        assert_eq!(fm.purge_trash(week).expect("purge"), 2);
        assert!(trash.join("stray").exists());

        let now_id = format!("{:013}-cccccc", now_millis());
        fs::create_dir_all(trash.join(&now_id)).expect("mkdir");
        assert_eq!(fm.purge_trash(Duration::ZERO).expect("purge all"), 1);
        assert!(!trash.join(&now_id).exists());
        assert!(trash.join("stray").exists());
    }

    #[test]
    fn purge_does_not_follow_links_inside_the_trash() {
        let (dir, fm) = manager();
        let outside = tempfile::tempdir().expect("outside");
        fs::write(outside.path().join("precious.txt"), b"keep").expect("write");
        let trash = dir.path().join(TRASH_FOLDER);
        let item = trash.join("1000000000000-dddddd");
        fs::create_dir_all(item.join(DATA_FOLDER)).expect("mkdir");
        if make_dir_link(&item.join(DATA_FOLDER).join("link"), outside.path()) {
            fm.purge_trash(Duration::ZERO).expect("purge");
            assert_eq!(
                fs::read(outside.path().join("precious.txt")).expect("still there"),
                b"keep"
            );
        } else {
            eprintln!("SKIPPED: this host cannot create a directory link");
        }
    }

    #[test]
    fn remove_tree_removes_files_and_folders() {
        let dir = tempfile::tempdir().expect("temp");
        let tree = dir.path().join("tree");
        fs::create_dir_all(tree.join("a").join("b")).expect("mkdir");
        fs::write(tree.join("a").join("b").join("f"), b"f").expect("write");
        remove_tree_no_follow(&tree).expect("remove");
        assert!(!tree.exists());
    }

    /// Creates a directory link (symlink, or a junction on Windows), returning false when the host refuses.
    #[cfg(unix)]
    fn make_dir_link(link: &Path, target: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    /// Creates a junction with `mklink /J`, which needs no special privilege.
    #[cfg(windows)]
    fn make_dir_link(link: &Path, target: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|out| out.status.success())
    }
}
