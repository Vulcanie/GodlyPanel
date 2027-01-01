//! What a new modded Minecraft server gets besides the pack's own files: the ServerPackCreator start scripts the panel
//! ships, `variables.txt` from the uploaded zip's manifest, the mods from CurseForge and the zip's overrides (Node's
//! `minecraft-modpack` template).

use std::fs;
use std::path::{Path, PathBuf};

use gp_core::paths::DataDirs;
use gp_install::creation::{BoxFut, Log, PackExtras};
use serde_json::{Map, Value};

use crate::content_routes::mods::target::curseforge_key;
use crate::panel::jobs::modpack::{parse_manifest, Manifest};

const PACK: &str = "minecraft-modpack";
const SCRIPTS: [&str; 3] = ["start.bat", "start.ps1", "install_java.ps1"];
/// `variables.txt`'s comment header, from the install the template was taken from.
const HEADER: &str = include_str!("variables_header.txt");
const NOT_UPLOADED: &str = "No modpack was uploaded.";
const GONE: &str =
    "That upload is gone: it may have expired or already been used. Upload the zip again.";

pub(super) struct Extras {
    pub(super) dirs: DataDirs,
}

impl Extras {
    /// The unpacked upload the request names. The route has already checked the id's shape.
    fn upload_of(&self, params: &Map<String, Value>) -> Result<PathBuf, String> {
        let id = params
            .get("uploadId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(NOT_UPLOADED)?;
        let dir = self.dirs.data_dir.join("uploads").join(id);
        if !dir.join("extracted").is_dir() {
            return Err(GONE.to_string());
        }
        Ok(dir)
    }
}

impl PackExtras for Extras {
    fn check(&self, pack_id: &str, params: &Map<String, Value>) -> Result<(), String> {
        if pack_id != PACK {
            return Ok(());
        }
        let upload = self.upload_of(params)?;
        // Read again from the saved zip, never from what the form echoes back.
        let manifest = parse_manifest(&upload.join("extracted"))?;
        loader_name(&manifest.family)?;
        // The launch is `start.ps1` here and the loader's `run.sh` elsewhere, which only that script's first run makes.
        if !cfg!(windows) {
            return Err(
                "Making a modded Minecraft server from a zip only works on Windows for now.".into(),
            );
        }
        Ok(())
    }

    fn finish(
        &self,
        pack_id: String,
        params: Map<String, Value>,
        install_dir: PathBuf,
        log: Log,
    ) -> BoxFut<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            if pack_id != PACK {
                return Ok(Vec::new());
            }
            let upload = self.upload_of(&params)?;
            let extracted = upload.join("extracted");
            let manifest = parse_manifest(&extracted)?;
            copy_scripts(&install_dir)?;
            let memory = params
                .get("maxMemoryGB")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
                .filter(|gb| (1..=256).contains(gb))
                .unwrap_or(6);
            fs::write(
                install_dir.join("variables.txt"),
                variables(&manifest, memory)?,
            )
            .map_err(|e| format!("variables.txt could not be written: {e}"))?;

            let mut ctx = gp_mods::Ctx::from_env();
            ctx.curseforge_api_key = curseforge_key(&self.dirs);
            log(&format!(
                "Downloading {} mod(s) from CurseForge...",
                manifest.files.len()
            ));
            let report = gp_mods::modpack::download_modpack(
                &ctx,
                &manifest.files,
                &install_dir.join("mods"),
                log.as_ref(),
            )
            .await
            .map_err(|e| e.message().to_string())?;
            log(&format!("Downloaded {} mod(s).", report.downloaded.len()));
            if !report.client_only.is_empty() {
                log(&format!(
                    "Left out {} client-only mod(s): {}",
                    report.client_only.len(),
                    report.client_only.join(", ")
                ));
            }

            let overrides = extracted.join(&manifest.overrides);
            if overrides.is_dir() {
                log("Copying the modpack's overrides...");
                let to = install_dir.clone();
                tokio::task::spawn_blocking(move || copy_tree(&overrides, &to))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| format!("The modpack's overrides could not be copied: {e}"))?;
            }
            let _ = fs::remove_dir_all(&upload);

            Ok(report
                .failed
                .iter()
                .map(|(project, why)| {
                    let line = format!(
                        "CurseForge project {project} is missing: {why} Add that mod by hand."
                    );
                    log(&format!("WARNING: {line}"));
                    line
                })
                .collect())
        })
    }
}

/// The settings `start.ps1` reads. No GC flags: which are safe depends on the Java version.
fn variables(manifest: &Manifest, memory: u64) -> Result<String, String> {
    let mc = manifest
        .mc_version
        .as_str()
        .filter(|v| is_version(v))
        .ok_or("The modpack's manifest names no Minecraft version.")?;
    if !is_version(&manifest.loader_version) {
        return Err("The modpack's manifest names a modloader version the panel won't use.".into());
    }
    let lines = [
        HEADER.to_string(),
        format!("MINECRAFT_VERSION={mc}"),
        format!("MODLOADER={}", loader_name(&manifest.family)?),
        format!("MODLOADER_VERSION={}", manifest.loader_version),
        "LEGACYFABRIC_INSTALLER_VERSION=1.1.1".into(),
        "FABRIC_INSTALLER_VERSION=1.1.2".into(),
        "QUILT_INSTALLER_VERSION=0.15.1".into(),
        "RECOMMENDED_JAVA_VERSION=25".into(),
        "WAIT_FOR_USER_INPUT=false".into(),
        "JAVA=\"java\"".into(),
        format!("JAVA_ARGS=\"-Xmx{memory}G -Xms{}G\"", (memory / 2).max(2)),
        "ADDITIONAL_ARGS=\"-Dlog4j2.formatMsgNoLookups=true\"".into(),
        "SSJ_FORGE_ARGS=\"-Djava.security.manager=allow\"".into(),
        "RESTART=false".into(),
        "SKIP_JAVA_CHECK=false".into(),
        "JDK_VENDOR=temurin".into(),
        "JABBA_INSTALL_URL_SH=https://github.com/Jabba-Team/jabba/raw/main/install.sh".into(),
        "JABBA_INSTALL_URL_PS=https://github.com/Jabba-Team/jabba/raw/main/install.ps1".into(),
        "JABBA_INSTALL_VERSION=0.14.0".into(),
        "SERVERSTARTERJAR_FORCE_FETCH=true".into(),
        "SERVERSTARTERJAR_VERSION=latest".into(),
        "USE_SSJ=true".into(),
        "CLEANUP=\"libraries,run.sh,run.bat,*installer.jar,*installer.jar.log,server.jar,.mixin.out,ldlib,local,fabric-server-launcher.jar,fabric-server-launch.jar,.fabric-installer,fabric-installer.jar,legacyfabric-installer.jar,.fabric versions\"".into(),
        String::new(),
    ];
    Ok(lines.join("\r\n"))
}

/// A version number as it may go into `variables.txt`: the script reads that file's values into its command line.
fn is_version(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

/// The loader as `variables.txt` spells it.
fn loader_name(family: &str) -> Result<&'static str, String> {
    match family {
        "neoforge" => Ok("NeoForge"),
        "forge" => Ok("Forge"),
        "fabric" => Ok("Fabric"),
        other => Err(format!(
            "Unsupported modloader \"{other}\" — only NeoForge, Forge, and Fabric modpacks are supported."
        )),
    }
}

/// The scripts the panel ships, from its resource folder (`GHP_RESOURCE_ROOT`, else `resources`).
fn copy_scripts(to: &Path) -> Result<(), String> {
    let from = std::env::var_os("GHP_RESOURCE_ROOT")
        .map_or_else(|| PathBuf::from("resources"), PathBuf::from)
        .join("templates")
        .join("neoforge");
    for name in SCRIPTS {
        fs::copy(from.join(name), to.join(name))
            .map_err(|e| format!("The panel's {name} could not be copied: {e}"))?;
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}
