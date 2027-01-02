//! The Linux system install's update, as seen by its root helper (`gp-apply-update --linux-system`).
//!
//! The panel runs as an unprivileged user and cannot write to its own program folder. It leaves a signed release in its
//! `updates/linux` folder and a `request` file; systemd then starts the helper as root. Nothing in that folder is believed:
//! the helper reads each file without following links, checks the manifest's signature with the built-in key itself,
//! copies the package to a folder only root can write, checks the copy, and unpacks that. A panel that has been broken
//! into can therefore only ask for a genuine, newer release.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::manifest;
use crate::request::{is_valid_version, Mode, Plan, HEALTH_TIMEOUT_SECS};
use crate::version::compare_versions;
use crate::INBOX;

const MANIFEST_LIMIT: u64 = 64 * 1024;
const SIGNATURE_LIMIT: u64 = 1024;
const PACKAGE_LIMIT: u64 = 1024 * 1024 * 1024;

/// Where everything is. All but `data_dir` belong to root.
#[derive(Debug, Clone)]
pub struct Paths {
    /// The installed program folder (`/opt/godlypanel`).
    pub app_dir: PathBuf,
    /// The panel's data folder, which the panel's user can write.
    pub data_dir: PathBuf,
    /// Where the log and the verdict go (`/var/lib/godlypanel-update`).
    pub state_dir: PathBuf,
}

impl Paths {
    pub fn inbox(&self) -> PathBuf {
        self.data_dir.join("updates").join(INBOX)
    }

    /// Beside the program folder, so the new files can be moved in by renaming.
    pub fn work_dir(&self) -> PathBuf {
        let mut name = self.app_dir.clone().into_os_string();
        name.push(".update");
        PathBuf::from(name)
    }
}

/// A regular file in the inbox: never through a link, and never waiting on a pipe.
fn open_inbox(path: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "A file of the update is missing or isn't an ordinary file.".to_owned())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("A file of the update is missing or isn't an ordinary file.".to_owned());
    }
    Ok(file)
}

fn read_inbox(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    open_inbox(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("A file of the update is far too big.".to_owned());
    }
    Ok(bytes)
}

/// The installed version, from the payload's own list.
pub fn installed_version(app_dir: &Path) -> Result<String, String> {
    let text = fs::read_to_string(app_dir.join("stage-manifest.json"))
        .map_err(|_| "The installed version can't be read.".to_owned())?;
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("version")?.as_str().map(str::to_owned))
        .ok_or_else(|| "The installed version can't be read.".to_owned())
}

/// Check what is in the inbox and unpack it into the work folder. The error is the message the user is shown.
pub fn prepare(paths: &Paths, keys: &[String]) -> Result<Plan, String> {
    let inbox = paths.inbox();
    let text = read_inbox(&inbox.join(manifest::MANIFEST_ASSET), MANIFEST_LIMIT)?;
    let signature = read_inbox(&inbox.join(manifest::SIGNATURE_ASSET), SIGNATURE_LIMIT)?;
    if !manifest::verify_signature(&text, &String::from_utf8_lossy(&signature), keys) {
        return Err("The update's signature doesn't match, so it was not installed.".to_owned());
    }
    let release = manifest::parse(&text)?;
    let package = release
        .linux
        .ok_or_else(|| "This release has no Linux package.".to_owned())?;
    let old_version = installed_version(&paths.app_dir)?;
    if !is_valid_version(&release.version) || compare_versions(&release.version, &old_version) <= 0
    {
        return Err(format!(
            "Version {} isn't newer than {old_version}, so it was not installed.",
            release.version
        ));
    }
    if package.name.contains(['/', '\\']) || package.name.starts_with('.') {
        return Err("The update's package name isn't valid.".to_owned());
    }
    if package.size == 0 || package.size > PACKAGE_LIMIT {
        return Err("The update's package size isn't valid.".to_owned());
    }

    let work = paths.work_dir();
    if work.exists() {
        fs::remove_dir_all(&work).map_err(|e| e.to_string())?;
    }
    let unpacked = work.join("unpacked");
    fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;

    // What is checked is root's own copy: the panel's file could be changed after a check.
    let copy = work.join("package.tar.gz");
    let mut source = open_inbox(&inbox.join(&package.name))?.take(package.size + 1);
    let mut target = File::create(&copy).map_err(|e| e.to_string())?;
    let copied = io::copy(&mut source, &mut target).map_err(|e| e.to_string())?;
    if copied != package.size
        || manifest::sha256_file(&copy).map_err(|e| e.to_string())? != package.sha256
    {
        return Err("The package doesn't match the signed manifest.".to_owned());
    }

    let tar = Command::new("tar")
        .arg("-xzf")
        .arg(&copy)
        .arg("--no-same-owner")
        .arg("-C")
        .arg(&unpacked)
        .status()
        .map_err(|e| e.to_string())?;
    let stage = unpacked.join("godlypanel");
    let complete = ["bin/godlyd", "bin/godlystack", "stage-manifest.json"]
        .iter()
        .all(|f| stage.join(f).is_file());
    if !tar.success() || !complete {
        return Err("The unpacked update is incomplete.".to_owned());
    }
    if installed_version(&stage)? != release.version {
        return Err("The package holds a different version from its manifest.".to_owned());
    }

    Ok(Plan {
        app_dir: paths.app_dir.clone(),
        exe_path: paths.app_dir.join("bin").join("godlystack"),
        exe_args: Vec::new(),
        stage_dir: stage,
        mode: Mode::Full,
        version: release.version,
        old_version,
        parent_pid: u32::MAX,
        data_dir: paths.data_dir.clone(),
        log_file: paths.state_dir.join("update.log"),
        result_file: paths.state_dir.join("update-result.json"),
        health_file: paths.data_dir.join("state").join("update-health.json"),
        cleanup: vec![work],
        health_timeout_sec: HEALTH_TIMEOUT_SECS,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use ed25519_dalek::pkcs8::EncodePublicKey;
    use ed25519_dalek::{Signer, SigningKey};

    struct Scene {
        _root: tempfile::TempDir,
        paths: Paths,
        keys: Vec<String>,
        signer: SigningKey,
    }

    /// An installed 1.0.0 and an inbox holding a signed package of `version`.
    fn scene(version: &str) -> Scene {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            app_dir: root.path().join("opt"),
            data_dir: root.path().join("data"),
            state_dir: root.path().join("state"),
        };
        fs::create_dir_all(&paths.app_dir).unwrap();
        fs::write(
            paths.app_dir.join("stage-manifest.json"),
            r#"{"version":"1.0.0"}"#,
        )
        .unwrap();
        let signer = SigningKey::from_bytes(&[7; 32]);
        let der = signer.verifying_key().to_public_key_der().unwrap();
        let keys = vec![STANDARD.encode(der.as_bytes())];

        let payload = root.path().join("build").join("godlypanel");
        fs::create_dir_all(payload.join("bin")).unwrap();
        fs::write(payload.join("bin/godlyd"), "new").unwrap();
        fs::write(payload.join("bin/godlystack"), "new").unwrap();
        fs::write(
            payload.join("stage-manifest.json"),
            format!(r#"{{"version":"{version}"}}"#),
        )
        .unwrap();
        let inbox = paths.inbox();
        fs::create_dir_all(&inbox).unwrap();
        let tarball = inbox.join("p.tar.gz");
        let done = Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(root.path().join("build"))
            .arg("godlypanel")
            .status()
            .unwrap();
        assert!(done.success());
        let scene = Scene {
            _root: root,
            paths,
            keys,
            signer,
        };
        sign(&scene, version);
        scene
    }

    /// Write and sign a manifest describing the inbox's package as it is now.
    fn sign(s: &Scene, version: &str) {
        let tarball = s.paths.inbox().join("p.tar.gz");
        let text = serde_json::json!({"format": 1, "version": version, "electron": "",
            "linux": {"name": "p.tar.gz", "size": fs::metadata(&tarball).unwrap().len(),
                      "sha256": manifest::sha256_file(&tarball).unwrap()}})
        .to_string();
        let signature = s.signer.sign(&manifest::signed_message(text.as_bytes()));
        fs::write(s.paths.inbox().join(manifest::MANIFEST_ASSET), text).unwrap();
        fs::write(
            s.paths.inbox().join(manifest::SIGNATURE_ASSET),
            STANDARD.encode(signature.to_bytes()),
        )
        .unwrap();
    }

    #[test]
    fn a_signed_newer_release_is_unpacked() {
        let s = scene("1.1.0");
        let plan = prepare(&s.paths, &s.keys).unwrap();
        assert_eq!(
            (plan.old_version.as_str(), plan.version.as_str()),
            ("1.0.0", "1.1.0")
        );
        assert_eq!(
            fs::read_to_string(plan.stage_dir.join("bin/godlyd")).unwrap(),
            "new"
        );
    }

    #[test]
    fn another_key_or_a_changed_package_or_an_old_version_is_refused() {
        let s = scene("1.1.0");
        let other = vec![manifest::UPDATE_PUBLIC_KEYS[0].to_owned()];
        assert!(prepare(&s.paths, &other).unwrap_err().contains("signature"));
        let tarball = s.paths.inbox().join("p.tar.gz");
        let mut bytes = fs::read(&tarball).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&tarball, bytes).unwrap();
        assert!(prepare(&s.paths, &s.keys)
            .unwrap_err()
            .contains("doesn't match"));
        for version in ["1.0.0", "0.9.0"] {
            let s = scene(version);
            assert!(prepare(&s.paths, &s.keys)
                .unwrap_err()
                .contains("isn't newer"));
        }
    }

    #[test]
    fn a_link_in_the_inbox_is_not_followed() {
        let s = scene("1.1.0");
        let tarball = s.paths.inbox().join("p.tar.gz");
        let elsewhere = s.paths.data_dir.join("elsewhere");
        fs::rename(&tarball, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &tarball).unwrap();
        assert!(prepare(&s.paths, &s.keys)
            .unwrap_err()
            .contains("ordinary file"));
    }
}
