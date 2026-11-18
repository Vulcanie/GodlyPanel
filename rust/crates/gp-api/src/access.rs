//! What each role may do. A read-only mirror of the Node role store: three fixed roles plus the custom roles in `roles.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::{Map, Value};

/// Every permission, in catalog order.
pub const PERMISSIONS: [&str; 22] = [
    "server.control",
    "server.console",
    "server.update",
    "server.backup",
    "server.logs",
    "server.players",
    "players.kick",
    "players.ban",
    "activity.view",
    "schedules.view",
    "metrics.view",
    "files.view",
    "files.edit",
    "files.delete",
    "mods.manage",
    "servers.migrate",
    "roles.manage",
    "backup.restore",
    "backup.delete",
    "backup.settings",
    "schedules.manage",
    "server.options",
];

/// How many of the first [`PERMISSIONS`] the moderator role holds.
const MODERATOR_COUNT: usize = 11;
const MAX_PATTERNS: usize = 50;

/// One role: its display name and what it grants. `None` grants everything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleInfo {
    /// Shown to people.
    pub name: String,
    granted: Option<BTreeSet<String>>,
}

fn builtin(id: &str) -> Option<RoleInfo> {
    let granted = |n: usize| Some(PERMISSIONS[..n].iter().map(|p| (*p).to_string()).collect());
    match id {
        "admin" => Some(RoleInfo {
            name: "Administrator".into(),
            granted: None,
        }),
        "moderator" => Some(RoleInfo {
            name: "Moderator".into(),
            granted: granted(MODERATOR_COUNT),
        }),
        "guest" => Some(RoleInfo {
            name: "Viewer".into(),
            granted: granted(0),
        }),
        _ => None,
    }
}

const BUILTIN_NAMES: [&str; 3] = ["administrator", "moderator", "viewer"];

fn has_control(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
}

fn custom_id_ok(id: &str) -> bool {
    id.strip_prefix("r-").is_some_and(|hex| {
        hex.len() == 8 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn scope_ok(scope: Option<&Value>) -> bool {
    let Some(scope) = scope else { return true };
    let Some(obj) = scope.as_object() else {
        return false;
    };
    if !matches!(
        obj.get("mode").and_then(Value::as_str),
        Some("all" | "allow" | "deny")
    ) {
        return false;
    }
    let Some(patterns) = obj.get("patterns").and_then(Value::as_array) else {
        return false;
    };
    patterns.len() <= MAX_PATTERNS
        && patterns.iter().all(|p| {
            p.as_str()
                .is_some_and(|s| (1..=64).contains(&s.chars().count()) && !has_control(s))
        })
}

/// The custom roles from `roles.json`, validated the way the Node store does: a bad entry is dropped, not fatal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleBook {
    custom: BTreeMap<String, RoleInfo>,
}

impl RoleBook {
    /// Reads the file's parsed JSON. Anything that isn't the expected shape gives an empty book.
    pub fn parse(file: &Value) -> RoleBook {
        let mut custom: BTreeMap<String, RoleInfo> = BTreeMap::new();
        let mut names: Vec<String> = BUILTIN_NAMES.iter().map(|n| (*n).to_string()).collect();
        let Some(list) = file.get("roles").and_then(Value::as_array) else {
            return RoleBook::default();
        };
        for raw in list {
            let Some(id) = raw.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !custom_id_ok(id) || custom.contains_key(id) {
                continue;
            }
            let Some(name) = raw.get("name").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if !(1..=40).contains(&name.chars().count())
                || has_control(name)
                || names.contains(&name.to_lowercase())
            {
                continue;
            }
            let Some(perms) = raw.get("permissions").and_then(Value::as_array) else {
                continue;
            };
            let granted: Option<BTreeSet<String>> = perms
                .iter()
                .map(|p| {
                    p.as_str()
                        .filter(|s| PERMISSIONS.contains(s))
                        .map(str::to_string)
                })
                .collect();
            let Some(granted) = granted else { continue };
            if !scope_ok(raw.get("commandScope")) {
                continue;
            }
            names.push(name.to_lowercase());
            custom.insert(
                id.to_string(),
                RoleInfo {
                    name: name.to_string(),
                    granted: Some(granted),
                },
            );
        }
        RoleBook { custom }
    }

    /// The role with this id, built-in or custom.
    pub fn get(&self, id: &str) -> Option<RoleInfo> {
        builtin(id).or_else(|| self.custom.get(id).cloned())
    }

    /// Whether a role grants a permission. An unknown role grants none.
    pub fn can(&self, id: &str, permission: &str) -> bool {
        match self.get(id) {
            None => false,
            Some(RoleInfo { granted: None, .. }) => true,
            Some(RoleInfo {
                granted: Some(set), ..
            }) => set.contains(permission),
        }
    }

    /// Whether the id names a role.
    pub fn is_known(&self, id: &str) -> bool {
        builtin(id).is_some() || self.custom.contains_key(id)
    }

    /// The permissions a role grants: all of them in catalog order for the admin, otherwise sorted. An unknown role grants none.
    pub fn permission_names(&self, id: &str) -> Vec<String> {
        match self.get(id) {
            None => Vec::new(),
            Some(RoleInfo { granted: None, .. }) => {
                PERMISSIONS.iter().map(|p| (*p).to_string()).collect()
            }
            Some(RoleInfo {
                granted: Some(set), ..
            }) => set.into_iter().collect(),
        }
    }

    /// The permissions and per-server permissions shown on `/me`.
    pub fn describe(
        &self,
        role: &str,
        server_roles: Option<&BTreeMap<String, String>>,
    ) -> (Vec<String>, Map<String, Value>) {
        let mut per_server = Map::new();
        for (server, role_id) in server_roles.into_iter().flatten() {
            if role_id != "admin" {
                per_server.insert(server.clone(), Value::from(self.permission_names(role_id)));
            }
        }
        (self.permission_names(role), per_server)
    }
}

type Stamp = (SystemTime, u64);

/// `roles.json`, re-read when the file changes (the Node app writes it).
#[derive(Debug)]
pub struct RoleFile {
    path: PathBuf,
    cache: Mutex<(Option<Stamp>, RoleBook)>,
}

impl RoleFile {
    /// Watches `path`. A missing file is an empty book.
    pub fn new(path: impl Into<PathBuf>) -> RoleFile {
        RoleFile {
            path: path.into(),
            cache: Mutex::new((None, RoleBook::default())),
        }
    }

    /// The current roles.
    pub fn book(&self) -> RoleBook {
        let stamp = stamp(&self.path);
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0 != stamp || stamp.is_none() && guard.0.is_some() {
            let book = std::fs::read_to_string(&self.path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .map(|v| RoleBook::parse(&v))
                .unwrap_or_default();
            *guard = (stamp, book);
        }
        guard.1.clone()
    }
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn built_ins_match_the_node_catalog() {
        let book = RoleBook::default();
        assert_eq!(book.permission_names("admin").len(), 22);
        assert_eq!(book.permission_names("admin")[0], "server.control");
        assert_eq!(book.permission_names("moderator").len(), 11);
        assert!(book.permission_names("guest").is_empty());
        assert!(book.permission_names("nope").is_empty());
        assert_eq!(book.get("guest").unwrap().name, "Viewer");
    }

    #[test]
    fn custom_roles_are_validated_and_bad_ones_dropped() {
        let book = RoleBook::parse(&json!({"schemaVersion":1,"roles":[
            {"id":"r-0123abcd","name":"Helper","permissions":["server.logs","files.view"],"commandScope":{"mode":"all","patterns":[]}},
            {"id":"r-0123abcd","name":"Dup","permissions":[]},
            {"id":"admin","name":"Sneaky","permissions":[]},
            {"id":"r-11111111","name":"moderator","permissions":[]},
            {"id":"r-22222222","name":"Typo","permissions":["server.logz"]},
            {"id":"r-33333333","name":"BadScope","permissions":[],"commandScope":{"mode":"x","patterns":[]}}
        ]}));
        assert!(book.is_known("r-0123abcd"));
        assert_eq!(
            book.permission_names("r-0123abcd"),
            vec!["files.view", "server.logs"]
        );
        for id in ["r-11111111", "r-22222222", "r-33333333"] {
            assert!(!book.is_known(id), "{id}");
        }
    }

    #[test]
    fn describe_lists_server_permissions_except_admin() {
        let book = RoleBook::default();
        let mut sr = BTreeMap::new();
        sr.insert("a".to_string(), "guest".to_string());
        sr.insert("b".to_string(), "admin".to_string());
        sr.insert("c".to_string(), "moderator".to_string());
        let (_, per) = book.describe("guest", Some(&sr));
        assert_eq!(per.len(), 2);
        assert!(per["a"].as_array().unwrap().is_empty());
        assert_eq!(per["c"].as_array().unwrap().len(), 11);
    }

    #[test]
    fn role_file_follows_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roles.json");
        let file = RoleFile::new(&path);
        assert!(!file.book().is_known("r-0123abcd"));
        std::fs::write(
            &path,
            r#"{"roles":[{"id":"r-0123abcd","name":"Helper","permissions":[]}]}"#,
        )
        .unwrap();
        assert!(file.book().is_known("r-0123abcd"));
        std::fs::remove_file(&path).unwrap();
        assert!(!file.book().is_known("r-0123abcd"));
    }
}
