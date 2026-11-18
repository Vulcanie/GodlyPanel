//! The automatic update rules: the countdown and its warnings, the retry after a failed rollout, the shared lock, opt-in
//! settings, and the build record.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod update_common;

use std::time::{Duration, Instant};

use gp_install::auto_update::{is_enabled, read_settings, set_enabled, AutoUpdater};
use gp_install::update::Tuning;
use serde_json::json;
use update_common::{app_info_text, harness_with, quick_tuning, Harness};

const T0_BUILD: &str = "100";
const NEW_BUILD: &str = "200";

/// A harness whose auto-update source is the fake build list, with one server opted in and on build 100.
async fn setup(scenario: &str) -> (Harness, AutoUpdater, Instant) {
    let h = harness_with(scenario, quick_tuning(), false, None).await;
    h.add_server("vh", json!({ "autoUpdate": true })).await;
    h.control.set_running("vh", true);
    let updater = AutoUpdater::new(h.service.clone(), h.fake_info.clone(), h.notifier.clone());
    (h, updater, Instant::now())
}

async fn seed(h: &Harness, updater: &mut AutoUpdater, t0: Instant) {
    h.fake_info.set(Ok(app_info_text(T0_BUILD)));
    let report = updater.tick(t0).await;
    assert!(
        report.started.is_empty(),
        "the first check only sets the baseline"
    );
}

fn announce(h: &Harness, build: &str) {
    h.fake_info.set(Ok(app_info_text(build)));
}

#[tokio::test]
async fn a_build_change_counts_down_warns_then_updates() {
    let (h, mut updater, t0) = setup("success").await;
    seed(&h, &mut updater, t0).await;
    announce(&h, NEW_BUILD);

    let r = updater.tick(t0).await;
    assert_eq!(r.started.len(), 1);
    assert_eq!(r.notices, 1, "the 15-minute warning goes out at once");
    assert!(h
        .notifier
        .broadcasts()
        .iter()
        .any(|(_, m)| m.contains("15 minutes")));
    assert!(h
        .notifier
        .alerts()
        .iter()
        .any(|m| m.contains("Update detected")));

    let r = updater.tick(t0 + Duration::from_secs(5 * 60)).await;
    assert_eq!(r.notices, 1);
    assert!(h
        .notifier
        .broadcasts()
        .iter()
        .any(|(_, m)| m.contains("10 minutes")));

    let r = updater.tick(t0 + Duration::from_secs(10 * 60)).await;
    assert_eq!(r.notices, 1);
    assert!(h
        .notifier
        .broadcasts()
        .iter()
        .any(|(_, m)| m.contains("5 minutes")));

    // The window: nothing is updated before the countdown has run out.
    let r = updater.tick(t0 + Duration::from_secs(14 * 60)).await;
    assert!(r.updated.is_empty() && r.failed.is_empty());
    assert_eq!(h.steam_runs(), 0);
    assert_eq!(updater.pending(), 1);

    let r = updater.tick(t0 + Duration::from_secs(15 * 60)).await;
    assert_eq!(r.updated.len(), 1, "{r:?}");
    assert_eq!(h.steam_runs(), 1);
    assert!(
        h.control.calls().contains(&"start vh".to_string()),
        "a running server is restarted"
    );
    assert!(h
        .notifier
        .alerts()
        .iter()
        .any(|m| m.contains("Update rollout complete")));
    assert_eq!(updater.pending(), 0);

    // The build is marked as seen, so the next check reports nothing.
    let state = h.build_state().expect("build record");
    assert_eq!(state["896660:public"], NEW_BUILD);
    let r = updater.tick(t0 + Duration::from_secs(16 * 60)).await;
    assert!(r.started.is_empty());
}

#[tokio::test]
async fn a_failed_rollout_is_not_marked_and_is_retried_on_the_next_check() {
    // The first run fails, the second succeeds.
    let (h, mut updater, t0) = setup("error,success").await;
    seed(&h, &mut updater, t0).await;
    announce(&h, NEW_BUILD);
    updater.tick(t0).await;

    let r = updater.tick(t0 + Duration::from_secs(15 * 60)).await;
    assert_eq!(r.failed.len(), 1, "{r:?}");
    assert!(r.updated.is_empty());
    let state = h.build_state().expect("baseline");
    assert_eq!(
        state["896660:public"], T0_BUILD,
        "a failed rollout does not move the baseline"
    );

    // The next check sees the change again and starts a new countdown.
    let r = updater.tick(t0 + Duration::from_secs(16 * 60)).await;
    assert_eq!(r.started.len(), 1, "{r:?}");

    let r = updater.tick(t0 + Duration::from_secs(31 * 60)).await;
    assert_eq!(r.updated.len(), 1, "{r:?}");
    assert_eq!(h.build_state().unwrap()["896660:public"], NEW_BUILD);
}

#[tokio::test]
async fn an_update_never_overlaps_a_manual_one() {
    let (h, mut updater, t0) = setup("success").await;
    seed(&h, &mut updater, t0).await;
    announce(&h, NEW_BUILD);
    updater.tick(t0).await;

    // A manual update (or backup, or restart) holds the server.
    let held = h.ops.try_acquire("vh", "backup").unwrap();
    let r = updater.tick(t0 + Duration::from_secs(15 * 60)).await;
    assert_eq!(r.failed.len(), 1);
    assert!(r.failed[0].1.contains("busy"), "{:?}", r.failed);
    assert_eq!(
        h.steam_runs(),
        0,
        "SteamCMD did not run over the manual job"
    );
    assert!(!h.control.calls().iter().any(|c| c.starts_with("stop")));
    assert_eq!(h.build_state().unwrap()["896660:public"], T0_BUILD);
    drop(held);

    // Released: the next check starts over and the update runs.
    updater.tick(t0 + Duration::from_secs(16 * 60)).await;
    let r = updater.tick(t0 + Duration::from_secs(31 * 60)).await;
    assert_eq!(r.updated.len(), 1, "{r:?}");
}

#[tokio::test]
async fn a_build_no_one_opted_in_to_is_left_unmarked() {
    let h = harness_with("success", Tuning::default(), false, None).await;
    h.add_server("vh", json!({ "autoUpdate": false })).await;
    let mut updater = AutoUpdater::new(h.service.clone(), h.fake_info.clone(), h.notifier.clone());
    let t0 = Instant::now();
    seed(&h, &mut updater, t0).await;
    announce(&h, NEW_BUILD);

    let r = updater.tick(t0).await;
    assert!(r.started.is_empty());
    assert_eq!(r.not_opted_in.len(), 1);
    assert_eq!(updater.pending(), 0);
    assert_eq!(h.build_state().unwrap()["896660:public"], T0_BUILD);
}

#[tokio::test]
async fn the_settings_file_overrides_the_server_default() {
    let h = harness_with("success", Tuning::default(), false, None).await;
    h.add_server("vh", json!({ "autoUpdate": true })).await;
    let path = h.paths.auto_update_file.clone();
    let server = h.service.store().get("vh").await.unwrap();

    assert!(
        is_enabled(&read_settings(&path), &server),
        "the server default applies with no file"
    );
    set_enabled(&path, "vh", false).unwrap();
    assert!(
        !is_enabled(&read_settings(&path), &server),
        "a stored toggle wins"
    );

    // Node's layout: two-space indent and no trailing newline.
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, "{\n  \"vh\": false\n}");
}

#[tokio::test]
async fn a_failed_build_check_does_nothing_else() {
    let (h, mut updater, t0) = setup("success").await;
    h.fake_info.set(Err("the network is down".to_string()));
    let r = updater.tick(t0).await;
    assert!(
        r.check_error.is_none(),
        "a failed remote check is a warning, as in Node"
    );
    assert!(!r.warnings.is_empty());
    assert!(r.started.is_empty());
    assert_eq!(h.steam_runs(), 0);
}

#[tokio::test]
async fn run_stops_when_asked() {
    let (h, updater, _t0) = setup("success").await;
    let token = gp_install::steamcmd::CancelToken::new();
    let handle = tokio::spawn({
        let token = token.clone();
        async move { updater.run(Duration::from_millis(20), token).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    token.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("the loop stops")
        .unwrap();
    drop(h);
}
