#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::Path;

use gp_bundle::{import, inspect, Include};
use serde_json::json;

use common::*;

/// `tests/fixtures/node-export.gpserver`: written by the Node panel's own exporter (`exportServer`, include `all`, passwords
/// left out) from a server called "Bundle Test" with one password, one port-less record, one option, one schedule and one
/// mod. Its manifest has panelVersion 0.1.0-alpha.25.
fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/node-export.gpserver")
}

#[test]
fn the_node_bundle_is_read_as_the_node_panel_wrote_it() {
    let info = inspect(&fixture(), &catalog()).unwrap();
    assert_eq!(info.manifest.version, 1);
    assert_eq!(
        info.manifest.panel_version.as_deref(),
        Some("0.1.0-alpha.25")
    );
    assert_eq!(info.manifest.source_name.as_deref(), Some(NAME));
    assert_eq!(info.manifest.game, "conan");
    assert_eq!(info.manifest.include, Include::All);
    assert!(!info.manifest.secrets_included);
    assert_eq!(
        info.manifest.secret_fields,
        vec!["rconPassword".to_string()]
    );
    assert_eq!(
        info.manifest.dropped_fields,
        vec!["steamCmdPath".to_string()]
    );
    assert_eq!(
        info.manifest.server["rconPassword"],
        "{{secret:rconPassword}}"
    );
    assert_eq!(info.manifest.server["installDir"], "{{serverRoot}}");
    assert_eq!(info.manifest.mod_lock.len(), 1);
    assert_eq!(info.manifest.schedules.len(), 1);
    // The Node manifest has no `scrubbed` list; the Rust-only field reads as empty.
    assert!(info.manifest.scrubbed.is_empty());
    assert!(info
        .warnings
        .iter()
        .any(|w| w == "New passwords will be made for: rconPassword."));

    let names: Vec<&str> = info.entries.iter().map(|e| e.name.as_str()).collect();
    for expected in [
        ".godlypanel-bundle.json",
        "start.bat",
        "config/ServerSettings.ini",
        "config/Game.ini",
        "saves/world.sav",
        "bin/game.bin",
        "ConanSandbox/Mods/mod.pak",
    ] {
        assert!(names.contains(&expected), "{expected} in {names:?}");
    }
}

#[test]
fn the_node_bundle_imports_into_a_new_server() {
    let parent = tempdir();
    let p = plan(parent.path(), "Fixture Copy");
    let report = import(&fixture(), &p, &lax_limits(), |_| {}).unwrap();

    let dest = parent.path().join("fixture-copy");
    assert_eq!(report.dest, dest);
    assert!(
        !report.needs_game_download,
        "an all bundle carries the game"
    );
    assert_eq!(report.generated_secrets, vec!["rconPassword".to_string()]);

    // Tokens are filled in every file the record names, with this folder and the new name.
    let start = fs::read_to_string(dest.join("start.bat")).unwrap();
    assert!(start.contains(&dest.display().to_string()), "{start}");
    assert!(!start.contains("{{"), "{start}");

    let settings = fs::read_to_string(dest.join("config").join("ServerSettings.ini")).unwrap();
    assert!(
        settings.contains(&format!("{}\\saves", dest.display())),
        "{settings}"
    );
    assert!(!settings.contains("{{"), "{settings}");
    assert!(!settings.contains("Sup3rSecretRcon"), "{settings}");

    let game_ini = fs::read_to_string(dest.join("config").join("Game.ini")).unwrap();
    assert!(
        !game_ini.contains("{{") && !game_ini.contains("Sup3rSecretRcon"),
        "{game_ini}"
    );

    // The same password goes into every place the same field was (one password per field).
    let password = report.server["rconPassword"].as_str().unwrap().to_string();
    assert!(settings.contains(&password), "{settings}");
    assert!(game_ini.contains(&password), "{game_ini}");
    assert_eq!(password.len(), 16);

    assert!(dest.join("saves").join("world.sav").is_file());
    assert!(dest.join("bin").join("game.bin").is_file());
    assert!(dest
        .join("ConanSandbox")
        .join("Mods")
        .join("mod.pak")
        .is_file());

    // The record: this import's name, folder, and source; the panel's own fields.
    let server = &report.server;
    assert_eq!(server["name"], "Fixture Copy");
    assert_eq!(server["installDir"], json!(dest.display().to_string()));
    assert_eq!(server["source"], "created");
    assert_eq!(server["autoUpdate"], false);
    assert_eq!(server["steamCmdPath"], "C:\\Panel\\steamcmd.exe");
    assert_eq!(server["port"], 7777);
    assert!(report.port_changes.is_empty());

    // The rest goes back to the caller: options (autoStart off), schedules named for this server, and the mod list.
    assert_eq!(report.options["autoStart"], false);
    assert_eq!(report.schedules.len(), 1);
    assert_eq!(report.schedules[0]["servers"], json!(["Fixture Copy"]));
    assert_eq!(report.mod_lock.len(), 1);
    assert!(!report.auto_update);
    assert!(report
        .warnings
        .iter()
        .any(|w| w == "New passwords were made for: rconPassword."));

    let marker: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dest.join(".godlypanel-server.json")).unwrap())
            .unwrap();
    assert_eq!(marker["name"], "Fixture Copy");
    assert!(!dest.join(".godlypanel-bundle.json").exists());
}

#[test]
fn a_second_import_of_the_same_bundle_gets_its_own_passwords() {
    let parent = tempdir();
    let first = import(
        &fixture(),
        &plan(parent.path(), "First"),
        &lax_limits(),
        |_| {},
    )
    .unwrap();
    let second = import(
        &fixture(),
        &plan(parent.path(), "Second"),
        &lax_limits(),
        |_| {},
    )
    .unwrap();
    assert_ne!(first.server["rconPassword"], second.server["rconPassword"]);
}
