//! Steam Workshop items. SteamCMD fetches an item by its number, so this provider needs only the number, and the install runs
//! SteamCMD itself (Node's `installWorkshopItem`, Conan Exiles only).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::context::Ctx;
use crate::detect::is_workshop_id;
use crate::error::ModError;
use crate::placement::add_to_modlist;
use crate::sources::{BoxFuture, DepRef, Installed, ModSource, Resolved, Side};
use crate::templates::{Adapter, ServerTarget};
use crate::util::{io_failure, Scratch};

/// SteamCMD gets this long for one item.
const STEAMCMD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How deep the search for .pak files goes under the download folder.
const SEARCH_DEPTH: u32 = 6;

pub struct Workshop;

impl ModSource for Workshop {
    fn id(&self) -> &'static str {
        "workshop"
    }

    fn label(&self) -> &'static str {
        "Steam Workshop"
    }

    fn hosts(&self, _reference: &str) -> Vec<String> {
        vec!["steamcommunity.com".to_owned()]
    }

    fn resolve<'a>(
        &'a self,
        reference: &'a str,
        _ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Resolved, ModError>> {
        Box::pin(async move {
            if !is_workshop_id(reference) {
                return Err(ModError::bad(
                    "bad_id",
                    "A Workshop item number is digits only, like 1234567890.",
                ));
            }
            Ok(Resolved {
                source: "workshop".to_owned(),
                reference: reference.to_owned(),
                name: format!("Workshop item {reference}"),
                version: String::new(),
                side: Side::Both,
                files: Vec::new(),
                dependencies: Vec::<DepRef>::new(),
            })
        })
    }

    fn installs_itself(&self) -> bool {
        true
    }

    fn install<'a>(
        &'a self,
        target: &'a ServerTarget,
        reference: &'a str,
        _ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Installed, ModError>> {
        Box::pin(async move { install_item(target, reference).await })
    }
}

/// Downloads one Workshop item with SteamCMD and copies its .pak files into the mods folder, listing each in modlist.txt.
pub async fn install_item(target: &ServerTarget, id: &str) -> Result<Installed, ModError> {
    if target.template.adapter != Adapter::Workshop {
        return Err(ModError::bad(
            "unsupported",
            "This game doesn't take Steam Workshop mods.",
        ));
    }
    if !is_workshop_id(id) {
        return Err(ModError::bad(
            "bad_id",
            "A Workshop item number is digits only, like 1234567890.",
        ));
    }
    let steamcmd = match &target.steamcmd {
        Some(path) if path.is_file() => path.clone(),
        _ => {
            return Err(ModError::bad(
                "no_steamcmd",
                "SteamCMD isn't installed yet. Download it from Settings first.",
            ))
        }
    };
    let app_id = target
        .template
        .app_id
        .ok_or_else(|| ModError::bad("unsupported", "This game doesn't take Steam Workshop mods."))?
        .to_owned();

    let scratch = Scratch::new("gp-workshop-")?;
    let download_dir = scratch.path().to_path_buf();
    let item = id.to_owned();
    let output = run_steamcmd(steamcmd, download_dir.clone(), app_id, item.clone()).await?;
    if !reports_success(&output, &item) {
        let why = output
            .lines()
            .rev()
            .find(|l| {
                let lower = l.to_ascii_lowercase();
                ["error", "fail", "denied", "timeout", "no subscription"]
                    .iter()
                    .any(|w| lower.contains(w))
            })
            .unwrap_or("SteamCMD didn't report a finished download.")
            .trim()
            .to_owned();
        return Err(ModError::new(
            "download_failed",
            502,
            format!("Steam wouldn't download item {id}: {why}. Some Workshop items need a signed-in Steam account."),
        ));
    }

    let paks = find_paks(&download_dir, SEARCH_DEPTH);
    if paks.is_empty() {
        return Err(ModError::bad(
            "no_pak",
            format!("Item {id} downloaded but holds no .pak file, so it isn't a mod this server can load."),
        ));
    }
    fs::create_dir_all(&target.mods_dir).map_err(io_failure)?;
    let mut installed = Vec::new();
    for pak in paks {
        let Some(name) = pak.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        fs::copy(&pak, target.mods_dir.join(&name)).map_err(io_failure)?;
        add_to_modlist(&target.mods_dir, &name)?;
        installed.push(name);
    }
    Ok(Installed { installed })
}

/// True when SteamCMD printed "Success. Downloaded item <id>" with nothing word-like right after the id.
pub(crate) fn reports_success(output: &str, id: &str) -> bool {
    let needle = format!("success. downloaded item {id}");
    let lower = output.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        let end = from + found + needle.len();
        let next = lower[end..].chars().next();
        if !next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            return true;
        }
        from = end;
    }
    false
}

/// Runs SteamCMD for one item on a blocking thread, kills it at the time limit, and returns what it printed. SteamCMD's exit
/// code isn't reliable (it can be non-zero after a self-update), so only the output decides.
async fn run_steamcmd(
    exe: PathBuf,
    download_dir: PathBuf,
    app_id: String,
    item: String,
) -> Result<String, ModError> {
    tokio::task::spawn_blocking(move || -> Result<String, ModError> {
        let log_dir = Scratch::new("gp-steamcmd-")?;
        let log_path = log_dir.path().join("output.txt");
        let log = File::create(&log_path).map_err(io_failure)?;
        let args = [
            "+force_install_dir".to_owned(),
            download_dir.display().to_string(),
            "+login".to_owned(),
            "anonymous".to_owned(),
            "+workshop_download_item".to_owned(),
            app_id,
            item,
            "+quit".to_owned(),
        ];
        let mut child = Command::new(&exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ModError::new("steamcmd_failed", 500, "SteamCMD couldn't run."))?;
        let deadline = Instant::now() + STEAMCMD_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(200))
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                Err(_) => break,
            }
        }
        Ok(fs::read_to_string(&log_path).unwrap_or_default())
    })
    .await
    .map_err(|_| ModError::new("steamcmd_failed", 500, "SteamCMD couldn't run."))?
}

/// Every .pak file under `root`, down to `depth` folders. Links are not followed.
pub(crate) fn find_paks(root: &Path, depth: u32) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() && depth > 0 {
            found.extend(find_paks(&path, depth - 1));
        } else if meta.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pak"))
        {
            found.push(path);
        }
    }
    found
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_success_line_needs_the_exact_id_and_a_word_boundary_after_it() {
        assert!(reports_success(
            "Success. Downloaded item 1234567 to x",
            "1234567"
        ));
        assert!(reports_success(
            "success. downloaded item 1234567",
            "1234567"
        ));
        assert!(!reports_success(
            "Success. Downloaded item 12345678",
            "1234567"
        ));
        assert!(!reports_success(
            "Success. Downloaded item 1234567_x",
            "1234567"
        ));
        assert!(!reports_success(
            "Failed to download item 1234567",
            "1234567"
        ));
    }

    #[test]
    fn paks_are_found_down_to_six_folders_and_no_further() {
        let root = tempfile::tempdir().unwrap();
        let deep_ok = root.path().join("d1/d2/d3/d4/d5/d6");
        fs::create_dir_all(&deep_ok).unwrap();
        fs::write(deep_ok.join("inside.pak"), b"x").unwrap();
        fs::write(root.path().join("top.PAK"), b"x").unwrap();
        fs::write(root.path().join("notes.txt"), b"x").unwrap();
        let too_deep = deep_ok.join("d7");
        fs::create_dir_all(&too_deep).unwrap();
        fs::write(too_deep.join("deep.pak"), b"x").unwrap();

        let mut names: Vec<String> = find_paks(root.path(), 6)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["inside.pak", "top.PAK"]);
    }
}
