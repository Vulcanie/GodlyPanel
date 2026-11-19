//! Ports of tests/unit/schedule.test.js and tests/unit/countdown.test.js: due
//! times, the decision to run or skip, and validation with Node's error texts.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use gp_sched::runner::{run_countdown, Clock};
use gp_sched::schedule::{decide, due_at, next_daily, validate_task, Kind, Task, Verdict, When};
use serde_json::{json, Value};
use support::*;

fn validate(input: &Value, servers: &[String]) -> Result<gp_sched::schedule::Clean, String> {
    validate_task(input, servers, &berlin()).map_err(|err| format!("{err} ({})", err.status()))
}

fn servers(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

fn ms(y: i32, m: u32, d: u32, h: u32, mi: u32) -> i64 {
    at(&chrono_tz::Europe::Berlin, y, m, d, h, mi)
}

fn task_with(created: i64, last_run: Option<i64>, when: When, enabled: bool) -> Task {
    Task {
        id: "t".into(),
        kind: Kind::Backup,
        name: String::new(),
        servers: vec!["Alpha".into()],
        when,
        options: Default::default(),
        enabled,
        created_at: iso(created),
        last_run_at: last_run.map(iso),
        last_status: None,
        last_message: None,
        next_message: None,
        extra: Default::default(),
    }
}

// ---- when tasks are due ----------------------------------------------------------

#[test]
fn finds_the_next_time_of_day_today_if_it_has_not_passed_yet() {
    let zone = berlin();
    assert_eq!(
        next_daily("04:30", None, ms(2026, 9, 30, 3, 0), &zone),
        Some(ms(2026, 9, 30, 4, 30))
    );
    assert_eq!(
        next_daily("04:30", None, ms(2026, 9, 30, 5, 0), &zone),
        Some(ms(2026, 10, 1, 4, 30))
    );
    assert_eq!(
        next_daily("04:30", None, ms(2026, 9, 30, 4, 30), &zone),
        Some(ms(2026, 10, 1, 4, 30)),
        "strictly after"
    );
}

#[test]
fn honours_days_of_the_week_including_across_a_month_end() {
    let zone = berlin();
    // 2026-09-30 is a Wednesday (3). Saturday is 6.
    assert_eq!(
        next_daily("12:00", Some(&[6]), ms(2026, 9, 30, 13, 0), &zone),
        Some(ms(2026, 10, 3, 12, 0))
    );
    assert_eq!(
        next_daily("12:00", Some(&[3]), ms(2026, 9, 30, 13, 0), &zone),
        Some(ms(2026, 10, 7, 12, 0))
    );
}

#[test]
fn counts_from_when_a_task_was_made_or_last_ran() {
    let made = ms(2026, 9, 30, 10, 0);
    let zone = berlin();
    let daily = task_with(
        made,
        None,
        When::Daily {
            time: "04:00".into(),
            days: None,
        },
        true,
    );
    assert_eq!(
        due_at(&daily, &zone),
        Some(ms(2026, 10, 1, 4, 0)).map(|v| v as f64)
    );
    let ran = task_with(
        made,
        Some(ms(2026, 10, 1, 4, 0)),
        When::Daily {
            time: "04:00".into(),
            days: None,
        },
        true,
    );
    assert_eq!(
        due_at(&ran, &zone),
        Some(ms(2026, 10, 2, 4, 0)).map(|v| v as f64)
    );

    let every = task_with(made, None, When::Interval { every_minutes: 360 }, true);
    assert_eq!(due_at(&every, &zone), Some((made + 6 * HOUR) as f64));
    let every_ran = task_with(
        made,
        Some(made + 7 * HOUR),
        When::Interval { every_minutes: 360 },
        true,
    );
    assert_eq!(due_at(&every_ran, &zone), Some((made + 13 * HOUR) as f64));

    let once = task_with(
        made,
        None,
        When::Once {
            at: iso(made + 5000),
        },
        true,
    );
    assert_eq!(due_at(&once, &zone), Some((made + 5000) as f64));
    let once_ran = task_with(
        made,
        Some(made + 6000),
        When::Once {
            at: iso(made + 5000),
        },
        true,
    );
    assert_eq!(
        due_at(&once_ran, &zone),
        None,
        "a one-off does not come round again"
    );
}

#[test]
fn runs_what_is_due_waits_for_what_is_not_and_skips_what_is_long_overdue() {
    let made = ms(2026, 9, 30, 10, 0);
    let zone = berlin();
    let task = task_with(made, None, When::Interval { every_minutes: 60 }, true);
    let due = made + HOUR;
    let catch_up = 30 * MIN;
    assert_eq!(decide(&task, due - 1000, catch_up, &zone), Verdict::Wait);
    assert_eq!(decide(&task, due, catch_up, &zone), Verdict::Run);
    assert_eq!(
        decide(&task, due + 29 * MIN, catch_up, &zone),
        Verdict::Run,
        "a little late still runs"
    );
    assert_eq!(
        decide(&task, due + 31 * MIN, catch_up, &zone),
        Verdict::Skip,
        "a weekend late does not"
    );
}

// ---- checking a schedule before it is saved ---------------------------------------

#[test]
fn accepts_a_sensible_one_and_fills_in_the_defaults() {
    let s = servers(&["Alpha", "Beta"]);
    let good = json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "daily", "time": "04:00" } });
    let t = validate(&good, &s).unwrap();
    assert_eq!(t.options.warn_minutes, Some(vec![10, 5, 1]));
    assert_eq!(
        t.when,
        When::Daily {
            time: "04:00".into(),
            days: None
        }
    );
    assert!(t.enabled);
}

#[test]
fn every_day_of_the_week_becomes_any_day_and_the_warnings_are_sorted() {
    let s = servers(&["Alpha"]);
    let every = json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "daily", "time": "04:00", "days": [0, 1, 2, 3, 4, 5, 6] } });
    assert_eq!(
        validate(&every, &s).unwrap().when,
        When::Daily {
            time: "04:00".into(),
            days: None
        }
    );

    let warn = json!({ "kind": "restart", "servers": ["Alpha"], "options": { "warnMinutes": [1, 15, 5, 5] }, "when": { "type": "interval", "everyMinutes": 60 } });
    assert_eq!(
        validate(&warn, &s).unwrap().options.warn_minutes,
        Some(vec![15, 5, 1])
    );
    let none = json!({ "kind": "restart", "servers": ["Alpha"], "options": { "warnMinutes": [] }, "when": { "type": "interval", "everyMinutes": 60 } });
    assert_eq!(
        validate(&none, &s).unwrap().options.warn_minutes,
        Some(vec![])
    );
}

#[test]
fn refuses_what_does_not_make_sense_with_node_texts() {
    let s = servers(&["Alpha", "Beta"]);
    let good = json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "daily", "time": "04:00" } });
    let bad: Vec<(Value, &str)> = vec![
        (
            json!({ "kind": "format-disk", "servers": ["Alpha"], "when": good["when"] }),
            "kind must be one of backup, restart, update, command, announce. (400)",
        ),
        (
            json!({ "kind": "restart", "servers": [], "when": good["when"] }),
            "Choose at least one server. (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Nope"], "when": good["when"] }),
            "There is no server called \"Nope\". (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "daily", "time": "25:00" } }),
            "Time must look like 04:30. (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "daily", "time": "04:00", "days": [7] } }),
            "Days must be numbers from 0 (Sunday) to 6 (Saturday). (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "daily", "time": "04:00", "days": [] } }),
            "Choose at least one day. (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "interval", "everyMinutes": 1 } }),
            "Repeat every 5 minutes to 30 days. (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "once", "at": "soon" } }),
            "Choose a date and time. (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Alpha"], "when": { "type": "weekly" } }),
            "when.type must be \"daily\", \"interval\" or \"once\". (400)",
        ),
        (
            json!({ "kind": "restart", "servers": ["Alpha"], "options": { "warnMinutes": [500] }, "when": good["when"] }),
            "Warning times must be whole minutes from 1 to 120. (400)",
        ),
        (
            json!({ "kind": "command", "servers": ["Alpha"], "when": good["when"], "options": {} }),
            "Enter the command to send. (400)",
        ),
        (
            json!({ "kind": "backup", "servers": ["Alpha"], "when": good["when"], "options": { "mode": "eject" } }),
            "Backup mode must be \"stop\" or \"live\". (400)",
        ),
    ];
    for (input, message) in bad {
        assert_eq!(validate(&input, &s).unwrap_err(), message, "{input}");
    }
}

#[test]
fn a_non_object_is_a_schedule_is_required() {
    let s = servers(&["Alpha"]);
    assert_eq!(
        validate(&json!("nope"), &s).unwrap_err(),
        "A schedule is required. (400)"
    );
    assert_eq!(
        validate(&Value::Null, &s).unwrap_err(),
        "A schedule is required. (400)"
    );
}

#[test]
fn a_one_off_is_stored_as_iso_utc_with_milliseconds() {
    let s = servers(&["Alpha"]);
    let input = json!({ "kind": "backup", "servers": ["Alpha"], "options": {}, "when": { "type": "once", "at": "2026-10-01T04:00:00+02:00" } });
    assert_eq!(
        validate(&input, &s).unwrap().when,
        When::Once {
            at: "2026-10-01T02:00:00.000Z".into()
        }
    );
}

// ---- announcements --------------------------------------------------------------

#[test]
fn announcements_need_at_least_one_message_and_keep_them_short_and_on_one_line() {
    let s = servers(&["Alpha"]);
    let base = |options: Value| json!({ "kind": "announce", "servers": ["Alpha"], "when": { "type": "interval", "everyMinutes": 30 }, "options": options });
    assert_eq!(
        validate(&base(json!({})), &s).unwrap_err(),
        "Enter at least one message. (400)"
    );
    assert_eq!(
        validate(&base(json!({ "messages": ["  ", ""] })), &s).unwrap_err(),
        "Enter at least one message. (400)"
    );
    assert_eq!(
        validate(&base(json!({ "messages": ["x".repeat(201)] })), &s).unwrap_err(),
        "Keep each message under 200 characters. (400)"
    );
    assert_eq!(
        validate(
            &base(json!({ "messages": ["line one\nKick everyone"] })),
            &s
        )
        .unwrap_err(),
        "A message has to be a single line. (400)"
    );
    assert_eq!(
        validate(&base(json!({ "messages": vec!["hi"; 31] })), &s).unwrap_err(),
        "That is too many messages for one schedule. (400)"
    );
}

#[test]
fn announcements_keep_their_messages_in_order_trimmed() {
    let s = servers(&["Alpha"]);
    let input = json!({ "kind": "announce", "servers": ["Alpha"], "when": { "type": "interval", "everyMinutes": 30 }, "options": { "messages": [" Join our Discord ", "Be kind", ""] } });
    assert_eq!(
        validate(&input, &s).unwrap().options.messages,
        Some(vec!["Join our Discord".to_string(), "Be kind".to_string()])
    );
}

#[test]
fn the_name_is_trimmed_and_cut_to_80_characters() {
    let s = servers(&["Alpha"]);
    let long = format!("  {}  ", "n".repeat(100));
    let input = json!({ "kind": "backup", "name": long, "servers": ["Alpha"], "options": {}, "when": { "type": "interval", "everyMinutes": 30 } });
    assert_eq!(validate(&input, &s).unwrap().name.chars().count(), 80);
}

#[test]
fn a_command_is_trimmed_and_limited_to_500_characters() {
    let s = servers(&["Alpha"]);
    let base = |command: &str| json!({ "kind": "command", "servers": ["Alpha"], "options": { "command": command }, "when": { "type": "interval", "everyMinutes": 30 } });
    assert_eq!(
        validate(&base("  saveworld  "), &s)
            .unwrap()
            .options
            .command
            .as_deref(),
        Some("saveworld")
    );
    assert_eq!(
        validate(&base(&"c".repeat(501)), &s).unwrap_err(),
        "That command is too long. (400)"
    );
    assert!(validate(&base(&"c".repeat(500)), &s).is_ok());
}

// ---- countdown before a restart ---------------------------------------------------

/// Records every sleep, in ms, and does not move anywhere.
struct SleepLog(std::sync::Mutex<Vec<u64>>);

impl Clock for SleepLog {
    fn now_ms(&self) -> i64 {
        0
    }
    fn sleep_ms(&self, ms: u64) {
        self.0.lock().unwrap().push(ms);
    }
}

fn world_exec(running: &[&str]) -> FakeExec {
    let mut world = World::new(&["T"]);
    world.running = running.iter().map(|s| s.to_string()).collect();
    FakeExec(std::sync::Arc::new(std::sync::Mutex::new(world)))
}

#[test]
fn the_warnings_wait_the_right_pieces_and_add_up_to_ten_minutes() {
    let exec = world_exec(&["T"]);
    let clock = SleepLog(Default::default());
    run_countdown(&exec, &clock, "T", &[10, 5, 1], "restarting");
    let waited: Vec<u64> = clock
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|ms| ms / MIN as u64)
        .collect();
    assert_eq!(waited, [0, 5, 4, 1]);
    assert_eq!(waited.iter().sum::<u64>(), 10);
}

#[test]
fn nothing_happens_with_no_warnings_or_when_the_server_is_down() {
    let clock = SleepLog(Default::default());
    run_countdown(&world_exec(&["T"]), &clock, "T", &[], "restarting");
    run_countdown(&world_exec(&[]), &clock, "T", &[10, 5], "restarting");
    assert!(clock.0.lock().unwrap().is_empty());
}

#[test]
fn the_countdown_stops_if_the_server_goes_away_partway() {
    let exec = world_exec(&["T"]);
    exec.0.lock().unwrap().running_limit = Some(2);
    let clock = SleepLog(Default::default());
    run_countdown(&exec, &clock, "T", &[10, 5, 1], "restarting");
    assert!(clock.0.lock().unwrap().len() < 4);
}

#[test]
fn the_minutes_can_come_in_any_order() {
    let exec = world_exec(&["T"]);
    let clock = SleepLog(Default::default());
    run_countdown(&exec, &clock, "T", &[1, 15, 5], "restarting");
    let total: u64 = clock.0.lock().unwrap().iter().sum();
    assert_eq!(total, 15 * MIN as u64);
    let texts = exec.0.lock().unwrap().warnings.clone();
    assert_eq!(
        texts[0],
        "T: Server restarting in 15 minutes. Please find a safe place to log off."
    );
    assert_eq!(texts[3], "T: Server restarting now.");
}

#[test]
fn the_kinds_are_the_five_node_names() {
    for (name, kind) in [
        ("backup", Kind::Backup),
        ("restart", Kind::Restart),
        ("update", Kind::Update),
        ("command", Kind::Command),
        ("announce", Kind::Announce),
    ] {
        assert_eq!(Kind::parse(name), Some(kind));
        assert_eq!(kind.as_str(), name);
    }
    assert_eq!(Kind::parse("Backup"), None);
}
