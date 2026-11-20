//! The secrets folder is private to this account, SYSTEM and Administrators, and hidden on Windows (Node's
//! `util/lockDownDataDir.js` `lockDownPrivateDir`). On other systems it is mode 0700. Done again on every start: it changes
//! nothing when the permissions are already right.

use std::path::{Path, PathBuf};
use std::process::Command;

fn system32(name: &str) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:/Windows".into());
    PathBuf::from(root).join("System32").join(name)
}

fn run(exe: &Path, args: &[String]) -> Result<String, String> {
    let out = Command::new(exe)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if err.is_empty() {
        format!("{} failed", exe.display())
    } else {
        err
    })
}

/// The account running this process, as a SID (`whoami /user /fo csv /nh`).
fn current_sid() -> Result<String, String> {
    let args: Vec<String> = ["/user", "/fo", "csv", "/nh"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = run(&system32("whoami.exe"), &args)?;
    let start = out
        .find("\"S-1-")
        .map(|i| i + 1)
        .ok_or_else(|| "couldn't tell which Windows account this is".to_string())?;
    let sid: String = out[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == 'S')
        .collect();
    Ok(sid)
}

/// The icacls arguments that make `dir` private to these accounts.
pub fn lock_args(dir: &Path, sid: &str) -> Vec<String> {
    vec![
        dir.to_string_lossy().into_owned(),
        "/inheritance:r".into(),
        "/grant:r".into(),
        "*S-1-5-18:(OI)(CI)F".into(),
        "*S-1-5-32-544:(OI)(CI)F".into(),
        format!("*{sid}:(OI)(CI)F"),
        "/C".into(),
        "/Q".into(),
    ]
}

/// Creates the folder if needed and locks it down. Errors are returned for the log; the panel still runs without the lock.
pub fn lock_down(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    restrict(dir)
}

#[cfg(windows)]
fn restrict(dir: &Path) -> Result<(), String> {
    let sid = current_sid()?;
    run(&system32("icacls.exe"), &lock_args(dir, &sid))?;
    run(
        &system32("attrib.exe"),
        &["+H".to_string(), dir.to_string_lossy().into_owned()],
    )?;
    Ok(())
}

#[cfg(not(windows))]
fn restrict(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn lock_arguments_grant_only_system_admins_and_the_account() {
        let args = lock_args(Path::new(r"C:\secrets"), "S-1-5-21-1-2-3-1001");
        assert!(args.contains(&"/inheritance:r".to_string()));
        assert!(args.contains(&"*S-1-5-21-1-2-3-1001:(OI)(CI)F".to_string()));
        assert_eq!(args[0], r"C:\secrets");
    }

    #[test]
    fn lock_down_creates_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secrets");
        // Off Windows this only sets the mode; on Windows it runs icacls, which may refuse a temp folder. Either way the folder exists.
        let _ = lock_down(&target);
        assert!(target.is_dir());
    }
}
