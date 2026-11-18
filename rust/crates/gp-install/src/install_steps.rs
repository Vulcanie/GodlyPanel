//! Running a pack's install steps inside a game's install folder.
//!
//! Port of `runInstallSteps` in `src/server/games/packInstall.js`: `copy_if_missing`, `line_set`, `ini_set`,
//! `workshop_download`, and `web_install` (noted, not run, as in Node). Every path a step names is resolved through
//! [`gp_fs::SafePath`], so nothing leaves the install folder or goes through a link. A step that cannot copy its source
//! is logged and skipped; a path that leaves the folder stops the whole run.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gp_fs::{FsError, SafePath};
use gp_games::PackInstallStep;
use serde_json::Value;

use crate::creation::SteamRunner;
use crate::steamcmd::{CancelToken, SteamError};

const WORKSHOP_VPK_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const WORKSHOP_ITEM_TIMEOUT: Duration = Duration::from_secs(90 * 60);
const VPK_MAGIC: [u8; 4] = [0x34, 0x12, 0xaa, 0x55];

/// Where a step run sends its lines: `log` gets every line as it happens, `warn` the notes the person should see with
/// the finished server.
pub type Emit<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// Everything a step run needs from the job that runs it.
pub struct StepContext<'a> {
    /// SteamCMD, for `workshop_download`. None means the Workshop items are skipped with a warning.
    pub steamcmd_exe: Option<PathBuf>,
    pub runner: &'a dyn SteamRunner,
    pub cancel: CancelToken,
    pub log: Emit<'a>,
    pub warn: Emit<'a>,
}

/// Why a step run stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError {
    /// A path names something outside the install folder (or cannot be used at all).
    Path(String),
    /// A step is malformed (an empty path, a non-text section).
    Invalid(String),
    /// A file operation failed in a way that stops the run.
    Io(String),
    /// The job was cancelled between or during steps.
    Cancelled,
}

impl std::fmt::Display for StepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(m) | Self::Invalid(m) | Self::Io(m) => f.write_str(m),
            Self::Cancelled => f.write_str("The install was cancelled."),
        }
    }
}

impl std::error::Error for StepError {}

/// Runs the steps in order and returns the lines they logged. Stops at the first path that leaves `install_root`.
pub async fn run_install_steps(
    steps: &[PackInstallStep],
    install_root: &Path,
    ctx: &StepContext<'_>,
) -> Result<Vec<String>, StepError> {
    let mut out = Vec::new();
    for step in steps {
        if ctx.cancel.is_cancelled() {
            return Err(StepError::Cancelled);
        }
        match step {
            PackInstallStep::CopyIfMissing { from, to, guard } => {
                copy_if_missing(install_root, from, to, guard.as_deref(), ctx, &mut out)?;
            }
            PackInstallStep::LineSet { path, set, create } => {
                line_set(install_root, path, set, create.as_deref(), ctx, &mut out)?;
            }
            PackInstallStep::IniSet {
                path,
                section,
                set,
                create,
            } => {
                ini_set(install_root, path, section, set, *create, ctx, &mut out)?;
            }
            PackInstallStep::WorkshopDownload {
                app_id,
                ids,
                to,
                layout,
                expect,
                note,
            } => {
                let spec = WorkshopSpec {
                    app_id,
                    ids,
                    to,
                    layout,
                    expect,
                    note,
                };
                workshop_download(install_root, &spec, ctx, &mut out).await?;
            }
            PackInstallStep::WebInstall { .. } => {
                emit(
                    ctx,
                    &mut out,
                    "(web_install is not run by this step runner yet.)".into(),
                );
            }
        }
    }
    Ok(out)
}

fn emit(ctx: &StepContext<'_>, out: &mut Vec<String>, line: String) {
    (ctx.log)(&line);
    out.push(line);
}

/// A path a step names, resolved inside the install folder through [`SafePath`].
fn inside(root: &Path, rel: &str) -> Result<PathBuf, StepError> {
    if rel.is_empty() {
        return Err(StepError::Invalid(
            "Install step path must be a non-empty string.".into(),
        ));
    }
    match SafePath::resolve(root, rel) {
        Ok(path) => Ok(path.into_abs()),
        Err(FsError::Outside | FsError::BadPath(_)) => Err(StepError::Path(format!(
            "Install step path \"{rel}\" is outside the install folder."
        ))),
        Err(err) => Err(StepError::Path(format!(
            "Install step path \"{rel}\" can't be used: {err}"
        ))),
    }
}

fn io_reason(err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::NotFound {
        "it isn't there".into()
    } else {
        err.to_string()
    }
}

fn copy_if_missing(
    root: &Path,
    from: &str,
    to: &str,
    guard: Option<&str>,
    ctx: &StepContext<'_>,
    out: &mut Vec<String>,
) -> Result<(), StepError> {
    let from_abs = inside(root, from)?;
    let to_abs = inside(root, to)?;
    // `guard` names the path whose absence triggers the copy; it defaults to the destination.
    let guard_abs = match guard {
        Some(g) => inside(root, g)?,
        None => to_abs.clone(),
    };
    if guard_abs.exists() {
        return Ok(());
    }
    let meta = match fs::metadata(&from_abs) {
        Ok(meta) => meta,
        Err(err) => {
            emit(
                ctx,
                out,
                format!(
                    "(Couldn't copy {from}: {}. The game uses its built-in copy.)",
                    io_reason(&err)
                ),
            );
            return Ok(());
        }
    };
    let result = if meta.is_dir() {
        copy_tree(&from_abs, &to_abs)
    } else {
        match to_abs.parent() {
            Some(parent) => {
                fs::create_dir_all(parent).and_then(|()| fs::copy(&from_abs, &to_abs).map(|_| ()))
            }
            None => fs::copy(&from_abs, &to_abs).map(|_| ()),
        }
    };
    match result {
        Ok(()) => emit(ctx, out, format!("Copied {from} to {to}")),
        Err(err) => emit(
            ctx,
            out,
            format!("(Couldn't copy {from}: {err}. The game uses its built-in copy.)"),
        ),
    }
    Ok(())
}

/// A folder copy that never overwrites a file already there (`fs.cp` with `force: false`) and never follows a link.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dest = to.join(entry.file_name());
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else if !dest.exists() {
            fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

fn line_set(
    root: &Path,
    rel: &str,
    set: &[(String, String)],
    create: Option<&[String]>,
    ctx: &StepContext<'_>,
    out: &mut Vec<String>,
) -> Result<(), StepError> {
    const CRLF: &str = "\r\n";
    let file = inside(root, rel)?;
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let Some(lines) = create else {
                emit(
                    ctx,
                    out,
                    format!("({rel} isn't there yet, skipping its settings.)"),
                );
                return Ok(());
            };
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent).map_err(|e| StepError::Io(e.to_string()))?;
            }
            // [...create, ""].join(CRLF): the made file ends with a line break.
            let mut parts: Vec<&str> = lines.iter().map(String::as_str).collect();
            parts.push("");
            fs::write(&file, parts.join(CRLF)).map_err(|e| StepError::Io(e.to_string()))?;
            emit(ctx, out, format!("Made {rel}."));
            return Ok(());
        }
        Err(err) => return Err(StepError::Io(err.to_string())),
    };
    let eol = if text.contains(CRLF) { CRLF } else { "\n" };
    let mut updated = text.clone();
    for (key, value) in set {
        updated = set_first_line(&updated, key, value, eol);
    }
    if updated == text {
        return Ok(());
    }
    fs::write(&file, &updated).map_err(|e| StepError::Io(e.to_string()))?;
    emit(ctx, out, format!("Updated {rel}."));
    Ok(())
}

/// Replaces the first line that starts with `key=` (keeping a CR at its end), or appends `key=value` when there is none.
fn set_first_line(text: &str, key: &str, value: &str, eol: &str) -> String {
    let prefix = format!("{key}=");
    let mut out = String::with_capacity(text.len() + key.len() + value.len() + 2);
    let mut done = false;
    for piece in text.split_inclusive('\n') {
        if !done && piece.starts_with(&prefix) {
            let (body, end) = match piece.strip_suffix('\n') {
                Some(body) => (body, "\n"),
                None => (piece, ""),
            };
            let cr = if body.ends_with('\r') { "\r" } else { "" };
            out.push_str(&format!("{prefix}{value}{cr}{end}"));
            done = true;
        } else {
            out.push_str(piece);
        }
    }
    if !done {
        if !(out.is_empty() || out.ends_with('\n')) {
            out.push_str(eol);
        }
        out.push_str(&format!("{key}={value}{eol}"));
    }
    out
}

fn ini_set(
    root: &Path,
    rel: &str,
    section: &Value,
    set: &[(String, String)],
    create: bool,
    ctx: &StepContext<'_>,
    out: &mut Vec<String>,
) -> Result<(), StepError> {
    let file = inside(root, rel)?;
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if !create {
                emit(
                    ctx,
                    out,
                    format!("({rel} isn't there yet, skipping its settings.)"),
                );
                return Ok(());
            }
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent).map_err(|e| StepError::Io(e.to_string()))?;
            }
            String::new()
        }
        Err(err) => return Err(StepError::Io(err.to_string())),
    };
    let cr = if text.contains("\r\n") { "\r" } else { "" };
    let had_trailing = text.is_empty() || text.ends_with('\n');
    let body = if had_trailing && !text.is_empty() {
        &text[..text.len() - 1]
    } else {
        text.as_str()
    };
    let mut lines: Vec<String> = if text.is_empty() {
        Vec::new()
    } else {
        body.split('\n').map(str::to_string).collect()
    };
    if !set.is_empty() {
        let section = section
            .as_str()
            .ok_or_else(|| StepError::Invalid("An ini_set step needs a section name.".into()))?;
        for (key, value) in set {
            set_key(&mut lines, section, key, value, cr);
        }
    }
    let mut updated = lines.join("\n");
    if had_trailing && !lines.is_empty() {
        updated.push('\n');
    }
    if updated == text {
        return Ok(());
    }
    fs::write(&file, &updated).map_err(|e| StepError::Io(e.to_string()))?;
    let section_label = section.as_str().unwrap_or_default();
    emit(ctx, out, format!("Updated {rel} [{section_label}]."));
    Ok(())
}

/// `[name]` header text, if the line is one.
fn bracket_name(trimmed: &str) -> Option<&str> {
    if trimmed.len() >= 2 && trimmed.starts_with('[') && trimmed.ends_with(']') {
        Some(&trimmed[1..trimmed.len() - 1])
    } else {
        None
    }
}

/// The header line, and the range of lines that belong to the section (case-insensitive name).
fn find_section(lines: &[String], section: &str) -> Option<(usize, usize, usize)> {
    let want = section.trim().to_lowercase();
    for (i, line) in lines.iter().enumerate() {
        if let Some(name) = bracket_name(line.trim()) {
            if name.trim().to_lowercase() == want {
                let mut end = i + 1;
                while end < lines.len() && bracket_name(lines[end].trim()).is_none() {
                    end += 1;
                }
                return Some((i, i + 1, end));
            }
        }
    }
    None
}

/// Changes one key in an INI section in place (`setKey`). `cr` is "\r" for a CRLF file, so new lines match it.
fn set_key(lines: &mut Vec<String>, section: &str, key: &str, value: &str, cr: &str) {
    let want = key.trim().to_lowercase();
    if let Some((header, start, end)) = find_section(lines, section) {
        for line in lines.iter_mut().take(end).skip(start) {
            let trimmed = line.trim().to_string();
            if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
                continue;
            }
            let Some(eq) = trimmed.find('=') else {
                continue;
            };
            let file_key = trimmed[..eq].trim();
            if file_key.to_lowercase() == want {
                *line = format!("{file_key}={value}{cr}");
                return;
            }
        }
        let mut last = header;
        for (i, line) in lines.iter().enumerate().take(end).skip(start) {
            if !line.trim().is_empty() {
                last = i;
            }
        }
        lines.insert(last + 1, format!("{key}={value}{cr}"));
        return;
    }
    if lines.last().is_some_and(|l| !l.trim().is_empty()) {
        lines.push(cr.to_string());
    }
    lines.push(format!("[{section}]{cr}"));
    lines.push(format!("{key}={value}{cr}"));
}

struct WorkshopSpec<'a> {
    app_id: &'a str,
    ids: &'a str,
    to: &'a str,
    layout: &'a Value,
    expect: &'a Value,
    note: &'a Value,
}

async fn workshop_download(
    root: &Path,
    spec: &WorkshopSpec<'_>,
    ctx: &StepContext<'_>,
    out: &mut Vec<String>,
) -> Result<(), StepError> {
    let ids: Vec<&str> = spec
        .ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    if spec.app_id.is_empty() || !spec.app_id.chars().all(|c| c.is_ascii_digit()) {
        return Err(StepError::Invalid(format!(
            "Workshop app id \"{}\" is not a number.",
            spec.app_id
        )));
    }
    let Some(exe) = ctx.steamcmd_exe.clone() else {
        (ctx.warn)("Workshop items were not downloaded: SteamCMD's location is not known.");
        return Ok(());
    };
    let dest = inside(root, spec.to)?;
    let expect = strings(spec.expect);
    let mut done: Vec<String> = Vec::new();
    let is_vpk = spec.layout.as_str() == Some("vpk");
    if is_vpk {
        let scratch = std::env::temp_dir().join(format!("gp-workshop-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&scratch).map_err(|e| StepError::Io(e.to_string()))?;
        let result = vpk_items(&exe, &scratch, &dest, &ids, spec, ctx, out, &mut done).await;
        let _ = fs::remove_dir_all(&scratch);
        result?;
    } else {
        let result =
            folder_items(&exe, root, &dest, &ids, &expect, spec, ctx, out, &mut done).await;
        let _ = fs::remove_dir_all(root.join("steamapps").join("workshop"));
        result?;
    }
    if !done.is_empty() {
        if let Some(note) = spec.note.as_str().filter(|n| !n.is_empty()) {
            (ctx.warn)(note);
        }
    }
    Ok(())
}

/// Runs SteamCMD for Workshop items and returns its transcript. A SteamCMD that cannot run is an empty transcript (the
/// items are then reported as not added), as in Node; cancellation stops the step.
async fn run_steam(
    ctx: &StepContext<'_>,
    exe: &Path,
    args: Vec<String>,
    timeout: Duration,
) -> Result<String, StepError> {
    match ctx
        .runner
        .raw_run(exe.to_path_buf(), args, timeout, ctx.cancel.clone())
        .await
    {
        Ok(output) => Ok(output.transcript),
        Err(SteamError::Cancelled) => Err(StepError::Cancelled),
        Err(_) => Ok(String::new()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn vpk_items(
    exe: &Path,
    scratch: &Path,
    dest: &Path,
    ids: &[&str],
    spec: &WorkshopSpec<'_>,
    ctx: &StepContext<'_>,
    out: &mut Vec<String>,
    done: &mut Vec<String>,
) -> Result<(), StepError> {
    let mut args = vec![
        "+force_install_dir".to_string(),
        scratch.to_string_lossy().into_owned(),
        "+login".to_string(),
        "anonymous".to_string(),
    ];
    for id in ids {
        args.push("+workshop_download_item".into());
        args.push(spec.app_id.to_string());
        args.push((*id).to_string());
    }
    args.push("+quit".into());
    emit(
        ctx,
        out,
        format!(
            "Downloading {} Workshop item(s) with SteamCMD...",
            ids.len()
        ),
    );
    let transcript = run_steam(ctx, exe, args, WORKSHOP_VPK_TIMEOUT).await?;
    fs::create_dir_all(dest).map_err(|e| StepError::Io(e.to_string()))?;
    for id in ids {
        let content = scratch
            .join("steamapps")
            .join("workshop")
            .join("content")
            .join(spec.app_id)
            .join(id);
        let mut packages = Vec::new();
        for file in files_under(&content, 4) {
            let is_package = file
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("vpk") || e.eq_ignore_ascii_case("bin"));
            if is_package && has_vpk_magic(&file) {
                packages.push(file);
            }
        }
        if packages.is_empty() {
            (ctx.warn)(&format!(
                "Workshop item {id} was not added: Steam gave no addon file for it{}. Check the number is an addon (not a collection) and that it is public.",
                why_it_failed(&transcript, id)
            ));
            continue;
        }
        for (i, file) in packages.iter().enumerate() {
            let name = if i == 0 {
                format!("{id}.vpk")
            } else {
                format!("{id}_{}.vpk", i + 1)
            };
            fs::copy(file, dest.join(&name)).map_err(|e| StepError::Io(e.to_string()))?;
            done.push(name.clone());
            emit(ctx, out, format!("Added {name} to {}.", spec.to));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn folder_items(
    exe: &Path,
    root: &Path,
    dest: &Path,
    ids: &[&str],
    expect: &[String],
    spec: &WorkshopSpec<'_>,
    ctx: &StepContext<'_>,
    out: &mut Vec<String>,
    done: &mut Vec<String>,
) -> Result<(), StepError> {
    let content = root
        .join("steamapps")
        .join("workshop")
        .join("content")
        .join(spec.app_id);
    fs::create_dir_all(dest).map_err(|e| StepError::Io(e.to_string()))?;
    for id in ids {
        emit(
            ctx,
            out,
            format!("Downloading Workshop item {id} with SteamCMD (this can take a long time for a big one)..."),
        );
        let args = vec![
            "+force_install_dir".to_string(),
            root.to_string_lossy().into_owned(),
            "+login".to_string(),
            "anonymous".to_string(),
            "+workshop_download_item".to_string(),
            spec.app_id.to_string(),
            (*id).to_string(),
            "+quit".to_string(),
        ];
        let transcript = run_steam(ctx, exe, args, WORKSHOP_ITEM_TIMEOUT).await?;
        let from = content.join(id);
        let found = fs::read_dir(&from).map(|d| d.count()).unwrap_or(0);
        if found == 0 {
            (ctx.warn)(&format!(
                "Workshop item {id} was not added: Steam gave no files for it{}. Check the number is the item's own page (not a collection) and that it is public.",
                why_it_failed(&transcript, id)
            ));
            continue;
        }
        let to = dest.join(id);
        let _ = fs::remove_dir_all(&to);
        if fs::rename(&from, &to).is_err() {
            copy_tree(&from, &to).map_err(|e| StepError::Io(e.to_string()))?;
        }
        done.push((*id).to_string());
        emit(ctx, out, format!("Added item {id} to {}.", spec.to));
        let top_names: Vec<String> = fs::read_dir(&to)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        if !matches_expect(&top_names, expect) {
            (ctx.warn)(&format!(
                "Item {id} was put in {}/{id}, but its top level has none of: {}. The game will not load an item that sits one folder too deep, so open that folder and check.",
                spec.to,
                expect.join(", ")
            ));
        }
    }
    Ok(())
}

/// Names at the top of a downloaded item: one of `expect` (exact, or `*.ext`), case-insensitively. No expectation matches.
fn matches_expect(names: &[String], expect: &[String]) -> bool {
    if expect.is_empty() {
        return true;
    }
    names.iter().any(|name| {
        let name = name.to_lowercase();
        expect.iter().any(|want| {
            let want = want.to_lowercase();
            match want.strip_prefix('*') {
                Some(ext) => name.ends_with(ext),
                None => name == want,
            }
        })
    })
}

/// SteamCMD's line about this item, when it printed an error for it (`whyItFailed`).
fn why_it_failed(transcript: &str, id: &str) -> String {
    let line = transcript.lines().rev().find(|l| {
        let lower = l.to_lowercase();
        l.contains(id)
            && ["error", "fail", "denied", "timeout", "no subscription"]
                .iter()
                .any(|word| lower.contains(word))
    });
    match line {
        Some(line) => format!(" ({})", line.trim().chars().take(160).collect::<String>()),
        None => String::new(),
    }
}

/// Files under `dir`, down to `depth` folders, sorted. Links are not followed.
fn files_under(dir: &Path, depth: u32) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() && depth > 0 {
            found.extend(files_under(&path, depth - 1));
        } else if file_type.is_file() {
            found.push(path);
        }
    }
    found.sort();
    found
}

fn has_vpk_magic(file: &Path) -> bool {
    let Ok(mut handle) = fs::File::open(file) else {
        return false;
    };
    let mut head = [0u8; 4];
    handle.read_exact(&mut head).is_ok() && head == VPK_MAGIC
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_first_line_replaces_then_appends() {
        let out = set_first_line("a=1\r\nb=2\r\n", "b", "9", "\r\n");
        assert_eq!(out, "a=1\r\nb=9\r\n");
        let out = set_first_line("a=1\n", "c", "3", "\n");
        assert_eq!(out, "a=1\nc=3\n");
    }

    #[test]
    fn set_key_keeps_section_and_adds_missing_keys() {
        let mut lines: Vec<String> = "[Net]\nPort=1\n\n[Other]\nX=1"
            .split('\n')
            .map(str::to_string)
            .collect();
        set_key(&mut lines, "net", "port", "7", "");
        set_key(&mut lines, "Net", "Name", "srv", "");
        assert_eq!(lines.join("\n"), "[Net]\nPort=7\nName=srv\n\n[Other]\nX=1");
    }

    #[test]
    fn expectations_match_names_and_wildcards() {
        let names = vec!["Item.DLL".to_string()];
        assert!(matches_expect(&names, &["*.dll".to_string()]));
        assert!(matches_expect(&names, &["item.dll".to_string()]));
        assert!(!matches_expect(&names, &["other".to_string()]));
        assert!(matches_expect(&names, &[]));
    }
}
