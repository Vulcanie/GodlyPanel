//! The mods of a CurseForge modpack export (its manifest's `files`), fetched for a new server. A mod that can't be had is
//! reported and the rest still come; client-only mods are left out.

use std::path::Path;

use futures_util::stream::{self, StreamExt};
use serde_json::Value;

use crate::context::Ctx;
use crate::error::ModError;
use crate::net::{self, api_client, api_json, download_client, Expect, Failure};
use crate::sources::curseforge::HOSTS;

const AT_ONCE: usize = 5;
const FAILED: Failure = Failure {
    code: "curseforge_failed",
    label: "CurseForge",
    auth: true,
};

/// What became of each file the manifest lists.
#[derive(Debug, Default)]
pub struct ModpackReport {
    pub downloaded: Vec<String>,
    pub client_only: Vec<String>,
    /// The project id and why, for each mod that is missing.
    pub failed: Vec<(u64, String)>,
}

enum One {
    Downloaded(String),
    ClientOnly(String),
    Failed(u64, String),
}

/// Downloads `files` (project id, file id) into `mods_dir`. Fails as a whole only when nothing can be asked at all: no
/// key, or CurseForge refusing it.
pub async fn download_modpack(
    ctx: &Ctx,
    files: &[(u64, u64)],
    mods_dir: &Path,
    log: &(dyn Fn(&str) + Send + Sync),
) -> Result<ModpackReport, ModError> {
    let mut report = ModpackReport::default();
    if files.is_empty() {
        return Ok(report);
    }
    let Some(key) = ctx.cf_key() else {
        return Err(ModError::bad(
            "needs_api_key",
            "No CurseForge API key set. Add one in Settings (free, from console.curseforge.com) to install modpacks.",
        ));
    };
    std::fs::create_dir_all(mods_dir)
        .map_err(|_| ModError::new("io", 500, "The mods folder could not be made."))?;
    let total = files.len();
    let mut results = stream::iter(files.iter().copied())
        .map(|(project, file)| one(ctx, key, project, file, mods_dir))
        .buffer_unordered(AT_ONCE);
    let mut done = 0;
    while let Some(result) = results.next().await {
        match result? {
            One::Downloaded(name) => report.downloaded.push(name),
            One::ClientOnly(name) => report.client_only.push(name),
            One::Failed(project, why) => report.failed.push((project, why)),
        }
        done += 1;
        log(&format!("Mods: {done}/{total}"));
    }
    Ok(report)
}

async fn one(
    ctx: &Ctx,
    key: &str,
    project: u64,
    file: u64,
    mods_dir: &Path,
) -> Result<One, ModError> {
    let base = &ctx.endpoints.curseforge;
    let client = api_client(ctx, base)?;
    let url = format!("{base}/mods/{project}/files/{file}");
    let answer = api_json(
        &client,
        &url,
        &[("x-api-key", key)],
        "CurseForge did not return this file.",
        FAILED,
    )
    .await;
    let data = match answer {
        Ok(value) => value.get("data").cloned().unwrap_or(Value::Null),
        Err(err) if err.code() == "needs_api_key" => return Err(err),
        Err(err) => return Ok(One::Failed(project, err.message().to_string())),
    };
    let Some(name) = data
        .get("fileName")
        .and_then(Value::as_str)
        .filter(|n| is_plain_name(n))
    else {
        return Ok(One::Failed(
            project,
            "CurseForge gave this file no name the panel will use.".to_string(),
        ));
    };
    let tagged = |tag: &str| {
        data.get("gameVersions")
            .and_then(Value::as_array)
            .is_some_and(|v| v.iter().any(|t| t.as_str() == Some(tag)))
    };
    // A file tagged for neither side is kept: better an unneeded mod than a missing one.
    if tagged("Client") && !tagged("Server") {
        return Ok(One::ClientOnly(name.to_string()));
    }
    let Some(address) = data
        .get("downloadUrl")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    else {
        return Ok(One::Failed(
            project,
            "its author doesn't allow downloads from outside CurseForge.".to_string(),
        ));
    };
    let sha1 = data
        .get("hashes")
        .and_then(Value::as_array)
        .and_then(|h| {
            h.iter()
                .find(|h| h.get("algo").and_then(Value::as_u64) == Some(1))
        })
        .and_then(|h| h.get("value"))
        .and_then(Value::as_str);
    let hosts: Vec<String> = HOSTS.iter().map(|h| (*h).to_string()).collect();
    let expect = Expect {
        sha256: None,
        sha1,
        sha512: None,
        size: data.get("fileLength").and_then(Value::as_u64),
        max_bytes: ctx.max_download_bytes.unwrap_or(net::DEFAULT_MAX_DOWNLOAD),
        source: "CurseForge listing",
    };
    let downloads = download_client(ctx, &hosts);
    Ok(
        match net::download(&downloads, address, &mods_dir.join(name), expect).await {
            Ok(_) => One::Downloaded(name.to_string()),
            Err(err) => One::Failed(project, err.message().to_string()),
        },
    )
}

/// One file name, never a path.
fn is_plain_name(name: &str) -> bool {
    (1..=200).contains(&name.len())
        && name != "."
        && name != ".."
        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
}
