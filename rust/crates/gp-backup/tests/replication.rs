#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Offsite destinations and replication on folders (port of the folder cases of tests/api/offsite.test.js and the
//! validation in backupDestinations.js): validation codes, copies, the retry sweep and its cap, the stale check with
//! its reminder and recovery, trimming, listing and fetching back, and removing a destination.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::DateTime;
use gp_backup::destinations::{
    DestinationDraft, DestinationStore, OffsiteConfig, SecretStore, TestTarget,
};
use gp_backup::layout::server_dir_name;
use gp_backup::replication::{ReplicationEvents, Replicator, ServerDirs, ServerSlot};
use serde_json::Value;

const NOW: &str = "2026-11-18T12:00:00.000Z";
const OLD: &str = "2026-11-10T09:00:00.000Z";
const SERVER: &str = "Fake Offsite";

fn now_ms() -> i64 {
    DateTime::parse_from_rfc3339(NOW)
        .unwrap()
        .timestamp_millis()
}

struct Config {
    local: PathBuf,
}

impl OffsiteConfig for Config {
    fn local_backup_dir(&self) -> PathBuf {
        self.local.clone()
    }
    fn keep_count(&self) -> i64 {
        2
    }
    fn keep_days(&self) -> i64 {
        0
    }
    fn stale_hours(&self) -> i64 {
        24
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<(String, String, String)>>);

impl Events {
    fn kinds(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().map(|e| e.0.clone()).collect()
    }
    fn count(&self, kind: &str) -> usize {
        self.kinds().iter().filter(|k| k.as_str() == kind).count()
    }
    fn last_message(&self, kind: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e.0 == kind)
            .map(|e| e.2.clone())
    }
}

impl ReplicationEvents for Events {
    fn activity(
        &self,
        kind: &str,
        level: &str,
        _server: Option<&str>,
        message: &str,
        _data: Value,
    ) {
        self.0
            .lock()
            .unwrap()
            .push((kind.to_string(), level.to_string(), message.to_string()));
    }
}

struct Servers(PathBuf);

impl ServerDirs for Servers {
    fn servers(&self) -> Vec<ServerSlot> {
        vec![ServerSlot {
            name: SERVER.into(),
            backup_dir: self.0.clone(),
        }]
    }
}

#[derive(Default)]
struct MemSecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemSecrets {
    fn destination_key(&self, id: &str) -> Result<Option<String>, gp_core::error::Error> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    fn set_destination_key(&self, id: &str, secret: &str) -> Result<(), gp_core::error::Error> {
        self.0.lock().unwrap().insert(id.into(), secret.into());
        Ok(())
    }
    fn remove_destination_key(&self, id: &str) -> Result<(), gp_core::error::Error> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

/// One panel's worth of state in a temporary folder.
struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    local: PathBuf,
    server_dir: PathBuf,
    slot: ServerSlot,
    secrets: Arc<MemSecrets>,
    destinations: Arc<DestinationStore>,
    events: Arc<Events>,
    replicator: Replicator,
    config: Arc<dyn OffsiteConfig>,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let local = root.join("local-backups");
        let server_dir = local.join(server_dir_name(SERVER));
        std::fs::create_dir_all(&server_dir).unwrap();
        let state = root.join("state");
        let config: Arc<dyn OffsiteConfig> = Arc::new(Config {
            local: local.clone(),
        });
        let secrets = Arc::new(MemSecrets::default());
        let destinations = Arc::new(DestinationStore::open(
            state.join("backup-destinations.json"),
            secrets.clone(),
            config.clone(),
        ));
        let events = Arc::new(Events::default());
        let replicator = Replicator::open(
            state.join("replication.json"),
            state.join("backup-destination-alerts.json"),
            destinations.clone(),
            config.clone(),
            Arc::new(Servers(server_dir.clone())),
            events.clone(),
        );
        let slot = ServerSlot {
            name: SERVER.into(),
            backup_dir: server_dir.clone(),
        };
        World {
            _dir: dir,
            root,
            local,
            server_dir,
            slot,
            secrets,
            destinations,
            events,
            replicator,
            config,
        }
    }

    fn reopen(&mut self) {
        let state = self.root.join("state");
        self.replicator = Replicator::open(
            state.join("replication.json"),
            state.join("backup-destination-alerts.json"),
            self.destinations.clone(),
            self.config.clone(),
            Arc::new(Servers(self.server_dir.clone())),
            self.events.clone(),
        );
    }

    /// A folder destination under the temporary root. `include_existing` copies older backups as well.
    fn folder_destination(&self, name: &str, path: &Path, include_existing: bool) -> String {
        let saved = self
            .destinations
            .save(
                &DestinationDraft {
                    kind: Some("folder".into()),
                    name: Some(name.into()),
                    folder_path: Some(path.display().to_string()),
                    include_existing,
                    ..DestinationDraft::default()
                },
                None,
            )
            .unwrap();
        saved.id
    }

    fn dir_name(&self) -> String {
        server_dir_name(SERVER)
    }

    fn state_file(&self, name: &str) -> PathBuf {
        self.root.join("state").join(name)
    }
}

/// An archive and its record, as Node writes them.
fn make_backup(server_dir: &Path, id: &str, created_at: &str) {
    std::fs::write(server_dir.join(format!("{id}.zip")), vec![9u8; 2048]).unwrap();
    std::fs::write(
        server_dir.join(format!("{id}.json")),
        format!(r#"{{"createdAt":"{created_at}","id":"{id}"}}"#),
    )
    .unwrap();
}

/// An archive without a record.
fn make_archive_only(server_dir: &Path, id: &str) {
    std::fs::write(server_dir.join(format!("{id}.zip")), vec![9u8; 2048]).unwrap();
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(dir) {
        Ok(read) => read
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

fn status_of(root: &Path, dest: &str, key: &str) -> Option<Value> {
    let text = std::fs::read_to_string(root.join("state").join("replication.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value.get(dest)?.get(key).cloned()
}

// ---- validation ---------------------------------------------------------------

#[test]
fn refuses_what_cannot_work_and_says_why() {
    let world = World::new();
    let shelf = world.root.join("shelf");
    let folder = |name: &str, path: &str| DestinationDraft {
        kind: Some("folder".into()),
        name: Some(name.into()),
        folder_path: Some(path.into()),
        ..DestinationDraft::default()
    };
    let code = |draft: DestinationDraft| world.destinations.save(&draft, None).unwrap_err().code;

    assert_eq!(code(folder("", &shelf.display().to_string())), "bad_name");
    assert_eq!(
        code(DestinationDraft {
            kind: Some("tape".into()),
            name: Some("X".into()),
            ..DestinationDraft::default()
        }),
        "bad_type"
    );
    assert_eq!(code(folder("X", "relative\\dir")), "bad_path");
    assert_eq!(
        code(folder(
            "X",
            &world.local.join("copies").display().to_string()
        )),
        "same_place"
    );
    assert_eq!(
        code(DestinationDraft {
            keep_count: Some(Some(0)),
            ..folder("X", &shelf.display().to_string())
        }),
        "bad_number"
    );
    let s3 = |endpoint: &str, bucket: &str, secret: Option<&str>| DestinationDraft {
        kind: Some("s3".into()),
        name: Some("X".into()),
        s3: Some(gp_backup::destinations::S3Draft {
            endpoint: Some(endpoint.into()),
            bucket: Some(bucket.into()),
            access_key_id: Some("k".into()),
            secret_access_key: secret.map(str::to_string),
            ..Default::default()
        }),
        ..DestinationDraft::default()
    };
    assert_eq!(code(s3("s3.example.com", "b", Some("s"))), "bad_endpoint");
    assert_eq!(
        code(s3("https://s3.example.com", "", Some("s"))),
        "bad_bucket"
    );
    assert_eq!(code(s3("https://s3.example.com", "b", None)), "bad_key");

    world
        .destinations
        .save(&folder("Shelf", &shelf.display().to_string()), None)
        .unwrap();
    assert_eq!(
        code(folder(
            "shelf",
            &world.root.join("other").display().to_string()
        )),
        "name_taken"
    );
    assert_eq!(
        world
            .destinations
            .save(
                &folder("Shelf", &shelf.display().to_string()),
                Some("dest-00000000")
            )
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(world.destinations.list().len(), 1, "nothing else was saved");
}

#[test]
fn a_saved_destination_keeps_its_id_and_its_secret_stays_out_of_the_list() {
    let world = World::new();
    let saved = world
        .destinations
        .save(
            &DestinationDraft {
                kind: Some("s3".into()),
                name: Some("Cloud".into()),
                s3: Some(gp_backup::destinations::S3Draft {
                    endpoint: Some("https://s3.example.com/".into()),
                    bucket: Some("gp".into()),
                    prefix: Some("/vault/".into()),
                    access_key_id: Some("AKIA".into()),
                    secret_access_key: Some("very/secret".into()),
                    ..Default::default()
                }),
                ..DestinationDraft::default()
            },
            None,
        )
        .unwrap();
    assert!(
        saved.id.starts_with("dest-") && saved.id.len() == 13,
        "{}",
        saved.id
    );
    let s3 = saved.s3.clone().unwrap();
    assert_eq!(s3.endpoint, "https://s3.example.com");
    assert_eq!(s3.prefix, "vault");
    assert_eq!(s3.region, "us-east-1");
    assert_eq!(s3.has_secret, Some(true));

    let updated = world
        .destinations
        .save(
            &DestinationDraft {
                name: Some("Cloud 2".into()),
                ..DestinationDraft::default()
            },
            Some(&saved.id),
        )
        .unwrap();
    assert_eq!(updated.id, saved.id);
    assert_eq!(updated.name, "Cloud 2");
    assert_eq!(updated.s3.unwrap().bucket, "gp", "fields not sent are kept");
    assert_eq!(
        world.secrets.destination_key(&saved.id).unwrap().as_deref(),
        Some("very/secret")
    );
    assert!(!serde_json::to_string(&world.destinations.list())
        .unwrap()
        .contains("very/secret"));
}

#[tokio::test]
async fn a_folder_test_writes_and_removes_its_probe_and_reports_nothing_it_does_not_know() {
    let world = World::new();
    let shelf = world.root.join("probe-shelf");
    let report = world
        .destinations
        .test(TestTarget::Draft(DestinationDraft {
            kind: Some("folder".into()),
            name: Some("Shelf".into()),
            folder_path: Some(shelf.display().to_string()),
            ..DestinationDraft::default()
        }))
        .await
        .unwrap();
    assert!(shelf.is_dir());
    assert!(names_in(&shelf).is_empty(), "the probe is removed");
    assert_eq!(report.where_, shelf.display().to_string());
    assert!(world.destinations.list().is_empty(), "a test saves nothing");
}

// ---- copies -------------------------------------------------------------------

#[tokio::test]
async fn a_folder_copy_is_the_archive_and_the_record_and_its_status_is_written_at_once() {
    let world = World::new();
    let id = "Fake-Offsite_20261118-090000_manual";
    make_backup(&world.server_dir, id, "2026-11-18T09:00:00.000Z");
    let shelf = world.root.join("shelf");
    let dest = world.folder_destination("Shelf", &shelf, true);

    world.replicator.replicate_backup(&world.slot, id).await;

    let there = shelf.join(world.dir_name());
    assert_eq!(
        names_in(&there),
        vec![format!("{id}.json"), format!("{id}.zip")]
    );
    assert_eq!(
        std::fs::metadata(there.join(format!("{id}.zip")))
            .unwrap()
            .len(),
        2048
    );
    let key = format!("{}/{id}", world.dir_name());
    let status = status_of(&world.root, &dest, &key).unwrap();
    assert_eq!(status["status"], "ok");
    assert_eq!(status["bytes"], 2048);
    assert_eq!(status["error"], Value::Null);
    assert_eq!(status["attempts"], 1);
    assert!(world.events.kinds().contains(&"backup.copied".to_string()));

    let replication = world.replicator.replication_for(&world.slot);
    let entries = replication[id].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["destinationId"], dest.as_str());
    assert_eq!(entries[0]["name"], "Shelf");
    assert_eq!(entries[0]["status"], "ok");
}

#[tokio::test]
async fn a_backup_without_a_record_copies_only_its_archive() {
    let world = World::new();
    let id = "Fake-Offsite_20261118-091000_manual";
    make_archive_only(&world.server_dir, id);
    let shelf = world.root.join("shelf");
    world.folder_destination("Shelf", &shelf, true);
    world.replicator.replicate_backup(&world.slot, id).await;
    assert_eq!(
        names_in(&shelf.join(world.dir_name())),
        vec![format!("{id}.zip")]
    );
}

#[tokio::test]
async fn backups_older_than_the_destination_wait_until_asked() {
    let world = World::new();
    let id = "Fake-Offsite_20261110-090000_manual";
    make_backup(&world.server_dir, id, OLD);
    let shelf = world.root.join("late");
    // Made now, so the old backup predates it.
    world.folder_destination("Late", &shelf, false);

    world.replicator.replicate_backup(&world.slot, id).await;
    assert!(!shelf.exists(), "an old backup is not copied on its own");

    let dest = world.destinations.list()[0].id.clone();
    let copied = world.replicator.backfill(&dest, &world.slot).await.unwrap();
    assert_eq!(copied, 1);
    assert_eq!(names_in(&shelf.join(world.dir_name())).len(), 2);
}

#[tokio::test]
async fn trimming_keeps_the_destinations_count_and_leaves_manual_backups() {
    let world = World::new();
    let shelf = world.root.join("trim");
    world.folder_destination("Trim", &shelf, true);
    let ids = [
        "Fake-Offsite_20261114-090000_scheduled",
        "Fake-Offsite_20261115-090000_scheduled",
        "Fake-Offsite_20261116-090000_scheduled",
    ];
    for (i, id) in ids.iter().enumerate() {
        make_backup(
            &world.server_dir,
            id,
            &format!("2026-11-1{}T09:00:00.000Z", 4 + i),
        );
    }
    let manual = "Fake-Offsite_20261101-090000_manual";
    make_backup(&world.server_dir, manual, "2026-11-01T09:00:00.000Z");
    world.replicator.replicate_backup(&world.slot, manual).await;
    for id in ids {
        world.replicator.replicate_backup(&world.slot, id).await;
        // Copies made in the same millisecond would share a modified time, and the trim would pick by chance.
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let there = names_in(&shelf.join(world.dir_name()));
    let scheduled: Vec<&String> = there
        .iter()
        .filter(|n| n.contains("_scheduled.zip"))
        .collect();
    assert_eq!(scheduled.len(), 2, "{there:?}");
    assert!(
        there.iter().any(|n| n == &format!("{manual}.zip")),
        "manual is never trimmed"
    );
    assert!(
        !there.iter().any(|n| n == &format!("{}.zip", ids[0])),
        "the oldest scheduled was trimmed: {there:?}"
    );
}

// ---- retry and stale checks ---------------------------------------------------

/// A destination whose folder cannot be made, because a file stands where its parent should be.
fn blocked_destination(world: &World) -> (String, PathBuf) {
    let blocker = world.root.join("blocker");
    std::fs::write(&blocker, b"in the way").unwrap();
    let path = blocker.join("shelf");
    let dest = world.folder_destination("Blocked", &path, true);
    (dest, blocker)
}

#[tokio::test]
async fn a_failed_copy_is_recorded_and_the_retry_lands_it() {
    let world = World::new();
    let id = "Fake-Offsite_20261118-090000_manual";
    make_backup(&world.server_dir, id, "2026-11-18T09:00:00.000Z");
    let (dest, blocker) = blocked_destination(&world);

    world.replicator.replicate_backup(&world.slot, id).await;
    let key = format!("{}/{id}", world.dir_name());
    let failed = status_of(&world.root, &dest, &key).unwrap();
    assert_eq!(failed["status"], "failed");
    assert!(!failed["error"].as_str().unwrap().is_empty(), "{failed}");
    assert_eq!(world.events.count("backup.copy_failed"), 1);
    assert!(world
        .events
        .last_message("backup.copy_failed")
        .unwrap()
        .ends_with("It will be tried again."));

    std::fs::remove_file(&blocker).unwrap();
    let sweep = world.replicator.retry_replication().await;
    assert_eq!(sweep.tried, 1);
    assert_eq!(sweep.copied, 1);
    let landed = status_of(&world.root, &dest, &key).unwrap();
    assert_eq!(landed["status"], "ok");
    assert_eq!(landed["attempts"], 2);

    let again = world.replicator.retry_replication().await;
    assert_eq!(again.tried, 0, "nothing left to do");
}

#[tokio::test]
async fn the_sweep_stops_trying_after_fifty_attempts() {
    let mut world = World::new();
    let id = "Fake-Offsite_20261118-090000_manual";
    make_backup(&world.server_dir, id, "2026-11-18T09:00:00.000Z");
    let (dest, _blocker) = blocked_destination(&world);
    world.replicator.replicate_backup(&world.slot, id).await;

    let path = world.state_file("replication.json");
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value[&dest][format!("{}/{id}", world.dir_name())]["attempts"] = Value::from(50);
    std::fs::write(&path, value.to_string()).unwrap();
    world.reopen();

    assert_eq!(world.replicator.retry_replication().await.tried, 0);
}

#[tokio::test]
async fn a_destination_that_stays_behind_is_reported_once_a_day_and_recovers() {
    let world = World::new();
    let id = "Fake-Offsite_20261110-090000_manual";
    make_backup(&world.server_dir, id, OLD);
    let (_dest, blocker) = blocked_destination(&world);
    world.replicator.replicate_backup(&world.slot, id).await;

    let now = now_ms();
    let behind = world.replicator.check_destinations(now, 24).await;
    assert_eq!(behind.len(), 1);
    assert_eq!(behind[0].destination, "Blocked");
    assert_eq!(behind[0].behind, 1);
    assert_eq!(behind[0].oldest_hours, 8 * 24 + 3);
    assert!(behind[0].error.is_some());
    assert_eq!(world.events.count("backup.destination_stale"), 1);
    assert!(world
        .events
        .last_message("backup.destination_stale")
        .unwrap()
        .starts_with("1 backup hasn't reached Blocked; the oldest was made 195 hours ago."));

    // Still behind an hour later: reported, but not logged again until a day has passed.
    let again = world
        .replicator
        .check_destinations(now + 3_600_000, 24)
        .await;
    assert_eq!(again.len(), 1);
    assert_eq!(world.events.count("backup.destination_stale"), 1);
    let next_day = world
        .replicator
        .check_destinations(now + 25 * 3_600_000, 24)
        .await;
    assert_eq!(next_day.len(), 1);
    assert_eq!(world.events.count("backup.destination_stale"), 2);

    // The fault clears; the next run copies, and the check says it caught up.
    std::fs::remove_file(&blocker).unwrap();
    world.replicator.replicate_backup(&world.slot, id).await;
    let caught_up = world
        .replicator
        .check_destinations(now + 26 * 3_600_000, 24)
        .await;
    assert!(caught_up.is_empty());
    assert_eq!(world.events.count("backup.destination_recovered"), 1);
    assert_eq!(
        world
            .events
            .last_message("backup.destination_recovered")
            .unwrap(),
        "Blocked has caught up: every backup has been copied there."
    );
}

#[tokio::test]
async fn a_zero_stale_limit_checks_nothing() {
    let world = World::new();
    let id = "Fake-Offsite_20261110-090000_manual";
    make_backup(&world.server_dir, id, OLD);
    let (_dest, _blocker) = blocked_destination(&world);
    world.replicator.replicate_backup(&world.slot, id).await;
    assert!(world
        .replicator
        .check_destinations(now_ms(), 0)
        .await
        .is_empty());
    assert_eq!(world.events.count("backup.destination_stale"), 0);
}

// ---- listing, fetching and removing -------------------------------------------

#[tokio::test]
async fn a_copy_is_listed_as_local_or_not_and_can_be_fetched_back() {
    let world = World::new();
    let id = "Fake-Offsite_20261118-090000_scheduled";
    let other = "Fake-Offsite_20261118-100000_manual";
    make_backup(&world.server_dir, id, "2026-11-18T09:00:00.000Z");
    make_archive_only(&world.server_dir, other);
    let shelf = world.root.join("shelf");
    let dest = world.folder_destination("Shelf", &shelf, true);
    world.replicator.replicate_backup(&world.slot, id).await;
    world.replicator.replicate_backup(&world.slot, other).await;

    std::fs::remove_file(world.server_dir.join(format!("{id}.zip"))).unwrap();
    let listed = world
        .replicator
        .list_remote(&dest, &world.slot)
        .await
        .unwrap();
    assert_eq!(listed.len(), 2);
    let scheduled = listed.iter().find(|b| b.id == id).unwrap();
    assert!(!scheduled.local);
    assert!(scheduled.has_record);
    assert_eq!(scheduled.kind, gp_backup::types::Kind::Scheduled);
    let manual = listed.iter().find(|b| b.id == other).unwrap();
    assert!(manual.local);
    assert!(!manual.has_record);

    let fetched = world.replicator.fetch_remote(&dest, &world.slot, id).await;
    assert!(fetched.is_ok(), "{fetched:?}");
    assert_eq!(
        std::fs::metadata(world.server_dir.join(format!("{id}.zip")))
            .unwrap()
            .len(),
        2048
    );
    assert!(world.server_dir.join(format!("{id}.json")).exists());
    assert!(!world.server_dir.join(format!("{id}.zip.partial")).exists());
    assert_eq!(world.events.count("backup.fetched"), 1);

    let again = world
        .replicator
        .fetch_remote(&dest, &world.slot, id)
        .await
        .unwrap_err();
    assert_eq!((again.code, again.status), ("already_local", 409));
    let bad = world
        .replicator
        .fetch_remote(&dest, &world.slot, "../escape")
        .await
        .unwrap_err();
    assert_eq!((bad.code, bad.status), ("bad_id", 400));
    let unknown = world
        .replicator
        .fetch_remote(&dest, &world.slot, "Fake-Offsite_20990101-000000_manual")
        .await
        .unwrap_err();
    assert_eq!((unknown.code, unknown.status), ("not_found", 404));
}

#[tokio::test]
async fn removing_a_destination_stops_copies_and_keeps_what_is_there() {
    let world = World::new();
    let id = "Fake-Offsite_20261118-090000_manual";
    make_backup(&world.server_dir, id, "2026-11-18T09:00:00.000Z");
    let shelf = world.root.join("shelf");
    let dest = world.folder_destination("Shelf", &shelf, true);
    world.replicator.replicate_backup(&world.slot, id).await;
    let before = names_in(&shelf.join(world.dir_name()));

    world.replicator.remove_destination(&dest).unwrap();
    assert!(world.destinations.list().is_empty());
    assert!(world.replicator.replication_for(&world.slot).is_empty());
    assert_eq!(
        names_in(&shelf.join(world.dir_name())),
        before,
        "copies stay"
    );
    assert_eq!(
        world.replicator.remove_destination(&dest).unwrap_err().code,
        "not_found"
    );
}

#[tokio::test]
async fn a_disabled_destination_is_not_copied_to() {
    let world = World::new();
    let id = "Fake-Offsite_20261118-090000_manual";
    make_backup(&world.server_dir, id, "2026-11-18T09:00:00.000Z");
    let shelf = world.root.join("shelf");
    let saved = world
        .destinations
        .save(
            &DestinationDraft {
                kind: Some("folder".into()),
                name: Some("Shelf".into()),
                folder_path: Some(shelf.display().to_string()),
                include_existing: true,
                enabled: Some(false),
                ..DestinationDraft::default()
            },
            None,
        )
        .unwrap();
    assert!(!saved.enabled);
    world.replicator.replicate_backup(&world.slot, id).await;
    assert!(!shelf.exists());
}
