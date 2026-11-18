//! Installs a mod from any source: its required dependencies first, then each of its files, each one downloaded through the
//! guarded client and checked before it is placed. Anything that fails takes back what this call installed, newest first, so a
//! half-installed mod is never left behind. Rules are Node's `modSources/installer.js`.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::context::Ctx;
use crate::error::ModError;
use crate::net::{download, download_client, Expect, DEFAULT_MAX_DOWNLOAD};
use crate::placement::{install_upload, remove_mod};
use crate::sources::{self, BoxFuture, FileSpec, ModSource};
use crate::templates::ServerTarget;
use crate::util::Scratch;

/// How deep dependencies may nest.
pub const MAX_DEPTH: u32 = 6;
/// A mod and up to 24 of its dependencies.
pub const MAX_MODS: usize = 25;
/// Files one mod may ship as.
pub const MAX_FILES: usize = 8;

/// One mod that was installed, with the names it put in the mods folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledMod {
    pub source: String,
    pub reference: String,
    pub name: String,
    pub version: Option<String>,
    pub side: String,
    pub installed: Vec<String>,
    /// The "source:ref" of the mod that asked for this one, or None for the mod that was asked for.
    pub dependency_of: Option<String>,
}

/// A dependency left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub source: String,
    pub reference: String,
    pub reason: &'static str,
    pub dependency_of: Option<String>,
}

/// What an install did. `mods` lists dependencies first; `unverified` names files with no checksum to check.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallReport {
    pub installed: Vec<String>,
    pub unverified: Vec<String>,
    pub mods: Vec<InstalledMod>,
    pub skipped: Vec<Skipped>,
}

#[derive(Default)]
struct State {
    seen: HashSet<String>,
    installed: Vec<String>,
    unverified: Vec<String>,
    mods: Vec<InstalledMod>,
    skipped: Vec<Skipped>,
}

/// Installs a mod from a source into the target, with its dependencies. Fails with the first error, after taking back what this call
/// installed.
pub async fn install_from_source(
    target: &ServerTarget,
    source: &str,
    reference: &str,
    ctx: &Ctx,
) -> Result<InstallReport, ModError> {
    let provider = sources::provider(source).ok_or_else(ModError::unknown_source)?;
    if provider.installs_itself() {
        let result = provider.install(target, reference, ctx).await?;
        return Ok(InstallReport {
            installed: result.installed.clone(),
            unverified: Vec::new(),
            mods: vec![InstalledMod {
                source: source.to_owned(),
                reference: reference.to_owned(),
                name: reference.to_owned(),
                version: None,
                side: "both".to_owned(),
                installed: result.installed,
                dependency_of: None,
            }],
            skipped: Vec::new(),
        });
    }

    let mut state = State::default();
    match install_one(target, provider, reference, ctx, &mut state, 0, None).await {
        Ok(()) => Ok(InstallReport {
            installed: state.installed,
            unverified: state.unverified,
            mods: state.mods,
            skipped: state.skipped,
        }),
        Err(err) => {
            for name in state.installed.iter().rev() {
                let _ = remove_mod(target, name);
            }
            Err(err)
        }
    }
}

/// Installs one mod and, first, its dependencies. A mod already seen in this install is skipped, so a cycle ends.
fn install_one<'a>(
    target: &'a ServerTarget,
    provider: &'static dyn ModSource,
    reference: &'a str,
    ctx: &'a Ctx,
    state: &'a mut State,
    depth: u32,
    parent: Option<String>,
) -> BoxFuture<'a, Result<(), ModError>> {
    Box::pin(async move {
        let source = provider.id();
        let key = format!("{source}:{reference}");
        if state.seen.contains(&key) {
            return Ok(());
        }
        state.seen.insert(key.clone());
        if depth > MAX_DEPTH || state.seen.len() > MAX_MODS {
            return Err(ModError::bad(
                "too_many_dependencies",
                "This mod pulls in too many other mods.",
            ));
        }

        if provider.installs_itself() {
            let result = provider.install(target, reference, ctx).await?;
            state.installed.extend(result.installed.iter().cloned());
            state.mods.push(InstalledMod {
                source: source.to_owned(),
                reference: reference.to_owned(),
                name: reference.to_owned(),
                version: None,
                side: "both".to_owned(),
                installed: result.installed,
                dependency_of: parent,
            });
            return Ok(());
        }

        let resolved = provider.resolve(reference, ctx).await?;
        // A mod for players only is refused when asked for directly. As a dependency it is skipped, with its own dependencies.
        if resolved.side == crate::sources::Side::Client {
            if depth == 0 {
                return Err(ModError::new(
                    "client_only",
                    409,
                    "This mod is for players only, so it isn't installed on the server.",
                ));
            }
            state.skipped.push(Skipped {
                source: source.to_owned(),
                reference: reference.to_owned(),
                reason: "client_only",
                dependency_of: None,
            });
            return Ok(());
        }

        for dep in &resolved.dependencies {
            let dep_provider =
                sources::provider(&dep.source).ok_or_else(ModError::unknown_source)?;
            install_one(
                target,
                dep_provider,
                &dep.reference,
                ctx,
                state,
                depth + 1,
                Some(key.clone()),
            )
            .await?;
        }

        if resolved.files.len() > MAX_FILES {
            return Err(ModError::bad(
                "too_many_files",
                "This mod has too many files.",
            ));
        }
        let hosts = provider.hosts(reference);
        // Dependencies are installed before this mod's own files, so the names from here on are this mod's alone.
        let start_at = state.installed.len();
        let unverified_at = state.unverified.len();
        let keep_existing = depth > 0 && ctx.skip_installed;
        let outcome = install_files(
            target,
            provider,
            &hosts,
            &resolved.files,
            ctx,
            state,
            keep_existing,
        )
        .await;
        if let Err(err) = outcome {
            // An update can meet a dependency that is already in the folder. That is not a failure for a dependency: the mod that
            // needs it still works with what is there. Only this one code is passed over, and only for a dependency.
            if depth == 0 || !ctx.skip_installed || err.code() != "already_installed" {
                return Err(err);
            }
            let taken: Vec<String> = state.installed.drain(start_at..).collect();
            for name in taken.iter().rev() {
                let _ = remove_mod(target, name);
            }
            state.unverified.truncate(unverified_at);
            state.skipped.push(Skipped {
                source: source.to_owned(),
                reference: reference.to_owned(),
                reason: "already_installed",
                dependency_of: parent,
            });
            return Ok(());
        }
        state.mods.push(InstalledMod {
            source: source.to_owned(),
            reference: reference.to_owned(),
            name: resolved.name.clone(),
            version: Some(resolved.version.clone()),
            side: resolved.side.as_str().to_owned(),
            installed: state.installed[start_at..].to_vec(),
            dependency_of: parent,
        });
        Ok(())
    })
}

/// Each of a mod's files, in order.
async fn install_files(
    target: &ServerTarget,
    provider: &dyn ModSource,
    hosts: &[String],
    files: &[FileSpec],
    ctx: &Ctx,
    state: &mut State,
    keep_existing: bool,
) -> Result<(), ModError> {
    for (index, file) in files.iter().enumerate() {
        install_file(
            target,
            provider,
            hosts,
            file,
            index,
            ctx,
            state,
            keep_existing,
        )
        .await?;
    }
    Ok(())
}

/// Downloads one file to a scratch folder, checks it, and places it in the mods folder.
#[allow(clippy::too_many_arguments)]
async fn install_file(
    target: &ServerTarget,
    provider: &dyn ModSource,
    hosts: &[String],
    file: &FileSpec,
    index: usize,
    ctx: &Ctx,
    state: &mut State,
    keep_existing: bool,
) -> Result<(), ModError> {
    let work = Scratch::new("gp-modsrc-")?;
    let dest: PathBuf = work.path().join(format!("{index}.bin"));
    let client = download_client(ctx, hosts);
    let source_label = format!("{} listing", provider.label());
    let expect = Expect {
        sha256: file.sha256.as_deref(),
        sha1: file.sha1.as_deref(),
        sha512: file.sha512.as_deref(),
        size: file.size,
        max_bytes: ctx.max_download_bytes.unwrap_or(DEFAULT_MAX_DOWNLOAD),
        source: &source_label,
    };
    download(&client, &file.url, &dest, expect).await?;

    // A file with no checksum can't be checked, so the caller is told it is unverified.
    if file.sha512.is_none() && file.sha256.is_none() && file.sha1.is_none() {
        state.unverified.push(file.name.clone());
    }

    // The name is only ever used here, where the placement checks it. The URL was used only by the guarded download.
    let owned_target = target.clone();
    let name = file.name.clone();
    let path = dest.clone();
    let names = tokio::task::spawn_blocking(move || {
        install_upload(&owned_target, &name, &path, keep_existing)
    })
    .await
    .map_err(|_| ModError::new("io", 500, "That file operation failed."))??;
    state.installed.extend(names);
    Ok(())
}
