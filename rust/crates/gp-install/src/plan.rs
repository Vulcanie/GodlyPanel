//! Planning a pack game for one server: the resolved settings, the launch, the install steps and the saved entry.
//!
//! Port of `src/server/games/packRuntime.js` (`planPack`, `webInstallFromPack`, `listingFromPack`), the entry builder of
//! `src/server/games/packTemplate.js` (`buildServerEntry`), the implicit-port rule of `src/server/data/portRules.js`, and the
//! two web resolvers of `src/server/services/webResolvers.js`. The renderer itself is `gp-games`; this module only decides
//! what to ask it and shapes the results the way the Node panel stores them.

use std::env;
use std::fmt;
use std::path::{Path, PathBuf};

use gp_games::{PackInstallStep, PackStop, Params, Val, Values};
use serde_json::{json, Map, Value};

use crate::creation::Downloader;

/// The platform id the pack renderer compares against (`platform.id` in Node).
pub const CURRENT_OS: &str = if cfg!(windows) { "windows" } else { "linux" };

pub const MOJANG_HOSTS: [&str; 3] = [
    "piston-meta.mojang.com",
    "piston-data.mojang.com",
    "launchermeta.mojang.com",
];
pub const TERRARIA_HOSTS: [&str; 1] = ["terraria.org"];
pub const GITHUB_API_HOST: &str = "api.github.com";
pub const ZIP_DOWNLOAD_HOSTS: [&str; 3] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
/// Largest file a web install fetches when the pack does not say otherwise (Node's DEFAULT_MAX_BYTES).
pub const DEFAULT_WEB_MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// A pack that cannot be planned, with the message the Node code shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError(pub String);

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PlanError {}

fn render(err: gp_games::RenderError) -> PlanError {
    PlanError(err.message().to_string())
}

/// The launch recipe a pack gives: `exe` (a full path, or a bare command found on PATH), `args` as one command line,
/// `argv` as the list, the full `cwd` and the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanLaunch {
    pub exe: String,
    pub args: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
}

impl PlanLaunch {
    /// The launch as the entry stores it: `exe`, `args`, `cwd`, `env` (when there is any) and `fromPack: true`.
    pub fn to_entry_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("exe".into(), Value::String(self.exe.clone()));
        out.insert("args".into(), Value::String(self.args.clone()));
        out.insert("cwd".into(), Value::String(self.cwd.clone()));
        if !self.env.is_empty() {
            out.insert("env".into(), env_json(&self.env));
        }
        out.insert("fromPack".into(), Value::Bool(true));
        Value::Object(out)
    }
}

/// What `planPack` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct PackPlan {
    pub values: Values,
    /// The exe as the pack wrote it (before it is made a full path); the entry's process name comes from it.
    pub exe_template: String,
    pub launch: PlanLaunch,
    pub stop: Option<PackStop>,
    pub steps: Vec<PackInstallStep>,
    pub warnings: Vec<String>,
    /// Generate-fields the person left empty. The launch is not used while there are any.
    pub secrets_pending: Vec<String>,
}

/// Converts the JSON settings of a request into the renderer's parameters. Only scalars take part (as in Node).
pub fn params_of(raw: &Map<String, Value>) -> Params {
    raw.iter()
        .filter_map(|(k, v)| Val::from_json(v).map(|val| (k.clone(), val)))
        .collect()
}

/// Everything the panel needs to run a pack game for one server (`planPack`).
pub fn plan_pack(
    pack: &Value,
    raw: &Map<String, Value>,
    install_root: &Path,
    os: &str,
) -> Result<PackPlan, PlanError> {
    let params = params_of(raw);
    let values = gp_games::resolve_values(pack, &params).map_err(render)?;
    let built = gp_games::build_launch(pack, &values, os).map_err(render)?;
    let cwd = join_rel(install_root, &built.cwd);
    // In a pack, `exe` is relative to `cwd`, not to the install folder. A bare command is looked up on PATH.
    let exe = if let Some(name) = system_program(&built.exe) {
        on_path(name, os).unwrap_or_else(|| built.exe.clone())
    } else if is_bare_command(&built.exe) {
        on_path(&built.exe, os).unwrap_or_else(|| built.exe.clone())
    } else {
        join_rel(&cwd, &built.exe).to_string_lossy().into_owned()
    };
    let steps = gp_games::build_install_steps(pack, &values).map_err(render)?;
    let warnings = gp_games::build_warnings(pack, &values).map_err(render)?;
    let stop = gp_games::build_stop(pack, &values);
    Ok(PackPlan {
        exe_template: built.exe.clone(),
        launch: PlanLaunch {
            exe,
            args: gp_games::quote_argv(&built.args),
            argv: built.args.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            env: built.env.clone(),
        },
        steps,
        warnings,
        stop,
        secrets_pending: secrets_pending(pack, &params),
        values,
    })
}

/// Generate-fields (`field.generate`) whose value is empty (`planPack`'s `secretsPending`).
fn secrets_pending(pack: &Value, params: &Params) -> Vec<String> {
    let mut out = Vec::new();
    for f in array(pack.get("field")) {
        let Some(key) = f.get("key").and_then(Value::as_str) else {
            continue;
        };
        if !truthy(f.get("generate")) {
            continue;
        }
        let value = params.get(key).map_or_else(String::new, Val::to_js_string);
        if value.trim().is_empty() {
            out.push(key.to_string());
        }
    }
    out
}

/// `bareCommand`: no folder and no extension (`java`), so it is looked up on PATH rather than in the install folder.
fn is_bare_command(exe: &str) -> bool {
    if exe.contains('/') {
        return false;
    }
    match exe.rfind('.') {
        Some(i) => {
            let ext = &exe[i + 1..];
            ext.is_empty() || !ext.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => true,
    }
}

/// A program of the operating system that packs name with its extension, as PATH is searched for it. Any other name
/// with an extension is a file of the server.
fn system_program(exe: &str) -> Option<&'static str> {
    exe.eq_ignore_ascii_case("powershell.exe")
        .then_some("powershell")
}

/// `onPath`: the full path of `name` on this machine's PATH, or None (also None when `os` is not this OS).
fn on_path(name: &str, os: &str) -> Option<String> {
    if os != CURRENT_OS {
        return None;
    }
    let exts: &[&str] = if os == "windows" {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        for ext in exts {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// `underRoot`/`path.join(root, ...rel.split("/"))`: `rel` (forward slashes) under `base`.
pub fn join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in rel
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
    {
        out.push(part);
    }
    out
}

/// One port a pack game takes for itself next to its game port (`implicitPortsOf`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Implicit {
    pub offset: u32,
    pub label: String,
    pub precaution: Option<bool>,
}

impl Implicit {
    fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("offset".into(), Value::from(self.offset));
        out.insert("label".into(), Value::String(self.label.clone()));
        if let Some(p) = self.precaution {
            out.insert("precaution".into(), Value::Bool(p));
        }
        Value::Object(out)
    }
}

/// The ports a game keeps free beside its game port: the game's own, plus offset 1 as a precaution (`implicitPortsOf`),
/// sorted by offset.
pub fn implicit_ports_of(known: &[Implicit]) -> Vec<Implicit> {
    let mut all: Vec<Implicit> = known.to_vec();
    if !known.iter().any(|i| i.offset == 1) {
        all.insert(
            0,
            Implicit {
                offset: 1,
                label: "a companion port".into(),
                precaution: Some(true),
            },
        );
    }
    all.sort_by_key(|i| i.offset);
    all
}

/// The `implicit_port` table of a pack, as [`Implicit`]s.
pub fn implicit_ports_from_pack(pack: &Value) -> Vec<Implicit> {
    array(pack.get("implicit_port"))
        .iter()
        .map(|i| Implicit {
            offset: i.get("offset").and_then(Value::as_u64).unwrap_or(0) as u32,
            label: str_of(i.get("label")),
            precaution: i.get("precaution").and_then(Value::as_bool),
        })
        .collect()
}

/// How a web download is looked up: a resolver by name (the two the Node panel has), or a fixed address (tests, and
/// callers that resolved the address themselves). Every address still has to be on the spec's host list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebResolver {
    /// Minecraft server jar of a release version, from Mojang's version manifest.
    Mojang { version: String },
    /// Terraria's dedicated server zip, from terraria.org (the size comes from a HEAD request).
    Terraria { version: String },
    Fixed {
        url: String,
        bytes: u64,
        sha1: Option<String>,
        sha256: Option<String>,
        version: String,
    },
}

/// What a web download is: a single file under `file_name`, or a zip unpacked into the server's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebKind {
    File { file_name: String },
    Zip,
}

/// A file the server needs besides its own download (`webInstall.extras`). Only `kind: "msi"` exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebExtra {
    pub label: String,
    pub why: String,
    pub hosts: Vec<String>,
    pub url: String,
    pub kind: String,
    pub bytes: u64,
    pub sha256: String,
    pub signer: String,
    /// A regular expression (case-insensitive) for the file names to copy out of the unpacked package.
    pub pick: String,
    pub expect: Vec<String>,
    /// A folder inside the server's folder, with forward slashes.
    pub into: String,
}

/// A web install (`webInstall`), before its address is looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSpec {
    pub label: String,
    pub hosts: Vec<String>,
    pub kind: WebKind,
    pub max_bytes: u64,
    pub expect: Vec<String>,
    pub resolver: WebResolver,
    pub extras: Vec<WebExtra>,
}

/// The address a resolver found, with its size and the checksums the maker publishes (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebFound {
    pub url: String,
    pub bytes: u64,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    pub version: String,
}

/// A lookup that failed. A refusal is a decision about the download (an address off the list, a size over the cap);
/// any other failure is the network or the maker's site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupError {
    Refused(String),
    Failed(String),
}

impl LookupError {
    pub fn message(&self) -> &str {
        match self {
            Self::Refused(m) | Self::Failed(m) => m,
        }
    }
}

/// The web install a pack describes (`webInstallFromPack`), or None when the pack has no `[install.web]`.
pub fn web_install_from_pack(pack: &Value) -> Result<Option<WebSpec>, PlanError> {
    let Some(w) = pack
        .get("install")
        .and_then(|i| i.get("web"))
        .filter(|w| w.is_object())
    else {
        return Ok(None);
    };
    let version = str_of(w.get("version"));
    let (resolver, hosts) = match str_of(w.get("resolver")).as_str() {
        "mojangServerJar" => {
            if !is_minecraft_version(&version) {
                return Err(PlanError(format!(
                    "\"{version}\" is not a Minecraft version number."
                )));
            }
            (
                WebResolver::Mojang {
                    version: version.clone(),
                },
                strings(&MOJANG_HOSTS),
            )
        }
        "terrariaServerZip" => {
            if !is_terraria_version(&version) {
                return Err(PlanError(format!(
                    "\"{version}\" is not a Terraria version number (four numbers, such as 1.4.5.8)."
                )));
            }
            (
                WebResolver::Terraria {
                    version: version.clone(),
                },
                strings(&TERRARIA_HOSTS),
            )
        }
        other => return Err(PlanError(format!("Unknown web resolver \"{other}\"."))),
    };
    let kind = match str_of(w.get("kind")).as_str() {
        "file" => WebKind::File {
            file_name: str_of(w.get("file_name")),
        },
        "zip" => WebKind::Zip,
        other => {
            return Err(PlanError(format!(
                "webInstall.kind must be \"file\" or \"zip\", not \"{other}\"."
            )))
        }
    };
    let extras = array(w.get("extra"))
        .iter()
        .map(|x| WebExtra {
            label: str_of(x.get("label")),
            why: str_of(x.get("why")),
            hosts: strings_of(x.get("hosts")),
            url: str_of(x.get("url")),
            kind: str_of(x.get("kind")),
            bytes: x.get("bytes").and_then(Value::as_u64).unwrap_or(0),
            sha256: str_of(x.get("sha256")),
            signer: str_of(x.get("signer")),
            pick: str_of(x.get("pick")),
            expect: strings_of(x.get("expect")),
            into: str_of(x.get("into")),
        })
        .collect();
    Ok(Some(WebSpec {
        label: str_of(w.get("label")),
        hosts,
        kind,
        max_bytes: DEFAULT_WEB_MAX_BYTES,
        expect: strings_of(w.get("expect")),
        resolver,
        extras,
    }))
}

/// Looks up what a web spec asks for. Mojang's manifest and listing come through the downloader's JSON call; Terraria's
/// size comes from a HEAD request. The address is not checked here (the caller checks it against the spec's hosts).
pub async fn resolve_web(spec: &WebSpec, dl: &dyn Downloader) -> Result<WebFound, LookupError> {
    match &spec.resolver {
        WebResolver::Fixed {
            url,
            bytes,
            sha1,
            sha256,
            version,
        } => Ok(WebFound {
            url: url.clone(),
            bytes: *bytes,
            sha1: sha1.clone(),
            sha256: sha256.clone(),
            version: version.clone(),
        }),
        WebResolver::Mojang { version } => {
            let manifest = dl
                .get_json(MANIFEST_URL.to_string(), strings(&MOJANG_HOSTS))
                .await
                .map_err(LookupError::Failed)?;
            let entry = array(manifest.get("versions"))
                .iter()
                .find(|v| {
                    v.get("id").and_then(Value::as_str) == Some(version.as_str())
                        && v.get("type").and_then(Value::as_str) == Some("release")
                })
                .cloned()
                .ok_or_else(|| {
                    LookupError::Failed(format!("Mojang's version list has no release {version}."))
                })?;
            let entry_url = str_of(entry.get("url"));
            let detail = dl
                .get_json(entry_url, strings(&MOJANG_HOSTS))
                .await
                .map_err(LookupError::Failed)?;
            let server = detail
                .get("downloads")
                .and_then(|d| d.get("server"))
                .filter(|s| s.is_object())
                .ok_or_else(|| {
                    LookupError::Failed(format!(
                        "Mojang's listing for {version} has no server download."
                    ))
                })?;
            Ok(WebFound {
                url: str_of(server.get("url")),
                bytes: server.get("size").and_then(Value::as_u64).unwrap_or(0),
                sha1: server
                    .get("sha1")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                sha256: None,
                version: version.clone(),
            })
        }
        WebResolver::Terraria { version } => {
            let url = format!(
                "https://terraria.org/api/download/pc-dedicated-server/terraria-server-{}.zip",
                version.replace('.', "")
            );
            let bytes = dl
                .head_length(url.clone(), strings(&TERRARIA_HOSTS))
                .await
                .map_err(LookupError::Failed)?;
            Ok(WebFound {
                url,
                bytes,
                sha1: None,
                sha256: None,
                version: version.clone(),
            })
        }
    }
}

/// `^[0-9]+(\.[0-9]+){1,2}$`
pub fn is_minecraft_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// `^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$`
pub fn is_terraria_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// The pack's entry for `GET /templates` (`listingFromPack`), or None for a pack without a `[ui]` table.
pub fn listing_from_pack(pack: &Value) -> Option<Value> {
    let ui = pack.get("ui").filter(|u| u.is_object())?;
    let game = pack.get("game");
    let ports: Vec<Value> = array(pack.get("port"))
        .iter()
        .map(|p| {
            json!({
                "key": p.get("key").cloned().unwrap_or(Value::Null),
                "label": p.get("label").cloned().unwrap_or(Value::Null),
                "default": p.get("default").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let has_game_port = ports
        .iter()
        .any(|p| p.get("key").and_then(Value::as_str) == Some("port"));
    let implicit: Vec<Value> = if has_game_port {
        implicit_ports_of(&implicit_ports_from_pack(pack))
            .iter()
            .map(Implicit::to_json)
            .collect()
    } else {
        Vec::new()
    };
    let web = web_install_from_pack(pack).ok().flatten();
    Some(json!({
        "id": str_of(game.and_then(|g| g.get("id"))),
        "displayName": str_of(game.and_then(|g| g.get("name"))),
        "type": str_of(game.and_then(|g| g.get("type"))),
        "sharedInstall": truthy(pack.get("install").and_then(|i| i.get("shared"))),
        "fields": ui.get("fields").cloned().unwrap_or(Value::Null),
        "ports": ports,
        "implicitPorts": implicit,
        "mapChoices": ui.get("map_choices").cloned().unwrap_or(Value::Null),
        "fieldMeta": ui.get("field_meta").cloned().unwrap_or(Value::Null),
        "requiresEula": truthy(game.and_then(|g| g.get("requires_eula"))),
        "sessionIsAddress": truthy(ui.get("session_is_address")),
        "zipInstall": Value::Null,
        "webInstall": match web {
            Some(w) => json!({ "label": w.label, "hosts": w.hosts }),
            None => Value::Null,
        },
    }))
}

/// The saved entry of a pack game (`buildServerEntry` in packTemplate.js). `p` holds the request's settings with the
/// chosen ports, `name`, `installDir` and `steamCmdExe` added, as the Node template builders see them.
pub fn pack_entry(
    pack: &Value,
    plan: &PackPlan,
    p: &Map<String, Value>,
    install_dir: &Path,
    layout: &str,
    steamcmd_exe: &str,
) -> Result<Map<String, Value>, PlanError> {
    let game = pack.get("game");
    let install = pack.get("install");
    let fields = gp_games::build_entry_fields(pack, &plan.values).map_err(render)?;
    let name = str_of(p.get("name"));
    let mut entry = Map::new();
    entry.insert("name".into(), Value::String(name.clone()));
    entry.insert(
        "type".into(),
        Value::String(str_of(game.and_then(|g| g.get("type")))),
    );
    entry.insert(
        "method".into(),
        Value::String(str_of(game.and_then(|g| g.get("method")))),
    );
    entry.insert("host".into(), Value::String("127.0.0.1".into()));
    entry.insert("port".into(), p.get("port").cloned().unwrap_or(Value::Null));
    let fields = fields.unwrap_or_else(|| gp_games::EntryFields {
        start_script: None,
        config_path: None,
        config_paths: None,
        session_name: None,
        query_port: false,
        server_password: false,
        working_dir: String::new(),
        extra: Vec::new(),
    });
    if fields.query_port {
        entry.insert(
            "queryPort".into(),
            p.get("queryPort").cloned().unwrap_or(Value::Null),
        );
    }
    if let Some(session) = &fields.session_name {
        let value = if session.is_empty() {
            name.clone()
        } else {
            session.clone()
        };
        entry.insert("sessionName".into(), Value::String(value));
    }
    if fields.server_password {
        entry.insert(
            "serverPassword".into(),
            p.get("serverPassword").cloned().unwrap_or(Value::Null),
        );
    }
    if let Some(config) = fields.config_path.as_deref().filter(|c| !c.is_empty()) {
        entry.insert(
            "configPath".into(),
            path_value(&join_rel(install_dir, config)),
        );
    }
    if let Some(pairs) = &fields.config_paths {
        let mut map = Map::new();
        for (k, v) in pairs {
            map.insert(k.clone(), path_value(&join_rel(install_dir, v)));
        }
        entry.insert("configPaths".into(), Value::Object(map));
    }
    if let Some(script) = &fields.start_script {
        let rel = if layout.is_empty() {
            script.clone()
        } else {
            format!("{layout}/{script}")
        };
        entry.insert(
            "startScriptPath".into(),
            path_value(&join_rel(install_dir, &rel)),
        );
    }
    entry.insert(
        "workingDir".into(),
        path_value(&join_rel(install_dir, &fields.working_dir)),
    );
    entry.insert(
        "processName".into(),
        Value::String(process_name(pack, plan)),
    );
    entry.insert(
        "steamCmdPath".into(),
        Value::String(steamcmd_exe.to_string()),
    );
    entry.insert(
        "installDir".into(),
        Value::String(format!("{}{}", install_dir.to_string_lossy(), path_sep())),
    );
    if let Some(app) = install
        .and_then(|i| i.get("steam_app_id"))
        .filter(|v| !v.is_null())
    {
        entry.insert("updateAppId".into(), app.clone());
    }
    entry.insert("autoUpdate".into(), Value::Bool(false));
    if CURRENT_OS == "linux"
        && install
            .and_then(|i| i.get("linux_depot"))
            .and_then(Value::as_str)
            == Some("windows")
    {
        entry.insert("steamPlatform".into(), Value::String("windows".into()));
    }
    if let Some(mode) = game
        .and_then(|g| g.get("window_mode"))
        .filter(|v| truthy(Some(v)))
    {
        entry.insert("windowMode".into(), mode.clone());
    }
    if let Some(branch) = install
        .and_then(|i| i.get("branch"))
        .filter(|v| truthy(Some(v)))
    {
        entry.insert("updateBranch".into(), branch.clone());
    }
    if let Some(module) = install
        .and_then(|i| i.get("update_mod"))
        .filter(|v| truthy(Some(v)))
    {
        entry.insert("updateMod".into(), module.clone());
    }
    if let Some(stop) = &plan.stop {
        if let Value::Object(map) = stop.to_json() {
            for (k, v) in map {
                entry.insert(k, v);
            }
        }
    }
    for (k, v) in &fields.extra {
        entry.insert(k.clone(), v.to_json());
    }
    Ok(entry)
}

/// `processNameOf`: the game's `process_name`, else the exe's file name; on Linux without the `.exe`.
pub fn process_name(pack: &Value, plan: &PackPlan) -> String {
    let name = match pack
        .get("game")
        .and_then(|g| g.get("process_name"))
        .and_then(Value::as_str)
    {
        Some(explicit) => explicit.to_string(),
        None => plan
            .exe_template
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string(),
    };
    // Under Wine the running program is the Windows one, named by the first argument.
    if CURRENT_OS == "linux" && plan.exe_template == "wine" {
        if let Some(program) = plan.launch.argv.first() {
            return program.rsplit('/').next().unwrap_or_default().to_string();
        }
    }
    // A Minecraft pack on Linux is started through its shell script, which hands over to Java.
    let kind = pack
        .get("game")
        .and_then(|g| g.get("type"))
        .and_then(Value::as_str);
    if CURRENT_OS == "linux" && name == "sh" && kind == Some("minecraft") {
        return "java".to_string();
    }
    if CURRENT_OS == "linux" && name.len() >= 4 && name.to_ascii_lowercase().ends_with("exe") {
        if let Some(stem) = name.get(..name.len() - 4) {
            // A native build keeps an extension of its own (`valheim_server.x86_64`): the running program has that name.
            let program = plan.exe_template.rsplit('/').next().unwrap_or_default();
            if program
                .strip_prefix(stem)
                .is_some_and(|rest| rest.starts_with('.'))
            {
                return program.to_string();
            }
            return stem.to_string();
        }
    }
    name
}

fn path_sep() -> char {
    if cfg!(windows) {
        '\\'
    } else {
        '/'
    }
}

fn path_value(p: &Path) -> Value {
    Value::String(p.to_string_lossy().into_owned())
}

/// The environment as a JSON object, in order.
pub fn env_json(env: &[(String, String)]) -> Value {
    let mut map = Map::new();
    for (k, v) in env {
        map.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(map)
}

fn array(v: Option<&Value>) -> &[Value] {
    match v {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

fn str_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_string()
}

fn strings_of(v: Option<&Value>) -> Vec<String> {
    array(v)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// JS truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_commands_have_no_folder_or_extension() {
        assert!(is_bare_command("java"));
        assert!(!is_bare_command("bin/java"));
        assert!(!is_bare_command("Server.exe"));
        assert!(!is_bare_command("v1.2"));
    }

    #[test]
    fn powershell_is_windows_own_not_a_file_of_the_server() {
        let pack = serde_json::json!({
            "schema": 1,
            "game": {"id": "x", "name": "X", "type": "x", "method": "process"},
            "launch": {"exe": "PowerShell.exe", "cwd": "", "args": []},
        });
        let plan = plan_pack(&pack, &Map::new(), Path::new("/srv/one"), "windows").unwrap();
        let exe = Path::new(&plan.launch.exe);
        assert!(!exe.starts_with("/srv/one"), "{}", plan.launch.exe);
        assert!(plan.launch.exe.to_lowercase().ends_with("powershell.exe"));
    }

    #[test]
    fn implicit_ports_add_the_companion_by_default() {
        let got = implicit_ports_of(&[Implicit {
            offset: 2,
            label: "query".into(),
            precaution: None,
        }]);
        let offsets: Vec<u32> = got.iter().map(|i| i.offset).collect();
        assert_eq!(offsets, vec![1, 2]);
        assert_eq!(got[0].precaution, Some(true));
    }

    #[test]
    fn versions_match_the_node_patterns() {
        assert!(is_minecraft_version("1.21.11"));
        assert!(is_minecraft_version("1.21"));
        assert!(!is_minecraft_version("1"));
        assert!(!is_minecraft_version("1.2.3.4"));
        assert!(is_terraria_version("1.4.5.8"));
        assert!(!is_terraria_version("1.4.5"));
    }
}
