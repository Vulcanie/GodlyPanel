//! Writes the mod lock for what one install put in the mods folder. A mod whose record can't be written takes back everything the
//! install put there, and the records already written: a mod the panel can't account for is worse than none.

use crate::error::ModError;
use crate::installer::InstallReport;
use crate::lock::{hash_entry, id_of, id_of_key, present_names, LockEntry, ModLocks};
use crate::placement::remove_mod;
use crate::templates::ServerTarget;
use crate::util::now_iso;

/// Records each mod an install put in the folder. A dependency that was already there gains the mod that needed it as a parent,
/// so a dependency two mods share keeps both and is not later called an orphan.
pub fn record_installed(
    locks: &ModLocks,
    target: &ServerTarget,
    result: &InstallReport,
) -> Result<(), ModError> {
    // Each id this call touched, with the entry it replaced (None when the id was new), in the order first touched.
    let mut touched: Vec<(String, Option<LockEntry>)> = Vec::new();
    match write_records(locks, target, result, &mut touched) {
        Ok(()) => Ok(()),
        Err(err) => {
            for (id, was) in &touched {
                match was {
                    Some(entry) => {
                        let _ = locks.add(&target.name, entry.clone());
                    }
                    None => {
                        let _ = locks.remove(&target.name, id);
                    }
                }
            }
            for name in result.installed.iter().rev() {
                let _ = remove_mod(target, name);
            }
            Err(err)
        }
    }
}

fn remember(
    locks: &ModLocks,
    server: &str,
    touched: &mut Vec<(String, Option<LockEntry>)>,
    id: &str,
) {
    if touched.iter().any(|(seen, _)| seen == id) {
        return;
    }
    let earlier = locks.read(server).into_iter().find(|m| m.id == id);
    touched.push((id.to_owned(), earlier));
}

fn write_records(
    locks: &ModLocks,
    target: &ServerTarget,
    result: &InstallReport,
    touched: &mut Vec<(String, Option<LockEntry>)>,
) -> Result<(), ModError> {
    let server = target.name.as_str();
    for m in &result.mods {
        // A mod whose names are not in the folder (a Thunderstore package is installed under its own name) has nothing to keep.
        let names = present_names(&target.mods_dir, &m.installed);
        if names.is_empty() {
            continue;
        }
        let id = id_of(&m.source, &m.reference);
        remember(locks, server, touched, &id);
        // A mod asked for directly is no one's dependency. A dependency keeps every parent it has been installed for.
        let mut parents: Vec<String> = Vec::new();
        if let Some(parent) = &m.dependency_of {
            let earlier = locks.read(server).into_iter().find(|e| e.id == id);
            for p in earlier.map(|e| e.dependency_of).unwrap_or_default() {
                if !parents.contains(&p) {
                    parents.push(p);
                }
            }
            let key = id_of_key(parent);
            if !parents.contains(&key) {
                parents.push(key);
            }
        }
        let files = hash_entry(&target.mods_dir, &names)?;
        locks.add(
            server,
            LockEntry {
                id,
                source: m.source.clone(),
                reference: m.reference.clone(),
                version: m.version.clone().unwrap_or_default(),
                side: m.side.clone(),
                names,
                files,
                dependency_of: parents,
                installed_at: now_iso(),
            },
        )?;
    }

    for skip in &result.skipped {
        if skip.reason != "already_installed" {
            continue;
        }
        let Some(parent_key) = &skip.dependency_of else {
            continue;
        };
        let id = id_of(&skip.source, &skip.reference);
        // Only a dependency the record already knows gets a new parent. One it doesn't know is not ours to record.
        let Some(current) = locks.read(server).into_iter().find(|m| m.id == id) else {
            continue;
        };
        let parent = id_of_key(parent_key);
        if current.dependency_of.contains(&parent) {
            continue;
        }
        remember(locks, server, touched, &id);
        let mut dependency_of = current.dependency_of.clone();
        dependency_of.push(parent);
        locks.add(
            server,
            LockEntry {
                dependency_of,
                ..current
            },
        )?;
    }
    Ok(())
}
