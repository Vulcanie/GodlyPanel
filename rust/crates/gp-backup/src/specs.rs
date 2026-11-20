//! What a server's backup holds: the built-in list per game, the pack's `[[backup]]` blocks, or the folders the owner chose.
//! Port of `backupSpecsFor`, `validateBackupPaths`, `baseFor`, `expandEnv`, `protectedReason` and the pack conversion
//! (`backupFromPack`). Paths are matched the way Windows matches them: case-insensitively.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::ports::{FromProperty, PackBackup, ServerView};
use crate::settings::{CustomPath, ServerBackupOptions};
use crate::types::BackupError;

/// The environment the paths are read against: variables for `%NAME%`, the profile folder, the Windows system places,
/// the temp folder and the panel's data folder (the last two are never backed up or deleted, see [`protected_reason`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub vars: Vec<(String, String)>,
    pub home: Option<PathBuf>,
    pub system_places: Vec<PathBuf>,
    pub temp_dir: PathBuf,
    pub data_dir: Option<PathBuf>,
}

impl Env {
    /// The current process: its variables, `USERPROFILE` as the home folder, and the system places from the usual variables.
    pub fn from_process(data_dir: Option<PathBuf>) -> Self {
        let vars: Vec<(String, String)> = std::env::vars().collect();
        let lookup = |name: &str| {
            vars.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| PathBuf::from(value))
        };
        let system_places = [
            "SystemRoot",
            "windir",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ]
        .iter()
        .filter_map(|name| lookup(name))
        .collect();
        Self {
            home: lookup("USERPROFILE"),
            system_places,
            temp_dir: std::env::temp_dir(),
            data_dir,
            vars,
        }
    }

    /// The value of a variable, matched without case (Windows variables are not case-sensitive).
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Where a folder's rule is measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    /// The server's working folder, else its install folder.
    Working,
    /// The server's install folder.
    Install,
    /// A full path with `%NAME%` variables.
    Abs,
}

/// One rule of a backup list. Each variant is one kind of `base` in the Node template list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    Path {
        base: Base,
        rel: String,
        label: String,
        exclude: Vec<String>,
    },
    /// The folder the start script names with a flag (`-savedir`), else a shared fallback.
    FlagValue {
        flag: String,
        join: Option<String>,
        fallback: String,
        label: String,
        exclude: Vec<String>,
    },
    /// A folder named by a `?Name=value` launch option (ARK).
    OptionValue {
        option: String,
        rel: String,
        fallback_rel: String,
        label: String,
        exclude: Vec<String>,
    },
    /// A folder named by a setting in one of the game's own files (Minecraft's `level-name`).
    PropertyValue {
        file: String,
        key: String,
        default: String,
        suffix: Option<String>,
        label: String,
        exclude: Vec<String>,
    },
}

/// One folder or file that a backup holds (`Spec` in Node).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub path: PathBuf,
    pub label: String,
    pub exclude: Vec<String>,
    pub exists: bool,
    pub is_directory: bool,
    /// The last name of the path: the top-level name inside the archive.
    pub leaf: String,
    /// A folder every such server on the PC shares (not restored without an explicit go-ahead).
    pub shared: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Custom,
    Default,
    None,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Custom => "custom",
            Source::Default => "default",
            Source::None => "none",
        }
    }
}

/// The specs of a server, and where they came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Specs {
    pub source: Source,
    pub specs: Vec<Spec>,
}

// ---- built-in lists (data/backupTemplates.js) -------------------------------

const LOGS: &[&str] = &["Logs", "Crashes"];
/// Distant Horizons' far-terrain database: not part of the world. The leading `*` matters for nested folders.
const DISTANT_HORIZONS: &str = "*DistantHorizons*";

fn w(rel: &str, label: &str) -> Rule {
    wx(rel, label, &[])
}

fn wx(rel: &str, label: &str, exclude: &[&str]) -> Rule {
    Rule::Path {
        base: Base::Working,
        rel: rel.into(),
        label: label.into(),
        exclude: strings(exclude),
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// The built-in list for a template type, or `None` when the game has none.
pub fn builtin(template_type: &str) -> Option<Vec<Rule>> {
    let rules = match template_type {
        "conan" => vec![wx("ConanSandbox/Saved", "Saved games and settings", LOGS)],
        "ark-asa" => vec![
            Rule::OptionValue {
                option: "AltSaveDirectoryName".into(),
                rel: "ShooterGame/Saved".into(),
                fallback_rel: "ShooterGame/Saved/SavedArks".into(),
                label: "This map's saved world".into(),
                exclude: vec![],
            },
            w("ShooterGame/Saved/Config/WindowsServer", "Server settings"),
            w("GodlyPanelConfigs", "Each map's own settings"),
            w("ClusterStorage", "Cluster transfers"),
        ],
        "ark-ase" => vec![wx("../../Saved", "Saved worlds and settings", LOGS)],
        "valheim" => vec![Rule::FlagValue {
            flag: "-savedir".into(),
            join: None,
            fallback: "%USERPROFILE%/AppData/LocalLow/IronGate/Valheim".into(),
            label: "Worlds and player data".into(),
            exclude: vec![],
        }],
        "enshrouded" => vec![
            w("savegame", "Saved world"),
            w("enshrouded_server.json", "Server settings"),
        ],
        "dragonwilds" => vec![wx("RSDragonwilds/Saved", "Saved worlds and settings", LOGS)],
        "windrose" => vec![
            wx("R5/Saved", "Saved worlds", LOGS),
            w("R5/ServerDescription.json", "Server settings"),
        ],
        "subsistence" => vec![
            w("UDKGame/SaveData", "Saved world and players"),
            w("../../UDKGame/SaveData", "Saved world and players"),
            w("UDKGame/Config", "Server settings"),
            w("../../UDKGame/Config", "Server settings"),
        ],
        "rust" => vec![w("server", "World, settings and player data")],
        "satisfactory" => vec![
            w("FactoryGame/Saved/SaveGames", "Saved factories"),
            w("FactoryGame/Saved/Config/WindowsServer", "Server settings"),
        ],
        "sotf" => vec![wx("userdata", "World and settings", &["Logs"])],
        "corekeeper" => vec![w("data", "Worlds")],
        "vrising" => vec![w("save-data", "World and settings")],
        "zomboid" => vec![
            w("zomboid/Saves", "World"),
            w("zomboid/Server", "Server settings"),
            w("zomboid/db", "Player accounts"),
        ],
        "7days" => vec![
            Rule::FlagValue {
                flag: "-UserDataFolder=".into(),
                join: Some("Saves".into()),
                fallback: "%APPDATA%/7DaysToDie/Saves".into(),
                label: "Saved worlds".into(),
                exclude: vec![],
            },
            Rule::FlagValue {
                flag: "-UserDataFolder=".into(),
                join: Some("GeneratedWorlds".into()),
                fallback: "%APPDATA%/7DaysToDie/GeneratedWorlds".into(),
                label: "Generated maps".into(),
                exclude: vec![],
            },
            w("serverconfig.xml", "Server settings"),
        ],
        "palworld" => vec![wx("Pal/Saved", "Saved worlds and settings", LOGS)],
        "minecraft-modpack" => {
            let world = |suffix: Option<&str>, label: &str| Rule::PropertyValue {
                file: "server.properties".into(),
                key: "level-name".into(),
                default: "world".into(),
                suffix: suffix.map(str::to_string),
                label: label.into(),
                exclude: strings(&["session.lock", DISTANT_HORIZONS]),
            };
            vec![
                world(None, "World"),
                world(Some("_nether"), "Nether"),
                world(Some("_the_end"), "The End"),
                w("config", "Mod settings"),
                w("defaultconfigs", "Default mod settings"),
                w("server.properties", "Server settings"),
                w("ops.json", "Operators"),
                w("whitelist.json", "Whitelist"),
                w("banned-players.json", "Bans"),
                w("banned-ips.json", "IP bans"),
            ]
        }
        _ => return None,
    };
    Some(rules)
}

/// The rules a pack's `[[backup]]` blocks give (`backupFromPack`), or `None` when it has none.
pub fn rules_from_pack(pack: &PackBackup) -> Option<Vec<Rule>> {
    let layout = &pack.layout_root;
    let under = |rel: &str| {
        if layout.is_empty() {
            rel.to_string()
        } else {
            format!("{layout}/{rel}")
        }
    };
    let rules: Vec<Rule> = pack
        .blocks
        .iter()
        .map(|block| match &block.from_property {
            Some(FromProperty {
                file,
                key,
                default,
                suffix,
            }) => Rule::PropertyValue {
                file: under(file),
                key: key.clone(),
                default: default.clone(),
                suffix: suffix.clone(),
                label: block.label.clone(),
                exclude: block.exclude.clone(),
            },
            None => Rule::Path {
                base: Base::Install,
                rel: under(block.path.as_deref().unwrap_or("")),
                label: block.label.clone(),
                exclude: block.exclude.clone(),
            },
        })
        .collect();
    (!rules.is_empty()).then_some(rules)
}

/// The rules a server uses: the built-in list for its template type (the games that were code before packs, whose
/// lists follow launch flags and profile folders a pack cannot say), else its pack's blocks when they give any.
pub fn rules_for(server: &ServerView) -> Option<Vec<Rule>> {
    server
        .template_type
        .as_deref()
        .and_then(builtin)
        .or_else(|| server.pack_backup.as_ref().and_then(rules_from_pack))
}

// ---- paths -------------------------------------------------------------------

/// Whether a path text is absolute as Windows reads it: a drive, a UNC share, or a root.
pub fn looks_absolute(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.starts_with('\\')
        || text.starts_with('/')
        || (bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

/// Resolves `.` and `..` lexically (as `path.resolve` does), without touching the disk.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            Component::Normal(name) => out.push(name),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
        }
    }
    out
}

/// `path.resolve(root, rel)`: `rel` joined under `root`, or itself when it is absolute.
pub fn resolve_under(root: &Path, rel: &str) -> PathBuf {
    let joined = if looks_absolute(rel) {
        PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    normalize(&joined)
}

/// Replaces each `%NAME%` with its value. A name that is not set is left as it is, as `expandEnv` does.
pub fn expand_env(text: &str, env: &Env) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                out.push_str(&rest[..start]);
                let name = &after[..end];
                match env.var(name) {
                    Some(value) => out.push_str(value),
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str(&rest[..=start]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A setting used as a folder name must be one plain folder name, never a path out of the server's folder.
pub fn plain_folder_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
}

// ---- launch line and property parsers (util/launchOptions.js) -----------------

/// The value of a `-flag value` or `-flag=value` (or `"-flag=value"`) in a launch script, or `None`.
pub fn flag_value(text: &str, flag: &str) -> Option<String> {
    let name = flag.trim_end_matches('=').to_ascii_lowercase();
    let lower = text.to_ascii_lowercase();

    // "-name=value" as one quoted word: the value runs to the next quote.
    let quoted = format!("\"{name}=");
    let mut from = 0;
    while let Some(found) = lower[from..].find(&quoted) {
        let start = from + found + quoted.len();
        if let Some(end) = text[start..].find('"') {
            return Some(text[start..start + end].to_string());
        }
        from = start;
    }

    // Preceded by the start or a space, followed by "=" or spaces, then a quoted or plain value.
    let mut from = 0;
    while let Some(found) = lower[from..].find(&name) {
        let at = from + found;
        from = at + name.len();
        let before_ok = at == 0 || lower[..at].ends_with(char::is_whitespace);
        if !before_ok {
            continue;
        }
        let after = &text[at + name.len()..];
        let value_text = if let Some(rest) = after.strip_prefix('=') {
            rest
        } else {
            let trimmed = after.trim_start();
            if trimmed.len() == after.len() {
                continue;
            }
            trimmed
        };
        if let Some(quoted_rest) = value_text.strip_prefix('"') {
            if let Some(end) = quoted_rest.find('"') {
                return Some(quoted_rest[..end].to_string());
            }
        }
        let token: String = value_text
            .chars()
            .take_while(|c| !c.is_whitespace())
            .collect();
        if !token.is_empty() {
            return Some(token);
        }
    }
    None
}

/// The value of a `?Name=value` or `&Name=value` option in a launch line, or `None`.
pub fn option_value(text: &str, name: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let key = name.to_ascii_lowercase();
    for marker in ['?', '&'] {
        let needle = format!("{marker}{key}=");
        let mut from = 0;
        while let Some(found) = lower[from..].find(&needle) {
            let start = from + found + needle.len();
            let value: String = text[start..]
                .chars()
                .take_while(|c| !matches!(c, '?' | '&' | '"') && !c.is_whitespace())
                .collect();
            if !value.is_empty() {
                return Some(value);
            }
            from = start;
        }
    }
    None
}

/// The value of `key=value` in a `.properties` file's text, or `None`.
pub fn property_value(text: &str, key: &str) -> Option<String> {
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line).trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        if let Some(at) = line.find('=') {
            if at > 0 && line[..at].trim() == key {
                return Some(line[at + 1..].trim().to_string());
            }
        }
    }
    None
}

// ---- custom folders (validateBackupPaths) -------------------------------------

/// One folder as the request gave it: `path` is `None` when it was not text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathInput {
    pub path: Option<String>,
    pub label: Option<String>,
}

/// A checked folder, with its full path and a label of at most 60 characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanPath {
    pub path: String,
    pub label: Option<String>,
}

fn norm_key(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn inside(child: &str, parent: &str) -> bool {
    child == parent || child.starts_with(&format!("{parent}\\"))
}

/// Why a folder can't be backed up or restored over: the top of a drive, a Windows system place, or a place that holds
/// or is a profile folder or the panel's own data. `None` when it is fine.
pub fn protected_reason(full: &str, env: &Env) -> Option<&'static str> {
    let dir = norm_key(full);
    let drive_root = dir.len() == 2 && dir.ends_with(':');
    if drive_root {
        return Some("That is the top of a drive.");
    }
    if env
        .system_places
        .iter()
        .map(|p| norm_key(&p.to_string_lossy()))
        .any(|place| inside(&dir, &place) || inside(&place, &dir))
    {
        return Some("That is in a Windows system location.");
    }
    let mut places: Vec<String> = Vec::new();
    if let Some(home) = &env.home {
        let home = home.to_string_lossy().into_owned();
        for folder in [
            "",
            "Desktop",
            "Documents",
            "Downloads",
            "AppData",
            "Pictures",
            "Videos",
            "Music",
        ] {
            places.push(if folder.is_empty() {
                norm_key(&home)
            } else {
                norm_key(&format!("{home}\\{folder}"))
            });
        }
    }
    places.push(norm_key(&env.temp_dir.to_string_lossy()));
    if let Some(data) = &env.data_dir {
        places.push(norm_key(&data.to_string_lossy()));
        if let Some(parent) = data.parent() {
            places.push(norm_key(&parent.to_string_lossy()));
        }
    }
    let protected = places
        .iter()
        .filter(|place| !place.is_empty())
        .any(|place| dir == *place || inside(place, &dir));
    protected.then_some(
        "That is, or contains, a protected location (your profile folders or the panel's own data).",
    )
}

/// Checks a custom folder list (`validateBackupPaths`): at most 30 entries, each an absolute path that is not a protected
/// place, with unique last names (case-insensitive). The label is trimmed and kept to 60 characters.
pub fn validate_backup_paths(list: &[PathInput], env: &Env) -> Result<Vec<CleanPath>, BackupError> {
    if list.len() > 30 {
        return Err(BackupError::bad(
            "bad_paths",
            "That's a lot of folders. Keep it to 30 or fewer.",
        ));
    }
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut clean = Vec::new();
    for item in list {
        let raw = match &item.path {
            Some(text) if !text.trim().is_empty() => text,
            _ => {
                return Err(BackupError::bad(
                    "bad_paths",
                    "Each backup folder needs a path. Remove any blank entry.",
                ))
            }
        };
        let expanded = expand_env(raw.trim(), env);
        if !looks_absolute(&expanded) {
            return Err(BackupError::bad(
                "bad_paths",
                format!("\"{raw}\" isn't a full path (like D:\\Servers\\World)."),
            ));
        }
        let full = normalize(Path::new(&expanded))
            .to_string_lossy()
            .into_owned();
        if let Some(reason) = protected_reason(&full, env) {
            return Err(BackupError::bad(
                "bad_paths",
                format!("\"{raw}\" can't be a backup folder. {reason}"),
            ));
        }
        let leaf = Path::new(&full)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let key = leaf.to_lowercase();
        if let Some(previous) = seen.get(&key) {
            return Err(BackupError::bad(
                "bad_paths",
                format!(
                    "Two of these are both called \"{leaf}\" ({previous} and {full}). Each needs a different last folder name."
                ),
            ));
        }
        seen.insert(key, full.clone());
        let label: String = item
            .label
            .as_deref()
            .unwrap_or("")
            .trim()
            .chars()
            .take(60)
            .collect();
        clean.push(CleanPath {
            path: full,
            label: (!label.is_empty()).then_some(label),
        });
    }
    Ok(clean)
}

// ---- the specs of a server (backupSpecsFor) ---------------------------------

struct Raw {
    path: PathBuf,
    label: String,
    exclude: Vec<String>,
    shared: bool,
}

fn base_dir(server: &ServerView, base: Base) -> Option<PathBuf> {
    let non_empty = |p: &Option<PathBuf>| p.as_ref().filter(|p| !p.as_os_str().is_empty()).cloned();
    match base {
        Base::Working => non_empty(&server.working_dir).or_else(|| non_empty(&server.install_dir)),
        Base::Install => non_empty(&server.install_dir),
        Base::Abs => None,
    }
}

/// The text of a server's start script, or empty when it can't be read.
fn script_text(server: &ServerView) -> String {
    server
        .start_script
        .as_ref()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default()
}

fn working_or_empty(server: &ServerView) -> PathBuf {
    base_dir(server, Base::Working).unwrap_or_default()
}

fn raws_from_rules(server: &ServerView, rules: &[Rule], env: &Env) -> Vec<Raw> {
    let script = script_text(server);
    let mut out = Vec::new();
    for rule in rules {
        match rule {
            Rule::Path {
                base,
                rel,
                label,
                exclude,
            } => {
                let path = match base {
                    Base::Abs => normalize(Path::new(&expand_env(rel, env))),
                    other => match base_dir(server, *other) {
                        Some(root) => resolve_under(&root, rel),
                        None => continue,
                    },
                };
                out.push(Raw {
                    path,
                    label: label.clone(),
                    exclude: exclude.clone(),
                    shared: false,
                });
            }
            Rule::FlagValue {
                flag,
                join,
                fallback,
                label,
                exclude,
            } => {
                let working = working_or_empty(server);
                let working_text = working.to_string_lossy().into_owned();
                match flag_value(&script, flag).filter(|v| !v.is_empty()) {
                    Some(value) => {
                        let replaced = value.replace("%~dp0", &format!("{working_text}\\"));
                        let dir = resolve_under(&working, &replaced);
                        let path = match join.as_deref().filter(|j| !j.is_empty()) {
                            Some(join) => dir.join(join),
                            None => dir,
                        };
                        out.push(Raw {
                            path,
                            label: label.clone(),
                            exclude: exclude.clone(),
                            shared: false,
                        });
                    }
                    None => out.push(Raw {
                        path: normalize(Path::new(&expand_env(fallback, env))),
                        label: label.clone(),
                        exclude: exclude.clone(),
                        shared: true,
                    }),
                }
            }
            Rule::OptionValue {
                option,
                rel,
                fallback_rel,
                label,
                exclude,
            } => {
                let working = working_or_empty(server);
                let target = match option_value(&script, option) {
                    Some(value) => PathBuf::from(rel)
                        .join(value)
                        .to_string_lossy()
                        .into_owned(),
                    None => fallback_rel.clone(),
                };
                out.push(Raw {
                    path: resolve_under(&working, &target),
                    label: label.clone(),
                    exclude: exclude.clone(),
                    shared: false,
                });
            }
            Rule::PropertyValue {
                file,
                key,
                default,
                suffix,
                label,
                exclude,
            } => {
                let working = working_or_empty(server);
                let text = fs::read_to_string(working.join(file)).unwrap_or_default();
                let name = match property_value(&text, key) {
                    Some(value) if plain_folder_name(&value) => value,
                    _ => default.clone(),
                };
                let name = format!("{name}{}", suffix.as_deref().unwrap_or(""));
                out.push(Raw {
                    path: resolve_under(&working, &name),
                    label: label.clone(),
                    exclude: exclude.clone(),
                    shared: false,
                });
            }
        }
    }
    out
}

fn basename(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The folders a server backs up: the owner's list when it has one, else the built-in or pack list for its game, else
/// none. Each spec says whether it exists now and what its last name is.
pub fn specs_for(server: &ServerView, options: &ServerBackupOptions, env: &Env) -> Specs {
    let (source, raws) = match &options.paths {
        Some(list) => (
            Source::Custom,
            list.iter()
                .map(|p: &CustomPath| {
                    let path = PathBuf::from(&p.path);
                    let label = p
                        .label
                        .clone()
                        .filter(|l| !l.is_empty())
                        .unwrap_or_else(|| basename(&path));
                    Raw {
                        path,
                        label,
                        exclude: p.exclude.clone(),
                        shared: false,
                    }
                })
                .collect(),
        ),
        None => match rules_for(server) {
            Some(rules) if !rules.is_empty() => {
                (Source::Default, raws_from_rules(server, &rules, env))
            }
            _ => (Source::None, Vec::new()),
        },
    };
    let specs = raws
        .into_iter()
        .map(|raw| {
            let meta = fs::metadata(&raw.path).ok();
            Spec {
                leaf: basename(&raw.path),
                exists: meta.is_some(),
                is_directory: meta.as_ref().is_some_and(fs::Metadata::is_dir),
                path: raw.path,
                label: raw.label,
                exclude: raw.exclude,
                shared: raw.shared,
            }
        })
        .collect();
    Specs { source, specs }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn env() -> Env {
        Env {
            vars: vec![
                ("USERPROFILE".into(), r"C:\Users\pat".into()),
                ("SystemRoot".into(), r"C:\Windows".into()),
                ("APPDATA".into(), r"C:\Users\pat\AppData\Roaming".into()),
            ],
            home: Some(PathBuf::from(r"C:\Users\pat")),
            system_places: vec![PathBuf::from(r"C:\Windows")],
            temp_dir: PathBuf::from(r"C:\Users\pat\AppData\Local\Temp"),
            data_dir: Some(PathBuf::from(r"D:\GodlyPanel\data")),
        }
    }

    #[test]
    fn flag_value_forms() {
        assert_eq!(
            flag_value(r#"Server.exe -savedir "D:\Saves""#, "-savedir").as_deref(),
            Some(r"D:\Saves")
        );
        assert_eq!(
            flag_value("Game.exe -UserDataFolder=C:\\Data -x", "-UserDataFolder=").as_deref(),
            Some(r"C:\Data")
        );
        assert_eq!(
            flag_value(r#"Game.exe "-savedir=D:\a b""#, "-savedir").as_deref(),
            Some(r"D:\a b")
        );
        assert_eq!(flag_value("Game.exe -savedirx D", "-savedir"), None);
        assert_eq!(flag_value("Game.exe -savedir", "-savedir"), None);
        assert_eq!(
            flag_value("Game.exe -SaveDir D:\\x", "-savedir").as_deref(),
            Some("D:\\x")
        );
    }

    #[test]
    fn option_value_forms() {
        let line = "ArkAscendedServer.exe Map?listen?AltSaveDirectoryName=RagnarokSave?Port=7777";
        assert_eq!(
            option_value(line, "AltSaveDirectoryName").as_deref(),
            Some("RagnarokSave")
        );
        assert_eq!(
            option_value(
                "Map?Listen&AltSaveDirectoryName=Last",
                "AltSaveDirectoryName"
            )
            .as_deref(),
            Some("Last")
        );
        assert_eq!(
            option_value("Map?AltSaveDirectoryNameX=Bad", "AltSaveDirectoryName"),
            None
        );
        assert_eq!(
            option_value("Map?AltSaveDirectoryName=", "AltSaveDirectoryName"),
            None
        );
    }

    #[test]
    fn property_value_forms() {
        let text = "#level-name=ignored\r\n level-name = my=world \r\n";
        assert_eq!(
            property_value(text, "level-name").as_deref(),
            Some("my=world")
        );
        assert_eq!(property_value("!level-name=x", "level-name"), None);
        assert_eq!(property_value("", "level-name"), None);
    }

    #[test]
    fn expand_env_rules() {
        let env = env();
        assert_eq!(
            expand_env("%USERPROFILE%\\AppData", &env),
            r"C:\Users\pat\AppData"
        );
        assert_eq!(expand_env("%userprofile%\\x", &env), r"C:\Users\pat\x");
        assert_eq!(expand_env("%NOPE%\\x", &env), "%NOPE%\\x");
        assert_eq!(expand_env("100%", &env), "100%");
        assert_eq!(expand_env("%%USERPROFILE%", &env), "%C:\\Users\\pat");
    }

    #[test]
    fn plain_names() {
        assert!(plain_folder_name("world"));
        assert!(!plain_folder_name(".."));
        assert!(!plain_folder_name("a\\b"));
        assert!(!plain_folder_name(""));
    }

    #[test]
    fn resolve_paths() {
        assert_eq!(
            resolve_under(Path::new(r"D:\srv\bin"), "../../Saved"),
            PathBuf::from(r"D:\Saved")
        );
        assert_eq!(
            resolve_under(Path::new(r"D:\srv"), r"E:\abs\x"),
            PathBuf::from(r"E:\abs\x")
        );
        assert_eq!(
            normalize(Path::new(r"C:\a\..\..\b")),
            PathBuf::from(r"C:\b")
        );
    }

    #[test]
    fn protected_places() {
        let env = env();
        assert_eq!(
            protected_reason(r"C:\", &env),
            Some("That is the top of a drive.")
        );
        assert!(protected_reason(r"C:\Windows\System32", &env)
            .unwrap_or("")
            .contains("system location"));
        assert!(protected_reason(r"C:\Users\pat", &env)
            .unwrap_or("")
            .contains("protected"));
        assert!(protected_reason(r"C:\Users\pat\Desktop\Servers\One", &env).is_none());
        assert!(protected_reason(r"C:\Users\pat\AppData\Roaming\Other", &env).is_none());
        assert!(protected_reason(r"D:\GodlyPanel", &env)
            .unwrap_or("")
            .contains("protected"));
        // A folder inside the panel's data is fine (its backups live there); a folder that holds it is not.
        assert!(protected_reason(r"D:\GodlyPanel\data\backups", &env).is_none());
        assert!(protected_reason(r"%USERPROFILE%", &env).is_none());
    }

    #[test]
    fn custom_paths_are_checked() {
        let env = env();
        let ok = validate_backup_paths(
            &[PathInput {
                path: Some(r"D:\Servers\World".into()),
                label: Some("  The world  ".into()),
            }],
            &env,
        )
        .unwrap();
        assert_eq!(ok[0].path, r"D:\Servers\World");
        assert_eq!(ok[0].label.as_deref(), Some("The world"));
        let long = validate_backup_paths(
            &[PathInput {
                path: Some(r"D:\a\w".into()),
                label: Some("x".repeat(70)),
            }],
            &env,
        )
        .unwrap();
        assert_eq!(long[0].label.as_ref().map(String::len), Some(60));
        let blank = validate_backup_paths(&[PathInput::default()], &env).unwrap_err();
        assert_eq!(blank.code, "bad_paths");
        let relative = validate_backup_paths(
            &[PathInput {
                path: Some("World".into()),
                label: None,
            }],
            &env,
        )
        .unwrap_err();
        assert!(relative.message.contains("isn't a full path"));
        let dup = validate_backup_paths(
            &[
                PathInput {
                    path: Some(r"D:\a\World".into()),
                    label: None,
                },
                PathInput {
                    path: Some(r"E:\b\WORLD".into()),
                    label: None,
                },
            ],
            &env,
        )
        .unwrap_err();
        assert!(dup
            .message
            .starts_with("Two of these are both called \"WORLD\""));
        let too_many = vec![
            PathInput {
                path: Some(r"D:\a\w".into()),
                label: None
            };
            31
        ];
        assert_eq!(
            validate_backup_paths(&too_many, &env).unwrap_err().code,
            "bad_paths"
        );
    }

    #[test]
    fn builtin_lists_and_pack_conversion() {
        assert_eq!(builtin("conan").map(|r| r.len()), Some(1));
        assert!(builtin("nope").is_none());
        let pack = PackBackup {
            layout_root: "game".into(),
            blocks: vec![
                crate::ports::PackBlock {
                    path: Some("Saved".into()),
                    from_property: None,
                    label: "Saved".into(),
                    exclude: vec!["Logs".into()],
                },
                crate::ports::PackBlock {
                    path: None,
                    from_property: Some(FromProperty {
                        file: "server.properties".into(),
                        key: "level-name".into(),
                        default: "world".into(),
                        suffix: None,
                    }),
                    label: "World".into(),
                    exclude: vec![],
                },
            ],
        };
        let rules = rules_from_pack(&pack).unwrap();
        assert_eq!(
            rules[0],
            Rule::Path {
                base: Base::Install,
                rel: "game/Saved".into(),
                label: "Saved".into(),
                exclude: vec!["Logs".into()],
            }
        );
        assert!(
            matches!(&rules[1], Rule::PropertyValue { file, .. } if file == "game/server.properties")
        );
        assert!(rules_from_pack(&PackBackup::default()).is_none());
    }
}

#[cfg(test)]
mod folder_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn server_in(root: &Path, template: &str, script: Option<PathBuf>) -> ServerView {
        ServerView {
            name: "S".into(),
            install_dir: Some(root.to_path_buf()),
            working_dir: Some(root.to_path_buf()),
            start_script: script,
            template_type: Some(template.into()),
            pack_backup: None,
        }
    }

    fn env_for(root: &Path) -> Env {
        Env {
            vars: vec![("USERPROFILE".into(), root.to_string_lossy().into_owned())],
            ..Env::default()
        }
    }

    #[test]
    fn ark_each_map_gets_its_own_world_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("ShooterGame/Saved/RagnarokSave")).unwrap();
        fs::create_dir_all(root.join("ShooterGame/Saved/SavedArks")).unwrap();
        let script = root.join("start.bat");
        fs::write(
            &script,
            "ArkAscendedServer.exe Ragnarok?listen?AltSaveDirectoryName=RagnarokSave?Port=7777",
        )
        .unwrap();
        let env = env_for(root);

        let ragnarok = server_in(root, "ark-asa", Some(script));
        let specs = specs_for(&ragnarok, &ServerBackupOptions::default(), &env);
        assert_eq!(specs.source, Source::Default);
        let world = specs
            .specs
            .iter()
            .find(|s| s.label == "This map's saved world")
            .unwrap();
        assert_eq!(world.path, root.join("ShooterGame/Saved/RagnarokSave"));
        assert!(world.exists && world.is_directory);

        let bare = server_in(root, "ark-asa", None);
        let specs = specs_for(&bare, &ServerBackupOptions::default(), &env);
        let world = specs
            .specs
            .iter()
            .find(|s| s.label == "This map's saved world")
            .unwrap();
        assert_eq!(world.path, root.join("ShooterGame/Saved/SavedArks"));
    }

    #[test]
    fn minecraft_world_follows_level_name_and_refuses_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("server.properties"),
            "# comment\r\nlevel-name = survival\r\n",
        )
        .unwrap();
        let env = env_for(root);
        let server = server_in(root, "minecraft-modpack", None);
        let specs = specs_for(&server, &ServerBackupOptions::default(), &env);
        assert_eq!(specs.specs[0].path, root.join("survival"));
        assert_eq!(specs.specs[1].path, root.join("survival_nether"));
        assert_eq!(specs.specs[2].path, root.join("survival_the_end"));
        assert!(specs.specs[0]
            .exclude
            .iter()
            .any(|e| e == "*DistantHorizons*"));

        fs::write(
            root.join("server.properties"),
            r"level-name=..\..\Windows".to_string() + "\n",
        )
        .unwrap();
        let specs = specs_for(&server, &ServerBackupOptions::default(), &env);
        assert_eq!(specs.specs[0].path, root.join("world"));

        fs::write(root.join("server.properties"), "level-name=../elsewhere\n").unwrap();
        let specs = specs_for(&server, &ServerBackupOptions::default(), &env);
        assert_eq!(specs.specs[0].path, root.join("world"));
    }

    #[test]
    fn valheim_without_a_save_flag_uses_the_shared_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let env = env_for(root);
        let server = server_in(root, "valheim", None);
        let specs = specs_for(&server, &ServerBackupOptions::default(), &env);
        assert_eq!(specs.source, Source::Default);
        assert!(specs.specs[0].shared);
        assert_eq!(
            specs.specs[0].path,
            root.join("AppData/LocalLow/IronGate/Valheim")
        );

        let script = root.join("run.bat");
        fs::write(&script, r"valheim.exe -savedir D:\Worlds\Valheim").unwrap();
        let with_flag = server_in(root, "valheim", Some(script));
        let specs = specs_for(&with_flag, &ServerBackupOptions::default(), &env);
        assert!(!specs.specs[0].shared);
        assert_eq!(specs.specs[0].path, PathBuf::from(r"D:\Worlds\Valheim"));
    }

    #[test]
    fn custom_list_replaces_the_game_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let env = env_for(root);
        let options = ServerBackupOptions {
            paths: Some(vec![crate::settings::CustomPath {
                path: root.join("mine").to_string_lossy().into_owned(),
                label: None,
                exclude: vec![],
            }]),
            ..ServerBackupOptions::default()
        };
        let server = server_in(root, "conan", None);
        let specs = specs_for(&server, &options, &env);
        assert_eq!(specs.source, Source::Custom);
        assert_eq!(specs.specs[0].label, "mine");
        assert!(!specs.specs[0].exists);
    }
}
