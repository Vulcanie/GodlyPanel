//! How each game takes mods (Node's `data/modTemplates.js`), and the server folders a mod install works in.
//!
//! The ids, accepted file types, sources, directories and notes are the Node table. The game modules' own `mods` blocks
//! (Node's `collectModBlocks`) are not read here: no game module declares one today.

use std::fs;
use std::path::{Path, PathBuf};

use gp_fs::SafePath;

use crate::error::ModError;

/// How a game's mods are placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    /// Files or folders dropped into a directory the game reads.
    Folder,
    /// Steam Workshop items fetched with SteamCMD and listed in modlist.txt.
    Workshop,
    /// Thunderstore packages unpacked into BepInEx's plugins folder, with the framework installed first.
    Thunderstore,
    /// Mod ids written into the start script. Not ported: listing and editing the script is S6 work.
    ScriptIds,
}

impl Adapter {
    /// The name Node uses for the adapter.
    pub fn name(self) -> &'static str {
        match self {
            Adapter::Folder => "folder",
            Adapter::Workshop => "workshop",
            Adapter::Thunderstore => "thunderstore",
            Adapter::ScriptIds => "script-ids",
        }
    }
}

/// Which of the server's folders a mod directory is under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirBase {
    Install,
    Working,
}

/// A Thunderstore package that must be present before any other Thunderstore mod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Framework {
    pub owner: &'static str,
    pub name: &'static str,
}

/// One game's mod support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModTemplate {
    pub id: &'static str,
    pub adapter: Adapter,
    pub label: &'static str,
    pub base: DirBase,
    pub rel: &'static str,
    pub app_id: Option<&'static str>,
    pub accepts: &'static [&'static str],
    pub sources: &'static [&'static str],
    pub note: &'static str,
    pub community: Option<&'static str>,
    pub framework: Option<Framework>,
    pub flag: Option<&'static str>,
}

/// Every game with mod support, by template id.
pub static TEMPLATES: [ModTemplate; 7] = [
    ModTemplate {
        id: "minecraft-modpack",
        adapter: Adapter::Folder,
        label: "Mods",
        base: DirBase::Working,
        rel: "mods",
        app_id: None,
        accepts: &[".jar"],
        sources: &["modrinth", "curseforge", "github", "url"],
        note: "Drop mod .jar files here. They must match the modpack's Minecraft and loader version.",
        community: None,
        framework: None,
        flag: None,
    },
    ModTemplate {
        id: "7days",
        adapter: Adapter::Folder,
        label: "Mods",
        base: DirBase::Working,
        rel: "Mods",
        app_id: None,
        accepts: &["archive"],
        sources: &["github", "url"],
        note: "Each mod is a folder (with a ModInfo.xml) inside the Mods folder. Upload a mod's .zip.",
        community: None,
        framework: None,
        flag: None,
    },
    ModTemplate {
        id: "palworld",
        adapter: Adapter::Folder,
        label: "Mods",
        base: DirBase::Working,
        rel: "Pal/Content/Paks/~mods",
        app_id: None,
        accepts: &[".pak"],
        sources: &["github", "url"],
        note: "Pak mods go in the ~mods folder.",
        community: None,
        framework: None,
        flag: None,
    },
    ModTemplate {
        id: "conan",
        adapter: Adapter::Workshop,
        label: "Mods",
        base: DirBase::Working,
        rel: "ConanSandbox/Mods",
        app_id: Some("440900"),
        accepts: &[".pak"],
        sources: &["workshop", "url"],
        note: "Add a Steam Workshop item by its number, or upload a .pak. The panel keeps modlist.txt for you.",
        community: None,
        framework: None,
        flag: None,
    },
    ModTemplate {
        id: "valheim",
        adapter: Adapter::Thunderstore,
        label: "Mods (BepInEx)",
        base: DirBase::Working,
        rel: "BepInEx/plugins",
        app_id: None,
        accepts: &[".dll", "archive"],
        sources: &["thunderstore", "github", "url"],
        note: "Adds BepInEx if it isn't there, then installs mods from Thunderstore by name (Owner-Name).",
        community: Some("valheim"),
        framework: Some(Framework {
            owner: "denikson",
            name: "BepInExPack_Valheim",
        }),
        flag: None,
    },
    ModTemplate {
        id: "ark-ase",
        adapter: Adapter::ScriptIds,
        label: "Mods",
        base: DirBase::Working,
        rel: "",
        app_id: None,
        accepts: &[],
        sources: &[],
        note: "Steam Workshop mod numbers, in the order they load.",
        community: None,
        framework: None,
        flag: Some("GameModIds"),
    },
    ModTemplate {
        id: "ark-asa",
        adapter: Adapter::ScriptIds,
        label: "Mods",
        base: DirBase::Working,
        rel: "",
        app_id: None,
        accepts: &[],
        sources: &[],
        note: "CurseForge mod numbers, in the order they load.",
        community: None,
        framework: None,
        flag: Some("-mods="),
    },
];

/// The mod support for a template id, when the game has any.
pub fn template(id: &str) -> Option<&'static ModTemplate> {
    TEMPLATES.iter().find(|t| t.id == id)
}

/// A server's mod folder and the places a mod install may touch. Built once per call; everything is an absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerTarget {
    /// The server's name. The mod lock is keyed on it.
    pub name: String,
    pub template: &'static ModTemplate,
    /// The folder the game reads its mods from.
    pub mods_dir: PathBuf,
    /// The server's own folder (the working folder, else the install folder). A framework is installed here.
    pub root: PathBuf,
    /// SteamCMD, for the Workshop adapter. None when it isn't installed.
    pub steamcmd: Option<PathBuf>,
}

impl ServerTarget {
    /// Works out the mod folder for a server. `install_dir` and `working_dir` are the server's own folders; the template
    /// says which one the mod folder sits under. Fails when the folder it needs is not recorded.
    pub fn new(
        name: impl Into<String>,
        template: &'static ModTemplate,
        install_dir: Option<&Path>,
        working_dir: Option<&Path>,
        steamcmd: Option<PathBuf>,
    ) -> Result<Self, ModError> {
        let root = working_dir.or(install_dir).ok_or_else(|| {
            ModError::bad(
                "no_folder",
                "This server has no folder recorded, so mods can't be managed.",
            )
        })?;
        let base = match template.base {
            DirBase::Install => install_dir.ok_or_else(|| {
                ModError::bad(
                    "no_folder",
                    "This server has no folder recorded, so mods can't be managed.",
                )
            })?,
            DirBase::Working => root,
        };
        let mods_dir = SafePath::resolve(base, template.rel)
            .map_err(|e| ModError::new(e.code(), e.status(), e.to_string()))?
            .into_abs();
        Ok(Self {
            name: name.into(),
            template,
            mods_dir,
            root: root.to_path_buf(),
            steamcmd,
        })
    }
}

/// The loader and game version a modpack's `variables.txt` gives. Anything unexpected is left out, so a bad file gives nothing.
pub fn modpack_variables(root: &Path) -> (Option<String>, Option<String>) {
    const MAX_BYTES: u64 = 64 * 1024;
    const LOADERS: [&str; 4] = ["forge", "fabric", "quilt", "neoforge"];
    let file = root.join("variables.txt");
    let Ok(meta) = fs::metadata(&file) else {
        return (None, None);
    };
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return (None, None);
    }
    let Ok(text) = fs::read_to_string(&file) else {
        return (None, None);
    };
    let mut version: Option<String> = None;
    let mut loader: Option<String> = None;
    for line in text.lines() {
        let Some(eq) = line.find('=') else {
            continue;
        };
        let key = line[..eq].trim();
        let value = line[eq + 1..].trim();
        let value = value.strip_prefix(['"', '\'']).unwrap_or(value);
        let value = value.strip_suffix(['"', '\'']).unwrap_or(value);
        if key == "MINECRAFT_VERSION" {
            version = Some(value.to_owned());
        }
        if key == "MODLOADER" {
            loader = Some(value.to_ascii_lowercase());
        }
    }
    let game_version = version.filter(|v| is_minecraft_version(v));
    let loader = loader.filter(|l| LOADERS.contains(&l.as_str()));
    (loader, game_version)
}

/// Starts with a digit, then up to 31 letters, digits, dots, underscores or dashes.
fn is_minecraft_version(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_digit()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
