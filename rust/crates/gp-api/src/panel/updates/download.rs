//! Downloading the new GodlyPanel zip into the data folder and checking its checksum (Node's `downloadPanelUpdate` in
//! `services/panelUpdate.js`). It never installs anything: that is `install.rs`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gp_net::{DownloadOpts, NetError};
use serde_json::{json, Map, Value};

use super::check::net_client;
use super::release::{is_windows_zip, trusted_url};
use super::{refuse, Refused, UpdatesHost};

/// Progress is sent to the administrators every this many bytes (Node's 2 MB).
const PROGRESS_EVERY: u64 = 2 * 1024 * 1024;

impl UpdatesHost {
    /// The download's state for the route (Node's `downloadState()`): null before any download.
    pub(super) fn download_state(&self) -> Value {
        match &*self.cell(&self.download) {
            Some(map) => Value::Object(map.clone()),
            None => Value::Null,
        }
    }

    /// Changes the download's state, keeping the key order of the object.
    fn patch_download(&self, patch: &[(&str, Value)]) {
        let mut guard = self.cell(&self.download);
        if let Some(map) = guard.as_mut() {
            for (key, value) in patch {
                map.insert((*key).to_owned(), value.clone());
            }
        }
    }

    /// Starts the download of the newest release's zip and answers at once with its state.
    pub(super) async fn start_download(self: &Arc<Self>) -> Result<Value, Refused> {
        if self.download_state().get("status").and_then(Value::as_str) == Some("downloading") {
            return Err(refuse(409, "A download is already running."));
        }
        let (asset, signed) = self.download_asset()?;
        let name = asset
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let url = asset
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !is_windows_zip(&name) || !trusted_url(&url, super::check::overridden()) {
            return Err(refuse(
                400,
                "That download isn't from a place the panel trusts, so it was not fetched.",
            ));
        }

        let dir = self.updates_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|_| refuse(500, "The updates folder can't be made."))?;
        let file: PathBuf = dir.join(&name);
        let mut state = Map::new();
        state.insert("status".into(), json!("downloading"));
        state.insert("name".into(), json!(name));
        state.insert("received".into(), json!(0));
        state.insert(
            "total".into(),
            asset.get("size").cloned().unwrap_or(Value::Null),
        );
        state.insert("file".into(), json!(file.to_string_lossy()));
        state.insert("verified".into(), Value::Null);
        state.insert("signed".into(), json!(signed));
        state.insert("error".into(), Value::Null);
        *self.cell(&self.download) = Some(state.clone());

        let host = self.clone();
        let expected = asset
            .get("sha256")
            .and_then(Value::as_str)
            .map(str::to_owned);
        tokio::spawn(async move {
            host.run_download(url, file, expected).await;
        });
        Ok(Value::Object(state))
    }

    /// The file to download: the signed manifest's whole-package entry when the release's signature verified, else the
    /// release notes' asset. The flag says which.
    fn download_asset(&self) -> Result<(Value, bool), Refused> {
        let latest = self.latest_release();
        let signed_full = match &latest {
            Some(release) => {
                let verified = release.get("signature").and_then(Value::as_str) == Some("valid");
                release
                    .get("manifest")
                    .and_then(|m| m.get("full"))
                    .filter(|full| verified && full.is_object())
                    .cloned()
            }
            None => None,
        };
        let signed = signed_full.is_some();
        let asset = match (signed_full, &latest) {
            (Some(full), _) => Some(full),
            (None, Some(release)) => release.get("asset").filter(|a| a.is_object()).cloned(),
            (None, None) => None,
        };
        match asset {
            Some(asset) => Ok((asset, signed)),
            None => Err(refuse(
                400,
                "There is no update to download. Check for updates first.",
            )),
        }
    }

    /// The newest release as the last check found it, or none.
    pub(super) fn latest_release(&self) -> Option<Value> {
        let latest = self
            .cell(&self.check)
            .get("latest")
            .cloned()
            .unwrap_or(Value::Null);
        latest.is_object().then_some(latest)
    }

    /// The download itself, in the background: progress to the administrators, then the checksum.
    async fn run_download(self: Arc<Self>, url: String, file: PathBuf, expected: Option<String>) {
        let last_sent = Arc::new(AtomicU64::new(0));
        let progress = {
            let host = self.clone();
            move |bytes: u64| report_progress(&host, bytes, &last_sent)
        };
        let opts = DownloadOpts {
            progress_cb: Some(Box::new(progress)),
            ..DownloadOpts::default()
        };
        let outcome = net_client().download_to_file(&url, &file, opts).await;
        match outcome {
            Ok(done) => {
                let digest = done.sha256;
                if let Some(expected) = expected.as_deref().filter(|e| !e.is_empty()) {
                    if digest != expected {
                        let _ = std::fs::remove_file(&file);
                        let message = format!(
                            "The download doesn't match the checksum in the release notes (got {}…, expected {}…), so it was deleted.",
                            head(&digest),
                            head(expected)
                        );
                        self.fail_download(message);
                        return;
                    }
                }
                let verified = expected.as_deref().is_some_and(|e| !e.is_empty());
                self.patch_download(&[
                    ("status", json!("done")),
                    ("verified", json!(verified)),
                    ("sha256", json!(digest)),
                ]);
                self.broadcast_admin(&json!({"type": "panel_update_progress", "done": true}));
            }
            Err(err) => self.fail_download(download_message(&err)),
        }
    }

    fn fail_download(&self, message: String) {
        self.patch_download(&[("status", json!("failed")), ("error", json!(message))]);
        self.broadcast_admin(&json!({"type": "panel_update_progress", "failed": message}));
    }
}

/// Records the bytes received and tells the administrators every `PROGRESS_EVERY` bytes.
fn report_progress(host: &Arc<UpdatesHost>, bytes: u64, last_sent: &AtomicU64) {
    {
        let mut guard = host.cell(&host.download);
        if let Some(map) = guard.as_mut() {
            map.insert("received".into(), json!(bytes));
        }
    }
    let sent = last_sent.load(Ordering::Relaxed);
    if bytes.saturating_sub(sent) > PROGRESS_EVERY {
        last_sent.store(bytes, Ordering::Relaxed);
        let total = host
            .download_state()
            .get("total")
            .cloned()
            .unwrap_or(Value::Null);
        host.broadcast_admin(
            &json!({"type": "panel_update_progress", "received": bytes, "total": total}),
        );
    }
}

/// The first twelve characters of a checksum, as Node's messages show them.
fn head(text: &str) -> &str {
    text.get(..12).unwrap_or(text)
}

/// The message a failed download gives the user (the same words as Node's `downloadVerified`).
pub(super) fn download_message(err: &NetError) -> String {
    match err {
        NetError::BlockedHost(_) => {
            "The download was redirected somewhere the panel doesn't trust.".to_owned()
        }
        NetError::HttpStatus(status) => format!("The download answered {status}."),
        NetError::TooLarge { .. } => {
            "The download is larger than it should be, so it was stopped.".to_owned()
        }
        other => other.to_string(),
    }
}
