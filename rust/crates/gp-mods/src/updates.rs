//! Checking the mods in the lock for newer versions, and updating one of them. A check only asks each source what is newest; nothing
//! is downloaded or written. An update stages the old mod's files outside the game folders, removes them, installs the new version,
//! and puts the staged files back if anything fails, so a failed update leaves the old mod as it was.

use std::fs;
use std::path::Path;

use crate::context::Ctx;
use crate::error::ModError;
use crate::installer::{install_from_source, InstallReport, Skipped};
use crate::lock::{LockEntry, ModLocks};
use crate::placement::{remove_mod, set_mod_enabled};
use crate::record::record_installed;
use crate::sources::{self, Resolved};
use crate::templates::{Adapter, ServerTarget};
use crate::util::{copy_tree, is_safe_name, present, remove_path, Scratch};

/// At most this many lock entries are checked in one call.
pub const MAX_CHECKED: usize = 50;
/// At most this many are asked at once.
pub const CHECK_AT_ONCE: usize = 3;
const DISABLED: &str = ".disabled";

/// What a check found for one mod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// A newer version exists.
    Update,
    /// The newest version is the one installed.
    Current,
    /// It can't be asked from the panel (a direct link, a Workshop item, or a source that needs a choice).
    Manual,
    /// The check failed; the row carries the reason.
    Error,
}

impl Status {
    /// The text the API uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Update => "update",
            Status::Current => "current",
            Status::Manual => "manual",
            Status::Error => "error",
        }
    }
}

/// Why a check failed: the stable code and a message a person can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckError {
    pub code: &'static str,
    pub message: String,
}

/// One row of an update check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRow {
    pub id: String,
    pub name: String,
    pub source: String,
    pub reference: String,
    pub current: String,
    pub latest: Option<String>,
    pub status: Status,
    pub error: Option<CheckError>,
    /// True when another mod needed this one.
    pub dependency: bool,
}

/// The result of a successful update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOutcome {
    pub id: String,
    pub from: String,
    pub to: String,
    pub installed: Vec<String>,
    pub unverified: Vec<String>,
    pub skipped: Vec<Skipped>,
}

/// A reference with any "@pin" taken off, so the source is asked for its newest version rather than the pinned one.
fn unpinned_ref(entry: &LockEntry) -> &str {
    entry
        .reference
        .find('@')
        .map_or(entry.reference.as_str(), |at| &entry.reference[..at])
}

/// A direct link has nothing to ask, and a Workshop item is updated by SteamCMD: neither is checked here.
fn is_manual(entry: &LockEntry) -> bool {
    entry.source == "url" || entry.source == "workshop"
}

/// The newest version a source has for an entry. None for a source that can't be asked, or whose answer needs a choice a person
/// has to make. Any other failure goes up.
async fn latest_of(entry: &LockEntry, ctx: &Ctx) -> Result<Option<Resolved>, ModError> {
    if is_manual(entry) {
        return Ok(None);
    }
    let Some(provider) = sources::provider(&entry.source) else {
        return Ok(None);
    };
    match provider.resolve(unpinned_ref(entry), ctx).await {
        Ok(resolved) if resolved.version.is_empty() => Err(ModError::new(
            "check_failed",
            502,
            "Couldn't check this mod.",
        )),
        Ok(resolved) => Ok(Some(resolved)),
        Err(err) if err.code() == "choose_asset" => Ok(None),
        Err(err) => Err(err),
    }
}

/// One entry's check. Never fails: a failure is a row with status `error`.
async fn check_one(entry: &LockEntry, ctx: &Ctx) -> UpdateRow {
    let mut row = UpdateRow {
        id: entry.id.clone(),
        name: entry
            .names
            .first()
            .cloned()
            .unwrap_or_else(|| entry.reference.clone()),
        source: entry.source.clone(),
        reference: entry.reference.clone(),
        current: entry.version.clone(),
        latest: None,
        status: Status::Manual,
        error: None,
        dependency: !entry.dependency_of.is_empty(),
    };
    match latest_of(entry, ctx).await {
        Ok(None) => {}
        Ok(Some(resolved)) => {
            row.status = if resolved.version == entry.version {
                Status::Current
            } else {
                Status::Update
            };
            row.latest = Some(resolved.version);
        }
        Err(err) => {
            row.status = Status::Error;
            row.error = Some(CheckError {
                code: err.code(),
                message: err.message().to_owned(),
            });
        }
    }
    row
}

/// What each mod in the lock could be updated to: one row per entry (at most 50), with its status. Nothing is downloaded or written.
/// Asks three sources at a time, and the rows keep the lock's order.
pub async fn check_updates(locks: &ModLocks, server_name: &str, ctx: &Ctx) -> Vec<UpdateRow> {
    let mods = locks.read(server_name);
    let mut rows = Vec::new();
    for chunk in mods
        .iter()
        .take(MAX_CHECKED)
        .collect::<Vec<_>>()
        .chunks(CHECK_AT_ONCE)
    {
        let checked =
            futures_util::future::join_all(chunk.iter().map(|entry| check_one(entry, ctx))).await;
        rows.extend(checked);
    }
    rows
}

/// Removes the files under each name, with and without the disabled suffix. Only ever called with names that are plain.
fn forget_files(dir: &Path, names: &[String]) {
    for name in names {
        remove_path(&dir.join(name));
        remove_path(&dir.join(format!("{name}{DISABLED}")));
    }
}

/// Copies a file or a folder tree.
fn copy_any(from: &Path, to: &Path) -> Result<(), ModError> {
    let meta = fs::symlink_metadata(from)
        .map_err(|_| ModError::new("io", 500, "That file operation failed."))?;
    if meta.is_dir() {
        copy_tree(from, to)
    } else {
        fs::copy(from, to)
            .map(|_| ())
            .map_err(|_| ModError::new("io", 500, "That file operation failed."))
    }
}

/// Updates one mod in the lock to the newest version its source has. Refused for a direct link, for a mod already on its newest
/// version, or for a lock record that doesn't hold plain names. If the new version can't be installed, the old files go back as they
/// were and the lock is unchanged.
pub async fn apply_update(
    locks: &ModLocks,
    target: &ServerTarget,
    id: &str,
    ctx: &Ctx,
) -> Result<UpdateOutcome, ModError> {
    let before = locks.read(&target.name);
    let entry = before.iter().find(|m| m.id == id).cloned().ok_or_else(|| {
        ModError::new(
            "not_found",
            404,
            "That mod isn't in the lock, so it can't be updated.",
        )
    })?;

    let resolved = latest_of(&entry, ctx).await?.ok_or_else(|| {
        ModError::new(
            "manual_update",
            409,
            "This mod can't be updated from the panel. Update it by hand.",
        )
    })?;
    if resolved.version == entry.version {
        return Err(ModError::new(
            "up_to_date",
            409,
            "This mod is already up to date.",
        ));
    }
    // The names in the record are the only paths this update will touch, so each one must be a plain name before anything is joined.
    if !entry.names.iter().all(|n| is_safe_name(n)) {
        return Err(ModError::new(
            "lock_damaged",
            409,
            "The mod lock's record of this mod is damaged, so it wasn't updated.",
        ));
    }
    if target.template.adapter == Adapter::ScriptIds {
        return Err(ModError::bad(
            "unsupported",
            "This game's mods can't be updated from the panel.",
        ));
    }
    let dir = target.mods_dir.clone();

    // The old mod's files on disk, under the name each one has now (a turned-off mod has ".disabled" added).
    let mut old_names: Vec<String> = Vec::new();
    for name in &entry.names {
        for form in [name.clone(), format!("{name}{DISABLED}")] {
            if present(&dir.join(&form)) {
                old_names.push(form);
            }
        }
    }
    let was_off = old_names.iter().any(|n| n.ends_with(DISABLED));
    let stage = Scratch::new("ghp-modupd-")?;

    let mut installed_now: Vec<String> = Vec::new();
    let mut started = false;
    let run = run_update(
        locks,
        target,
        &entry,
        &resolved.version,
        ctx,
        &dir,
        &old_names,
        was_off,
        &stage,
        &mut started,
        &mut installed_now,
    )
    .await;
    match run {
        Ok(mut outcome) => {
            outcome.id = entry.id.clone();
            Ok(outcome)
        }
        Err(err) => {
            if started {
                // Take out what the new install left, then put the staged files back under the names they had.
                for name in installed_now.iter().filter(|n| is_safe_name(n)) {
                    forget_files(&dir, std::slice::from_ref(name));
                }
                forget_files(&dir, &old_names);
                for name in &old_names {
                    let _ = copy_any(&stage.path().join(name), &dir.join(name));
                }
                let _ = locks.restore(&target.name, &before);
            }
            Err(err)
        }
    }
}

/// The steps of an update once the old files are known: stage, remove, install, record, and the disabled state.
#[allow(clippy::too_many_arguments)]
async fn run_update(
    locks: &ModLocks,
    target: &ServerTarget,
    entry: &LockEntry,
    new_version: &str,
    ctx: &Ctx,
    dir: &Path,
    old_names: &[String],
    was_off: bool,
    stage: &Scratch,
    started: &mut bool,
    installed_now: &mut Vec<String>,
) -> Result<UpdateOutcome, ModError> {
    for name in old_names {
        copy_any(&dir.join(name), &stage.path().join(name))?;
    }
    *started = true;
    for name in old_names {
        remove_mod(target, name)?;
    }

    let mut install_ctx = ctx.clone();
    install_ctx.skip_installed = true;
    let report: InstallReport =
        install_from_source(target, &entry.source, unpinned_ref(entry), &install_ctx).await?;
    installed_now.extend(report.installed.iter().cloned());
    record_installed(locks, target, &report)?;

    // The mod's own files are the last entry of the install: its dependencies come before it.
    if was_off {
        if let Some(own) = report.mods.last() {
            for name in &own.installed {
                set_mod_enabled(target, name, false)?;
            }
        }
    }
    Ok(UpdateOutcome {
        id: entry.id.clone(),
        from: entry.version.clone(),
        to: new_version.to_owned(),
        installed: report.installed,
        unverified: report.unverified,
        skipped: report.skipped,
    })
}
