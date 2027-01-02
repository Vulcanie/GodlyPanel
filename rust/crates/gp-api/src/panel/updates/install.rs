//! "Update now" (Node's `services/selfUpdate.js`): download the release's zip, check it, unpack it, and ask the desktop shell over
//! the stdio channel to swap it in and restart. Game servers are not touched. The shell does the swap (`gp-update` and the shell's
//! helper); this side only decides what may be installed and hands it over.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gp_net::DownloadOpts;
use gp_process::activity::Level;
use gp_update::manifest as signed;
use serde_json::{json, Map, Value};

use super::check::{current_version, net_client, overridden};
use super::download::download_message;
use super::release::trusted_url;
use super::unpack::unpack_and_check;
use super::{refuse, Refused, UpdatesHost};
use crate::routes::js_string;

/// How long the desktop app gets to take over after it is handed the update (Node's `HANDOVER_TIMEOUT_MS`).
const HANDOVER_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the system updater gets in all: its own health wait and a rollback fit well inside it.
const SYSTEM_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a successful support check is trusted before the folder is probed again (Node: one minute).
const WRITABLE_TTL: Duration = Duration::from_secs(60);
/// The slack a download may have over its declared size (Node's 1 MB).
const SIZE_SLACK: u64 = 1024 * 1024;
const PHASES_IN_PROGRESS: [&str; 3] = ["downloading", "verifying", "restarting"];
const TAKE_OVER_LATE: &str = "The desktop app didn't take over, so nothing was changed.";
const REFUSED_BY_APP: &str = "The desktop app refused.";

/// Where the Linux system updater keeps its marker and verdict (a test points this elsewhere).
fn system_state_dir() -> PathBuf {
    std::env::var_os("GHP_UPDATE_STATE_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || PathBuf::from("/var/lib/godlypanel-update"),
            PathBuf::from,
        )
}

/// A Linux copy can update itself only when the system updater was installed for the folder it runs from.
fn system_updater() -> Result<(), String> {
    let installed = fs::read_to_string(system_state_dir().join(gp_update::READY))
        .ok()
        .map(|text| PathBuf::from(text.trim()));
    let running = std::env::current_exe().ok();
    match (installed, running) {
        (Some(folder), Some(exe)) if !folder.as_os_str().is_empty() && exe.starts_with(&folder) => {
            Ok(())
        }
        _ => Err("This copy has no system updater, so it can't replace itself. Install the release's Linux package once with sudo packaging/linux/install-stack.sh; after that it updates from here.".to_owned()),
    }
}

/// The Linux package of a release. The updater refuses anything unsigned, so there is no fallback.
pub fn linux_payload(latest: &Value) -> Option<Payload> {
    if latest.get("signature").and_then(Value::as_str) != Some("valid") {
        return None;
    }
    let entry = latest.get("manifest")?.get("linux")?;
    payload_of(entry, "linux", "release's update manifest")
}

/// The download that updates this install, for the system it runs on.
fn payload_here(latest: &Value) -> Option<Payload> {
    if cfg!(windows) {
        choose_payload(latest, running_electron().as_deref(), signature_required())
    } else {
        linux_payload(latest)
    }
}

/// The download that updates this install (Node's `choosePayload`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    /// `app` (the app's own files) or `full` (the whole package).
    pub kind: &'static str,
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub url: String,
    pub checksum_source: &'static str,
}

/// The Electron version the running app was built on. Only a test names one (`GHP_ELECTRON_VERSION`); the Tauri shell has none.
pub fn running_electron() -> Option<String> {
    std::env::var("GHP_ELECTRON_VERSION")
        .ok()
        .filter(|v| !v.is_empty())
}

/// Must the release be signed? (Node's `signatureRequired`: yes whenever there is a key to check against, unless the test waiver
/// applies.)
pub fn signature_required() -> bool {
    let key = std::env::var("GHP_UPDATE_PUBLIC_KEY").ok();
    let keys = signed::trusted_keys(key.as_deref());
    let waived = std::env::var("GHP_UPDATE_UNSIGNED_OK").as_deref() == Ok("1") && overridden();
    signed::signature_required(&keys, waived)
}

/// The download to install, if the release allows one. Only a manifest the maker signed is believed when there is a key; without
/// one, a release with no manifest can only be the whole package, and only with a checksum in its notes.
pub fn choose_payload(latest: &Value, electron: Option<&str>, required: bool) -> Option<Payload> {
    let signature = latest.get("signature").and_then(Value::as_str);
    if required && signature != Some("valid") {
        return None;
    }
    if let Some(manifest) = latest.get("manifest").filter(|m| m.is_object()) {
        let built_on = manifest.get("electron").and_then(Value::as_str);
        if let (Some(app), Some(here), Some(built)) = (
            manifest.get("app").filter(|a| a.is_object()),
            electron,
            built_on,
        ) {
            if built == here {
                if let Some(p) = payload_of(app, "app", "release's update manifest") {
                    return Some(p);
                }
            }
        }
        if let Some(full) = manifest.get("full").filter(|f| f.is_object()) {
            if let Some(p) = payload_of(full, "full", "release's update manifest") {
                return Some(p);
            }
        }
    }
    if required {
        return None;
    }
    let asset = latest.get("asset").filter(|a| a.is_object())?;
    let sha = asset
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mut p = payload_of(asset, "full", "release notes")?;
    p.sha256 = sha.to_owned();
    Some(p)
}

fn payload_of(entry: &Value, kind: &'static str, source: &'static str) -> Option<Payload> {
    let name = entry.get("name").and_then(Value::as_str)?.to_owned();
    let url = entry.get("url").and_then(Value::as_str)?.to_owned();
    let sha256 = entry.get("sha256").and_then(Value::as_str)?.to_owned();
    let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
    Some(Payload {
        kind,
        name,
        size,
        sha256,
        url,
        checksum_source: source,
    })
}

/// Node's `busyMessage`: what the update waits for.
fn busy_message(list: &[String]) -> String {
    let (has, it) = if list.len() == 1 {
        ("has", "it")
    } else {
        ("have", "them")
    };
    format!(
        "Wait until {} {has} finished, then update. Restarting now would cut {it} off.",
        list.join(", ")
    )
}

fn head(text: &str) -> &str {
    text.get(..12).unwrap_or(text)
}

impl UpdatesHost {
    /// The install's state for the route (Node's `installState()`).
    pub(super) fn install_state(&self) -> Value {
        Value::Object(self.cell(&self.install).clone())
    }

    fn set_phase(&self, phase: &str) {
        self.cell(&self.install)
            .insert("phase".into(), json!(phase));
        self.broadcast_admin(&json!({
            "type": "panel_update_progress",
            "install": {"phase": phase}
        }));
    }

    /// Whether the folder the app runs from can be written to (probed at most once a minute).
    fn folder_writable(&self, dir: &str) -> bool {
        if let Some((at, ok)) = *self.cell(&self.writable) {
            if at.elapsed() < WRITABLE_TTL {
                return ok;
            }
        }
        let probe = Path::new(dir).join(".update-write-test");
        let ok = fs::write(&probe, "x").is_ok();
        let _ = fs::remove_file(&probe);
        *self.cell(&self.writable) = Some((Instant::now(), ok));
        ok
    }

    /// Node's `selfUpdateSupport`: `Ok` when this copy is the installed app and can be restarted by the shell, else the reason.
    pub(super) fn support(&self) -> Result<(), String> {
        if !cfg!(windows) {
            return system_updater();
        }
        let app_dir = std::env::var("GHP_APP_DIR").unwrap_or_default();
        let exe = std::env::var("GHP_APP_EXE").unwrap_or_default();
        if std::env::var("GHP_SELF_UPDATE").as_deref() != Ok("1")
            || app_dir.is_empty()
            || exe.is_empty()
        {
            return Err("This copy of GodlyPanel isn't the installed app (it is running from source), so it can't replace itself. Download the package and unzip it instead.".to_owned());
        }
        if !self.shell.attached() {
            return Err("The panel can't reach the desktop app that would restart it, so it can't update itself. Download the package and unzip it instead.".to_owned());
        }
        if !self.folder_writable(&app_dir) {
            return Err(format!("This Windows account can't change the files in {app_dir}, so the panel can't update itself there. Run it from a folder you own, or download the package and unzip it instead."));
        }
        Ok(())
    }

    /// The newest release's payload, as the status shows it: `{kind, name, size}`, or null.
    fn plan_of(&self) -> Value {
        match self
            .latest_release()
            .and_then(|latest| payload_here(&latest))
        {
            Some(p) => json!({"kind": p.kind, "name": p.name, "size": p.size}),
            None => Value::Null,
        }
    }

    /// Node's `selfUpdateInfo`: what the update card needs beyond the version check.
    pub(super) fn self_update_info(&self) -> Value {
        self.pick_up_result();
        let support = match self.support() {
            Ok(()) => json!({"ok": true}),
            Err(reason) => json!({"ok": false, "reason": reason}),
        };
        let signature = self
            .latest_release()
            .and_then(|l| {
                l.get("signature")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "not-checked".to_owned());
        let last_update = self
            .cell(&self.remembered)
            .get("lastUpdate")
            .cloned()
            .unwrap_or(Value::Null);
        json!({
            "support": support,
            "plan": self.plan_of(),
            "signature": signature,
            "install": self.install_state(),
            "lastUpdate": last_update,
        })
    }

    /// The panel's status with the download and the install state, as `GET /api/updates/panel` answers.
    pub(super) fn with_details(&self, status: Value) -> Value {
        let mut out: Map<String, Value> = status.as_object().cloned().unwrap_or_default();
        out.insert("download".into(), self.download_state());
        out.insert(
            "downloadFolder".into(),
            json!(self.updates_dir().to_string_lossy()),
        );
        out.insert("selfUpdate".into(), self.self_update_info());
        Value::Object(out)
    }

    /// Node's `startInstall`: checks everything up front, then does the download and the hand-over in the background. Answers
    /// with the install state at once.
    pub(super) fn start_install(self: &Arc<Self>, from_outside: bool) -> Result<Value, Refused> {
        if from_outside {
            return Err(refuse(403, "Updating GodlyPanel has to be done from this PC or your home network, not through the public address."));
        }
        self.support().map_err(|reason| refuse(400, reason))?;
        let phase = js_string(self.cell(&self.install).get("phase"));
        if PHASES_IN_PROGRESS.contains(&phase.as_str()) {
            return Err(refuse(409, "An update is already under way."));
        }
        let available = self
            .update_status()
            .get("available")
            .and_then(Value::as_bool)
            == Some(true);
        if !available {
            return Err(refuse(
                400,
                "There is no newer version to install. Check for updates first.",
            ));
        }
        let latest = self.latest_release().ok_or_else(|| {
            refuse(
                400,
                "There is no newer version to install. Check for updates first.",
            )
        })?;
        let Some(payload) = payload_here(&latest) else {
            return Err(self.no_payload_refusal(&latest));
        };
        if !trusted_url(&payload.url, overridden()) {
            return Err(refuse(
                400,
                "That download isn't from a place the panel trusts, so it was not fetched.",
            ));
        }
        let busy = self.busy_with();
        if !busy.is_empty() {
            return Err(refuse(409, busy_message(&busy)));
        }

        let version = js_string(latest.get("version"));
        let mut install = Map::new();
        install.insert("phase".into(), json!("downloading"));
        install.insert("kind".into(), json!(payload.kind));
        install.insert("version".into(), json!(version));
        install.insert("name".into(), json!(payload.name));
        install.insert("received".into(), json!(0));
        install.insert("total".into(), json!(payload.size));
        install.insert("error".into(), Value::Null);
        *self.cell(&self.install) = install;
        self.broadcast_admin(
            &json!({"type": "panel_update_progress", "install": {"phase": "downloading"}}),
        );

        let host = self.clone();
        tokio::spawn(async move {
            host.run_install(payload, version).await;
        });
        Ok(self.install_state())
    }

    /// Why no download can be installed (Node's refusals for an unsigned, badly signed, or checksum-less release).
    fn no_payload_refusal(&self, latest: &Value) -> Refused {
        let signature = latest
            .get("signature")
            .and_then(Value::as_str)
            .unwrap_or("");
        if signature_required() && signature != "valid" {
            return if signature == "invalid" {
                refuse(400, "This release's signature doesn't match, so the panel won't install it. It may have been changed after it was published. Don't use it; tell the project.")
            } else {
                refuse(400, "This release isn't signed by the project, so the panel won't install it by itself. Download it from the releases page only if you trust where it came from.")
            };
        }
        if !cfg!(windows) {
            return refuse(
                400,
                "This release has no signed Linux package, so the panel can't install it.",
            );
        }
        refuse(400, "This release gives no checksum the panel can verify, so it won't install it by itself. Download the package and unzip it instead.")
    }

    /// What must not be interrupted: the server operations under way (Node's `busyWith`; the job list is not ported yet).
    fn busy_with(&self) -> Vec<String> {
        let snapshot = self.panel.process.snapshot();
        let mut busy = Vec::new();
        if let Some(ops) = snapshot.get("ops").and_then(Value::as_object) {
            for (name, entry) in ops {
                let op = entry.get("op").and_then(Value::as_str).unwrap_or("");
                busy.push(format!("{name} ({op})"));
            }
        }
        busy
    }

    /// The background part: download, check, unpack, and hand over. Any failure removes the unpacked folder and says why.
    async fn run_install(self: Arc<Self>, payload: Payload, version: String) {
        if payload.kind == "linux" {
            if let Err(message) = self.hand_to_system(&payload, &version).await {
                let _ = fs::remove_dir_all(self.updates_dir().join(gp_update::INBOX));
                self.fail(message);
            }
            return;
        }
        let dir = self.updates_dir();
        let zip = dir.join(&payload.name);
        let stage = dir.join(format!("stage-{version}"));
        if let Err(message) = self
            .fetch_and_hand_over(&payload, &version, &zip, &stage)
            .await
        {
            let _ = fs::remove_dir_all(&stage);
            self.fail(message);
        }
    }

    async fn fetch_and_hand_over(
        self: &Arc<Self>,
        payload: &Payload,
        version: &str,
        zip: &Path,
        stage: &Path,
    ) -> Result<(), String> {
        self.download_for_install(payload, zip).await?;
        self.set_phase("verifying");
        let (kind, electron) = (payload.kind, running_electron());
        let (zip_owned, stage_owned, version_owned) =
            (zip.to_path_buf(), stage.to_path_buf(), version.to_owned());
        tokio::task::spawn_blocking(move || {
            unpack_and_check(
                &zip_owned,
                &stage_owned,
                kind,
                &version_owned,
                electron.as_deref(),
            )
        })
        .await
        .map_err(|_| "The update couldn't be checked, so it was not used.".to_owned())??;

        // Something may have started while it downloaded.
        let busy = self.busy_with();
        if !busy.is_empty() {
            return Err(format!(
                "{} (The update was downloaded and checked; press Update again when they are done.)",
                busy_message(&busy)
            ));
        }
        self.set_phase("restarting");
        let what = if kind == "app" {
            "app files only"
        } else {
            "whole package"
        };
        self.log(
            "panel.updating",
            Level::Info,
            format!(
                "Updating GodlyPanel from {} to {version} ({what}). The panel restarts; game servers keep running.",
                current_version()
            ),
            None,
        );
        self.arm_handover();
        self.shell.send(&json!({
            "type": "apply-update",
            "mode": kind,
            "stageDir": stage.to_string_lossy(),
            "version": version,
            "files": [zip.to_string_lossy()],
        }));
        Ok(())
    }

    /// The Linux system install: leave the package, its signed manifest and a request in the inbox, and wait for the updater.
    async fn hand_to_system(
        self: &Arc<Self>,
        payload: &Payload,
        version: &str,
    ) -> Result<(), String> {
        const FAILED: &str = "The update couldn't be handed to the system updater.";
        if payload.name.contains(['/', '\\']) {
            return Err(FAILED.to_owned());
        }
        let inbox = self.updates_dir().join(gp_update::INBOX);
        let _ = fs::remove_dir_all(&inbox);
        fs::create_dir_all(&inbox).map_err(|_| FAILED.to_owned())?;
        self.download_for_install(payload, &inbox.join(&payload.name))
            .await?;
        self.set_phase("verifying");
        let assets = self
            .latest_release()
            .and_then(|l| l.get("assets").and_then(Value::as_array).cloned())
            .unwrap_or_default();
        for wanted in [signed::MANIFEST_ASSET, signed::SIGNATURE_ASSET] {
            let url = assets
                .iter()
                .find(|a| a.get("name").and_then(Value::as_str) == Some(wanted))
                .and_then(|a| a.get("url").and_then(Value::as_str))
                .filter(|u| trusted_url(u, overridden()))
                .ok_or_else(|| FAILED.to_owned())?;
            let text = self
                .fetch_text(url, 64 * 1024)
                .await
                .ok()
                .flatten()
                .ok_or_else(|| FAILED.to_owned())?;
            fs::write(inbox.join(wanted), text).map_err(|_| FAILED.to_owned())?;
        }
        let busy = self.busy_with();
        if !busy.is_empty() {
            return Err(format!(
                "{} (The update was downloaded; press Update again when they are done.)",
                busy_message(&busy)
            ));
        }
        self.set_phase("restarting");
        self.log(
            "panel.updating",
            Level::Info,
            format!(
                "Updating GodlyPanel from {} to {version}. The panel restarts; game servers keep running.",
                current_version()
            ),
            None,
        );
        let request = inbox.join(gp_update::REQUEST);
        fs::write(&request, version).map_err(|_| FAILED.to_owned())?;

        // The updater takes the request away as it starts, and restarts the panel unless it refuses the release.
        let started = Instant::now();
        while started.elapsed() < SYSTEM_TIMEOUT {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Whoever reads the verdict first (this, or a status request) ends the install.
            self.pick_up_system_result();
            if js_string(self.cell(&self.install).get("phase")) != "restarting" {
                return Ok(());
            }
            if request.exists() && started.elapsed() > HANDOVER_TIMEOUT {
                return Err("The system updater didn't start, so nothing was changed.".to_owned());
            }
        }
        Err(
            "The system updater didn't finish. Look at /var/lib/godlypanel-update/update.log."
                .to_owned(),
        )
    }

    /// Takes in the system updater's verdict once. The file is root's, so it stays; its time says whether it is new.
    pub(super) fn pick_up_system_result(&self) {
        if cfg!(windows) {
            return;
        }
        let path = system_state_dir().join("update-result.json");
        let Some(result) = gp_store::atomic::read_json(&path).ok().flatten() else {
            return;
        };
        let Some(at) = result.get("at").and_then(Value::as_str).map(str::to_owned) else {
            return;
        };
        if self.cell(&self.remembered).get("seenSystemResult") == Some(&json!(at)) {
            return;
        }
        let ok = result.get("ok") == Some(&Value::Bool(true));
        let message = js_string(result.get("message"));
        {
            let mut remembered = self.cell(&self.remembered);
            remembered.insert("seenSystemResult".into(), json!(at));
            remembered.insert("lastUpdate".into(), result);
        }
        self.save_remembered();
        if ok {
            self.log("panel.updated", Level::Info, message, None);
        } else if js_string(self.cell(&self.install).get("phase")) == "restarting" {
            self.fail(message);
        } else {
            self.log("panel.update_failed", Level::Error, message, None);
        }
    }

    /// The download of the install's zip, with the size and checksum the release gave (Node's `downloadVerified` for the install).
    async fn download_for_install(
        self: &Arc<Self>,
        payload: &Payload,
        zip: &Path,
    ) -> Result<(), String> {
        let host = self.clone();
        let opts = DownloadOpts {
            max_bytes: (payload.size > 0).then(|| payload.size + SIZE_SLACK),
            progress_cb: Some(Box::new(move |bytes: u64| {
                host.cell(&host.install)
                    .insert("received".into(), json!(bytes));
            })),
            ..DownloadOpts::default()
        };
        let done = net_client()
            .download_to_file(&payload.url, zip, opts)
            .await
            .map_err(|err| download_message(&err))?;
        if payload.size > 0 && done.bytes != payload.size {
            let _ = fs::remove_file(zip);
            return Err(format!(
                "The download is {} bytes but should be {}, so it was deleted.",
                done.bytes, payload.size
            ));
        }
        if done.sha256 != payload.sha256 {
            let _ = fs::remove_file(zip);
            return Err(format!(
                "The download doesn't match the checksum in the {} (got {}…, expected {}…), so it was deleted.",
                payload.checksum_source,
                head(&done.sha256),
                head(&payload.sha256)
            ));
        }
        Ok(())
    }

    /// Starts the hand-over timer: if the desktop app has not taken over in time, the install is marked failed.
    fn arm_handover(self: &Arc<Self>) {
        let host = self.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(HANDOVER_TIMEOUT).await;
            host.fail(TAKE_OVER_LATE.to_owned());
        });
        if let Some(previous) = self.cell(&self.handover).replace(timer) {
            previous.abort();
        }
    }

    /// Node's `fail`: the install is over with this reason, and the activity log says so.
    pub(super) fn fail(&self, message: String) {
        if let Some(timer) = self.cell(&self.handover).take() {
            timer.abort();
        }
        let version = js_string(self.cell(&self.install).get("version"));
        let version = if version.is_empty() {
            "the new version".to_owned()
        } else {
            version
        };
        {
            let mut install = self.cell(&self.install);
            install.insert("phase".into(), json!("failed"));
            install.insert("error".into(), json!(message));
        }
        self.broadcast_admin(
            &json!({"type": "panel_update_progress", "install": {"phase": "failed"}}),
        );
        self.log(
            "panel.update_failed",
            Level::Error,
            format!("Updating GodlyPanel to {version} didn't go ahead: {message}"),
            None,
        );
    }

    /// The shell's messages: a refusal of the hand-over ends the install that is waiting for it.
    pub(super) fn on_shell_message(&self, message: &Value) {
        if message.get("type").and_then(Value::as_str) != Some("update-refused") {
            return;
        }
        let waiting = js_string(self.cell(&self.install).get("phase")) == "restarting";
        if waiting {
            let reason = match message.get("reason") {
                None | Some(Value::Null) => REFUSED_BY_APP.to_owned(),
                Some(value) => js_string(Some(value)),
            };
            self.fail(reason);
        }
    }

    /// Writes the health file the update script waits for once this version is serving (Node's `markHealthy`).
    pub(super) fn mark_healthy(&self) {
        let value = json!({
            "version": current_version(),
            "pid": std::process::id(),
            "at": super::check::iso_now(),
        });
        let _ = gp_store::atomic::write_json_atomic(&self.state_file("update-health.json"), &value);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn latest_with(signature: &str, manifest: Value, asset: Value) -> Value {
        json!({"version": "1.2.3", "signature": signature, "manifest": manifest, "asset": asset})
    }

    fn payload_entry(name: &str, size: u64, sha: &str) -> Value {
        json!({"name": name, "size": size, "sha256": sha, "url": "https://github.com/x"})
    }

    #[test]
    fn busy_message_names_what_it_waits_for() {
        assert_eq!(
            busy_message(&["mc (backup)".to_owned()]),
            "Wait until mc (backup) has finished, then update. Restarting now would cut it off."
        );
        assert_eq!(
            busy_message(&["a (x)".to_owned(), "b (y)".to_owned()]),
            "Wait until a (x), b (y) have finished, then update. Restarting now would cut them off."
        );
    }

    #[test]
    fn the_small_download_is_used_when_the_electron_matches() {
        let sha = "e".repeat(64);
        let manifest = json!({
            "electron": "44.4.5",
            "app": payload_entry("GodlyPanel-1.2.3-app.zip", 10, &sha),
            "full": payload_entry("GodlyPanel-1.2.3-win.zip", 99, &sha),
        });
        let latest = latest_with("valid", manifest, Value::Null);
        let p = choose_payload(&latest, Some("44.4.5"), true).unwrap();
        assert_eq!(p.kind, "app");
        let other = choose_payload(&latest, Some("1.0.0"), true).unwrap();
        assert_eq!(
            other.kind, "full",
            "a different Electron takes the whole package"
        );
    }

    #[test]
    fn a_release_that_is_not_signed_is_not_installed_when_signatures_are_required() {
        let sha = "e".repeat(64);
        let manifest =
            json!({"electron": "1", "full": payload_entry("GodlyPanel-1.2.3-win.zip", 9, &sha)});
        let latest = latest_with("missing", manifest, Value::Null);
        assert!(choose_payload(&latest, None, true).is_none());
    }

    #[test]
    fn without_a_manifest_the_notes_checksum_is_the_last_resort() {
        let sha = "f".repeat(64);
        let asset = json!({"name": "GodlyPanel-1.2.3-win.zip", "size": 7, "url": "https://github.com/a", "sha256": sha});
        let latest = latest_with("not-checked", Value::Null, asset);
        let p = choose_payload(&latest, None, false).unwrap();
        assert_eq!(p.checksum_source, "release notes");
        assert_eq!(p.size, 7);
        assert!(
            choose_payload(&latest, None, true).is_none(),
            "signed releases only"
        );
    }

    #[test]
    fn a_release_with_no_checksum_gives_no_payload() {
        let asset = json!({"name": "GodlyPanel-1.2.3-win.zip", "size": 7, "url": "https://github.com/a", "sha256": null});
        let latest = latest_with("not-checked", Value::Null, asset);
        assert!(choose_payload(&latest, None, false).is_none());
    }
}
