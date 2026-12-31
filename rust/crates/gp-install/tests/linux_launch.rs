//! A pack's Linux program must resolve to a file in the install folder, not to a command looked up on PATH.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use serde_json::{Map, Value};

#[cfg(unix)]
#[test]
fn valheim_launches_the_program_in_its_install_folder() {
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games");
    let packs = gp_games::load_all_packs(&games).unwrap();
    let pack = packs.iter().find(|p| p.id == "valheim").unwrap();
    let mut raw = Map::new();
    for (key, value) in [
        ("installDir", "/srv/s"),
        ("sessionName", "Home"),
        ("slug", "home"),
    ] {
        raw.insert(key.into(), Value::from(value));
    }
    let plan =
        gp_install::plan::plan_pack(&pack.value, &raw, Path::new("/srv/s"), "linux").unwrap();
    assert_eq!(plan.launch.exe, "/srv/s/valheim_server.x86_64");
}

/// The panel finds a running server by its program's file name, which on Linux keeps the `.x86_64`.
#[cfg(unix)]
#[test]
fn valheim_is_recorded_under_its_linux_program_name() {
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games");
    let packs = gp_games::load_all_packs(&games).unwrap();
    let pack = packs.iter().find(|p| p.id == "valheim").unwrap();
    let mut raw = Map::new();
    for (key, value) in [
        ("installDir", "/srv/s"),
        ("sessionName", "Home"),
        ("slug", "home"),
    ] {
        raw.insert(key.into(), Value::from(value));
    }
    let plan =
        gp_install::plan::plan_pack(&pack.value, &raw, Path::new("/srv/s"), "linux").unwrap();
    assert_eq!(
        gp_install::plan::process_name(&pack.value, &plan),
        "valheim_server.x86_64"
    );
}

/// `run.sh` hands over to Java with relative paths only. The panel knows the process by the name `java` and by a
/// command line that names the server's folder (`--universe` pointing where the worlds already are).
#[cfg(unix)]
#[test]
fn a_modpack_can_be_recognised_while_it_runs() {
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games");
    let packs = gp_games::load_all_packs(&games).unwrap();
    let pack = packs.iter().find(|p| p.id == "minecraft-modpack").unwrap();
    let mut raw = Map::new();
    for (key, value) in [
        ("installDir", "/srv/s"),
        ("sessionName", "Home"),
        ("slug", "home"),
    ] {
        raw.insert(key.into(), Value::from(value));
    }
    let plan =
        gp_install::plan::plan_pack(&pack.value, &raw, Path::new("/srv/s"), "linux").unwrap();
    assert_eq!(
        plan.launch.args,
        "/srv/s/run.sh --nogui --universe /srv/s/."
    );
    assert_eq!(gp_install::plan::process_name(&pack.value, &plan), "java");
}

/// ARK has no Linux server: the Windows one runs under Wine, so the panel must fetch the Windows files, and know the
/// running program by the name Wine gives it.
#[cfg(unix)]
#[test]
fn ark_runs_the_windows_server_under_wine() {
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games");
    let packs = gp_games::load_all_packs(&games).unwrap();
    let pack = packs.iter().find(|p| p.id == "ark-asa").unwrap();
    assert!(gp_games::supports_os(&pack.value, "linux"));
    let mut raw = Map::new();
    for (key, value) in [
        ("installDir", "/srv/a"),
        ("sessionName", "Home"),
        ("slug", "home"),
        ("name", "Home"),
        ("rconPassword", "x"),
    ] {
        raw.insert(key.into(), Value::from(value));
    }
    let dir = Path::new("/srv/a");
    let plan = gp_install::plan::plan_pack(&pack.value, &raw, dir, "linux").unwrap();
    assert!(
        plan.launch
            .args
            .starts_with("/srv/a/ShooterGame/Binaries/Win64/ArkAscendedServer.exe "),
        "{}",
        plan.launch.args
    );
    assert!(!plan.launch.args.contains('\\'), "{}", plan.launch.args);
    assert!(plan
        .launch
        .env
        .contains(&("WINEPREFIX".into(), "/srv/a/.wine".into())));
    assert_eq!(
        gp_install::plan::process_name(&pack.value, &plan),
        "ArkAscendedServer.exe"
    );
    let entry = gp_install::plan::pack_entry(&pack.value, &plan, &raw, dir, "", "").unwrap();
    assert_eq!(entry["steamPlatform"], "windows");
}
