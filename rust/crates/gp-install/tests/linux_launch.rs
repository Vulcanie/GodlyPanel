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
