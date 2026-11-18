//! The SteamCMD driver against the fake SteamCMD (`src/bin/fakesteamcmd.rs`): verdicts, progress, retries, timeouts
//! and cancellation, with real processes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gp_install::build_tracker::{branch_build_id, AppInfoSource, SteamCmdAppInfo};
use gp_install::steamcmd::{
    exe_name, run, run_app_job, AppJob, JobKind, JobOptions, Progress, RunOptions, SteamError,
};

/// A folder holding a copy of the fake SteamCMD and the scenario it should follow.
struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn new(scenario: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(exe_name());
        std::fs::copy(env!("CARGO_BIN_EXE_fakesteamcmd"), &exe).unwrap();
        std::fs::write(dir.path().join("scenario.txt"), scenario).unwrap();
        Self { dir }
    }

    fn exe(&self) -> PathBuf {
        self.dir.path().join(exe_name())
    }

    fn runs(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("runs.txt")).unwrap_or_default()
    }
}

fn install_job() -> AppJob {
    AppJob::new(
        JobKind::Install,
        896660,
        Some(PathBuf::from("D:\\servers\\valheim")),
    )
}

fn options(timeout: Duration) -> JobOptions<'static> {
    JobOptions::new(timeout)
}

#[tokio::test]
async fn a_confirmed_install_succeeds_in_one_run() {
    let fake = Fake::new("success");
    let mut opts = options(Duration::from_secs(30));
    let report = run_app_job(&fake.exe(), &install_job(), &mut opts)
        .await
        .unwrap();
    assert_eq!(report.attempts, 1);
    assert_eq!(report.exit_code, Some(0));
    assert_eq!(fake.runs(), "1");
}

#[tokio::test]
async fn an_update_uses_the_same_verdict() {
    let fake = Fake::new("uptodate");
    let job = AppJob::new(JobKind::Update, 896660, None);
    let mut opts = options(Duration::from_secs(30));
    let report = run_app_job(&fake.exe(), &job, &mut opts).await.unwrap();
    assert_eq!(report.attempts, 1);
}

#[tokio::test]
async fn progress_lines_are_reported_as_they_arrive() {
    let fake = Fake::new("success");
    let seen: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let mut opts = options(Duration::from_secs(30));
    opts.run.on_progress = Some(Box::new(move |p| sink.lock().unwrap().push(p)));
    run_app_job(&fake.exe(), &install_job(), &mut opts)
        .await
        .unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "two redraws and the final line");
    assert_eq!(seen[1].phase, "downloading");
    assert!((seen[1].percent - 45.2).abs() < 1e-9);
    assert_eq!((seen[1].bytes_done, seen[1].bytes_total), (226, 500));
    assert!((seen[2].percent - 100.0).abs() < 1e-9);
}

#[tokio::test]
async fn output_lines_reach_the_log_callback() {
    let fake = Fake::new("success");
    let lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let mut opts = options(Duration::from_secs(30));
    opts.run.on_line = Some(Box::new(move |line| {
        sink.lock().unwrap().push(line.to_string())
    }));
    run_app_job(&fake.exe(), &install_job(), &mut opts)
        .await
        .unwrap();
    let lines = lines.lock().unwrap();
    assert!(lines
        .iter()
        .any(|l| l.starts_with("Success! App '896660' fully installed.")));
}

#[tokio::test]
async fn missing_configuration_is_retried_then_succeeds() {
    let fake = Fake::new("missing,success");
    let mut opts = options(Duration::from_secs(30));
    let report = run_app_job(&fake.exe(), &install_job(), &mut opts)
        .await
        .unwrap();
    assert_eq!(report.attempts, 2);
    assert_eq!(fake.runs(), "2");
}

#[tokio::test]
async fn the_app_state_error_after_an_update_job_is_retried() {
    let fake = Fake::new("transient,success");
    let job = AppJob::new(JobKind::Update, 896660, None);
    let mut opts = options(Duration::from_secs(30));
    let report = run_app_job(&fake.exe(), &job, &mut opts).await.unwrap();
    assert_eq!(report.attempts, 2);
}

#[tokio::test]
async fn retries_stop_at_the_limit_with_a_clear_failure() {
    let fake = Fake::new("missing");
    let mut opts = options(Duration::from_secs(30));
    let err = run_app_job(&fake.exe(), &install_job(), &mut opts)
        .await
        .unwrap_err();
    assert_eq!(fake.runs(), "3", "three runs, as Node allows");
    match err {
        SteamError::Failed { message } => assert!(message.contains("after 3 runs"), "{message}"),
        other => panic!("unexpected error: {other}"),
    }
}

#[tokio::test]
async fn an_error_line_is_the_failure_message() {
    let fake = Fake::new("error");
    let mut opts = options(Duration::from_secs(30));
    let err = run_app_job(&fake.exe(), &install_job(), &mut opts)
        .await
        .unwrap_err();
    assert_eq!(fake.runs(), "1", "a hard error is not retried");
    assert_eq!(
        err.to_string(),
        "SteamCMD couldn't install the game: Disk write failure (28)"
    );
}

#[tokio::test]
async fn exit_zero_without_the_closing_line_is_a_failure() {
    let fake = Fake::new("unconfirmed");
    let job = AppJob::new(JobKind::Update, 896660, None);
    let mut opts = options(Duration::from_secs(30));
    let err = run_app_job(&fake.exe(), &job, &mut opts).await.unwrap_err();
    assert!(
        err.to_string().contains("without confirming the update"),
        "{err}"
    );
}

#[tokio::test]
async fn a_run_that_goes_past_its_timeout_has_its_whole_tree_ended() {
    let fake = Fake::new("hang");
    let mut opts = RunOptions::new(Duration::from_secs(3));
    let started = Instant::now();
    let err = run(
        &fake.exe(),
        &["+app_update".into(), "896660".into()],
        &mut opts,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SteamError::TimedOut { .. }), "{err}");
    assert!(started.elapsed() < Duration::from_secs(60));

    let grandchild = read_pid(&fake);
    assert!(
        wait_until_gone(grandchild).await,
        "grandchild {grandchild} is still running"
    );
}

#[tokio::test]
async fn cancelling_a_run_ends_it_and_its_children() {
    let fake = Fake::new("hang");
    let mut opts = RunOptions::new(Duration::from_secs(600));
    let cancel = opts.cancel.clone();
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        cancel.cancel();
    });
    let err = run(
        &fake.exe(),
        &["+app_update".into(), "896660".into()],
        &mut opts,
    )
    .await
    .unwrap_err();
    canceller.await.unwrap();
    assert!(matches!(err, SteamError::Cancelled), "{err}");

    let grandchild = read_pid(&fake);
    assert!(
        wait_until_gone(grandchild).await,
        "grandchild {grandchild} is still running"
    );
}

#[tokio::test]
async fn a_cancelled_job_does_not_start_another_run() {
    let fake = Fake::new("missing,success");
    let mut opts = options(Duration::from_secs(30));
    opts.run.cancel.cancel();
    let err = run_app_job(&fake.exe(), &install_job(), &mut opts)
        .await
        .unwrap_err();
    assert!(matches!(err, SteamError::Cancelled));
    assert_eq!(fake.runs(), "", "no run was started");
}

#[tokio::test]
async fn the_build_check_reads_the_branch_build_from_app_info() {
    let fake = Fake::new("success");
    let app_info = "AppID : 412680, change number : 1/1\n\"412680\"\n{\n\t\"depots\"\n\t{\n\t\t\"branches\"\n\t\t{\n\t\t\t\"public\"\n\t\t\t{\n\t\t\t\t\"buildid\"\t\t\"4444\"\n\t\t\t}\n\t\t\t\"evrima\"\n\t\t\t{\n\t\t\t\t\"buildid\"\t\t\"5555\"\n\t\t\t}\n\t\t}\n\t}\n}\n";
    std::fs::write(fake.dir.path().join("app_info.txt"), app_info).unwrap();

    let source = SteamCmdAppInfo {
        timeout: Duration::from_secs(30),
    };
    let text = source.app_info(&fake.exe(), 412680).await.unwrap();
    assert_eq!(branch_build_id(&text, "public").as_deref(), Some("4444"));
    assert_eq!(branch_build_id(&text, "evrima").as_deref(), Some("5555"));
}

/// The pid the hanging fake wrote for its grandchild.
fn read_pid(fake: &Fake) -> u32 {
    let text = std::fs::read_to_string(fake.dir.path().join("grandchild.pid")).expect("pid file");
    text.trim().parse().expect("pid")
}

/// Polls until the process is gone, for up to ten seconds.
async fn wait_until_gone(pid: u32) -> bool {
    for _ in 0..100 {
        if gp_platform::process(pid).is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}
