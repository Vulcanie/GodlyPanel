//! What is installed for a server, as Node's `listMods` (modService.js) shows it: a folder listing, the Workshop list in
//! `modlist.txt`, Thunderstore's folder with BepInEx's state, or the mod numbers in an ARK start script. Reads only.

use std::fs;
use std::path::Path;

use gp_mods::{Adapter, ModError, ModTemplate, ServerTarget};
use serde_json::{json, Map, Value};

use crate::content_routes::mods::target::{folder_of, root_of};

const DISABLED: &str = ".disabled";

/// The support block every game with mod support gives (Node's `modSupport`), in Node's key order.
pub fn support_of(template: &ModTemplate) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("supported".into(), Value::Bool(true));
    out.insert("adapter".into(), Value::from(template.adapter.name()));
    out.insert("label".into(), Value::from(template.label));
    out.insert("note".into(), Value::from(template.note));
    out.insert("accepts".into(), json!(template.accepts));
    out.insert("sources".into(), json!(template.sources));
    if let Some(app_id) = template.app_id {
        out.insert("appId".into(), Value::from(app_id));
    }
    if let Some(community) = template.community {
        out.insert("community".into(), Value::from(community));
    }
    out
}

/// The listing for a server with mod support. `target` is None for a game whose mods are in its start script.
pub fn list_mods(
    template: &ModTemplate,
    server: &Value,
    target: Option<&ServerTarget>,
) -> Result<Value, ModError> {
    let mut out = support_of(template);
    match template.adapter {
        Adapter::ScriptIds => {
            let text = crate::content_routes::mods::target::text(server, "startScriptPath");
            let text = if text.is_empty() {
                String::new()
            } else {
                fs::read_to_string(&text).unwrap_or_default()
            };
            let mods: Vec<Value> = script_ids(&text, template.flag)
                .into_iter()
                .map(|id| json!({ "id": id, "name": id, "enabled": true, "type": "id" }))
                .collect();
            out.insert("mods".into(), Value::Array(mods));
        }
        Adapter::Workshop | Adapter::Folder | Adapter::Thunderstore => {
            let dir = target
                .and_then(folder_of)
                .ok_or_else(|| {
                    ModError::bad(
                        "no_folder",
                        "This server has no folder recorded, so mods can't be managed.",
                    )
                })?
                .to_path_buf();
            let mods = if template.adapter == Adapter::Workshop {
                workshop_list(&dir)
            } else {
                folder_list(&dir)
            };
            out.insert("directory".into(), Value::from(path_text(&dir)));
            if template.adapter == Adapter::Thunderstore {
                let root = root_of(server);
                out.insert(
                    "frameworkInstalled".into(),
                    Value::Bool(framework_installed(root.as_deref())),
                );
            }
            out.insert("mods".into(), Value::Array(mods));
        }
    }
    Ok(Value::Object(out))
}

/// A path as JavaScript's `String(path)` shows it on this platform.
fn path_text(path: &Path) -> String {
    path.display().to_string()
}

/// BepInEx is in place when its core folder or its doorstop DLL is.
pub fn framework_installed(root: Option<&Path>) -> bool {
    let Some(root) = root else { return false };
    root.join("BepInEx").join("core").exists() || root.join("winhttp.dll").exists()
}

/// One entry per name in a mods folder. A turned-off mod carries ".disabled" on its name.
fn folder_list(dir: &Path) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut mods: Vec<(String, Value)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let disabled = name.ends_with(DISABLED);
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let stat = fs::metadata(&path).ok();
        let modified = stat
            .as_ref()
            .and_then(|s| s.modified().ok())
            .map(|t| Value::from(gp_fs::time::iso_millis(t)))
            .unwrap_or(Value::Null);
        let shown = if disabled {
            name[..name.len() - DISABLED.len()].to_owned()
        } else {
            name.clone()
        };
        let value = json!({
            "id": name,
            "name": shown,
            "enabled": !disabled,
            "type": if is_dir { "folder" } else { "file" },
            "sizeBytes": size_of(&path),
            "modified": modified,
        });
        mods.push((shown.to_lowercase(), value));
    }
    // Node sorts by name with localeCompare; a case-insensitive order is what that gives for these names.
    mods.sort_by(|a, b| a.0.cmp(&b.0));
    mods.into_iter().map(|(_, v)| v).collect()
}

/// The bytes under a path (a file, or every file under a folder). Missing or unreadable parts count as nothing.
fn size_of(path: &Path) -> u64 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries.flatten().map(|e| size_of(&e.path())).sum()
}

/// The name a modlist.txt line gives: its base name without the leading asterisk, lower case.
fn listed_name(line: &str) -> String {
    base_name(line.trim().trim_start_matches('*')).to_lowercase()
}

/// The last part of a path that may use either slash.
fn base_name(text: &str) -> String {
    let normal = text.replace('\\', "/");
    normal.rsplit('/').next().unwrap_or("").to_owned()
}

fn read_modlist(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("modlist.txt"))
        .unwrap_or_default()
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The Workshop mods: the .pak files in the folder, enabled when listed, then any listed file that is missing.
fn workshop_list(dir: &Path) -> Vec<Value> {
    let lines = read_modlist(dir);
    let enabled: Vec<String> = lines.iter().map(|l| listed_name(l)).collect();
    let mut mods: Vec<Value> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for item in folder_list(dir) {
        let is_pak = item["type"] == "file"
            && item["name"]
                .as_str()
                .is_some_and(|n| n.to_lowercase().ends_with(".pak"));
        if !is_pak {
            continue;
        }
        let name = item["name"].as_str().unwrap_or_default().to_owned();
        let on = enabled.contains(&name.to_lowercase());
        let mut value = item.clone();
        value["enabled"] = Value::Bool(on);
        value["missing"] = Value::Bool(false);
        names.push(name.to_lowercase());
        mods.push(value);
    }
    for line in &lines {
        let name = listed_name(line);
        if names.contains(&name) {
            continue;
        }
        let shown = base_name(line.trim_start_matches('*'));
        mods.push(json!({
            "id": shown,
            "name": shown,
            "enabled": true,
            "type": "file",
            "sizeBytes": 0,
            "modified": Value::Null,
            "missing": true,
        }));
    }
    mods
}

/// The mod numbers in a start script: `?GameModIds=` for ARK Survival Evolved, `-mods=` for Ascended.
pub fn script_ids(text: &str, flag: Option<&str>) -> Vec<String> {
    let found = if flag == Some("GameModIds") {
        after_marker(text, "?GameModIds=")
    } else {
        after_marker(text, "-mods=")
    };
    found
        .map(|ids| {
            ids.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The digits and commas after the first case-insensitive `marker` (ARK's flags are read the same way Node reads them).
fn after_marker(text: &str, marker: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find(&marker.to_ascii_lowercase())? + marker.len();
    let rest = &text[at..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == ','))
        .unwrap_or(rest.len());
    Some(rest[..end].to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn script_ids_read_both_flags() {
        let ark = "start \"Map\" ShooterGameServer.exe TheIsland?listen?GameModIds=731604991,889745138?SessionName=x";
        assert_eq!(
            script_ids(ark, Some("GameModIds")),
            vec!["731604991", "889745138"]
        );
        let asa = "ArkAscendedServer.exe TheIsland_WP -log -mods=930404,931999\r\n";
        assert_eq!(script_ids(asa, Some("-mods")), vec!["930404", "931999"]);
        assert!(script_ids("nothing here", Some("-mods")).is_empty());
    }

    #[test]
    fn listed_names_ignore_asterisk_folder_and_case() {
        assert_eq!(listed_name("*Cool.pak"), "cool.pak");
        assert_eq!(listed_name("  *Sub\\Other.PAK  "), "other.pak");
    }

    #[test]
    fn folder_listing_marks_disabled_mods_and_skips_dot_names() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("B.jar"), b"12345").unwrap();
        fs::write(dir.path().join("a.jar.disabled"), b"1").unwrap();
        fs::write(dir.path().join(".hidden"), b"x").unwrap();
        fs::create_dir(dir.path().join("Folder")).unwrap();
        fs::write(dir.path().join("Folder").join("f.txt"), b"abc").unwrap();
        let mods = folder_list(dir.path());
        let names: Vec<&str> = mods.iter().map(|m| m["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["a.jar", "B.jar", "Folder"]);
        assert_eq!(mods[0]["enabled"], false);
        assert_eq!(mods[0]["id"], "a.jar.disabled");
        assert_eq!(mods[1]["sizeBytes"], 5);
        assert_eq!(mods[2]["type"], "folder");
        assert_eq!(mods[2]["sizeBytes"], 3);
    }
}
