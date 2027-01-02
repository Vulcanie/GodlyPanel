//! The Rust pack renderer and validator against the Node implementation. `tests/golden/render.json` is written by
//! `node scripts/gen-pack-goldens.mjs` from src/server/games/packs.js and packRuntime.js; this test re-runs the same
//! parameter sets (the generator's `paramSets`) and mutations and compares the JSON exactly, key order included.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use gp_games::{
    build_config_files, build_entry_fields, build_install_steps, build_launch, build_stop,
    build_warnings, load_all_packs, quote_argv, resolve_values, supports_os, validate_pack, Params,
    RenderError, Val, Values,
};
use serde_json::{json, Map, Value};

const GOLDEN: &str = include_str!("golden/render.json");
const RUST_ONLY_LINUX: [&str; 4] = ["valheim", "minecraft-modpack", "ark-asa", "dragonwilds"];
const GEN_TOKEN: &str = "GENTOKEN1234567890";
/// The generator's NASTY: `a b "q" \ end\`.
const NASTY: &str = "a b \"q\" \\ end\\";

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("render.json parses")
}

fn games_dir() -> std::path::PathBuf {
    // The crate is rust/crates/gp-games; the packs are at the repo root.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("games")
}

fn base() -> Params {
    let mut p = Params::new();
    p.insert("name".into(), Val::Str("Srv One".into()));
    p.insert("installDir".into(), Val::Str("INSTALL".into()));
    p.insert("slug".into(), Val::Str("srv-one".into()));
    p.insert("steamCmdExe".into(), Val::Str("STEAMCMD".into()));
    p
}

/// The generator's `paramSets(pack)`, in its order: defaults, typed, awkward, ports.
fn param_sets(pack: &Value) -> Vec<(&'static str, Params)> {
    let mut typed = base();
    let mut awkward = base();
    let mut ports = base();
    let fields = pack
        .get("field")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for f in &fields {
        let key = f["key"].as_str().unwrap().to_string();
        if f.get("generate")
            .is_some_and(|g| g.as_i64().unwrap_or(0) != 0)
        {
            typed.insert(key.clone(), Val::Str(GEN_TOKEN.into()));
            awkward.insert(key, Val::Str(GEN_TOKEN.into()));
            continue;
        }
        let num = |v: Option<&Value>, dflt: f64| v.and_then(Value::as_f64).unwrap_or(dflt);
        match f["type"].as_str().unwrap_or("") {
            "int" => {
                typed.insert(key.clone(), Val::Num(num(f.get("min"), 1.0) + 3.0));
                awkward.insert(key, Val::Num(num(f.get("max"), 100.0) + 5.0));
            }
            "bool" => {
                typed.insert(key.clone(), Val::Bool(true));
                awkward.insert(key, Val::Bool(false));
            }
            "enum" => {
                let values = f["values"].as_array().unwrap();
                typed.insert(
                    key.clone(),
                    Val::Str(values.last().unwrap().as_str().unwrap().to_string()),
                );
                awkward.insert(key, Val::Str("not-a-value".into()));
            }
            "ids" => {
                typed.insert(
                    key.clone(),
                    Val::Str(
                        "123, 456 https://steamcommunity.com/sharedfiles/filedetails/?id=789"
                            .into(),
                    ),
                );
                awkward.insert(key, Val::Str("123,123".into()));
            }
            _ => {
                typed.insert(key.clone(), Val::Str("Plain Value 1".into()));
                awkward.insert(key, Val::Str(NASTY.into()));
            }
        }
    }
    let portlist = pack
        .get("port")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for p in &portlist {
        let key = p["key"].as_str().unwrap().to_string();
        let default = p.get("default").and_then(Value::as_f64).unwrap_or(7000.0);
        ports.insert(key.clone(), Val::Num(default + 11.0));
        typed.insert(key, Val::Num(default + 1.0));
    }
    // `{ ...typed, ...ports }`: the ports' values win, every other key is the typed one.
    let mut port_case = typed.clone();
    for (k, v) in ports {
        port_case.insert(k, v);
    }
    vec![
        ("defaults", base()),
        ("typed", typed),
        ("awkward", awkward),
        ("ports", port_case),
    ]
}

/// The defaults case leaves generated fields unset, so Node drew a random token for each. Give the golden's token
/// as the setting (it becomes the value unchanged) after checking it has the shape `randomToken` makes.
fn pin_generated_tokens(pack: &Value, params: &mut Params, golden_values: &Value) {
    let fields = pack
        .get("field")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for f in &fields {
        let Some(len) = f.get("generate").and_then(Value::as_u64) else {
            continue;
        };
        let key = f["key"].as_str().unwrap();
        let token = golden_values[key]
            .as_str()
            .unwrap_or_else(|| panic!("golden has no token for {key}"));
        assert_eq!(token.len() as u64, len, "token length for {key}");
        assert!(
            token.bytes().all(|b| b.is_ascii_alphanumeric()),
            "token alphabet for {key}"
        );
        params.insert(key.to_string(), Val::Str(token.to_string()));
    }
}

/// The output of one render, as the generator writes it. A failing part is `{ error }`; the launch, warnings and
/// install steps fail the whole case, as they do in the generator.
fn render_case(pack: &Value, params: &Params, os: &str) -> Value {
    fn render(pack: &Value, params: &Params, os: &str) -> Result<Value, RenderError> {
        let values: Values = resolve_values(pack, params)?;
        let launch = build_launch(pack, &values, os)?;
        let config_files = match build_config_files(pack, &values) {
            Ok(files) => Value::Array(
                files
                    .iter()
                    .map(|f| json!({ "path": f.path, "content": f.content }))
                    .collect(),
            ),
            Err(e) => json!({ "error": e.message() }),
        };
        let warnings = build_warnings(pack, &values)?;
        let entry = match build_entry_fields(pack, &values) {
            Ok(Some(e)) => e.to_json(),
            Ok(None) => Value::Null,
            Err(e) => json!({ "error": e.message() }),
        };
        let stop = build_stop(pack, &values).map_or(Value::Null, |s| s.to_json());
        let steps = build_install_steps(pack, &values)?;
        let mut launch_json = launch.to_json();
        launch_json
            .as_object_mut()
            .unwrap()
            .insert("commandLine".into(), Value::String(launch.command_line()));
        let mut out = Map::new();
        out.insert("values".into(), values.to_json());
        out.insert("launch".into(), launch_json);
        out.insert("configFiles".into(), config_files);
        out.insert("warnings".into(), json!(warnings));
        out.insert("entry".into(), entry);
        out.insert("stop".into(), stop);
        out.insert(
            "steps".into(),
            Value::Array(steps.iter().map(|s| s.to_json()).collect()),
        );
        Ok(Value::Object(out))
    }
    match render(pack, params, os) {
        Ok(v) => v,
        Err(e) => json!({ "error": e.message() }),
    }
}

/// `serde_json` output with key order: equal strings mean equal JSON including the order of keys.
fn same_json(actual: &Value, expected: &Value) -> bool {
    serde_json::to_string(actual).unwrap() == serde_json::to_string(expected).unwrap()
}

#[test]
fn every_shipped_pack_loads_and_validates_like_node() {
    let packs = load_all_packs(&games_dir()).expect("every shipped pack loads");
    let golden = golden();
    let rendered = golden["rendered"].as_object().unwrap();
    assert_eq!(packs.len(), rendered.len(), "one golden entry per pack");
    for pack in &packs {
        let entry = rendered
            .get(&pack.id)
            .unwrap_or_else(|| panic!("no golden for {}", pack.id));
        let expected: Vec<String> = serde_json::from_value(entry["problems"].clone()).unwrap();
        assert_eq!(
            validate_pack(&pack.value),
            expected,
            "problems of {}",
            pack.id
        );
        assert!(expected.is_empty(), "shipped pack {} has problems", pack.id);
    }
}

#[test]
fn every_case_renders_like_node() {
    let packs = load_all_packs(&games_dir()).expect("every shipped pack loads");
    let golden = golden();
    let rendered = golden["rendered"].as_object().unwrap();
    let mut compared = 0;
    for pack in &packs {
        let entry = &rendered[&pack.id];
        let golden_cases = entry["cases"].as_object().unwrap();
        let mut produced: Vec<String> = Vec::new();
        for os in ["windows", "linux"] {
            // Linux launches added after the Node app was removed: there is no Node output for them (see linux_launch.rs).
            let rust_only = os == "linux" && RUST_ONLY_LINUX.contains(&pack.id.as_str());
            if rust_only
                || !entry["problems"].as_array().unwrap().is_empty()
                || !supports_os(&pack.value, os)
            {
                continue;
            }
            for (label, mut params) in param_sets(&pack.value) {
                let key = format!("{os}/{label}");
                let expected = golden_cases
                    .get(&key)
                    .unwrap_or_else(|| panic!("golden has no case {key} for {}", pack.id));
                if label == "defaults" {
                    // Generated secrets in the defaults case come from Node's crypto: the golden holds that one draw,
                    // so it is given as the setting. The token's shape is checked; the draw itself is tested in render.rs.
                    pin_generated_tokens(&pack.value, &mut params, &expected["values"]);
                }
                let actual = render_case(&pack.value, &params, os);
                assert!(
                    same_json(&actual, expected),
                    "{} {key}:\n  actual   {}\n  expected {}",
                    pack.id,
                    serde_json::to_string(&actual).unwrap(),
                    serde_json::to_string(expected).unwrap()
                );
                produced.push(key);
                compared += 1;
            }
        }
        let mut golden_keys: Vec<&String> = golden_cases.keys().collect();
        golden_keys.sort();
        produced.sort();
        assert_eq!(
            produced.iter().collect::<Vec<_>>(),
            golden_keys,
            "cases of {}",
            pack.id
        );
    }
    assert!(compared > 300, "compared {compared} cases");
}

#[test]
fn invalid_mutations_of_abiotic_match_node() {
    let packs = load_all_packs(&games_dir()).expect("every shipped pack loads");
    let rich = packs
        .iter()
        .find(|p| p.id == "abiotic")
        .expect("abiotic pack")
        .value
        .clone();
    let golden = golden();
    let invalid = golden["invalid"].as_object().unwrap();
    assert_eq!(invalid.len(), 12);
    for (name, expected) in invalid {
        let mut p = rich.clone();
        mutate(name, &mut p);
        let actual = Value::Array(validate_pack(&p).into_iter().map(Value::String).collect());
        assert!(
            same_json(&actual, expected),
            "{name}: actual {actual} expected {expected}"
        );
    }
}

/// The generator's `mutations` table, applied to a copy of the abiotic pack.
fn mutate(name: &str, p: &mut Value) {
    match name {
        "noGameId" => {
            p["game"].as_object_mut().unwrap().remove("id");
        }
        "badFieldType" => p["field"][0]["type"] = json!("wat"),
        "duplicateFieldKey" => {
            let first = p["field"][0].clone();
            p["field"].as_array_mut().unwrap().push(first);
        }
        "badKey" => p["field"][0]["key"] = json!("1bad key"),
        "unknownPlaceholder" => p["launch"]["args"]
            .as_array_mut()
            .unwrap()
            .push(json!("{nope}")),
        "badOsTable" => p["launch"]["beos"] = json!({ "exe": "x" }),
        "absolutePath" => {
            p["config_file"] = json!([{ "path": "/etc/x", "kind": "lines", "lines": ["a"] }])
        }
        "dotdotPath" => {
            p["config_file"] = json!([{ "path": "../x", "kind": "lines", "lines": ["a"] }])
        }
        "badFilter" => p["launch"]["args"]
            .as_array_mut()
            .unwrap()
            .push(json!("{name|shout}")),
        "noLaunch" => {
            p.as_object_mut().unwrap().remove("launch");
        }
        "badSchema" => p["schema"] = json!(99),
        "badPort" => p["port"] = json!([{ "key": "port", "label": "P", "default": 70000 }]),
        other => panic!("unknown mutation {other}"),
    }
}

#[test]
fn quoting_matches_node_for_the_command_line() {
    // The abiotic typed launch: a keyed argument with a space, and a plain one.
    let argv = vec!["-log".to_string(), "-SteamServerName=Srv One".to_string()];
    assert_eq!(quote_argv(&argv), "-log -SteamServerName=\"Srv One\"");
}
