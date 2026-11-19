//! The runner and store against fake time, fake games and a fake panel. Ports the
//! timing and result cases of tests/api/schedules.test.js and
//! tests/unit/schedulerReenable.test.js, and the time-travel rules (missed runs,
//! DST gaps and overlaps) from the scheduling note.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::{Arc, Barrier};

use chrono::Utc;
use gp_sched::runner::Clock;
use gp_sched::runner::{RunOutcome, Scheduler};
use serde_json::{json, Value};
use support::*;

const T0_BERLIN: (i32, u32, u32, u32, u32) = (2026, 9, 30, 10, 0);

fn start() -> i64 {
    let (y, m, d, h, mi) = T0_BERLIN;
    at(&chrono_tz::Europe::Berlin, y, m, d, h, mi)
}

fn daily(time: &str) -> Value {
    json!({ "type": "daily", "time": time, "days": null })
}

fn row(server: &str, ok: bool, message: &str) -> (String, bool, String) {
    (server.to_string(), ok, message.to_string())
}

fn event_types(rig: &Rig) -> Vec<&'static str> {
    rig.sink.events().iter().map(|e| e.event_type).collect()
}

fn results_of(outcome: RunOutcome) -> (bool, Vec<(String, bool, String)>) {
    match outcome {
        RunOutcome::Finished { ok, results } => (
            ok,
            results
                .into_iter()
                .map(|r| (r.server, r.ok, r.message))
                .collect(),
        ),
        other => panic!("expected a finished run, got {other:?}"),
    }
}

// ---- time travel: missed runs --------------------------------------------------

#[test]
fn a_one_off_runs_when_it_is_only_29_minutes_late_and_switches_off() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    rig.world.lock().unwrap().running.insert("Alpha".into());
    rig.world.lock().unwrap().rcon.insert("Alpha".into());
    let due = start() + HOUR;
    let id = rig
        .sched
        .add(&json!({
            "kind": "command", "servers": ["Alpha"], "options": { "command": "saveworld" },
            "when": { "type": "once", "at": iso(due) }
        }))
        .unwrap()
        .task
        .id;

    rig.tick(due + 29 * MIN);

    assert!(rig.log().contains(&"rcon: saveworld".to_string()));
    let view = rig.task(&id);
    assert_eq!(view.task.last_status.as_deref(), Some("ok"));
    assert!(!view.task.enabled, "a one-off switches itself off");
    assert_eq!(view.next_run_at, None);
}

#[test]
fn a_one_off_31_minutes_late_is_skipped_and_switched_off() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let due = start() + HOUR;
    let id = rig
        .sched
        .add(&json!({
            "kind": "backup", "servers": ["Alpha"], "options": {},
            "when": { "type": "once", "at": iso(due) }
        }))
        .unwrap()
        .task
        .id;

    rig.tick(due + 31 * MIN);

    let view = rig.task(&id);
    assert_eq!(view.task.last_status.as_deref(), Some("skipped"));
    assert_eq!(
        view.task.last_message.as_deref(),
        Some("It was due while the panel wasn't running, so it was skipped.")
    );
    assert!(
        !view.task.enabled,
        "a skipped one-off is switched off (fix)"
    );
    assert!(rig.log().is_empty(), "nothing was backed up");
    let skipped = rig.sink.events();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].event_type, "schedule.skipped");
    assert_eq!(skipped[0].level, "warn");
}

#[test]
fn a_one_off_due_three_hours_ago_is_skipped_with_no_backup() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let id = rig
        .sched
        .add(&json!({
            "kind": "backup", "servers": ["Alpha"], "options": {},
            "when": { "type": "once", "at": iso(start() - 3 * HOUR) }
        }))
        .unwrap()
        .task
        .id;

    rig.tick(start());

    assert_eq!(rig.task(&id).task.last_status.as_deref(), Some("skipped"));
    assert!(rig.log().is_empty());
}

#[test]
fn an_interval_counts_from_the_end_of_the_last_run_so_it_drifts() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    rig.world.lock().unwrap().backup_ms = 20 * MIN;
    let id = rig
        .sched
        .add(&json!({
            "kind": "backup", "servers": ["Alpha"], "options": {},
            "when": { "type": "interval", "everyMinutes": 60 }
        }))
        .unwrap()
        .task
        .id;

    rig.tick(start() + 59 * MIN);
    assert!(rig.log().is_empty(), "not due yet");

    rig.tick(start() + 60 * MIN);
    let view = rig.task(&id);
    assert_eq!(
        view.task.last_run_at,
        Some(iso(start() + 80 * MIN)),
        "stamped when it finished"
    );
    assert_eq!(
        view.next_run_at,
        Some(iso(start() + 140 * MIN)),
        "an hour after that"
    );
}

#[test]
fn a_daily_time_in_the_spring_gap_runs_at_the_first_valid_minute() {
    // Berlin, 29 March 2026: 02:00 CET jumps to 03:00 CEST.
    let rig = rig(
        shared_zone(berlin()),
        at(&chrono_tz::Europe::Berlin, 2026, 3, 28, 12, 0),
        &["Alpha"],
    );
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("02:30") }))
        .unwrap()
        .task
        .id;
    let first_valid = at(&Utc, 2026, 3, 29, 1, 0);
    assert_eq!(rig.task(&id).next_run_at, Some(iso(first_valid)));

    rig.tick(first_valid);
    assert!(rig.log().contains(&"backup Alpha".to_string()));
}

#[test]
fn a_daily_time_in_the_autumn_overlap_runs_once_at_the_first_occurrence() {
    // Berlin, 25 October 2026: 03:00 CEST falls back to 02:00 CET, so 02:30 happens twice.
    let rig = rig(
        shared_zone(berlin()),
        at(&chrono_tz::Europe::Berlin, 2026, 10, 24, 12, 0),
        &["Alpha"],
    );
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("02:30") }))
        .unwrap()
        .task
        .id;
    let first = at(&Utc, 2026, 10, 25, 0, 30);
    let second = at(&Utc, 2026, 10, 25, 1, 30);
    assert_eq!(rig.task(&id).next_run_at, Some(iso(first)));

    rig.tick(first);
    rig.tick(second);
    assert_eq!(rig.log().len(), 1, "the second 02:30 does not run it again");
    assert_eq!(
        rig.task(&id).next_run_at,
        Some(iso(at(&Utc, 2026, 10, 26, 1, 30)))
    );
}

#[test]
fn a_daily_time_in_the_lord_howe_half_hour_gap_runs_at_the_first_valid_minute() {
    // Lord Howe, 4 October 2026: 02:00 standard becomes 02:30 daylight time.
    let rig = rig(
        shared_zone(lord_howe()),
        at(&chrono_tz::Australia::Lord_Howe, 2026, 10, 3, 12, 0),
        &["Alpha"],
    );
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("02:15") }))
        .unwrap()
        .task
        .id;
    assert_eq!(
        rig.task(&id).next_run_at,
        Some(iso(at(
            &chrono_tz::Australia::Lord_Howe,
            2026,
            10,
            4,
            2,
            30
        )))
    );
}

// ---- re-enabling and editing ---------------------------------------------------

#[test]
fn switching_a_schedule_back_on_counts_from_now_and_is_not_logged_as_skipped() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let id = rig
        .sched
        .add(&json!({
            "kind": "backup", "servers": ["Alpha"], "options": {}, "enabled": false, "when": daily("04:00")
        }))
        .unwrap()
        .task
        .id;
    let later = start() + 5 * DAY;
    rig.clock.set(later);

    let back = rig
        .sched
        .update(&id, &json!({ "enabled": true }))
        .unwrap()
        .unwrap();
    assert!(back.task.enabled);
    assert!(
        back.next_run_at.is_some_and(|next| next > iso(later)),
        "next run is ahead of us"
    );
    rig.tick(later);
    assert_eq!(
        rig.task(&id).task.last_status,
        None,
        "it was not logged as skipped"
    );
}

#[test]
fn renaming_keeps_the_time_it_was_made_but_a_new_time_counts_from_now() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;
    let made = rig.task(&id).task.created_at;
    rig.clock.set(start() + DAY);

    let renamed = rig
        .sched
        .update(&id, &json!({ "name": "Nightly backup" }))
        .unwrap()
        .unwrap();
    assert_eq!(renamed.task.created_at, made);

    let moved = rig
        .sched
        .update(&id, &json!({ "when": daily("05:00") }))
        .unwrap()
        .unwrap();
    assert_eq!(moved.task.created_at, iso(start() + DAY));
    assert_eq!(moved.task.last_run_at, None);
}

#[test]
fn update_of_an_unknown_id_is_none_and_a_bad_edit_is_a_400() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    assert!(rig
        .sched
        .update("nope", &json!({ "enabled": true }))
        .unwrap()
        .is_none());
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;
    let err = rig
        .sched
        .update(&id, &json!({ "kind": "explode" }))
        .unwrap_err();
    assert_eq!(err.status(), 400);
}

// ---- refusals and what is stored ----------------------------------------------

#[test]
fn a_refused_schedule_is_a_400_and_nothing_is_stored() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let bad = [
        json!({ "kind": "backup", "servers": [], "when": daily("04:00") }),
        json!({ "kind": "backup", "servers": ["Nobody"], "when": daily("04:00") }),
        json!({ "kind": "backup", "servers": ["Alpha"], "when": { "type": "daily", "time": "4am" } }),
        json!({ "kind": "explode", "servers": ["Alpha"], "when": daily("04:00") }),
        json!({ "kind": "command", "servers": ["Alpha"], "when": daily("04:00"), "options": {} }),
    ];
    for body in bad {
        let err = rig.sched.add(&body).unwrap_err();
        assert_eq!(err.status(), 400, "{body}");
    }
    assert!(rig.sched.list().is_empty());
}

#[test]
fn the_file_is_schemaversion_then_tasks_and_survives_a_reopen() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "name": "Nightly", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;
    let text = std::fs::read_to_string(&rig.path).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    let keys: Vec<&str> = doc
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["schemaVersion", "tasks"]);
    let task_keys: Vec<&str> = doc["tasks"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        task_keys,
        [
            "id",
            "kind",
            "name",
            "servers",
            "when",
            "options",
            "enabled",
            "createdAt",
            "lastRunAt",
            "lastStatus",
            "lastMessage"
        ]
    );
    assert!(
        text.starts_with("{\n\t\"schemaVersion\""),
        "tab-indented, as Node writes it"
    );

    let reopened = Scheduler::open(
        rig.path.clone(),
        rig.clock.clone(),
        shared_zone(berlin()),
        FakeExec(Arc::clone(&rig.world)),
        Arc::new(rig.sink.clone()),
    );
    assert_eq!(reopened.list()[0].task.id, id);
}

#[test]
fn a_missing_or_damaged_file_is_an_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schedules.json");
    let make = || {
        Scheduler::open(
            path.clone(),
            FakeClock::new(0),
            shared_zone(berlin()),
            FakeExec(Arc::new(std::sync::Mutex::new(World::new(&["Alpha"])))),
            Arc::new(RecordingSink::default()),
        )
    };
    assert!(make().list().is_empty(), "missing");
    std::fs::write(&path, "{ not json").unwrap();
    assert!(make().list().is_empty(), "damaged");
}

#[test]
fn forgetting_a_server_takes_it_out_and_drops_schedules_left_empty() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha", "Beta"]);
    let both = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha", "Beta"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;
    rig.sched
        .add(&json!({ "kind": "backup", "servers": ["Beta"], "options": {}, "when": daily("05:00") }))
        .unwrap();

    rig.sched.forget_server("Beta").unwrap();

    let list = rig.sched.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].task.id, both);
    assert_eq!(list[0].task.servers, ["Alpha"]);
}

// ---- running tasks --------------------------------------------------------------

#[test]
fn a_restart_of_a_stopped_server_is_left_alone_and_counts_as_ok() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let id = rig
        .sched
        .add(&json!({ "kind": "restart", "servers": ["Alpha"], "options": { "warnMinutes": [] }, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    let (ok, results) = results_of(rig.sched.run_task(&id, true).unwrap());

    assert!(ok);
    assert_eq!(
        results,
        vec![row("Alpha", true, "wasn't running, so left alone")]
    );
    assert!(rig.log().is_empty());
    assert_eq!(event_types(&rig), ["schedule.ran"]);
}

#[test]
fn a_restart_warns_in_turn_restarts_and_logs_one_event() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    rig.world.lock().unwrap().running.insert("Alpha".into());
    let id = rig
        .sched
        .add(&json!({ "kind": "restart", "name": "Nightly restart", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    let before = rig.clock.now_ms();
    let (ok, results) = results_of(rig.sched.run_task(&id, true).unwrap());

    assert!(ok);
    assert_eq!(results, vec![row("Alpha", true, "restarted")]);
    assert_eq!(
        rig.clock.now_ms() - before,
        10 * MIN,
        "the countdown lasts ten minutes"
    );
    let warnings = rig.world.lock().unwrap().warnings.clone();
    assert_eq!(
        warnings,
        [
            "Alpha: Server restarting in 10 minutes. Please find a safe place to log off.",
            "Alpha: Server restarting in 5 minutes. Please find a safe place to log off.",
            "Alpha: Server restarting in 1 minute. Please find a safe place to log off.",
            "Alpha: Server restarting now.",
        ]
    );
    assert_eq!(rig.log(), ["restart Alpha"]);
    let restarts: Vec<_> = rig
        .sink
        .events()
        .into_iter()
        .filter(|e| e.event_type == "server.restarted.scheduled")
        .collect();
    assert_eq!(restarts.len(), 1);
    assert_eq!(restarts[0].message, "Alpha was restarted on schedule.");
    assert_eq!(restarts[0].server.as_deref(), Some("Alpha"));
    let ran = rig.task(&id).task;
    assert_eq!(ran.last_status.as_deref(), Some("ok"));
    assert_eq!(ran.last_message.as_deref(), Some("Alpha: restarted"));
}

#[test]
fn a_restart_that_does_not_come_back_fails_with_the_logs_hint() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    {
        let mut world = rig.world.lock().unwrap();
        world.running.insert("Alpha".into());
        world.restart_ok = false;
    }
    let id = rig
        .sched
        .add(&json!({ "kind": "restart", "servers": ["Alpha"], "options": { "warnMinutes": [] }, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    let (ok, results) = results_of(rig.sched.run_task(&id, false).unwrap());

    assert!(!ok);
    assert!(results[0].2.contains("Check its Logs tab."));
    assert_eq!(rig.task(&id).task.last_status.as_deref(), Some("failed"));
    assert!(rig
        .sink
        .events()
        .iter()
        .all(|e| e.event_type != "server.restarted.scheduled"));
    assert_eq!(rig.sink.events()[0].event_type, "schedule.failed");
    assert_eq!(rig.sink.events()[0].level, "error");
}

#[test]
fn announcements_say_each_message_in_turn_and_wrap_round() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    {
        let mut world = rig.world.lock().unwrap();
        world.running.insert("Alpha".into());
        world.rcon.insert("Alpha".into());
    }
    let id = rig
        .sched
        .add(&json!({
            "kind": "announce", "name": "Reminders", "servers": ["Alpha"],
            "when": { "type": "interval", "everyMinutes": 30 },
            "options": { "messages": ["Join our Discord", "Be kind to each other"] }
        }))
        .unwrap()
        .task
        .id;

    let (_, first) = results_of(rig.sched.run_task(&id, false).unwrap());
    assert_eq!(first[0].2, "announced \"Join our Discord\"");
    rig.sched.run_task(&id, false).unwrap();
    rig.sched.run_task(&id, false).unwrap();

    let said: Vec<String> = rig
        .log()
        .into_iter()
        .filter_map(|line| line.strip_prefix("broadcast ").map(str::to_string))
        .collect();
    assert_eq!(
        said,
        [
            "Join our Discord",
            "Be kind to each other",
            "Join our Discord"
        ]
    );
    assert_eq!(
        rig.task(&id).task.next_message,
        Some(1),
        "three runs leave the rotation on the second message"
    );
}

#[test]
fn an_announcement_to_a_stopped_server_does_not_move_the_rotation() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let id = rig
        .sched
        .add(&json!({
            "kind": "announce", "servers": ["Alpha"], "when": { "type": "interval", "everyMinutes": 30 },
            "options": { "messages": ["hi", "there"] }
        }))
        .unwrap()
        .task
        .id;

    let (_, results) = results_of(rig.sched.run_task(&id, false).unwrap());

    assert_eq!(results[0].2, "wasn't running, so nothing was announced");
    assert_eq!(rig.task(&id).task.next_message, None);
}

#[test]
fn an_announcement_with_no_rcon_fails_and_keeps_the_rotation() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    rig.world.lock().unwrap().running.insert("Alpha".into());
    let id = rig
        .sched
        .add(&json!({
            "kind": "announce", "servers": ["Alpha"], "when": { "type": "interval", "everyMinutes": 30 },
            "options": { "messages": ["hi"] }
        }))
        .unwrap()
        .task
        .id;

    let (ok, results) = results_of(rig.sched.run_task(&id, false).unwrap());

    assert!(!ok);
    assert_eq!(
        results[0].2,
        "couldn't announce: RCON isn't set up for this server"
    );
    let task = rig.task(&id).task;
    assert_eq!(task.last_status.as_deref(), Some("failed"));
    assert_eq!(task.next_message, None);
}

#[test]
fn a_command_goes_over_rcon_only_to_a_running_server() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha", "Beta"]);
    {
        let mut world = rig.world.lock().unwrap();
        world.running.insert("Alpha".into());
        world.rcon.insert("Alpha".into());
    }
    let id = rig
        .sched
        .add(&json!({ "kind": "command", "servers": ["Alpha", "Beta"], "options": { "command": "saveworld" }, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    let (ok, results) = results_of(rig.sched.run_task(&id, false).unwrap());

    assert!(ok, "a server that is not running is ok, as in Node");
    assert_eq!(results[0], row("Alpha", true, "sent (no reply)"));
    assert_eq!(
        results[1],
        row("Beta", true, "wasn't running, so the command wasn't sent")
    );
    assert!(rig.log().contains(&"rcon: saveworld".to_string()));
}

#[test]
fn one_failing_server_fails_the_run_but_the_others_still_run() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha", "Beta"]);
    {
        let mut world = rig.world.lock().unwrap();
        world.running.insert("Alpha".into());
        world.running.insert("Beta".into());
        world.rcon.insert("Alpha".into());
    }
    let id = rig
        .sched
        .add(&json!({ "kind": "command", "name": "Save", "servers": ["Alpha", "Beta"], "options": { "command": "saveworld" }, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    let (ok, results) = results_of(rig.sched.run_task(&id, true).unwrap());

    assert!(!ok);
    assert_eq!(results[0].2, "sent (no reply)");
    assert_eq!(
        results[1],
        row("Beta", false, "RCON isn't set up for this server")
    );
    let task = rig.task(&id).task;
    assert_eq!(task.last_status.as_deref(), Some("failed"));
    assert_eq!(
        task.last_message.as_deref(),
        Some("Alpha: sent (no reply); Beta: RCON isn't set up for this server")
    );
    let event = rig.sink.events().pop().unwrap();
    assert_eq!(event.event_type, "schedule.failed");
    assert_eq!(event.server, None, "two servers, so no single server name");
    assert_eq!(
        event.message,
        "Ran: Save had a problem. Alpha: sent (no reply); Beta: RCON isn't set up for this server"
    );
}

#[test]
fn a_server_deleted_during_the_schedule_fails_only_that_server() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha", "Beta"]);
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha", "Beta"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;
    rig.world.lock().unwrap().servers.retain(|s| s != "Beta");

    let (ok, results) = results_of(rig.sched.run_task(&id, false).unwrap());

    assert!(!ok);
    assert_eq!(results[0], row("Alpha", true, "backed up"));
    assert_eq!(
        results[1],
        row("Beta", false, "the server no longer exists")
    );
}

#[test]
fn an_unchanged_backup_reports_skipped_but_is_not_a_failure() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    rig.world.lock().unwrap().backup_unchanged = true;
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    let (ok, results) = results_of(rig.sched.run_task(&id, false).unwrap());

    assert!(ok);
    assert_eq!(results[0].2, "no changes since last backup, skipped");
}

#[test]
fn a_run_already_in_progress_refuses_a_second_run() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    rig.world.lock().unwrap().gate = Some((Arc::clone(&started), Arc::clone(&release)));
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    let sched = Arc::clone(&rig.sched);
    let first_id = id.clone();
    let runner = std::thread::spawn(move || sched.run_task(&first_id, false).unwrap());
    started.wait();

    assert_eq!(
        rig.sched.run_task(&id, true).unwrap(),
        RunOutcome::AlreadyRunning
    );
    assert!(rig.sched.list()[0].running);

    release.wait();
    let (ok, _) = results_of(runner.join().unwrap());
    assert!(ok);
    assert!(!rig.sched.list()[0].running);
}

#[test]
fn a_task_that_is_not_there_is_not_found() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    assert_eq!(
        rig.sched.run_task("nope", true).unwrap(),
        RunOutcome::NotFound
    );
}

#[test]
fn the_message_and_event_for_a_single_server_run_name_the_server_and_the_task() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "name": "Nightly", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    rig.sched.run_task(&id, false).unwrap();

    let event = rig.sink.events().pop().unwrap();
    assert_eq!(event.event_type, "schedule.ran");
    assert_eq!(event.level, "info");
    assert_eq!(event.server.as_deref(), Some("Alpha"));
    assert_eq!(
        event.message,
        "Scheduled: Nightly finished. Alpha: backed up"
    );
    assert_eq!(
        event.data.unwrap(),
        json!({ "taskId": id, "kind": "backup" })
    );
}

#[test]
fn a_run_over_a_long_summary_keeps_the_last_message_to_500_characters() {
    let names: Vec<String> = (0..20).map(|i| format!("Server number {i:02}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let rig = rig(shared_zone(berlin()), start(), &refs);
    let id = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": names, "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;

    rig.sched.run_task(&id, false).unwrap();

    let message = rig.task(&id).task.last_message.unwrap();
    assert_eq!(message.encode_utf16().count(), 500);
}

#[test]
fn ids_are_random_uuids_and_each_add_gets_its_own() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let a = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;
    let b = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap()
        .task
        .id;
    assert_ne!(a, b);
    assert_eq!(a.len(), 36);
}

#[test]
fn a_task_view_lists_the_stored_keys_then_next_run_and_running() {
    let rig = rig(shared_zone(berlin()), start(), &["Alpha"]);
    let view = rig
        .sched
        .add(&json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": daily("04:00") }))
        .unwrap();
    let value = view.to_value();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let n = keys.len();
    assert_eq!(&keys[n - 2..], ["nextRunAt", "running"]);
    assert_eq!(value["running"], json!(false));
}
