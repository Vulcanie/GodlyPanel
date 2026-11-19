//! The payload of `GET .../backups`: the folders, the effective settings, the totals and the backups on disk, in Node's
//! JSON shape and key order. Port of `backupOverview`.

use serde::Serialize;

use crate::create::{newest_first, Deps};
use crate::layout::server_dir_name;
use crate::listing::Backup;
use crate::ports::ServerView;
use crate::settings::resolve_mode;
use crate::specs::{specs_for, Spec};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OverviewSpec {
    pub path: String,
    pub label: String,
    pub exists: bool,
    pub exclude: Vec<String>,
    pub shared: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OverviewEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// One backup in the list (`listBackups` in Node).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OverviewBackup {
    pub id: String,
    pub format: &'static str,
    pub level: Option<String>,
    pub kind: &'static str,
    pub reason: Option<String>,
    pub created_at: String,
    pub size_bytes: u64,
    pub source_bytes: Option<u64>,
    pub mode: Option<String>,
    pub consistent: Option<bool>,
    pub server_was_running: Option<bool>,
    pub entries: Vec<OverviewEntry>,
    pub has_record: bool,
    pub fingerprint: Option<String>,
    pub bytes_before: Option<u64>,
    pub bytes_after: Option<u64>,
}

/// The whole overview. Settings the server does not set are left out, as `undefined` is in Node.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub directory: String,
    pub free_bytes: Option<u64>,
    pub source: &'static str,
    pub specs: Vec<OverviewSpec>,
    pub needs_setup: bool,
    pub mode: String,
    pub effective_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_days: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_daily: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_weekly: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_monthly: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_manual: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_unchanged: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_update: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    pub effective_format: String,
    pub effective_level: String,
    pub effective_keep_daily: i64,
    pub effective_keep_weekly: i64,
    pub effective_keep_monthly: i64,
    pub effective_keep_manual: i64,
    pub effective_skip_unchanged: bool,
    pub effective_before_update: bool,
    pub can_save_on_command: bool,
    pub total_bytes: u64,
    pub saved_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
    pub backups: Vec<OverviewBackup>,
}

fn spec_json(spec: &Spec) -> OverviewSpec {
    OverviewSpec {
        path: spec.path.to_string_lossy().into_owned(),
        label: spec.label.clone(),
        exists: spec.exists,
        exclude: spec.exclude.clone(),
        shared: spec.shared,
    }
}

fn backup_json(backup: Backup) -> OverviewBackup {
    OverviewBackup {
        id: backup.id,
        format: backup.format.as_str(),
        level: backup.level,
        kind: backup.kind.as_str(),
        reason: backup.reason,
        created_at: backup.created_at,
        size_bytes: backup.size_bytes,
        source_bytes: backup.source_bytes,
        mode: backup.mode,
        consistent: backup.consistent,
        server_was_running: backup.server_was_running,
        entries: backup
            .entries
            .into_iter()
            .map(|e| OverviewEntry {
                label: e.label,
                path: e.path,
            })
            .collect(),
        has_record: backup.has_record,
        fingerprint: backup.fingerprint,
        bytes_before: backup.bytes_before,
        bytes_after: backup.bytes_after,
    }
}

/// Builds the overview of a server. Nothing is written.
pub async fn backup_overview(deps: &Deps<'_>, server: &ServerView) -> Overview {
    let name = server.name.as_str();
    let options = deps.config.server_options(name);
    let panel = deps.config.panel();
    let found = specs_for(server, &options, deps.env);
    let dir = panel.root.join(server_dir_name(name));
    let backups = newest_first(&dir);
    let plan = deps.rcon.save_plan(name).await;
    let can_save = plan.can_save_on_command();
    // A folder that can't be made (a bad drive) reads as no figure; the page shows the folders anyway.
    let free_bytes = deps.disk.free_bytes(&dir).ok();

    let saved_bytes = backups
        .iter()
        .filter_map(|b| {
            b.bytes_before
                .map(|before| before.saturating_sub(b.size_bytes))
        })
        .sum();
    let total_bytes = backups.iter().map(|b| b.size_bytes).sum();

    Overview {
        directory: dir.to_string_lossy().into_owned(),
        free_bytes,
        source: found.source.as_str(),
        specs: found.specs.iter().map(spec_json).collect(),
        needs_setup: found.specs.is_empty(),
        mode: options.mode.clone().unwrap_or_else(|| "auto".into()),
        effective_mode: resolve_mode(None, &options, can_save),
        keep_count: options.keep_count,
        keep_days: options.keep_days,
        keep_daily: options.keep_daily,
        keep_weekly: options.keep_weekly,
        keep_monthly: options.keep_monthly,
        keep_manual: options.keep_manual,
        skip_unchanged: options.skip_unchanged,
        before_update: options.before_update,
        format: options.format.clone(),
        level: options.level.clone(),
        effective_format: options
            .format
            .clone()
            .unwrap_or_else(|| panel.format.clone()),
        effective_level: options.level.clone().unwrap_or_else(|| panel.level.clone()),
        effective_keep_daily: options.keep_daily.unwrap_or(panel.keep_daily),
        effective_keep_weekly: options.keep_weekly.unwrap_or(panel.keep_weekly),
        effective_keep_monthly: options.keep_monthly.unwrap_or(panel.keep_monthly),
        effective_keep_manual: options.keep_manual.unwrap_or(panel.keep_manual),
        effective_skip_unchanged: options.skip_unchanged.unwrap_or(panel.skip_unchanged),
        effective_before_update: options.before_update.unwrap_or(panel.before_update),
        can_save_on_command: can_save,
        total_bytes,
        saved_bytes,
        max_total_bytes: options.max_total_bytes,
        backups: backups.into_iter().map(backup_json).collect(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::ports::fakes::{FakeConfig, FakeDisk, FakeEvents, FakeGate, FakeRcon, FakeSettle};
    use crate::settings::{CustomPath, PanelBackupConfig, ServerBackupOptions};
    use crate::specs::Env;
    use std::fs;

    #[tokio::test]
    async fn overview_lists_folders_settings_and_totals_in_node_order() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("srv");
        fs::create_dir_all(install.join("Saved")).unwrap();
        fs::write(install.join("Saved").join("w.sav"), b"abc").unwrap();
        let backups = root.path().join("backups");
        let folder = backups.join(server_dir_name("Ov"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("Ov_20260301-100000_manual.zip"), vec![0u8; 10]).unwrap();
        fs::write(
            folder.join("Ov_20260301-100000_manual.json"),
            r#"{"format":1,"id":"Ov_20260301-100000_manual","server":"Ov","kind":"manual","reason":null,"createdAt":"2026-03-01T10:00:00.000Z","mode":"stop","serverWasRunning":true,"consistent":true,"sourceBytes":30,"fingerprint":"ab","archiveFormat":"zip","archiveLevel":"balanced","entries":[{"name":"Saved","path":"x","label":"World","type":"dir","exclude":[]}],"sizeBytes":10,"bytesBefore":30,"bytesAfter":10,"durationMs":5}"#,
        )
        .unwrap();
        let server = ServerView {
            name: "Ov".into(),
            install_dir: Some(install.clone()),
            working_dir: Some(install.clone()),
            template_type: None,
            ..ServerView::default()
        };
        let mut config = FakeConfig {
            panel: PanelBackupConfig {
                root: backups,
                ..PanelBackupConfig::default()
            },
            ..FakeConfig::default()
        };
        config.servers.insert(
            "Ov".into(),
            ServerBackupOptions {
                paths: Some(vec![CustomPath {
                    path: install.join("Saved").to_string_lossy().into_owned(),
                    label: Some("World".into()),
                    exclude: vec![],
                }]),
                mode: Some("live".into()),
                ..ServerBackupOptions::default()
            },
        );
        let gate = FakeGate::new(false);
        let rcon = FakeRcon::default();
        let events = FakeEvents::default();
        let disk = FakeDisk(7);
        let settle = FakeSettle::default();
        let env = Env::default();
        let deps = Deps {
            gate: &gate,
            rcon: &rcon,
            events: &events,
            disk: &disk,
            settle: &settle,
            config: &config,
            env: &env,
        };
        let overview = backup_overview(&deps, &server).await;
        assert_eq!(overview.source, "custom");
        assert_eq!(overview.specs.len(), 1);
        assert!(overview.specs[0].exists);
        assert_eq!(overview.effective_mode, "live");
        assert!(!overview.can_save_on_command);
        assert_eq!(overview.total_bytes, 10);
        assert_eq!(overview.saved_bytes, 20);
        assert_eq!(overview.free_bytes, Some(7));
        assert_eq!(overview.backups.len(), 1);
        assert_eq!(overview.backups[0].kind, "manual");
        let json = serde_json::to_string(&overview).unwrap();
        let order = [
            "\"directory\"",
            "\"freeBytes\"",
            "\"source\"",
            "\"specs\"",
            "\"needsSetup\"",
            "\"mode\"",
            "\"effectiveMode\"",
            "\"effectiveFormat\"",
            "\"canSaveOnCommand\"",
            "\"totalBytes\"",
            "\"savedBytes\"",
            "\"backups\"",
        ];
        let mut last = 0;
        for key in order {
            let at = json.find(key).unwrap_or(usize::MAX);
            assert!(
                at >= last && at != usize::MAX,
                "{key} out of order in {json}"
            );
            last = at;
        }
        assert!(
            !json.contains("\"keepCount\""),
            "unset settings are left out"
        );
        assert!(json.contains("\"id\":\"Ov_20260301-100000_manual\""));
    }

    #[tokio::test]
    async fn no_folders_means_needs_setup() {
        let root = tempfile::tempdir().unwrap();
        let server = ServerView {
            name: "Bare".into(),
            ..ServerView::default()
        };
        let config = FakeConfig {
            panel: PanelBackupConfig {
                root: root.path().to_path_buf(),
                ..PanelBackupConfig::default()
            },
            ..FakeConfig::default()
        };
        let gate = FakeGate::new(false);
        let rcon = FakeRcon::default();
        let events = FakeEvents::default();
        let disk = FakeDisk(1);
        let settle = FakeSettle::default();
        let env = Env::default();
        let deps = Deps {
            gate: &gate,
            rcon: &rcon,
            events: &events,
            disk: &disk,
            settle: &settle,
            config: &config,
            env: &env,
        };
        let overview = backup_overview(&deps, &server).await;
        assert!(overview.needs_setup);
        assert_eq!(overview.source, "none");
        assert!(overview.backups.is_empty());
    }
}
