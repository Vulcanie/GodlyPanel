//! What the mod routes need to know about a server: which mod template its game has (Node's `templateOfServer` and
//! `MOD_TEMPLATES`), the folders the game reads, the file types and sources it takes, and the context a provider call uses
//! (loader, game version, the CurseForge key from the secrets file the Node app writes).

use std::path::{Path, PathBuf};

use gp_core::paths::DataDirs;
use gp_mods::{Ctx, ModError, ModTemplate, ServerTarget};
use serde_json::Value;

/// The mod template for a server, or None when its game has no mod support in the Rust port. The game types below are the
/// ones `gameTemplates.js` gives mods to; `ark` picks its template by app id, and any other app id falls to ASA, the first
/// ARK template Node lists. A game the Rust port does not know is forwarded to Node, which may have a mods block for it.
pub fn template_of(server: &Value) -> Option<&'static ModTemplate> {
    let game = text(server, "type");
    let app = text(server, "updateAppId");
    let id = match game.as_str() {
        "minecraft" => "minecraft-modpack",
        "7days" => "7days",
        "Palword" => "palworld",
        "conan" => "conan",
        "valheim" => "valheim",
        "ark" if app == "376030" => "ark-ase",
        "ark" => "ark-asa",
        _ => return None,
    };
    gp_mods::template(id)
}

/// A string field of the server record, or "" when it is missing or not a string.
pub fn text(server: &Value, key: &str) -> String {
    match server.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// A non-empty path field of the server record.
pub fn path_of(server: &Value, key: &str) -> Option<PathBuf> {
    let value = text(server, key);
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// The server's folders as the template reads them: `installDir`, then `workingDir` for the working base (Node's `modsDirOf`).
pub fn target_of(
    name: &str,
    template: &'static ModTemplate,
    server: &Value,
    dirs: &DataDirs,
) -> Result<ServerTarget, ModError> {
    let install = path_of(server, "installDir");
    let working = path_of(server, "workingDir");
    let recorded_steamcmd = path_of(server, "steamCmdPath");
    let steamcmd = gp_install::steamcmd::resolve_exe(
        recorded_steamcmd.as_deref(),
        &gp_install::steamcmd::managed_exe(&dirs.data_dir),
    );
    ServerTarget::new(
        name,
        template,
        install.as_deref(),
        working.as_deref(),
        Some(steamcmd),
    )
}

/// The folder a server's mods are read from, or None for a game whose mods are numbers in its start script.
pub fn folder_of(target: &ServerTarget) -> Option<&Path> {
    (target.template.adapter != gp_mods::Adapter::ScriptIds).then_some(target.mods_dir.as_path())
}

/// The server's own folder (working, else install), for the folder checks the listing makes.
pub fn root_of(server: &Value) -> Option<PathBuf> {
    path_of(server, "workingDir").or_else(|| path_of(server, "installDir"))
}

/// The CurseForge key, read from the secrets file the Node app writes (`curseForgeApiKey`). Read-only; a missing or
/// unreadable file is no key.
pub fn curseforge_key(dirs: &DataDirs) -> Option<String> {
    let text = std::fs::read_to_string(dirs.secrets_path()).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("curseForgeApiKey")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
}

/// The context a server's provider calls get: what Node's `modInstallContext` gives (the accepted file types, and for a
/// Minecraft modpack its loader and version from `variables.txt`), plus the keys and endpoints from the environment.
pub fn install_context(template: &'static ModTemplate, server: &Value, dirs: &DataDirs) -> Ctx {
    let mut ctx = Ctx::from_env();
    ctx.accepts = template.accepts.iter().map(|a| (*a).to_owned()).collect();
    ctx.curseforge_api_key = curseforge_key(dirs);
    ctx.skip_installed = true;
    if template.id == "minecraft-modpack" {
        if let Some(root) = root_of(server) {
            let (loader, version) = gp_mods::modpack_variables(&root);
            ctx.game_version = version;
            ctx.loader = loader;
        }
    }
    ctx
}

/// The mod error as Node's `fail` answers it: its status, message and code, plus any details.
pub fn mod_error_body(err: &ModError) -> (u16, Value) {
    let mut body = serde_json::Map::new();
    body.insert("error".into(), Value::from(err.message()));
    body.insert("code".into(), Value::from(err.code()));
    if let Some(details) = err.details() {
        body.insert("details".into(), details.clone());
    }
    (err.status(), Value::Object(body))
}

/// What an engine failure looks like to the client: the engine's own answer when it gave one, else Node's 503 wording.
pub fn engine_error_body(err: &crate::content_routes::mods::engine::EngineError) -> (u16, Value) {
    use crate::content_routes::mods::engine::EngineError;
    match err {
        // Node's `fail` answers a refused call with its message and code only.
        EngineError::Refused { status, body } => {
            let mut out = serde_json::Map::new();
            let message = body.get("error").and_then(Value::as_str).map_or_else(
                || format!("The process engine answered {status}."),
                str::to_owned,
            );
            out.insert("error".into(), Value::from(message));
            if let Some(code) = body.get("code") {
                out.insert("code".into(), code.clone());
            }
            (*status, Value::Object(out))
        }
        EngineError::Unreachable(message) => (
            503,
            serde_json::json!({
                "error": format!("The process engine (godlyd) is not answering: {message}"),
                "code": "engine_unreachable",
            }),
        ),
    }
}
