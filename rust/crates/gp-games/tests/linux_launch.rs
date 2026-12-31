//! The packs that have a Linux server must launch it on Linux, with Linux paths.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use serde_json::Value;

fn pack(id: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../../games/{id}.toml"));
    let text = std::fs::read_to_string(path).unwrap();
    serde_json::to_value(toml::from_str::<toml::Value>(&text).unwrap()).unwrap()
}

fn linux_launch(id: &str) -> gp_games::PackLaunch {
    let pack = pack(id);
    assert!(
        gp_games::supports_os(&pack, "linux"),
        "{id} has no Linux launch"
    );
    let mut params = gp_games::Params::new();
    for (key, value) in [
        ("installDir", "/srv/s"),
        ("sessionName", "Home"),
        ("slug", "home"),
    ] {
        params.insert(
            key.into(),
            gp_games::Val::from_json(&Value::from(value)).unwrap(),
        );
    }
    let values = gp_games::resolve_values(&pack, &params).unwrap();
    gp_games::build_launch(&pack, &values, "linux").unwrap()
}

#[test]
fn valheim_runs_the_native_server() {
    let launch = linux_launch("valheim");
    assert_eq!(launch.exe, "./valheim_server.x86_64");
    assert!(
        launch.args.contains(&"/srv/s/saves".to_string()),
        "{:?}",
        launch.args
    );
    assert!(
        launch.args.iter().all(|a| !a.contains('\\')),
        "{:?}",
        launch.args
    );
    assert!(launch
        .env
        .contains(&("LD_LIBRARY_PATH".into(), "/srv/s/linux64".into())));
    assert!(launch.env.contains(&("SteamAppId".into(), "892970".into())));
}

#[test]
fn a_modpack_runs_its_own_run_script() {
    let launch = linux_launch("minecraft-modpack");
    assert_eq!(launch.exe, "sh");
    assert_eq!(
        launch.args,
        ["/srv/s/run.sh", "--nogui", "--universe", "/srv/s/."]
    );
}
