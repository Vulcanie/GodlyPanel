#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use gp_bundle::{
    export, import, inspect, ExportOptions, ImportProgress, Include, MANIFEST_NAME, MARKER_NAME,
};

use common::*;

#[test]
fn export_then_import_round_trips_with_secrets_off() {
    let src = tempdir();
    let root = src.path().join("servers").join("bundle-test");
    build_server(&root);
    let out = tempdir();
    let bundle = out.path().join("bundle-test.gpserver");

    let report = export(
        &export_spec(&root, Include::All, false),
        &bundle,
        &ExportOptions::default(),
    )
    .unwrap();

    // What the export leaves out: the trash, the .bak file, the control files, and the big text file it cannot scrub.
    let names = entry_names(&bundle);
    assert!(names.iter().any(|n| n == MANIFEST_NAME));
    assert!(
        !names.iter().any(|n| n.contains(".godlypanel-trash")),
        "{names:?}"
    );
    assert!(!names.iter().any(|n| n.ends_with(".bak")), "{names:?}");
    assert!(!names.iter().any(|n| n == "big.log"), "{names:?}");
    assert_eq!(report.skipped_unscrubbed, vec!["big.log".to_string()]);
    assert!(
        report.scrubbed.iter().any(|r| r == "notes/readme.txt"),
        "{report:?}"
    );
    assert_eq!(report.secret_fields, vec!["rconPassword".to_string()]);
    assert!(
        report.dropped_fields.iter().any(|f| f == "steamCmdPath"),
        "{report:?}"
    );
    assert!(
        report
            .dropped_fields
            .iter()
            .any(|f| f == "options.backup.paths[0].path"),
        "{report:?}"
    );
    assert_eq!(report.omitted_schedules, 1);

    // Nothing of this PC or the password is in the extracted files.
    let extracted = extract_all(&bundle);
    let readme = fs::read_to_string(extracted.path().join("notes").join("readme.txt")).unwrap();
    assert!(!readme.contains(SECRET), "{readme}");
    assert!(readme.contains("{{secret:rconPassword}}"), "{readme}");
    assert!(readme.contains("{{serverRoot}}"), "{readme}");
    let config =
        fs::read_to_string(extracted.path().join("config").join("ServerSettings.ini")).unwrap();
    assert!(!config.contains(SECRET) && !config.contains(&root.display().to_string()));

    // The manifest keeps the name and the password as tokens.
    let info = inspect(&bundle, &catalog()).unwrap();
    assert_eq!(info.manifest.game, "conan");
    assert_eq!(info.manifest.include, Include::All);
    assert!(!info.manifest.secrets_included);
    assert_eq!(info.manifest.server["name"], "{{serverName}}");
    assert_eq!(
        info.manifest.server["rconPassword"],
        "{{secret:rconPassword}}"
    );
    assert!(info.manifest.server.get("id").is_none());
    assert!(info.manifest.server.get("steamCmdPath").is_none());
    assert_eq!(info.manifest.schedules.len(), 1);
    assert_eq!(
        info.manifest.schedules[0]["servers"],
        serde_json::json!(["{{serverName}}"])
    );

    // Import into a new folder.
    let parent = tempdir();
    let imported = import(
        &bundle,
        &plan(parent.path(), "Copy Of It"),
        &lax_limits(),
        |_| {},
    )
    .unwrap();
    let dest = parent.path().join("copy-of-it");
    assert_eq!(imported.dest, dest);
    assert_eq!(imported.generated_secrets, vec!["rconPassword".to_string()]);
    assert!(
        !imported.needs_game_download,
        "an all bundle carries the game"
    );
    assert!(imported
        .warnings
        .iter()
        .any(|w| w.starts_with("New passwords were made for: rconPassword")));

    let new_start = fs::read_to_string(dest.join("start.bat")).unwrap();
    assert!(
        new_start.contains(&dest.display().to_string()),
        "{new_start}"
    );
    assert!(!new_start.contains("{{"), "{new_start}");
    let new_config = fs::read_to_string(dest.join("config").join("ServerSettings.ini")).unwrap();
    assert!(!new_config.contains(SECRET), "{new_config}");
    assert!(!new_config.contains("{{"), "{new_config}");
    assert!(
        new_config.contains(&format!("{}\\saves", dest.display())),
        "{new_config}"
    );
    assert!(
        new_config.contains("ServerName=Copy Of It")
            || new_config.contains("ServerName=Bundle Test")
    );
    let new_readme = fs::read_to_string(dest.join("notes").join("readme.txt")).unwrap();
    assert!(!new_readme.contains("{{"), "{new_readme}");
    assert!(dest.join("bin").join("game.bin").is_file());
    assert!(dest
        .join("ConanSandbox")
        .join("Mods")
        .join("mod.pak")
        .is_file());
    assert!(!dest.join(MANIFEST_NAME).exists());
    assert!(!dest.join("big.log").exists());

    let marker: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dest.join(MARKER_NAME)).unwrap()).unwrap();
    assert_eq!(marker["name"], "Copy Of It");

    let server = &imported.server;
    assert_eq!(server["name"], "Copy Of It");
    assert_eq!(
        server["installDir"],
        serde_json::json!(dest.display().to_string())
    );
    assert_eq!(server["source"], "created");
    assert_eq!(server["autoUpdate"], false);
    assert_eq!(server["steamCmdPath"], "C:\\Panel\\steamcmd.exe");
    assert_eq!(server["port"], 7777);
    let password = server["rconPassword"].as_str().unwrap();
    assert_eq!(password.len(), 16);
    assert_ne!(password, SECRET);
    assert!(!password.contains('{'));
    assert_eq!(imported.options["autoStart"], false);
    assert_eq!(imported.options["autoRestart"], true);
    assert_eq!(imported.schedules.len(), 1);
    assert_eq!(
        imported.schedules[0]["servers"],
        serde_json::json!(["Copy Of It"])
    );
    assert_eq!(imported.mod_lock.len(), 1);
    assert!(imported.port_changes.is_empty());
}

#[test]
fn secrets_on_keeps_the_password_and_the_paths_are_still_tokens() {
    let src = tempdir();
    let root = src.path().join("bundle-test");
    build_server(&root);
    let out = tempdir();
    let bundle = out.path().join("with-secrets.gpserver");
    let report = export(
        &export_spec(&root, Include::All, true),
        &bundle,
        &ExportOptions::default(),
    )
    .unwrap();
    assert!(
        report.skipped_unscrubbed.is_empty(),
        "secrets on never skips: {report:?}"
    );

    let extracted = extract_all(&bundle);
    let config =
        fs::read_to_string(extracted.path().join("config").join("ServerSettings.ini")).unwrap();
    assert!(config.contains(SECRET), "{config}");
    assert!(config.contains("{{serverRoot}}"), "{config}");
    let readme = fs::read_to_string(extracted.path().join("notes").join("readme.txt")).unwrap();
    assert!(
        readme.contains(SECRET),
        "a walked file is copied as it is with secrets on: {readme}"
    );

    let info = inspect(&bundle, &catalog()).unwrap();
    assert!(info.manifest.secrets_included);
    assert!(
        !info.warnings.iter().any(|w| w.contains("passwords")),
        "{:?}",
        info.warnings
    );

    let parent = tempdir();
    let imported = import(&bundle, &plan(parent.path(), "Kept"), &lax_limits(), |_| {}).unwrap();
    assert!(imported.generated_secrets.is_empty());
    assert_eq!(imported.server["rconPassword"], SECRET);
    let dest = parent.path().join("kept");
    let new_config = fs::read_to_string(dest.join("config").join("ServerSettings.ini")).unwrap();
    assert!(new_config.contains(SECRET));
    assert!(new_config.contains(&dest.display().to_string()));
}

#[test]
fn progress_reports_each_phase_in_order() {
    let src = tempdir();
    let root = src.path().join("bundle-test");
    build_server(&root);
    let out = tempdir();
    let bundle = out.path().join("p.gpserver");
    export(
        &export_spec(&root, Include::All, false),
        &bundle,
        &ExportOptions::default(),
    )
    .unwrap();

    let parent = tempdir();
    let mut phases: Vec<String> = Vec::new();
    import(
        &bundle,
        &plan(parent.path(), "Phases"),
        &lax_limits(),
        |p| {
            let label = match p {
                ImportProgress::Checking => "checking".to_string(),
                ImportProgress::Extracting { .. } => "extracting".to_string(),
                ImportProgress::Registering => "registering".to_string(),
                ImportProgress::Done => "done".to_string(),
            };
            if phases.last() != Some(&label) {
                phases.push(label);
            }
        },
    )
    .unwrap();
    assert_eq!(
        phases,
        vec!["checking", "extracting", "registering", "done"]
    );
}

#[test]
fn an_export_refuses_what_the_panel_refuses() {
    let src = tempdir();
    let root = src.path().join("bundle-test");
    build_server(&root);
    let out = tempdir();
    let bundle = out.path().join("refused.gpserver");
    let opts = ExportOptions::default();

    let mut spec = export_spec(&root, Include::All, false);
    spec.running = true;
    assert_eq!(
        export(&spec, &bundle, &opts).unwrap_err().code(),
        "server_running"
    );
    assert_eq!(export(&spec, &bundle, &opts).unwrap_err().status(), 409);

    let mut spec = export_spec(&root, Include::All, false);
    spec.shared_install = true;
    assert_eq!(
        export(&spec, &bundle, &opts).unwrap_err().code(),
        "shared_install"
    );

    let mut spec = export_spec(&root, Include::All, false);
    spec.exportable = false;
    assert_eq!(
        export(&spec, &bundle, &opts).unwrap_err().code(),
        "not_exportable"
    );

    let mut spec = export_spec(&root, Include::Saves, false);
    spec.record.remove("updateAppId");
    assert_eq!(
        export(&spec, &bundle, &opts).unwrap_err().code(),
        "saves_unsupported"
    );

    let spec = export_spec(&root, Include::All, false);
    let full = ExportOptions {
        free_bytes: Some(Box::new(|_: &std::path::Path| Some(1u64))),
    };
    let err = export(&spec, &bundle, &full).unwrap_err();
    assert_eq!(err.code(), "disk_full");
    assert_eq!(err.status(), 507);
    assert!(
        !bundle.exists(),
        "nothing is written when the room check fails"
    );
    assert!(
        fs::read_dir(out.path()).unwrap().next().is_none(),
        "no staging folder is left behind"
    );

    // An existing output file is never replaced.
    fs::write(&bundle, b"keep me").unwrap();
    let err = export(&export_spec(&root, Include::All, false), &bundle, &opts).unwrap_err();
    assert_eq!(err.code(), "already_exists");
    assert_eq!(fs::read(&bundle).unwrap(), b"keep me");
}

#[test]
fn the_export_never_changes_the_server_folder() {
    let src = tempdir();
    let root = src.path().join("bundle-test");
    build_server(&root);
    let before = fs::read(root.join("config").join("ServerSettings.ini")).unwrap();
    let out = tempdir();
    export(
        &export_spec(&root, Include::All, false),
        &out.path().join("x.gpserver"),
        &ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(root.join("config").join("ServerSettings.ini")).unwrap(),
        before
    );
    assert!(fs::read_dir(out.path()).unwrap().all(|e| {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        name == "x.gpserver"
    }));
}

#[test]
fn a_big_binary_file_is_copied_as_it_is_and_a_big_text_file_only_with_secrets_on() {
    let src = tempdir();
    let root = src.path().join("bundle-test");
    build_server(&root);
    write(&root, "saves/huge.dat", &vec![0u8; 2 * 1024 * 1024]);
    let out = tempdir();

    let off = out.path().join("off.gpserver");
    let report = export(
        &export_spec(&root, Include::All, false),
        &off,
        &ExportOptions::default(),
    )
    .unwrap();
    let names = entry_names(&off);
    assert!(
        names.iter().any(|n| n == "saves/huge.dat"),
        "a binary is not a text file, so it goes in: {names:?}"
    );
    assert!(report
        .skipped_unscrubbed
        .iter()
        .all(|r| r != "saves/huge.dat"));

    let on = out.path().join("on.gpserver");
    let report = export(
        &export_spec(&root, Include::All, true),
        &on,
        &ExportOptions::default(),
    )
    .unwrap();
    assert!(
        entry_names(&on).iter().any(|n| n == "big.log"),
        "with secrets on nothing is scrubbed, so nothing is skipped"
    );
    assert!(report.skipped_unscrubbed.is_empty());
}
