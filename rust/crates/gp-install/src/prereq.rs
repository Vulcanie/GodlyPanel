//! The one prerequisite the panel fetches for a game: Microsoft's XNA Framework 4.0 redistributable, which Terraria's
//! Windows server needs (`webInstall.extras` in `games/terraria-vanilla.toml`).
//!
//! Port of the extra-file part of `src/server/services/webInstall.js` (`installExtra`). The MSI is fetched through the
//! guarded client with its pinned SHA-256 and size, its Authenticode signature is checked by Windows (through
//! [`SignatureCheck`]), it is unpacked as an administrative image (not installed) through [`MsiUnpacker`], and only the
//! files the pack picks are copied beside the server. On anything other than Windows nothing is needed: the outcome is
//! [`PrereqOutcome::NotNeeded`]. Java and the Visual C++ runtime are not provisioned by this crate (none is in Node
//! either, beyond the scripts the packs generate).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gp_fs::SafePath;

use crate::creation::{DownloadRequest, Downloader};

use crate::plan::WebExtra;

const MSI_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const SIGNATURE_TIMEOUT: Duration = Duration::from_secs(30);
const EXTRA_MAX_BYTES: u64 = 100 * 1024 * 1024;

/// The result of Windows' signature check on one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// Windows' status word, such as `Valid` or `NotSigned`. `Unknown` when the check itself could not run.
    pub status: String,
    /// The signer certificate's subject, as Windows prints it.
    pub subject: String,
}

/// Checks the Authenticode signature of a file. The real one asks PowerShell; tests supply their own answer.
pub trait SignatureCheck: Send + Sync {
    fn check(&self, file: &Path) -> Result<Signature, String>;
}

/// Unpacks an MSI as an administrative image into a folder (`msiexec /a`). Nothing is installed on the PC.
pub trait MsiUnpacker: Send + Sync {
    fn unpack(&self, msi: &Path, dir: &Path) -> Result<(), String>;
}

/// The real signature check: `Get-AuthenticodeSignature` run by PowerShell, as Node runs it.
#[derive(Debug, Default, Clone, Copy)]
pub struct PowerShellSignature;

impl SignatureCheck for PowerShellSignature {
    fn check(&self, file: &Path) -> Result<Signature, String> {
        let unknown = Signature {
            status: "Unknown".into(),
            subject: String::new(),
        };
        let script = "$s = Get-AuthenticodeSignature -LiteralPath $env:GP_FILE; \"$($s.Status)|$($s.SignerCertificate.Subject)\"";
        let mut child = match Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("GP_FILE", file)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return Ok(unknown),
        };
        let deadline = Instant::now() + SIGNATURE_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return Ok(unknown),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                _ => {
                    let _ = child.kill();
                    return Ok(unknown);
                }
            }
        }
        let mut text = String::new();
        if let Some(mut out) = child.stdout.take() {
            use std::io::Read;
            let _ = out.read_to_string(&mut text);
        }
        let text = text.trim();
        let (status, subject) = text.split_once('|').unwrap_or((text, ""));
        Ok(Signature {
            status: if status.is_empty() {
                "Unknown".into()
            } else {
                status.to_string()
            },
            subject: subject.to_string(),
        })
    }
}

/// The real unpacker: `msiexec /a <msi> /qn TARGETDIR="<dir>"`, given three minutes.
#[derive(Debug, Default, Clone, Copy)]
pub struct MsiexecUnpacker;

impl MsiUnpacker for MsiexecUnpacker {
    fn unpack(&self, msi: &Path, dir: &Path) -> Result<(), String> {
        let mut child = Command::new("msiexec")
            .arg("/a")
            .arg(msi)
            .arg("/qn")
            .arg(format!("TARGETDIR={}", dir.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| {
                "Windows could not unpack the installer file (msiexec did not start).".to_string()
            })?;
        let deadline = Instant::now() + MSI_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => {
                    return Err(format!(
                        "Windows could not unpack the installer file (exit code {}).",
                        status.code().unwrap_or(-1)
                    ))
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(200))
                }
                _ => {
                    let _ = child.kill();
                    return Err("Windows could not unpack the installer file in time.".into());
                }
            }
        }
    }
}

/// What the prerequisite step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrereqOutcome {
    /// Not needed on this platform.
    NotNeeded,
    /// Fetched, checked and copied; `copied` files were put beside the server.
    Installed { copied: usize },
}

/// The pieces an extra needs from its job.
pub struct PrereqEnv<'a> {
    pub downloader: &'a dyn Downloader,
    pub signature: &'a dyn SignatureCheck,
    pub msi: &'a dyn MsiUnpacker,
    pub log: &'a (dyn Fn(&str) + Send + Sync),
}

/// Checks an extra's pinned fields as the template checks (`checkExtra`). A malformed one is a mistake in the pack.
pub fn validate_extra(extra: &WebExtra) -> Result<(), String> {
    let label = &extra.label;
    if extra.kind != "msi" {
        return Err(format!(
            "webInstall extra \"{label}\": kind must be \"msi\"."
        ));
    }
    if extra.hosts.is_empty() || !extra.hosts.iter().all(|h| is_host_name(h)) {
        return Err(format!(
            "webInstall extra \"{label}\": hosts must list the host names."
        ));
    }
    let https_on_host = extra
        .url
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .is_some_and(|host| extra.hosts.iter().any(|h| h.eq_ignore_ascii_case(host)));
    if !https_on_host {
        return Err(format!(
            "webInstall extra \"{label}\": url must be https on one of its hosts."
        ));
    }
    if extra.sha256.len() != 64 || !extra.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "webInstall extra \"{label}\": sha256 must be pinned (64 hex digits)."
        ));
    }
    if extra.bytes == 0 || extra.bytes > EXTRA_MAX_BYTES {
        return Err(format!(
            "webInstall extra \"{label}\": bytes must be the pinned size, at most 100 MB."
        ));
    }
    if extra.signer.trim().is_empty() {
        return Err(format!(
            "webInstall extra \"{label}\": signer must name who signed the file."
        ));
    }
    if regex::Regex::new(&format!("(?i){}", extra.pick)).is_err() {
        return Err(format!(
            "webInstall extra \"{label}\": pick must be a regular expression."
        ));
    }
    if extra.into.starts_with('/')
        || extra.into.starts_with('\\')
        || extra.into.contains(':')
        || extra.into.split(['/', '\\']).any(|p| p == "..")
    {
        return Err(format!(
            "webInstall extra \"{label}\": into must be a folder inside the server's folder."
        ));
    }
    Ok(())
}

fn is_host_name(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let bytes = h.as_bytes();
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'.' || *b == b'-')
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
}

/// Fetches, checks, unpacks and copies one extra. `scratch` is a folder the caller removes afterwards.
pub async fn install_extra(
    extra: &WebExtra,
    install_dir: &Path,
    scratch: &Path,
    env: &PrereqEnv<'_>,
    windows: bool,
) -> Result<PrereqOutcome, String> {
    if !windows {
        return Ok(PrereqOutcome::NotNeeded);
    }
    validate_extra(extra)?;
    let label = &extra.label;
    let host = extra
        .url
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .unwrap_or_default()
        .to_string();
    let why = if extra.why.is_empty() {
        String::new()
    } else {
        format!(" ({})", extra.why)
    };
    (env.log)(&format!("Fetching {label}{why} from {host} ..."));

    let dir = scratch.join("extra");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join("extra.msi");
    let received = env
        .downloader
        .download(DownloadRequest {
            url: extra.url.clone(),
            hosts: extra.hosts.clone(),
            dest: file.clone(),
            sha256: Some(extra.sha256.clone()),
            sha1: None,
            max_bytes: extra.bytes,
        })
        .await?;
    if received.bytes != extra.bytes {
        let _ = fs::remove_file(&file);
        return Err(format!(
            "The download is {} bytes but should be {}, so it was deleted.",
            received.bytes, extra.bytes
        ));
    }
    (env.log)(&format!(
        "{label} matches the checksum fixed in the panel (SHA-256 {}).",
        extra.sha256
    ));

    let sig = env.signature.check(&file)?;
    if sig.status != "Valid" || !subject_has_org(&sig.subject, &extra.signer) {
        return Err(format!(
            "{label} does not carry a valid signature from {} (Windows says {}), so it was not used.",
            extra.signer, sig.status
        ));
    }
    (env.log)(&format!(
        "The signature is valid and belongs to {}.",
        extra.signer
    ));

    let unpacked = dir.join("files");
    fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;
    env.msi.unpack(&file, &unpacked)?;

    let pick = regex::Regex::new(&format!("(?i){}", extra.pick)).map_err(|e| e.to_string())?;
    let mut all = Vec::new();
    walk_files(&unpacked, &mut all)?;
    let picked: Vec<PathBuf> = all
        .into_iter()
        .filter(|f| {
            f.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| pick.is_match(n))
        })
        .collect();
    let names: Vec<String> = picked
        .iter()
        .filter_map(|f| {
            f.file_name()
                .and_then(|n| n.to_str())
                .map(str::to_lowercase)
        })
        .collect();
    for want in &extra.expect {
        if !names.contains(&want.to_lowercase()) {
            return Err(format!(
                "{label} did not contain {want}, so nothing was copied."
            ));
        }
    }
    if picked.is_empty() {
        return Err(format!(
            "{label} did not contain the files that were expected, so nothing was copied."
        ));
    }

    let target = SafePath::resolve(install_dir, &extra.into)
        .map_err(|_| {
            format!("{label}: the folder to copy into is not inside the server's folder.")
        })?
        .into_abs();
    fs::create_dir_all(&target).map_err(|e| e.to_string())?;
    for f in &picked {
        if let Some(name) = f.file_name() {
            fs::copy(f, target.join(name)).map_err(|e| e.to_string())?;
        }
    }
    (env.log)(&format!(
        "Copied {} files from {label} next to the server. Nothing was installed on this PC.",
        picked.len()
    ));
    Ok(PrereqOutcome::Installed {
        copied: picked.len(),
    })
}

/// Whether a certificate subject names `signer` as its organisation (`(^|, )O=<signer>(,|$)`).
fn subject_has_org(subject: &str, signer: &str) -> bool {
    let want = format!("O={}", signer.trim());
    subject.split(',').any(|part| part.trim() == want)
}

/// Every file under `dir`. A link is refused, as the Node walk refuses it.
fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let file_type = entry.file_type().map_err(|e| e.to_string())?;
        let path = entry.path();
        if file_type.is_symlink() {
            return Err(format!(
                "The installer file contained a link ({}), so it was not used.",
                entry.file_name().to_string_lossy()
            ));
        }
        if file_type.is_dir() {
            walk_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_needs_the_exact_organisation() {
        assert!(subject_has_org(
            "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond",
            "Microsoft Corporation"
        ));
        assert!(!subject_has_org(
            "CN=Evil, O=Microsoft Corporation Ltd",
            "Microsoft Corporation"
        ));
    }

    #[test]
    fn host_names_are_plain() {
        assert!(is_host_name("download.microsoft.com"));
        assert!(!is_host_name("-bad.example"));
        assert!(!is_host_name("a/b"));
    }
}
