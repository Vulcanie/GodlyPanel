//! The update flow: stop, backup, SteamCMD, restart or rollback, the lock, timeouts, cancellation and the history file.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod update_common;

use std::sync::Arc;
use std::time::Duration;

use gp_install::update::{rollback_refusal, Health, Tuning, UpdateError, UpdateOptions};
use serde_json::json;
use update_common::{harness, harness_with, quick_tuning, read_json_file, Harness};

fn restart_opts() -> UpdateOptions {
    UpdateOptions {
        restart: true,
        ..UpdateOptions::default()
    }
}

fn backup_opts(restart: bool) -> UpdateOptions {
    UpdateOptions {
        restart,
        backup: Some(true),
        ..UpdateOptions::default()
    }
}

async fn valheim(h: &Harness, name: &str) {
    h.add_server(name, json!({})).await;
}

#[tokio::test]
async fn success_restarts_a_previously_running_server() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);

    let report = h.service.update("vh", restart_opts()).await.unwrap();

    assert_eq!(report.restarted, vec!["vh".to_string()]);
    assert!(h.control.is_up("vh"), "the server is running again");
    assert_eq!(
        h.control.calls(),
        vec!["stop vh".to_string(), "start vh".to_string()]
    );
    assert_eq!(h.steam_runs(), 1);

    // The record waits for the health check, which settles it once the server is seen online.
    let history = h.history("vh");
    assert_eq!(history.last().unwrap()["outcome"], "checking");
    let health = h.service.watch_health("vh", &report.at).await;
    assert_eq!(health, Health::Ok);
    assert_eq!(h.history("vh").last().unwrap()["outcome"], "ok");

    // The build is recorded as seen, so the check does not announce it again.
    let state = h.build_state().expect("build record written");
    assert_eq!(state["896660:public"], "100");
}

#[tokio::test]
async fn success_without_restart_leaves_the_server_stopped() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);

    let report = h
        .service
        .update("vh", UpdateOptions::default())
        .await
        .unwrap();

    assert!(report.restarted.is_empty());
    assert!(!h.control.is_up("vh"));
    assert!(!h.control.calls().iter().any(|c| c.starts_with("start")));
    assert_eq!(h.history("vh").last().unwrap()["outcome"], "updated");
}

#[tokio::test]
async fn a_failed_update_rolls_back_and_restarts_the_server() {
    let h = harness("error").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);

    let err = h
        .service
        .update("vh", backup_opts(false))
        .await
        .unwrap_err();
    match &err {
        UpdateError::Steam {
            rolled_back,
            message,
        } => {
            assert!(*rolled_back, "saves were put back");
            assert!(message.contains("couldn't update"), "{message}");
        }
        other => panic!("expected a SteamCMD failure, got {other:?}"),
    }
    assert!(h.backups.calls().contains(&"restore vh bk-vh".to_string()));
    assert!(
        h.control.is_up("vh"),
        "the server that was running is started again"
    );

    let record = h.history("vh").last().cloned().unwrap();
    assert_eq!(record["outcome"], "rolled_back");
    assert!(record.get("rolledBackAt").is_some_and(|v| !v.is_null()));
    assert_eq!(record["backupId"], "bk-vh");
    // The build record only moves on success, so it was never written.
    assert!(h.build_state().is_none());
}

#[tokio::test]
async fn a_failed_update_keeps_stopped_servers_stopped() {
    let h = harness("error").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", false);

    let err = h
        .service
        .update("vh", backup_opts(false))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            UpdateError::Steam {
                rolled_back: true,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(!h.control.calls().iter().any(|c| c.starts_with("start")));
    assert!(!h.control.is_up("vh"));
}

#[tokio::test]
async fn a_failed_update_without_a_backup_is_recorded_as_failed() {
    let h = harness("error").await;
    valheim(&h, "vh").await;
    let err = h
        .service
        .update("vh", UpdateOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            UpdateError::Steam {
                rolled_back: false,
                ..
            }
        ),
        "{err:?}"
    );
    let record = h.history("vh").last().cloned().unwrap();
    assert_eq!(record["outcome"], "failed");
    assert_eq!(record["backupId"], json!(null));
}

#[tokio::test]
async fn a_failed_backup_stops_the_update_and_restarts_what_ran() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);
    h.backups
        .fail_backup
        .lock()
        .unwrap()
        .insert("vh".to_string());

    let err = h
        .service
        .update("vh", backup_opts(false))
        .await
        .unwrap_err();
    assert!(matches!(err, UpdateError::BackupFailed { .. }), "{err:?}");
    assert_eq!(err.code(), "backup_failed");
    assert_eq!(h.steam_runs(), 0, "SteamCMD was not run");
    assert!(h.control.is_up("vh"));
}

#[tokio::test]
async fn proceeding_without_a_backup_runs_the_update_anyway() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.backups
        .fail_backup
        .lock()
        .unwrap()
        .insert("vh".to_string());
    let opts = UpdateOptions {
        backup: Some(true),
        proceed_without_backup: true,
        ..UpdateOptions::default()
    };
    let report = h.service.update("vh", opts).await.unwrap();
    assert!(report.backup_ids.is_empty());
    assert_eq!(h.steam_runs(), 1);
}

#[tokio::test]
async fn a_busy_server_refuses_at_once_without_stopping() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);
    let _held = h.ops.try_acquire("vh", "backup").unwrap();

    let err = h.service.update("vh", restart_opts()).await.unwrap_err();
    assert!(matches!(err, UpdateError::Busy(_)), "{err:?}");
    assert_eq!(err.code(), "server_busy");
    assert!(h.control.calls().is_empty(), "nothing was stopped");
    assert_eq!(h.steam_runs(), 0);
}

#[tokio::test]
async fn a_group_is_locked_as_one() {
    let h = harness("success").await;
    h.add_server(
        "ark-a",
        json!({ "type": "ark", "updateAppId": "2430930", "installDir": "D:\\ark" }),
    )
    .await;
    h.add_server(
        "ark-b",
        json!({ "type": "ark", "updateAppId": "2430930", "installDir": "D:\\ark" }),
    )
    .await;
    let _held = h.ops.try_acquire("ark-b", "restart").unwrap();

    let err = h.service.update("ark-a", restart_opts()).await.unwrap_err();
    assert!(matches!(err, UpdateError::Busy(_)), "{err:?}");
    assert!(
        h.ops.current("ark-a").is_none(),
        "the sibling's refusal released ark-a"
    );
}

#[tokio::test]
async fn a_server_that_will_not_stop_aborts_and_runs_nothing() {
    let h = harness_with("success", quick_tuning(), false, None).await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);
    h.control.stuck.lock().unwrap().insert("vh".to_string());

    let err = h.service.update("vh", restart_opts()).await.unwrap_err();
    assert!(matches!(err, UpdateError::Stop(_)), "{err:?}");
    assert_eq!(h.steam_runs(), 0);
    assert!(
        h.control.is_up("vh"),
        "a server that did not stop is not started a second time"
    );
}

#[tokio::test]
async fn a_stop_that_was_lost_is_sent_again() {
    let tuning = Tuning {
        stop_timeout: Duration::from_secs(5),
        stop_retry: Duration::from_millis(100),
        ..quick_tuning()
    };
    let h = harness_with("success", tuning, false, None).await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);
    h.control.stuck.lock().unwrap().insert("vh".to_string());

    // The first stop is lost (the server ignores it); the second one, after the retry delay, works.
    let control = h.control.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        control.stuck.lock().unwrap().remove("vh");
    });
    h.service.update("vh", restart_opts()).await.unwrap();
    let stops = h.control.calls().iter().filter(|c| *c == "stop vh").count();
    assert!(
        stops >= 2,
        "the stop was sent again, calls: {:?}",
        h.control.calls()
    );
}

#[tokio::test]
async fn a_hung_steamcmd_run_times_out_and_rolls_back() {
    let tuning = Tuning {
        steam_timeout: Duration::from_secs(2),
        ..quick_tuning()
    };
    let h = harness_with("hang", tuning, false, None).await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);

    let err = h
        .service
        .update("vh", backup_opts(false))
        .await
        .unwrap_err();
    match err {
        UpdateError::Steam {
            message,
            rolled_back,
        } => {
            assert!(message.contains("did not finish"), "{message}");
            assert!(rolled_back);
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert!(h.control.is_up("vh"));
}

#[tokio::test]
async fn a_cancelled_update_stops_nothing() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);
    let opts = UpdateOptions::default();
    opts.cancel.cancel();

    let err = h.service.update("vh", opts).await.unwrap_err();
    assert!(matches!(err, UpdateError::Cancelled), "{err:?}");
    assert!(h.control.calls().is_empty());
}

#[tokio::test]
async fn a_missing_steamcmd_is_refused_before_anything_stops() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    std::fs::remove_file(&h.steam_exe).unwrap();
    h.control.set_running("vh", true);

    let err = h.service.update("vh", restart_opts()).await.unwrap_err();
    assert!(matches!(err, UpdateError::SteamCmdMissing), "{err:?}");
    assert!(h.control.calls().is_empty());
}

#[tokio::test]
async fn progress_and_output_reach_the_callback_and_the_log() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let opts = UpdateOptions {
        events: Some(Arc::new(move |event| {
            sink.lock().unwrap().push(format!("{event:?}"));
        })),
        ..UpdateOptions::default()
    };
    let report = h.service.update("vh", opts).await.unwrap();

    let seen = events.lock().unwrap().join("\n");
    assert!(
        seen.contains("stopping") && seen.contains("updating"),
        "{seen}"
    );
    assert!(seen.contains("Finished"), "{seen}");
    let log = std::fs::read_to_string(&report.log_path).unwrap();
    assert!(
        log.contains("Success! App '896660' fully installed."),
        "{log}"
    );
}

#[tokio::test]
async fn the_history_file_has_the_node_shape() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.service.update("vh", backup_opts(false)).await.unwrap();

    let file = read_json_file(&h.paths.history_file);
    let records = file["vh"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    for key in [
        "at",
        "fromBuild",
        "toBuild",
        "branch",
        "backupId",
        "outcome",
    ] {
        assert!(record.get(key).is_some(), "missing {key} in {record}");
    }
    assert_eq!(record["fromBuild"], "100");
    assert_eq!(record["toBuild"], "100");
    assert_eq!(record["backupId"], "bk-vh");
    assert_eq!(record["outcome"], "updated");
    assert_eq!(record["branch"], json!(null));

    // Node writes tabs and a trailing newline.
    let text = std::fs::read_to_string(&h.paths.history_file).unwrap();
    assert!(text.starts_with("{\n\t\""), "{text}");
    assert!(text.ends_with("}\n"));
}

#[tokio::test]
async fn the_history_keeps_the_newest_twenty() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    for _ in 0..22 {
        h.service
            .update("vh", UpdateOptions::default())
            .await
            .unwrap();
    }
    assert_eq!(h.history("vh").len(), 20);
}

#[tokio::test]
async fn rollback_restores_a_stopped_server_and_refuses_a_running_one() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.service.update("vh", backup_opts(false)).await.unwrap();

    h.control.set_running("vh", true);
    let state = h.service.rollback_state("vh").await;
    assert!(!state.available);
    let err = h.service.rollback("vh", false).await.unwrap_err();
    assert_eq!(err.code(), "server_running");

    h.control.set_running("vh", false);
    let state = h.service.rollback_state("vh").await;
    assert!(state.available);
    assert_eq!(state.backup_id.as_deref(), Some("bk-vh"));

    let report = h.service.rollback("vh", false).await.unwrap();
    assert_eq!(report.backup_id, "bk-vh");
    assert!(!report.binaries_rolled_back);
    assert!(h.backups.calls().contains(&"restore vh bk-vh".to_string()));
    assert_eq!(h.history("vh").last().unwrap()["outcome"], "rolled_back");

    // Once rolled back, it cannot be rolled back again.
    let err = h.service.rollback("vh", false).await.unwrap_err();
    assert_eq!(err.code(), "already_rolled_back");
}

#[tokio::test]
async fn rollback_is_refused_without_a_record_or_a_backup() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    assert_eq!(rollback_refusal(None).unwrap().code, "no_update");
    h.service
        .update("vh", UpdateOptions::default())
        .await
        .unwrap();
    let record = h.history("vh").last().cloned().unwrap();
    assert_eq!(rollback_refusal(Some(&record)).unwrap().code, "no_backup");
    let checking = json!({"at": "t", "backupId": "bk", "outcome": "checking"});
    assert_eq!(
        rollback_refusal(Some(&checking)).unwrap().code,
        "still_checking"
    );
}

#[tokio::test]
async fn a_restarted_server_that_never_comes_back_is_failed() {
    let h = harness_with("success", quick_tuning(), false, None).await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);
    let report = h.service.update("vh", restart_opts()).await.unwrap();
    // The fake control says the server is up, so take it down before the health watch starts.
    h.control.set_running("vh", false);
    h.control
        .start_fail
        .lock()
        .unwrap()
        .insert("vh".to_string());
    let health = h.service.watch_health("vh", &report.at).await;
    assert_eq!(health, Health::Failed);
    assert_eq!(h.history("vh").last().unwrap()["outcome"], "failed");
}

#[tokio::test]
async fn a_server_that_fails_to_start_after_the_update_is_failed_at_once() {
    let h = harness("success").await;
    valheim(&h, "vh").await;
    h.control.set_running("vh", true);
    h.control
        .start_fail
        .lock()
        .unwrap()
        .insert("vh".to_string());
    let report = h.service.update("vh", restart_opts()).await.unwrap();
    assert_eq!(report.failed_starts.len(), 1);
    assert!(report.restarted.is_empty());
    assert_eq!(h.history("vh").last().unwrap()["outcome"], "failed");
}
