//! The manifest: its names and limits, the panel's catalog of games, and the checks a manifest must pass before any of it is
//! used. Ports validateManifest and warningsFor from bundleImport.js, and the constants of serverBundle.js.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::error::BundleError;
use crate::util::{clip, list_of};

/// The manifest version this build writes and reads. A larger number is refused as a newer bundle.
pub const BUNDLE_VERSION: u64 = 1;
/// The manifest's name inside the archive.
pub const MANIFEST_NAME: &str = ".godlypanel-bundle.json";
/// The file the panel writes into a server's own folder so that deletion knows the folder is its own.
pub const MARKER_NAME: &str = ".godlypanel-server.json";
/// Text files at or above this size are not read for scrubbing (Node's limit).
pub const TEXT_LIMIT: u64 = 1024 * 1024;
/// The largest manifest that is read.
pub const DEFAULT_MANIFEST_BYTES: u64 = 1024 * 1024;
/// The most entries a bundle may hold.
pub const DEFAULT_MAX_ENTRIES: u64 = 200_000;

const MAX_STRING_UNITS: usize = 4096;
const MAX_SCHEDULES: usize = 50;
const MAX_MOD_LOCK: usize = 5000;

/// What a bundle holds: the saves only (the game is downloaded again on import) or the whole install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Include {
    Saves,
    All,
}

impl Include {
    /// The name written in the manifest.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Saves => "saves",
            Self::All => "all",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "saves" => Some(Self::Saves),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// A game the panel knows, as far as bundles need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameInfo {
    /// The game's id, as the manifest names it.
    pub id: String,
    /// The game's name for people.
    pub display_name: String,
    /// True for a game whose servers share one install (such as the extra maps of a game). Those cannot be bundled.
    pub shared_install: bool,
    /// The keys of the game's ports in a server record, such as `port` and `queryPort`.
    pub port_keys: Vec<String>,
}

/// What the panel supplies so that bundles can be checked and made the way the panel makes them.
#[derive(Debug, Clone)]
pub struct Catalog {
    /// Every game the panel knows.
    pub games: Vec<GameInfo>,
    /// The panel's version, as `1.2.3`. Compared with the bundle's, for a warning.
    pub panel_version: String,
    /// The game id of a server record (the panel's `templateOfServer`), or `None` when the panel does not know it.
    pub record_game: fn(&Map<String, Value>) -> Option<String>,
    /// The panel's top-level option keys. Only these are carried from a bundle into a new server.
    pub option_keys: Vec<String>,
    /// The panel's keys under a server's `backup` option. Only these are carried, and `paths` is handled apart.
    pub backup_option_keys: Vec<String>,
}

/// A manifest that has passed the checks, with its fields read out.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub version: u64,
    pub panel_version: Option<String>,
    pub source_name: Option<String>,
    pub created_at: Option<String>,
    pub game: String,
    pub include: Include,
    pub secrets_included: bool,
    /// The server record as the export wrote it (paths as tokens, secrets as tokens unless they were included).
    pub server: Map<String, Value>,
    pub ports: BTreeMap<String, u16>,
    pub options: Option<Map<String, Value>>,
    pub auto_update: bool,
    pub schedules: Vec<Value>,
    pub mod_lock: Vec<Value>,
    pub omitted_schedules: u64,
    pub dropped_fields: Vec<String>,
    pub dropped_files: Vec<String>,
    pub secret_fields: Vec<String>,
    /// Archive paths of the files the export scrubbed (they carry tokens). Written by this crate only; the Node panel
    /// does not write the list, and ignores it on import.
    pub scrubbed: Vec<String>,
}

fn bad_manifest(why: &str) -> BundleError {
    BundleError::bad(
        "bad_manifest",
        format!("The bundle's manifest isn't valid: {why}."),
    )
}

/// Checks a manifest the way validateManifest does, in the same order, and reads its fields.
pub(crate) fn parse(value: &Value, catalog: &Catalog) -> Result<Manifest, BundleError> {
    let m = value
        .as_object()
        .ok_or_else(|| bad_manifest("it is not an object"))?;
    let version = m
        .get("version")
        .and_then(Value::as_u64)
        .filter(|v| *v >= 1)
        .ok_or_else(|| bad_manifest("there is no version"))?;
    if version > BUNDLE_VERSION {
        return Err(BundleError::bad(
            "newer_bundle",
            "This bundle was made by a newer GodlyPanel. Update the panel and try again.",
        ));
    }
    if too_long(value) {
        return Err(bad_manifest("a value is too long"));
    }
    let game = m
        .get("game")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_manifest("there is no game"))?;
    if !catalog.games.iter().any(|g| g.id == game) {
        return Err(BundleError::bad(
            "unknown_game",
            format!(
                "This bundle is for {}, which this panel doesn't have. Update the panel and try again.",
                clip(game, 80)
            ),
        ));
    }
    let include = m
        .get("include")
        .and_then(Value::as_str)
        .and_then(Include::parse)
        .ok_or_else(|| bad_manifest("the include is not saves or all"))?;
    let server = m
        .get("server")
        .and_then(Value::as_object)
        .ok_or_else(|| bad_manifest("there is no server record"))?;
    if (catalog.record_game)(server).as_deref() != Some(game) {
        return Err(bad_manifest("the game and the server record disagree"));
    }
    let ports =
        parse_ports(m.get("ports")).ok_or_else(|| bad_manifest("the ports are not numbers"))?;
    let options = match m.get("options") {
        None => None,
        Some(Value::Object(o)) => Some(o.clone()),
        Some(_) => return Err(bad_manifest("the options are not an object")),
    };
    let schedules = match m.get("schedules") {
        Some(Value::Array(list))
            if list.len() <= MAX_SCHEDULES && list.iter().all(Value::is_object) =>
        {
            list.clone()
        }
        _ => return Err(bad_manifest("the schedules are not a list")),
    };
    let mod_lock = match m.get("modLock") {
        Some(Value::Array(list)) if list.len() <= MAX_MOD_LOCK => list.clone(),
        _ => return Err(bad_manifest("the mod list is not a list")),
    };
    let secret_fields = match m.get("secretFields") {
        Some(Value::Array(list)) if list.iter().all(Value::is_string) => {
            string_list(Some(&Value::Array(list.clone())))
        }
        _ => return Err(bad_manifest("the password list is not a list")),
    };
    let text = |key: &str| m.get(key).and_then(Value::as_str).map(str::to_string);
    let nested = |outer: &str, inner: &str| m.get(outer).and_then(|o| o.get(inner));
    Ok(Manifest {
        version,
        panel_version: text("panelVersion"),
        source_name: text("sourceName"),
        created_at: text("createdAt"),
        game: game.to_string(),
        include,
        secrets_included: m.get("secretsIncluded").and_then(Value::as_bool) == Some(true),
        server: server.clone(),
        ports,
        options,
        auto_update: m.get("autoUpdate").and_then(Value::as_bool) == Some(true),
        schedules,
        mod_lock,
        omitted_schedules: nested("omitted", "schedules")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        dropped_fields: string_list(nested("dropped", "fields")),
        dropped_files: string_list(nested("dropped", "files")),
        secret_fields,
        scrubbed: string_list(m.get("scrubbed")),
    })
}

/// The ports: an object whose values are whole numbers from 1 to 65535.
fn parse_ports(value: Option<&Value>) -> Option<BTreeMap<String, u16>> {
    let Some(Value::Object(map)) = value else {
        return None;
    };
    let mut out = BTreeMap::new();
    for (key, value) in map {
        let port = value
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|p| *p >= 1)?;
        out.insert(key.clone(), port);
    }
    Some(out)
}

/// A list of strings, skipping anything that is not one. A missing or non-list value is an empty list.
fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether any string in the value is longer than the limit (counted in UTF-16 units, as the Node panel counts).
fn too_long(value: &Value) -> bool {
    match value {
        Value::String(s) => s.encode_utf16().count() > MAX_STRING_UNITS,
        Value::Array(items) => items.iter().any(too_long),
        Value::Object(map) => map.values().any(too_long),
        _ => false,
    }
}

/// The notes that come with any bundle, as warningsFor writes them.
pub(crate) fn warnings(m: &Manifest, panel_version: &str) -> Vec<String> {
    let mut out = Vec::new();
    if !m.secrets_included && !m.secret_fields.is_empty() {
        out.push(format!(
            "New passwords will be made for: {}.",
            list_of(&m.secret_fields)
        ));
    }
    if !m.dropped_fields.is_empty() {
        out.push(format!(
            "Some settings pointed outside the server folder and were not carried: {}.",
            list_of(&m.dropped_fields)
        ));
    }
    if m.omitted_schedules > 0 {
        out.push(format!(
            "{} schedule(s) that also covered other servers were not carried.",
            m.omitted_schedules
        ));
    }
    if let Some(theirs) = m.panel_version.as_deref().filter(|t| !t.is_empty()) {
        if major_minor(theirs) != major_minor(panel_version) {
            out.push(format!(
                "This bundle was made by GodlyPanel {theirs}; this panel is {panel_version}. Check the settings after the import."
            ));
        }
    }
    out
}

/// The first two parts of a version, without a leading `v`.
fn major_minor(version: &str) -> String {
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version);
    version.split('.').take(2).collect::<Vec<_>>().join(".")
}
