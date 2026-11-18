#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use gp_bundle::{
    Catalog, ExportSpec, GameInfo, ImportLimits, ImportPlan, Include, PortPolicy, MANIFEST_NAME,
};
use serde_json::{json, Map, Value};
use tempfile::TempDir;

pub const SECRET: &str = "Sup3rSecretRcon";
pub const NAME: &str = "Bundle Test";

pub fn catalog() -> Catalog {
    Catalog {
        games: vec![
            GameInfo {
                id: "conan".into(),
                display_name: "Conan Exiles".into(),
                shared_install: false,
                port_keys: vec!["port".into()],
            },
            GameInfo {
                id: "shared".into(),
                display_name: "Shared Game".into(),
                shared_install: true,
                port_keys: vec!["port".into()],
            },
        ],
        panel_version: "0.1.0".into(),
        record_game: |record| match record.get("type").and_then(Value::as_str) {
            Some("conan") => Some("conan".into()),
            Some("shared") => Some("shared".into()),
            _ => None,
        },
        option_keys: vec![
            "autoRestart".into(),
            "autoStart".into(),
            "restartWhenUnresponsive".into(),
            "unresponsiveMinutes".into(),
        ],
        backup_option_keys: vec!["mode".into(), "keepCount".into(), "format".into()],
    }
}

pub fn policy() -> PortPolicy {
    PortPolicy {
        suggested: [("port".to_string(), 7777u16)].into(),
        is_free: Box::new(|_: u16| true),
        validate: Box::new(|_: &BTreeMap<String, u16>| Ok(())),
    }
}

pub fn plan(parent: &Path, name: &str) -> ImportPlan {
    ImportPlan {
        catalog: catalog(),
        name: name.to_string(),
        parent: parent.to_path_buf(),
        existing_names: Vec::new(),
        wanted_ports: BTreeMap::new(),
        ports: policy(),
        steam_cmd_path: "C:\\Panel\\steamcmd.exe".to_string(),
        free_bytes: None,
    }
}

/// Limits that let the test helpers read everything they make.
pub fn lax_limits() -> ImportLimits {
    ImportLimits {
        max_ratio: 1_000_000,
        ..ImportLimits::default()
    }
}

pub fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// A server folder with the kinds of file a real one has: saves, settings with a password and the install path, a start
/// script, mods, a binary, a trash folder, a `.bak` file, and a big text file.
pub fn build_server(root: &Path) {
    write(root, "saves/world.sav", b"world v1\n");
    write(
        root,
        "config/ServerSettings.ini",
        format!(
            "[ServerSettings]\r\nAdminPassword={SECRET}\r\nServerName={NAME}\r\nInstall={}\\saves\r\n",
            root.display()
        )
        .as_bytes(),
    );
    write(
        root,
        "config/Game.ini",
        format!("[RconPlugin]\r\nRconPassword={SECRET}\r\nRconPort=28016\r\n").as_bytes(),
    );
    write(
        root,
        "start.bat",
        format!(
            "@echo off\r\ncd /d \"{}\"\r\nstart \"{NAME}\" game.exe\r\n",
            root.display()
        )
        .as_bytes(),
    );
    write(root, "ConanSandbox/Mods/mod.pak", b"a mod\n");
    write(
        root,
        "notes/readme.txt",
        format!("rcon {SECRET} in {}\n", root.display()).as_bytes(),
    );
    write(root, "bin/game.bin", &vec![0u8; 4096]);
    write(root, ".godlypanel-trash/old.txt", b"deleted\n");
    write(root, "saves/autosave.bak", b"old save\n");
    write(root, "big.log", &vec![b'a'; 1_200_000]);
}

/// Records the server as the panel stores it, with `installDir` set to the folder.
pub fn server_record(root: &Path) -> Map<String, Value> {
    let root_text = root.display().to_string();
    json!({
        "name": NAME,
        "type": "conan",
        "method": "rcon",
        "host": "127.0.0.1",
        "rconPassword": SECRET,
        "processName": "gp-bundle-test.exe",
        "installDir": root_text,
        "workingDir": root_text,
        "startScriptPath": root.join("start.bat").display().to_string(),
        "configPath": root.join("config").join("ServerSettings.ini").display().to_string(),
        "configPaths": { "rcon": root.join("config").join("Game.ini").display().to_string() },
        "source": "created",
        "updateAppId": "2465200",
        "steamCmdPath": "C:\\Tools\\steamcmd.exe",
        "id": "gone-after-export",
    })
    .as_object()
    .cloned()
    .unwrap()
}

pub fn export_spec(root: &Path, include: Include, secrets: bool) -> ExportSpec {
    ExportSpec {
        record: server_record(root),
        game: "conan".into(),
        shared_install: false,
        exportable: true,
        running: false,
        include,
        secrets,
        panel_version: "0.1.0".into(),
        folders: Vec::new(),
        files: Vec::new(),
        mods_folder: None,
        ports: [("port".to_string(), 7777u16)].into(),
        options: Some(
            json!({
                "autoRestart": true,
                "autoStart": true,
                "backup": { "mode": "auto", "paths": [ { "path": "C:\\Elsewhere\\saves", "label": "Off box" } ] }
            })
            .as_object()
            .cloned()
            .unwrap(),
        ),
        schedules: vec![
            json!({"kind": "command", "name": "Only mine", "servers": [NAME], "id": "x"})
                .as_object()
                .cloned()
                .unwrap(),
            json!({"kind": "command", "name": "Shared", "servers": [NAME, "Other"]})
                .as_object()
                .cloned()
                .unwrap(),
        ],
        auto_update: false,
        mod_lock: vec![json!({"id": "workshop:123", "names": ["mod.pak"]})],
    }
}

/// A new temporary folder, removed when the value is dropped.
pub fn tempdir() -> TempDir {
    tempfile::Builder::new()
        .prefix("gp-bundle-test-")
        .tempdir()
        .unwrap()
}

/// Extracts a bundle into a new temporary folder, for reading what it holds.
pub fn extract_all(bundle: &Path) -> TempDir {
    let dir = tempdir();
    gp_archive::extract(
        bundle,
        dir.path(),
        &gp_archive::Limits {
            max_ratio: 1_000_000,
            ..gp_archive::Limits::default()
        },
        |_, _, _| {},
    )
    .unwrap();
    dir
}

/// A minimal valid manifest for `game` `conan`, with the given overrides applied on top.
pub fn manifest(overrides: Value) -> Value {
    let mut base = json!({
        "version": 1,
        "panelVersion": "0.1.0",
        "sourceName": NAME,
        "createdAt": "2026-01-01T00:00:00.000Z",
        "game": "conan",
        "include": "all",
        "secretsIncluded": false,
        "server": {
            "name": "{{serverName}}",
            "type": "conan",
            "installDir": "{{serverRoot}}",
            "startScriptPath": "{{serverRoot}}\\start.bat",
            "configPath": "{{serverRoot}}\\config\\ServerSettings.ini",
            "rconPassword": "{{secret:rconPassword}}",
            "updateAppId": "2465200",
        },
        "ports": {},
        "options": {},
        "autoUpdate": false,
        "schedules": [],
        "modLock": [],
        "omitted": { "schedules": 0 },
        "dropped": { "fields": [], "files": [] },
        "secretFields": ["rconPassword"],
    });
    if let (Value::Object(b), Value::Object(o)) = (&mut base, overrides) {
        for (k, v) in o {
            b.insert(k, v);
        }
    }
    base
}

/// Builds a zip bundle from (name, bytes) entries and optional symlinks (name, target). A name ending in '/' is a folder.
pub fn make_zip(files: &[(&str, &[u8])], links: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in files {
        if name.ends_with('/') {
            writer.add_directory(*name, options).unwrap();
        } else {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
    }
    for (name, target) in links {
        writer.add_symlink(*name, *target, options).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// A bundle file with a manifest and the given extra entries, written into `dir`.
pub fn bundle_with(
    dir: &Path,
    name: &str,
    manifest_value: &Value,
    extra: &[(&str, &[u8])],
) -> PathBuf {
    let manifest_text = serde_json::to_string(manifest_value).unwrap();
    let mut files: Vec<(&str, &[u8])> = vec![(MANIFEST_NAME, manifest_text.as_bytes())];
    files.extend_from_slice(extra);
    let path = dir.join(name);
    fs::write(&path, make_zip(&files, &[])).unwrap();
    path
}

/// The entry names of a zip file, as the archive stores them.
pub fn entry_names(bundle: &Path) -> Vec<String> {
    gp_archive::inspect(bundle)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect()
}
