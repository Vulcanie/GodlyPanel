//! `GET /api/server/:serverName/checklist`: what is worth doing so one server keeps running and people can reach it (Node's
//! `services/setupChecklist.js`, `serverChecklist` and `summarise`). It only looks; nothing here changes anything.

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Path as UrlPath, RawQuery, State};
use axum::response::Response;
use chrono::{DateTime, Local, Utc};
use gp_process::options::OptionsStore;
use serde_json::{json, Value};

use super::access::{name_of, operator_and_server};
use crate::panel::PanelHost;
use crate::routes::{json_response, Caller};

const DAY_MS: i64 = 86_400_000;

/// One line of the checklist: where it stands, what it says and where to go to change it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: &'static str,
    pub status: &'static str,
    pub title: String,
    pub detail: String,
    /// The settings tab to open, as Node's `fix: { tab }`.
    pub tab: Option<&'static str>,
}

impl Item {
    fn new(
        id: &'static str,
        status: &'static str,
        title: &str,
        detail: &str,
        tab: Option<&'static str>,
    ) -> Item {
        Item {
            id,
            status,
            title: title.to_string(),
            detail: detail.to_string(),
            tab,
        }
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "status": self.status,
            "title": self.title,
            "detail": self.detail,
            "fix": self.tab.map(|tab| json!({ "tab": tab })),
        })
    }
}

/// The worst status of a checklist, weighed as Node's `summarise` does (`info` counts as fine).
fn weight(status: &str) -> u8 {
    match status {
        "warn" => 1,
        "todo" => 2,
        _ => 0,
    }
}

/// Node's `summarise`: how many lines are done, how many there are, and the worst status among them.
pub fn summarise(items: &[Item]) -> (usize, usize, &'static str) {
    let done = items.iter().filter(|i| i.status == "ok").count();
    let mut worst = "ok";
    for item in items {
        if weight(item.status) > weight(worst) {
            worst = match item.status {
                "warn" => "warn",
                "todo" => "todo",
                _ => worst,
            };
        }
    }
    (done, items.len(), worst)
}

/// A non-empty string field of the record.
fn non_empty(server: &Value, key: &str) -> Option<String> {
    server
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Node's `toLocaleString()` of a time, as an English locale shows it in local time.
fn locale_time(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|at| {
            at.with_timezone(&Local)
                .format("%-m/%-d/%Y, %-I:%M:%S %p")
                .to_string()
        })
        .unwrap_or_default()
}

/// The lines for one server. `with_firewall` is Node's `?firewall=0` switch (reading the firewall takes a moment).
pub async fn items(host: &PanelHost, server: &Value, with_firewall: bool) -> Vec<Item> {
    let mut out = Vec::new();
    let name = name_of(server);

    let missing: Vec<String> = [
        non_empty(server, "startScriptPath"),
        non_empty(server, "installDir"),
    ]
    .into_iter()
    .flatten()
    .filter(|p| !Path::new(p).exists())
    .collect();
    if missing.is_empty() {
        let dir = non_empty(server, "installDir").unwrap_or_default();
        out.push(Item::new(
            "files",
            "ok",
            "Its files are where the panel expects",
            &dir,
            None,
        ));
    } else {
        out.push(Item::new(
            "files",
            "todo",
            "Some of its files are missing",
            &missing.join(", "),
            Some("config"),
        ));
    }

    // Node: no save folders chosen (or the backup setup cannot be read) is a warning; otherwise the newest backup decides.
    let overview = host.ops.overview(&name).await.ok();
    let specs_empty = overview.as_ref().is_none_or(|o| o.specs.is_empty());
    if specs_empty {
        out.push(Item::new(
            "backup-setup",
            "warn",
            "No save folders are chosen for backups",
            "Choose the folders that hold this server's world.",
            Some("backups"),
        ));
    } else {
        let newest = overview
            .as_ref()
            .and_then(|o| o.backups.first())
            .and_then(|b| DateTime::parse_from_rfc3339(&b.created_at).ok())
            .map_or(0, |at| at.timestamp_millis());
        if newest == 0 {
            out.push(Item::new(
                "backup-made",
                "warn",
                "It has never been backed up",
                "Take one now, or schedule them.",
                Some("backups"),
            ));
        } else if Utc::now().timestamp_millis() - newest > 7 * DAY_MS {
            out.push(Item::new(
                "backup-made",
                "warn",
                "Its last backup is more than a week old",
                &locale_time(newest),
                Some("backups"),
            ));
        } else {
            out.push(Item::new(
                "backup-made",
                "ok",
                "It has a recent backup",
                &locale_time(newest),
                None,
            ));
        }
    }

    let options = OptionsStore::new(
        host.state
            .dirs
            .data_dir
            .join("state")
            .join("server-options.json"),
    )
    .get(&name);
    if options.auto_restart {
        out.push(Item::new(
            "recovery",
            "ok",
            "It restarts itself if it crashes",
            "",
            None,
        ));
    } else {
        out.push(Item::new(
            "recovery",
            "warn",
            "It won't restart itself if it crashes",
            "Turn on crash recovery so a crash at night doesn't keep it down until morning.",
            Some("automation"),
        ));
    }

    let has_port =
        crate::routes::truthy(server.get("port")) || crate::routes::truthy(server.get("queryPort"));
    if with_firewall && has_port {
        if let Some(players) = host.get::<crate::panel::players::PlayersHost>() {
            let report = crate::panel::players::firewall_report(&players, server, false).await;
            out.extend(firewall_item(&report));
        }
    }
    out
}

/// The firewall line from a firewall report (Node: nothing on a system the panel cannot read the firewall of).
fn firewall_item(report: &Value) -> Option<Item> {
    if report["unsupported"] == json!(true) {
        return None;
    }
    let ports = |key: &str| -> String {
        report[key]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|p| {
                        format!(
                            "{}/{}",
                            p["port"],
                            p["protocol"].as_str().unwrap_or_default()
                        )
                    })
                    .collect::<Vec<String>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    Some(if report["readable"] != json!(true) {
        Item::new(
            "firewall",
            "info",
            "Couldn't check Windows Firewall",
            report["error"].as_str().unwrap_or_default(),
            Some("network"),
        )
    } else if report["allOpen"] == json!(true) {
        Item::new(
            "firewall",
            "ok",
            "Windows Firewall lets players in",
            &ports("ports"),
            Some("network"),
        )
    } else {
        Item::new(
            "firewall",
            "todo",
            "Windows Firewall may be blocking players",
            &format!("No rule covers {}.", ports("missing")),
            Some("network"),
        )
    })
}

/// `GET /api/server/:serverName/checklist`.
pub async fn show(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let server = match operator_and_server(&host, &caller, &name, "server.control").await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let with_firewall = !query
        .unwrap_or_default()
        .split('&')
        .any(|pair| pair == "firewall=0");
    let lines = items(&host, &server, with_firewall).await;
    let (done, total, worst) = summarise(&lines);
    json_response(
        200,
        &json!({
            "items": lines.iter().map(Item::json).collect::<Vec<Value>>(),
            "done": done,
            "total": total,
            "worst": worst,
        }),
    )
}
