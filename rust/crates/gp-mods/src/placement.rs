//! Putting a mod into a game's folder, switching it on or off, and taking it out. Each destination is built through
//! `gp_fs::SafePath`, and a name is only ever one plain name in the mods folder.
//!
//! The rules are Node's `modService.js`: which file types a game takes, a plain file is copied, a zip is unpacked through
//! gp-archive with the default limits and one top-level folder is kept (else a folder named after the zip), and a name that
//! is already there is `already_installed` (or replaced, for an upload).

use std::fs;
use std::path::{Path, PathBuf};

use gp_archive::{ArchiveError, Format, Limits};
use gp_fs::SafePath;

use crate::error::ModError;
use crate::templates::{Adapter, ServerTarget};
use crate::util::{io_failure, move_tree, present, remove_path, Scratch};

/// The extension a disabled mod carries.
pub(crate) const DISABLED: &str = ".disabled";
/// A mod never unpacks to more entries than this.
const MAX_ENTRIES: u64 = 20_000;
/// A mod never unpacks to more bytes than this (2 GiB).
const MAX_UNPACKED: u64 = 2 * 1024 * 1024 * 1024;

/// Turns a file-system refusal into the mod error with the same code.
pub(crate) fn fs_failure(err: gp_fs::FsError) -> ModError {
    ModError::new(err.code(), err.status(), err.to_string())
}

/// The path of one plain name inside a mods folder, through SafePath.
pub(crate) fn entry_path(dir: &Path, name: &str) -> Result<PathBuf, ModError> {
    SafePath::resolve(dir, name)
        .map(SafePath::into_abs)
        .map_err(fs_failure)
}

/// A file name the panel will use: letters, digits, spaces and `. _ - ( ) +`, starting with a letter or digit, 121 characters at most.
pub(crate) fn clean_name(raw: &str) -> Result<String, ModError> {
    let normalized = raw.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or("").to_owned();
    let bytes = base.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 121
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'(' | b')' | b'+' | b'-')
        })
        && !base.contains("..");
    if ok {
        Ok(base)
    } else {
        Err(ModError::bad(
            "bad_name",
            format!("\"{base}\" isn't a file name the panel will use. Use letters, numbers, spaces and . _ - ( ) +"),
        ))
    }
}

/// The extension of a name, lower-case, with its dot. Empty when there is none.
fn extension_of(name: &str) -> String {
    match name.rfind('.') {
        Some(at) if at > 0 => name[at..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Everything that can go wrong opening an archive, mapped to the codes Node gives.
fn open_failure() -> ModError {
    ModError::bad("bad_archive", "That file couldn't be opened as a zip.")
}

fn too_large() -> ModError {
    ModError::bad(
        "archive_too_large",
        "That archive would unpack to far more than a mod ever does, so it was refused.",
    )
}

fn extract_failure(err: ArchiveError) -> ModError {
    match err {
        ArchiveError::UnsafeName { .. }
        | ArchiveError::SpecialEntry { .. }
        | ArchiveError::Encrypted { .. }
        | ArchiveError::Duplicate { .. }
        | ArchiveError::Conflict { .. }
        | ArchiveError::LinkInPath { .. } => ModError::bad(
            "unsafe_archive",
            "That archive holds paths outside its own folder, so it was refused.",
        ),
        ArchiveError::TooManyEntries { .. }
        | ArchiveError::TotalTooLarge { .. }
        | ArchiveError::FileTooLarge { .. }
        | ArchiveError::RatioExceeded { .. } => too_large(),
        _ => open_failure(),
    }
}

/// Opens a zip into a fresh scratch folder, after checking its declared sizes and names. A bomb or a path that escapes is refused
/// before anything is written, and the extraction counts the bytes it really writes against the same limits.
pub(crate) fn unpack(zip: &Path) -> Result<Scratch, ModError> {
    match gp_archive::detect(zip) {
        Ok(Format::Zip) => {}
        _ => return Err(open_failure()),
    }
    let entries = gp_archive::inspect(zip).map_err(|_| open_failure())?;
    if entries.len() as u64 > MAX_ENTRIES {
        return Err(too_large());
    }
    let declared = entries
        .iter()
        .fold(0u64, |sum, e| sum.saturating_add(e.size));
    if declared > MAX_UNPACKED {
        return Err(too_large());
    }
    for entry in &entries {
        if gp_archive::validate_entry_name(&entry.name).is_err() {
            return Err(ModError::bad(
                "unsafe_archive",
                "That archive holds paths outside its own folder, so it was refused.",
            ));
        }
    }
    if entries.is_empty() {
        return Err(ModError::bad("empty_archive", "That archive is empty."));
    }
    let scratch = Scratch::new("gp-mod-")?;
    let limits = Limits {
        max_entries: MAX_ENTRIES,
        max_total_bytes: MAX_UNPACKED,
        max_file_bytes: MAX_UNPACKED,
        ..Limits::default()
    };
    gp_archive::extract(zip, scratch.path(), &limits, |_, _, _| {}).map_err(extract_failure)?;
    Ok(scratch)
}

/// Places one file in a mods folder. `keep_existing` leaves a plain file that is already there alone and reports it.
/// Returns the name it is known by in the folder.
pub(crate) fn install_into_folder(
    dir: &Path,
    original_name: &str,
    file: &Path,
    accepts: &[&str],
    keep_existing: bool,
) -> Result<String, ModError> {
    let name = clean_name(original_name)?;
    let ext = extension_of(&name);
    let is_archive = ext == ".zip";
    let allowed = if is_archive {
        accepts.contains(&"archive")
    } else {
        accepts.contains(&ext.as_str())
    };
    if !allowed {
        let list: Vec<&str> = accepts
            .iter()
            .map(|a| if *a == "archive" { ".zip archives" } else { *a })
            .collect();
        let shown = if ext.is_empty() {
            "that".to_owned()
        } else {
            ext
        };
        return Err(ModError::bad(
            "wrong_type",
            format!("This game takes {} files, not {shown}.", list.join(" or ")),
        ));
    }
    fs::create_dir_all(dir).map_err(io_failure)?;

    if !is_archive {
        let target = entry_path(dir, &name)?;
        if present(&target) {
            if keep_existing {
                return Err(ModError::new(
                    "already_installed",
                    409,
                    format!("{name} is already installed. Remove it first to replace it."),
                ));
            }
            remove_path(&target);
        }
        fs::copy(file, &target).map_err(io_failure)?;
        return Ok(name);
    }

    let scratch = unpack(file)?;
    let top: Vec<String> = fs::read_dir(scratch.path())
        .map_err(io_failure)?
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| !n.starts_with('.'))
        .collect();
    let single = match top.as_slice() {
        [only] => fs::symlink_metadata(scratch.path().join(only)).is_ok_and(|m| m.is_dir()),
        _ => false,
    };
    // A zip with one folder in it is that mod; anything else gets a folder named after the zip.
    let folder_name = if single {
        top[0].clone()
    } else {
        name.strip_suffix(".zip").unwrap_or(&name).to_owned()
    };
    let target = entry_path(dir, &clean_name(&folder_name)?)?;
    if present(&target) {
        return Err(ModError::new(
            "already_installed",
            409,
            format!("{folder_name} is already installed. Remove it first to replace it."),
        ));
    }
    let source = if single {
        scratch.path().join(&top[0])
    } else {
        scratch.path().to_path_buf()
    };
    move_tree(&source, &target)?;
    Ok(folder_name)
}

/// Adds a mod from a file already on disk (a download or an upload) to the target's mods folder. Returns the names it was given.
pub fn install_upload(
    target: &ServerTarget,
    original_name: &str,
    file: &Path,
    keep_existing: bool,
) -> Result<Vec<String>, ModError> {
    let template = target.template;
    if template.adapter == Adapter::ScriptIds {
        return Err(ModError::bad(
            "unsupported",
            "This game's mods aren't files you can upload.",
        ));
    }
    let name = install_into_folder(
        &target.mods_dir,
        original_name,
        file,
        template.accepts,
        keep_existing,
    )?;
    if template.adapter == Adapter::Workshop && name.to_ascii_lowercase().ends_with(".pak") {
        add_to_modlist(&target.mods_dir, &name)?;
    }
    Ok(vec![name])
}

/// Turns a mod on or off. A turned-off folder mod is renamed with ".disabled"; a Workshop mod is listed or unlisted in modlist.txt.
pub fn set_mod_enabled(target: &ServerTarget, id: &str, enabled: bool) -> Result<(), ModError> {
    match target.template.adapter {
        Adapter::ScriptIds => Err(ModError::bad(
            "unsupported",
            "Mods for this game are turned off by removing them.",
        )),
        Adapter::Workshop => {
            let name = clean_name(id)?.to_ascii_lowercase();
            let lines = read_modlist(&target.mods_dir);
            let others: Vec<String> = lines
                .into_iter()
                .filter(|l| listed_name(l) != name)
                .collect();
            let next = if enabled {
                let mut next = others;
                next.push(modlist_line(&clean_name(id)?));
                next
            } else {
                others
            };
            write_modlist(&target.mods_dir, &next)
        }
        Adapter::Folder | Adapter::Thunderstore => {
            toggle_folder_entry(&target.mods_dir, id, enabled)
        }
    }
}

/// Takes a mod out of the folder by its name. Only a name in the mods folder is accepted, never a path.
pub fn remove_mod(target: &ServerTarget, id: &str) -> Result<(), ModError> {
    match target.template.adapter {
        Adapter::ScriptIds => Err(ModError::bad(
            "unsupported",
            "Mods for this game are turned off by removing them.",
        )),
        Adapter::Workshop => {
            let name = clean_name(id)?;
            let key = name.to_ascii_lowercase();
            let lines: Vec<String> = read_modlist(&target.mods_dir)
                .into_iter()
                .filter(|l| listed_name(l) != key)
                .collect();
            write_modlist(&target.mods_dir, &lines)?;
            let path = entry_path(&target.mods_dir, &name)?;
            if present(&path) {
                remove_path(&path);
            }
            Ok(())
        }
        Adapter::Folder | Adapter::Thunderstore => remove_folder_entry(&target.mods_dir, id),
    }
}

fn toggle_folder_entry(dir: &Path, id: &str, enabled: bool) -> Result<(), ModError> {
    let name = clean_name(id.strip_suffix(DISABLED).unwrap_or(id))?;
    let on = entry_path(dir, &name)?;
    let off = entry_path(dir, &format!("{name}{DISABLED}"))?;
    let (from, to) = if enabled { (&off, &on) } else { (&on, &off) };
    if !present(from) {
        if present(to) {
            return Ok(()); // already in the state asked for
        }
        return Err(ModError::new("not_found", 404, "That mod isn't installed."));
    }
    if present(to) {
        return Err(ModError::new(
            "conflict",
            409,
            "A mod with that name is already in that state.",
        ));
    }
    fs::rename(from, to).map_err(io_failure)
}

fn remove_folder_entry(dir: &Path, id: &str) -> Result<(), ModError> {
    // An id is one name in the mods folder, never a path.
    let bad = || ModError::bad("bad_name", "That isn't a mod.");
    if id.is_empty() || id.contains(['/', '\\']) || id.contains("..") || id.starts_with('.') {
        return Err(bad());
    }
    let target = entry_path(dir, id)?;
    if !present(&target) {
        return Err(ModError::new("not_found", 404, "That mod isn't installed."));
    }
    remove_path(&target);
    Ok(())
}

/// The modlist.txt of a Workshop game: one `*Name.pak` line per enabled mod.
const MODLIST: &str = "modlist.txt";

/// The lines of modlist.txt, trimmed, without blank ones. A missing file is no lines.
pub(crate) fn read_modlist(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join(MODLIST))
        .map(|text| {
            text.split('\n')
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Writes modlist.txt with CRLF line ends, as the game reads it.
pub(crate) fn write_modlist(dir: &Path, lines: &[String]) -> Result<(), ModError> {
    fs::create_dir_all(dir).map_err(io_failure)?;
    let mut text = lines.join("\r\n");
    if !lines.is_empty() {
        text.push_str("\r\n");
    }
    fs::write(dir.join(MODLIST), text).map_err(io_failure)
}

/// The name a modlist line refers to: its file name, without the leading asterisk, lower-case.
pub(crate) fn listed_name(line: &str) -> String {
    let trimmed = line.trim();
    let without_star = trimmed.strip_prefix('*').unwrap_or(trimmed);
    let normalized = without_star.replace('\\', "/");
    normalized
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Conan wants each line as `*Name.pak`; the asterisk is part of the format.
pub(crate) fn modlist_line(pak_name: &str) -> String {
    format!("*{pak_name}")
}

/// Lists a pak in modlist.txt, unless it is listed already.
pub(crate) fn add_to_modlist(dir: &Path, pak_name: &str) -> Result<(), ModError> {
    let mut lines = read_modlist(dir);
    let key = pak_name.to_ascii_lowercase();
    if !lines.iter().any(|l| listed_name(l) == key) {
        lines.push(modlist_line(pak_name));
        write_modlist(dir, &lines)?;
    }
    Ok(())
}
