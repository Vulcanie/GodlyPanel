//! The update check: installed build against the remote build on the server's branch.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod update_common;

use std::sync::Arc;

use gp_install::build_tracker::AppInfoSource;
use gp_install::update::{update_group, CheckStatus, SteamAppInfo};
use serde_json::json;
use update_common::{app_info_text, harness, harness_with, quick_tuning, Harness};

async fn with_server(h: &Harness) {
    h.add_server("valheim-a", json!({})).await;
}

#[tokio::test]
async fn up_to_date_when_installed_matches_remote() {
    let h = harness("success").await;
    with_server(&h).await;
    h.fake_info.set(Ok(app_info_text("100")));
    let check = h.service.check("valheim-a").await.unwrap();
    assert_eq!(check.status, CheckStatus::UpToDate);
    assert_eq!(check.installed.as_deref(), Some("100"));
    assert_eq!(check.remote.as_deref(), Some("100"));
    assert_eq!(check.branch, "public");
    assert_eq!(check.app_id, 896660);
}

#[tokio::test]
async fn outdated_when_remote_is_newer() {
    let h = harness("success").await;
    with_server(&h).await;
    h.fake_info.set(Ok(app_info_text("101")));
    let check = h.service.check("valheim-a").await.unwrap();
    assert_eq!(check.status, CheckStatus::Outdated);
    assert_eq!(check.remote.as_deref(), Some("101"));
}

#[tokio::test]
async fn remote_unreachable_says_why() {
    let h = harness("success").await;
    with_server(&h).await;
    h.fake_info.set(Err("the network is down".to_string()));
    let check = h.service.check("valheim-a").await.unwrap();
    match check.status {
        CheckStatus::RemoteUnreachable(reason) => assert!(reason.contains("network is down")),
        other => panic!("expected RemoteUnreachable, got {other:?}"),
    }
    assert_eq!(check.remote, None);
}

#[tokio::test]
async fn installed_unknown_without_a_manifest() {
    let h = harness("success").await;
    h.add_server(
        "valheim-a",
        json!({ "installDir": h.dir.path().join("nothing-here").to_string_lossy() }),
    )
    .await;
    h.fake_info.set(Ok(app_info_text("100")));
    let check = h.service.check("valheim-a").await.unwrap();
    assert_eq!(check.status, CheckStatus::InstalledUnknown);
    assert_eq!(check.installed, None);
}

#[tokio::test]
async fn the_servers_own_branch_is_compared() {
    let h = harness("success").await;
    h.add_server("valheim-beta", json!({ "updateBranch": "beta" }))
        .await;
    // The beta branch is "1009" in the fixture; the install is on "100", so it is outdated on beta.
    h.fake_info.set(Ok(app_info_text("100")));
    let check = h.service.check("valheim-beta").await.unwrap();
    assert_eq!(check.branch, "beta");
    assert_eq!(check.remote.as_deref(), Some("1009"));
    assert_eq!(check.status, CheckStatus::Outdated);
}

#[tokio::test]
async fn the_real_source_runs_steamcmd_and_reads_the_branch() {
    // The fake SteamCMD prints app_info.txt for `+app_info_print`; the install is on build 100, so it is up to date.
    let source: Arc<dyn AppInfoSource> = Arc::new(SteamAppInfo::default());
    let h = harness_with("success", quick_tuning(), false, Some(source)).await;
    with_server(&h).await;
    let check = h.service.check("valheim-a").await.unwrap();
    assert_eq!(check.status, CheckStatus::UpToDate, "{check:?}");
    assert_eq!(check.remote.as_deref(), Some("100"));
    assert_eq!(h.steam_runs(), 0, "a build check does not run an update");
}

#[tokio::test]
async fn an_unknown_server_is_not_found() {
    let h = harness("success").await;
    assert!(h.service.check("nobody").await.is_err());
}

#[tokio::test]
async fn ark_siblings_share_one_update_group() {
    let all = vec![
        json!({"name": "ark-a", "type": "ark", "installDir": "D:\\ark"}),
        json!({"name": "ark-b", "type": "ark", "installDir": "D:\\ark"}),
        json!({"name": "ark-c", "type": "ark", "installDir": "D:\\other"}),
        json!({"name": "val", "type": "valheim", "installDir": "D:\\ark"}),
    ];
    assert_eq!(update_group(&all, &all[0]), vec!["ark-a", "ark-b"]);
    assert_eq!(update_group(&all, &all[3]), vec!["val"]);
}
