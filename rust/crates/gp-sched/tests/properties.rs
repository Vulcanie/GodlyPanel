//! Port of tests/unit/properties.schedule.test.js with proptest. Rules over every
//! time, day and setting: the next daily time, the run/skip decision, and what
//! validation accepts.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use chrono::{Datelike, NaiveDate, Timelike};
use gp_sched::schedule::{
    decide, due_at, next_daily, validate_task, Kind, LocalResolution, Task, Verdict, When, Zone,
};
use proptest::prelude::*;
use serde_json::{json, Value};
use support::*;

const DAY_MS: i64 = 86_400_000;

fn zones() -> Vec<std::sync::Arc<dyn Zone>> {
    vec![
        shared_zone(berlin()),
        shared_zone(new_york()),
        shared_zone(lord_howe()),
    ]
}

fn time_strategy() -> impl Strategy<Value = String> {
    (0u32..24, 0u32..60).prop_map(|(h, m)| format!("{h:02}:{m:02}"))
}

fn days_strategy() -> impl Strategy<Value = Option<Vec<u8>>> {
    proptest::option::of(
        proptest::collection::btree_set(0u8..7, 1..=7).prop_map(|set| set.into_iter().collect()),
    )
}

/// Any moment from 2024 to 2030, so each zone's rules and leap days get a turn.
fn moment() -> impl Strategy<Value = i64> {
    let from = at(&chrono::Utc, 2024, 1, 1, 0, 0);
    let to = at(&chrono::Utc, 2030, 12, 31, 0, 0);
    from..to
}

fn zone_index() -> impl Strategy<Value = usize> {
    0usize..3
}

fn weekday_sunday(zone: &dyn Zone, ms: i64) -> u8 {
    zone.local_from_ms(ms).weekday().num_days_from_sunday() as u8
}

fn at_local(zone: &dyn Zone, date: NaiveDate, hh: u32, mm: u32) -> LocalResolution {
    zone.ms_from_local(date.and_hms_opt(hh, mm, 0).unwrap())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn the_next_daily_time_is_later_within_a_week_on_a_chosen_day_at_the_chosen_time(
        t in time_strategy(), days in days_strategy(), after in moment(), z in zone_index(),
    ) {
        let zone = &zones()[z];
        let next = next_daily(&t, days.as_deref(), after, zone.as_ref()).expect("found");
        prop_assert!(next > after, "strictly after");
        prop_assert!(next - after <= 8 * DAY_MS, "within eight days");
        if let Some(days) = &days {
            prop_assert!(days.contains(&weekday_sunday(zone.as_ref(), next)), "on a chosen day");
        }
        let (hh, mm) = (t[0..2].parse::<u32>().unwrap(), t[3..5].parse::<u32>().unwrap());
        let local = zone.local_from_ms(next);
        // Where the clock time exists that day, the answer is at that time.
        if !matches!(at_local(zone.as_ref(), local.date(), hh, mm), LocalResolution::Gap(_)) {
            prop_assert_eq!((local.hour(), local.minute()), (hh, mm));
        }
    }

    #[test]
    fn the_next_daily_time_is_the_earliest_such_time(
        t in time_strategy(), days in days_strategy(), after in moment(), z in zone_index(),
    ) {
        let zone = &zones()[z];
        let next = next_daily(&t, days.as_deref(), after, zone.as_ref()).expect("found");
        let (hh, mm) = (t[0..2].parse::<u32>().unwrap(), t[3..5].parse::<u32>().unwrap());
        let first_day = zone.local_from_ms(after).date();
        let last_day = zone.local_from_ms(next).date();
        let mut day = first_day;
        while day <= last_day {
            let candidate = at_local(zone.as_ref(), day, hh, mm).ms();
            let allowed = days.as_ref().is_none_or(|d| d.contains(&weekday_sunday(zone.as_ref(), candidate)));
            prop_assert!(!(candidate > after && candidate < next && allowed), "{day} at {hh}:{mm} is earlier");
            day = day.succ_opt().unwrap();
        }
    }

    #[test]
    fn the_next_daily_time_never_moves_back_as_the_start_moves_forward(
        t in time_strategy(), days in days_strategy(), after in moment(), later in 0i64..(40 * DAY_MS), z in zone_index(),
    ) {
        let zone = &zones()[z];
        let a = next_daily(&t, days.as_deref(), after, zone.as_ref());
        let b = next_daily(&t, days.as_deref(), after + later, zone.as_ref());
        if let (Some(a), Some(b)) = (a, b) {
            prop_assert!(b >= a);
        }
    }
}

fn rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::Wait => 0,
        Verdict::Run => 1,
        Verdict::Skip => 2,
    }
}

fn iso_ms(ms: i64) -> String {
    gp_sched::schedule::iso_from_ms(ms).unwrap()
}

fn task_strategy() -> impl Strategy<Value = (Task, usize)> {
    (
        moment(),
        proptest::option::of(0i64..(400 * DAY_MS)),
        prop_oneof![
            (5u32..(60 * 24 * 30)).prop_map(|every| When::Interval {
                every_minutes: every
            }),
            (time_strategy(), days_strategy()).prop_map(|(time, days)| When::Daily { time, days }),
            moment().prop_map(|at| When::Once { at: iso_ms(at) }),
        ],
        any::<bool>(),
        zone_index(),
    )
        .prop_map(|(created, ran_after, when, enabled, z)| {
            let task = Task {
                id: "t".into(),
                kind: Kind::Backup,
                name: String::new(),
                servers: vec!["Alpha".into()],
                when,
                options: Default::default(),
                enabled,
                created_at: iso_ms(created),
                last_run_at: ran_after.map(|after| iso_ms(created + after)),
                last_status: None,
                last_message: None,
                next_message: None,
                extra: Default::default(),
            };
            (task, z)
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_task_goes_from_waiting_to_running_to_skipped_and_never_back(
        (task, z) in task_strategy(), now in moment(), step in 0i64..(365 * DAY_MS), catch_up in MIN..(14 * DAY_MS),
    ) {
        let zone = &zones()[z];
        let earlier = decide(&task, now, catch_up, zone.as_ref());
        let later = decide(&task, now + step, catch_up, zone.as_ref());
        prop_assert!(rank(earlier) <= rank(later), "{earlier:?} then {later:?}");
    }

    #[test]
    fn a_task_runs_exactly_when_it_is_due_and_not_long_overdue(
        (task, z) in task_strategy(), now in moment(), catch_up in MIN..(14 * DAY_MS),
    ) {
        let zone = &zones()[z];
        let answer = decide(&task, now, catch_up, zone.as_ref());
        match due_at(&task, zone.as_ref()) {
            None => prop_assert_eq!(answer, Verdict::Wait),
            Some(due) if due > now as f64 => prop_assert_eq!(answer, Verdict::Wait),
            Some(due) if now as f64 - due > catch_up as f64 => prop_assert_eq!(answer, Verdict::Skip),
            Some(_) => prop_assert_eq!(answer, Verdict::Run),
        }
    }

    #[test]
    fn a_one_off_that_has_run_is_never_due_again(at in moment(), ran_after in 1i64..(100 * DAY_MS)) {
        let task = Task {
            id: "t".into(),
            kind: Kind::Backup,
            name: String::new(),
            servers: vec!["Alpha".into()],
            when: When::Once { at: iso_ms(at) },
            options: Default::default(),
            enabled: true,
            created_at: iso_ms(at - DAY_MS),
            last_run_at: Some(iso_ms(at + ran_after)),
            last_status: None,
            last_message: None,
            next_message: None,
            extra: Default::default(),
        };
        prop_assert_eq!(due_at(&task, &berlin()), None);
    }

    #[test]
    fn an_interval_counts_from_the_later_of_creation_and_the_last_run(
        created in moment(), ran_after in 0i64..(100 * DAY_MS), every in 5u32..5000,
    ) {
        let task = Task {
            id: "t".into(),
            kind: Kind::Backup,
            name: String::new(),
            servers: vec!["Alpha".into()],
            when: When::Interval { every_minutes: every },
            options: Default::default(),
            enabled: true,
            created_at: iso_ms(created),
            last_run_at: Some(iso_ms(created + ran_after)),
            last_status: None,
            last_message: None,
            next_message: None,
            extra: Default::default(),
        };
        prop_assert_eq!(due_at(&task, &berlin()), Some((created + ran_after + i64::from(every) * MIN) as f64));
    }
}

// ---- validation -----------------------------------------------------------------

fn json_strategy() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i32>().prop_map(|n| json!(n)),
        "[ -~]{0,12}".prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            proptest::collection::hash_map("[a-zA-Z]{1,8}", inner, 0..4)
                .prop_map(|map| Value::Object(map.into_iter().collect())),
        ]
    })
}

fn message_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        "[ -~]{0,20}",
        "[ -~]{0,20}\n[ -~]{0,20}",
        "[ -~]{0,20}\r[ -~]{0,20}",
        "[ -~]{0,20}\r\n[ -~]{0,20}",
    ]
}

fn schedule_strategy() -> impl Strategy<Value = Value> {
    let when = prop_oneof![
        (
            "([01][0-9]|2[0-3]|[0-9]{1,2}):[0-9]{2}",
            proptest::option::of(proptest::collection::vec(-1i32..9, 0..9)),
        )
            .prop_map(|(time, days)| json!({ "type": "daily", "time": time, "days": days })),
        (0u32..(60 * 24 * 40))
            .prop_map(|every| json!({ "type": "interval", "everyMinutes": every })),
        moment().prop_map(|m| json!({ "type": "once", "at": iso_ms(m) })),
    ];
    let options = (
        proptest::collection::vec(0u32..130, 0..5),
        prop_oneof![Just("stop"), Just("live"), Just("other")],
        "[ -~]{0,520}",
        proptest::collection::vec(message_strategy(), 0..32),
    )
        .prop_map(|(warn, mode, command, messages)| {
            json!({ "warnMinutes": warn, "mode": mode, "command": command, "messages": messages })
        });
    (
        prop_oneof![
            Just("backup"),
            Just("restart"),
            Just("update"),
            Just("command"),
            Just("announce"),
            Just("explode"),
        ],
        "[ -~]{0,100}",
        proptest::collection::vec(prop_oneof![Just("Alpha"), Just("Beta"), Just("Gamma"), Just("Nope")], 0..4),
        when,
        options,
        any::<bool>(),
    )
        .prop_map(|(kind, name, servers, when, options, enabled)| {
            json!({ "kind": kind, "name": name, "servers": servers, "when": when, "options": options, "enabled": enabled })
        })
}

fn known() -> Vec<String> {
    vec!["Alpha".into(), "Beta".into(), "Gamma".into()]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn validation_either_accepts_or_refuses_with_a_400_and_a_message_whatever_it_is_sent(input in json_strategy()) {
        match validate_task(&input, &known(), &berlin()) {
            Ok(_) => {}
            Err(err) => {
                prop_assert_eq!(err.status(), 400);
                prop_assert!(!err.to_string().is_empty());
            }
        }
    }

    #[test]
    fn what_validation_accepts_it_accepts_again_unchanged_and_within_the_limits(input in schedule_strategy()) {
        let Ok(clean) = validate_task(&input, &known(), &berlin()) else {
            return Ok(());
        };
        let again = serde_json::to_value(&clean).unwrap();
        prop_assert_eq!(validate_task(&again, &known(), &berlin()).unwrap(), clean.clone(), "accepting it again changes nothing");

        prop_assert!(!clean.servers.is_empty() && clean.servers.iter().all(|s| known().contains(s)));
        let mut unique = clean.servers.clone();
        unique.sort();
        unique.dedup();
        prop_assert_eq!(unique.len(), clean.servers.len());
        prop_assert!(clean.name.encode_utf16().count() <= 80);
        match &clean.when {
            When::Daily { time, days } => {
                prop_assert!(time.len() == 5 && time.as_bytes()[2] == b':');
                if let Some(days) = days {
                    prop_assert!(!days.is_empty() && days.len() < 7 && days.iter().all(|d| *d <= 6));
                    let mut sorted = days.clone();
                    sorted.sort();
                    sorted.dedup();
                    prop_assert_eq!(&sorted, days);
                }
            }
            When::Interval { every_minutes } => {
                prop_assert!((5..=60 * 24 * 30).contains(every_minutes));
            }
            When::Once { .. } => {}
        }
        if let Some(warn) = &clean.options.warn_minutes {
            let mut sorted = warn.clone();
            sorted.sort_by(|a, b| b.cmp(a));
            prop_assert_eq!(&sorted, warn, "longest warning first");
        }
        if let Some(command) = &clean.options.command {
            prop_assert!(!command.is_empty() && command.encode_utf16().count() <= 500 && command == command.trim());
        }
        if let Some(messages) = &clean.options.messages {
            prop_assert!(!messages.is_empty() && messages.iter().all(|m| !m.is_empty() && m.encode_utf16().count() <= 200 && !m.contains(['\r', '\n'])));
        }
    }

    #[test]
    fn an_announcement_never_carries_a_line_break_into_the_command(
        messages in proptest::collection::vec("[ -~]{0,40}", 1..5),
        eol in prop_oneof![Just("\n"), Just("\r"), Just("\r\n")],
        at in 0usize..4,
    ) {
        let index = at % messages.len();
        let poisoned: Vec<String> = messages
            .iter()
            .enumerate()
            .map(|(i, m)| if i == index { format!("{}{eol}say hacked", if m.trim().is_empty() { "x" } else { m.trim() }) } else { m.clone() })
            .collect();
        let input = json!({ "kind": "announce", "servers": ["Alpha"], "when": { "type": "interval", "everyMinutes": 10 }, "options": { "messages": poisoned } });
        let err = validate_task(&input, &known(), &berlin()).unwrap_err();
        prop_assert_eq!(err.status(), 400);
        prop_assert!(err.to_string().contains("single line"), "{err}");
    }
}
