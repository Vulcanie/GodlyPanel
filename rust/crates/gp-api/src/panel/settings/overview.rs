//! The settings overview pages: the panel's setup checklist (Node's `services/setupChecklist.js` `panelChecklist` and `summarise`)
//! and where every server's files are (Node's `services/serverLocations.js`). Both only look; nothing here changes anything.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::schema;
use super::store;
use crate::panel::PanelHost;

fn item(id: &str, status: &str, title: &str, detail: &str, fix: Option<Value>) -> Value {
    json!({
        "id": id,
        "status": status,
        "title": title,
        "detail": detail,
        "fix": fix.unwrap_or(Value::Null),
    })
}

fn to(place: &str) -> Option<Value> {
    Some(json!({ "to": place }))
}

/// Node's `panelChecklist`, with `summarise` added the way the route answers it.
pub async fn checklist(host: &PanelHost) -> Value {
    let dirs = &host.content.dirs;
    let stored = store::current(dirs);
    let resolved = schema::resolved(&stored, &dirs.data_dir);
    let servers = host.content.servers.all().await;
    let mut items = Vec::new();

    items.push(if servers.is_empty() {
        item(
            "servers",
            "todo",
            "Add your first server",
            "Create one from a game's template, or import servers already on this PC.",
            to("create"),
        )
    } else {
        item(
            "servers",
            "ok",
            "You have a server",
            &format!("{} set up.", servers.len()),
            None,
        )
    });

    if servers
        .iter()
        .any(|s| s.get("updateAppId").is_some_and(truthy))
        || servers.is_empty()
    {
        let steamcmd = resolved["paths"]["steamCmdPath"]
            .as_str()
            .is_some_and(|p| Path::new(p).exists());
        items.push(if steamcmd {
            item(
                "steamcmd",
                "ok",
                "SteamCMD is installed",
                "Game servers can be installed and updated.",
                None,
            )
        } else {
            item(
                "steamcmd",
                "warn",
                "SteamCMD isn't installed",
                "It installs and updates most game servers. It is downloaded from Valve once, from Settings.",
                to("settings"),
            )
        });
    }

    let enabled: Vec<String> = host
        .ops
        .destinations
        .list()
        .into_iter()
        .filter(|d| d.enabled)
        .map(|d| d.name)
        .collect();
    items.push(if enabled.is_empty() {
        item(
            "offsite",
            "warn",
            "Backups only exist on this PC",
            "If this drive fails, the backups go with it. Add a folder on another drive, a network share or cloud storage.",
            to("settings"),
        )
    } else {
        item(
            "offsite",
            "ok",
            "Backups are copied off this PC",
            &enabled.join(", "),
            None,
        )
    });

    let open_at_login = stored["startup"]["openAtLogin"].as_bool().unwrap_or(false);
    items.push(if open_at_login {
        item(
            "startup",
            "ok",
            "The panel starts with Windows",
            "Servers set to start automatically come back after a reboot.",
            None,
        )
    } else {
        item(
            "startup",
            "warn",
            "The panel doesn't start with Windows",
            "After a reboot or power cut your servers stay off until someone opens the panel.",
            to("settings"),
        )
    });

    let secrets = store::describe_secrets(dirs);
    let webhook = truthy(&secrets["alertWebhookUrl"]);
    let email = truthy(&stored["notifications"]["email"]["enabled"]);
    let desktop = truthy(&stored["notifications"]["desktop"]);
    let mut parts = Vec::new();
    if desktop {
        parts.push("Windows notifications");
    }
    if webhook {
        parts.push("a webhook");
    }
    if email {
        parts.push("email");
    }
    items.push(if webhook || email || desktop {
        item(
            "alerts",
            "ok",
            "You'll be told when something goes wrong",
            &parts.join(", "),
            None,
        )
    } else {
        item(
            "alerts",
            "warn",
            "Nothing will tell you when a server crashes",
            "Turn on Windows notifications, a Discord/Slack webhook or email.",
            to("settings"),
        )
    });

    let done = items.iter().filter(|i| i["status"] == json!("ok")).count();
    let rank = |s: &str| match s {
        "warn" => 1,
        "todo" => 2,
        _ => 0,
    };
    let worst = items.iter().fold("ok", |w, i| {
        let status = i["status"].as_str().unwrap_or("ok");
        if rank(status) > rank(w) {
            status_name(status)
        } else {
            w
        }
    });
    json!({ "items": items, "done": done, "total": items.len(), "worst": worst })
}

fn status_name(status: &str) -> &'static str {
    match status {
        "warn" => "warn",
        "todo" => "todo",
        _ => "ok",
    }
}

/// Node's JavaScript truthiness for a JSON value.
fn truthy(value: &Value) -> bool {
    crate::routes::truthy(Some(value))
}

/// Node's `normalise`: a folder without trailing separators.
fn normalise(text: &str) -> String {
    text.trim_end_matches(['\\', '/']).to_string()
}

/// Node's `folderOf`: the install folder, else the start script's folder, else the working folder.
fn folder_of(server: &Value) -> Option<String> {
    let text = |key: &str| {
        server
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    if let Some(install) = text("installDir") {
        return Some(normalise(install));
    }
    if let Some(script) = text("startScriptPath") {
        let parent = Path::new(script).parent()?;
        return Some(normalise(&parent.to_string_lossy()));
    }
    text("workingDir").map(normalise)
}

/// Node's `within`: the same folder or inside it, without case.
fn within(child: &str, parent: &str) -> bool {
    let c = normalise(child).to_lowercase();
    let p = normalise(parent).to_lowercase();
    c == p || c.starts_with(&format!("{p}\\")) || c.starts_with(&format!("{p}/"))
}

/// Node's `serverLocations`, from the storage figures the scan has measured.
pub async fn locations(host: &PanelHost) -> Value {
    let dirs = &host.content.dirs;
    let stored = store::current(dirs);
    let resolved = schema::resolved(&stored, &dirs.data_dir);
    let new_root = resolved["paths"]["serversRoot"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let view = storage_view(host).await;
    let servers: Vec<Value> = host.content.servers.all().await;
    let entries: Vec<(Value, Option<String>)> = servers
        .into_iter()
        .map(|server| {
            let folder = folder_of(&server);
            (server, folder)
        })
        .collect();

    let mut rows: Vec<(Option<String>, String, Value)> = Vec::new();
    for (server, folder) in &entries {
        let name = server["name"].as_str().unwrap_or_default().to_string();
        let base = json!({
            "name": name,
            "type": server.get("type").cloned().unwrap_or(Value::Null),
            "createdByPanel": server.get("source").and_then(Value::as_str) == Some("created"),
        });
        let Some(folder) = folder else {
            let mut row = base.as_object().cloned().unwrap_or_default();
            for (k, v) in [
                ("folder", Value::Null),
                ("drive", Value::Null),
                ("exists", json!(false)),
                ("inNewServersFolder", json!(false)),
                ("sharedWith", json!([])),
                ("bytes", Value::Null),
                ("bytesScope", Value::Null),
            ] {
                row.insert(k.into(), v);
            }
            rows.push((None, name, Value::Object(row)));
            continue;
        };
        let shared: Vec<String> = entries
            .iter()
            .filter(|(other, other_folder)| {
                other["name"] != server["name"]
                    && other_folder
                        .as_ref()
                        .is_some_and(|f| f.to_lowercase() == folder.to_lowercase())
            })
            .filter_map(|(other, _)| other["name"].as_str().map(str::to_string))
            .collect();
        let holding = view
            .folders
            .iter()
            .find(|f| f.0.to_lowercase() == folder.to_lowercase())
            .cloned()
            .or_else(|| {
                view.roots
                    .iter()
                    .filter(|r| within(folder, &r.0))
                    .max_by_key(|r| r.0.len())
                    .cloned()
            });
        let scope = holding.as_ref().map(|(path, _)| {
            if !shared.is_empty() {
                "shared"
            } else if path.to_lowercase() == folder.to_lowercase() {
                "folder"
            } else {
                "larger"
            }
        });
        let drive = Path::new(folder)
            .ancestors()
            .last()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty());
        let mut row = base.as_object().cloned().unwrap_or_default();
        row.insert("folder".into(), json!(folder));
        row.insert("drive".into(), drive.map_or(Value::Null, |d| json!(d)));
        row.insert("exists".into(), json!(PathBuf::from(folder).exists()));
        row.insert(
            "inNewServersFolder".into(),
            json!(within(folder, &new_root)),
        );
        row.insert("sharedWith".into(), json!(shared));
        row.insert(
            "bytes".into(),
            holding
                .as_ref()
                .map_or(Value::Null, |(_, bytes)| json!(bytes)),
        );
        row.insert("bytesScope".into(), scope.map_or(Value::Null, |s| json!(s)));
        rows.push((Some(folder.to_lowercase()), name, Value::Object(row)));
    }
    rows.sort_by(|a, b| {
        a.0.clone()
            .unwrap_or_default()
            .cmp(&b.0.clone().unwrap_or_default())
            .then_with(|| a.1.cmp(&b.1))
    });
    let servers: Vec<Value> = rows.into_iter().map(|(_, _, row)| row).collect();
    json!({ "newServersFolder": new_root, "servers": servers })
}

/// The measured folders and roots the storage scan has, as (path, bytes) pairs. Empty until the scan has run.
async fn storage_view(host: &PanelHost) -> StorageFigures {
    let config = host.ops.config.document();
    let settings = crate::ops_routes::storage::storage_settings(&config);
    let runtime = host.ops.runtime.clone();
    let layout = crate::ops_routes::storage::layout(&host.ops, &config).await;
    let view = runtime.storage.snapshot(
        &layout,
        &settings,
        gp_ops::util::ms_now(),
        &gp_ops::disks::SystemDisks,
    );
    StorageFigures {
        roots: view
            .roots
            .iter()
            .map(|r| (r.path.clone(), r.bytes))
            .collect(),
        folders: view
            .folders
            .iter()
            .map(|f| (f.path.clone(), f.bytes))
            .collect(),
    }
}

/// The figures the locations page reads, as (path, bytes).
struct StorageFigures {
    roots: Vec<(String, u64)>,
    folders: Vec<(String, u64)>,
}
