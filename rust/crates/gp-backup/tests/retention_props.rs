#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Properties of the retention rules, over random folders. Each one is a rule the Node app keeps (ADR-014 item 10).

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use gp_backup::retention::{
    parse_time, pick_retained, plan_destination_trim, plan_make_room, plan_retention,
    DestinationRules, Item, LocalRules, Tiers,
};
use gp_backup::types::Kind;
use proptest::prelude::*;

fn base() -> i64 {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
        .single()
        .expect("date")
        .timestamp()
}

/// Well after every generated backup, so the age rule has something to remove.
fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(base() + 430 * 86_400, 0)
        .single()
        .expect("time")
}

fn kind() -> impl Strategy<Value = Kind> {
    prop_oneof![
        Just(Kind::Manual),
        Just(Kind::Scheduled),
        Just(Kind::Scheduled),
        Just(Kind::PreRestore),
        Just(Kind::PreUpdate),
        Just(Kind::Unknown),
    ]
}

/// Folders of up to 40 backups over 400 days. About one in ten has a date that does not parse.
fn items() -> impl Strategy<Value = Vec<Item>> {
    prop::collection::vec(
        (
            0i64..400 * 86_400,
            kind(),
            0u64..1_000_000,
            proptest::bool::weighted(0.1),
        ),
        0..40,
    )
    .prop_map(|raw| {
        raw.into_iter()
            .enumerate()
            .map(|(index, (secs, kind, size_bytes, unparseable))| {
                let id = format!("b{index:02}");
                let when = if unparseable {
                    "not a date".to_string()
                } else {
                    Utc.timestamp_opt(base() + secs, 0)
                        .single()
                        .expect("time")
                        .format("%Y-%m-%dT%H:%M:%SZ")
                        .to_string()
                };
                Item {
                    name: format!("{id}.zip"),
                    id,
                    kind,
                    when,
                    size_bytes,
                }
            })
            .collect()
    })
}

fn local_rules() -> impl Strategy<Value = LocalRules> {
    (0i64..6, 0i64..120, 0i64..5, 0i64..5, 0i64..4, 0i64..5).prop_map(
        |(count, days, daily, weekly, monthly, manual)| LocalRules {
            keep_count: count,
            keep_days: days,
            keep_daily: daily,
            keep_weekly: weekly,
            keep_monthly: monthly,
            keep_manual: manual,
        },
    )
}

fn scheduled_only(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .filter(|item| item.kind == Kind::Scheduled)
        .cloned()
        .collect()
}

proptest! {
    #[test]
    fn newest_dated_backup_is_always_kept(items in items(), daily in 0i64..6, weekly in 0i64..5, monthly in 0i64..4) {
        let kept = pick_retained(&items, Tiers { daily, weekly, monthly });
        let dated: Vec<(DateTime<Utc>, &Item)> = items.iter().filter_map(|item| parse_time(&item.when).map(|t| (t, item))).collect();
        match dated.iter().map(|(t, _)| *t).max() {
            None => prop_assert!(kept.is_empty()),
            Some(newest) => {
                let newest_ids: Vec<&str> = dated.iter().filter(|(t, _)| *t == newest).map(|(_, item)| item.id.as_str()).collect();
                prop_assert!(newest_ids.iter().any(|id| kept.contains(*id)), "one of the newest backups is kept");
            }
        }
        prop_assert!(kept.iter().all(|id| items.iter().any(|item| &item.id == id)), "the kept set only holds known ids");
    }

    #[test]
    fn local_plan_only_names_known_backups_and_running_it_again_removes_nothing(items in items(), rules in local_rules()) {
        let plan = plan_retention(&items, &rules, now());
        let known: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
        prop_assert!(plan.iter().all(|id| known.contains(id.as_str())));
        let remaining: Vec<Item> = items.iter().filter(|item| !plan.contains(&item.id)).cloned().collect();
        prop_assert!(plan_retention(&remaining, &rules, now()).is_empty(), "idempotent");
    }

    #[test]
    fn keeping_one_more_never_removes_more(items in items(), keep in 1i64..6) {
        let rules = LocalRules { keep_count: keep, keep_days: 0, keep_daily: 0, keep_weekly: 0, keep_monthly: 0, keep_manual: 0 };
        let more = LocalRules { keep_count: keep + 1, ..rules };
        let fewer_removed: HashSet<String> = plan_retention(&items, &rules, now()).into_iter().collect();
        let more_removed: HashSet<String> = plan_retention(&items, &more, now()).into_iter().collect();
        prop_assert!(more_removed.is_subset(&fewer_removed), "a higher count removes a subset");
    }

    #[test]
    fn the_newest_three_of_each_safety_kind_survive(items in items(), rules in local_rules()) {
        let plan: HashSet<String> = plan_retention(&items, &rules, now()).into_iter().collect();
        for kind in [Kind::PreRestore, Kind::PreUpdate] {
            let mut of_kind: Vec<&Item> = items.iter().filter(|item| item.kind == kind).collect();
            of_kind.sort_by(|a, b| b.when.cmp(&a.when));
            for item in of_kind.iter().take(3) {
                prop_assert!(!plan.contains(&item.id), "{} kept", item.id);
            }
        }
    }

    #[test]
    fn manual_backups_are_only_removed_past_keep_manual(items in items(), rules in local_rules()) {
        let plan: HashSet<String> = plan_retention(&items, &rules, now()).into_iter().collect();
        let manual_total = items.iter().filter(|item| item.kind == Kind::Manual).count();
        let manual_left = items.iter().filter(|item| item.kind == Kind::Manual && !plan.contains(&item.id)).count();
        if rules.keep_manual <= 0 {
            prop_assert_eq!(manual_left, manual_total);
        } else {
            prop_assert_eq!(manual_left, manual_total.min(rules.keep_manual as usize));
        }
    }

    #[test]
    fn unparseable_dates_are_untouched_by_tiers_and_age(items in items(), daily in 0i64..4, weekly in 0i64..3, days in 0i64..200) {
        // A count that cannot remove anything, so only the tiers or the age rule is in play.
        let rules = LocalRules { keep_count: 100_000, keep_days: days, keep_daily: daily, keep_weekly: weekly, keep_monthly: 0, keep_manual: 0 };
        let plan: HashSet<String> = plan_retention(&items, &rules, now()).into_iter().collect();
        for item in items.iter().filter(|item| item.kind == Kind::Scheduled && parse_time(&item.when).is_none()) {
            prop_assert!(!plan.contains(&item.id), "{} has no readable date and was removed", item.id);
        }
    }

    #[test]
    fn daily_tier_uses_utc_calendar_days(items in items(), daily in 1i64..6) {
        let scheduled = scheduled_only(&items);
        // Independent of pick_retained: the newest backup of each UTC date, then the newest `daily` dates.
        let mut by_date: BTreeMap<NaiveDate, (DateTime<Utc>, String)> = BTreeMap::new();
        for item in &scheduled {
            if let Some(when) = parse_time(&item.when) {
                let date = when.date_naive();
                let replace = match by_date.get(&date) {
                    Some((old, _)) => when > *old,
                    None => true,
                };
                if replace {
                    by_date.insert(date, (when, item.id.clone()));
                }
            }
        }
        let expected: HashSet<String> = by_date.values().rev().take(daily as usize).map(|(_, id)| id.clone()).collect();
        let actual = pick_retained(&scheduled, Tiers { daily, weekly: 0, monthly: 0 });
        prop_assert_eq!(actual, expected);
    }

    #[test]
    fn destination_plan_is_known_idempotent_and_never_names_manual(items in items(), keep in 0i64..5, days in 0i64..200) {
        let rules = DestinationRules { keep_count: keep, keep_days: days };
        let plan = plan_destination_trim(&items, &rules, now());
        let names: HashSet<&str> = items.iter().map(|item| item.name.as_str()).collect();
        prop_assert!(plan.iter().all(|name| names.contains(name.as_str())));
        for item in items.iter().filter(|item| item.kind == Kind::Manual) {
            prop_assert!(!plan.contains(&item.name), "manual {} trimmed at a destination", item.name);
        }
        let remaining: Vec<Item> = items.iter().filter(|item| !plan.contains(&item.name)).cloned().collect();
        prop_assert!(plan_destination_trim(&remaining, &rules, now()).is_empty());
    }

    #[test]
    fn make_room_spares_the_newest_and_fits_unless_it_is_a_safety_backup(
        items in items(),
        limit in 0u64..3_000_000,
        source in 0u64..2_000_000,
        new_kind in kind(),
    ) {
        let total: u128 = items.iter().map(|item| u128::from(item.size_bytes)).sum();
        match plan_make_room("Server", &items, new_kind, source, limit) {
            Err(err) => {
                prop_assert_eq!(err.code, "over_budget");
                prop_assert!(!new_kind.is_safety());
            }
            Ok(plan) => {
                // The rule sorts every item by its date text, so an unparseable one can be the newest. The first of equal texts wins.
                let mut newest: Option<&Item> = None;
                for item in &items {
                    match newest {
                        Some(current) if item.when <= current.when => {}
                        _ => newest = Some(item),
                    }
                }
                let first_newest = newest.map(|item| item.id.clone());
                if let Some(first) = &first_newest {
                    prop_assert!(!plan.remove.contains(first), "the newest backup is never removed");
                }
                for id in &plan.remove {
                    let item = items.iter().find(|item| &item.id == id).expect("known");
                    prop_assert_eq!(item.kind, Kind::Scheduled);
                }
                let removed: u128 = plan.remove.iter().map(|id| u128::from(items.iter().find(|item| &item.id == id).map_or(0, |item| item.size_bytes))).sum();
                let used_after = total - removed;
                let estimate = match newest {
                    Some(item) => u128::from(item.size_bytes),
                    None => (source as f64 * 0.6).round() as u128,
                };
                if plan.over_budget {
                    prop_assert!(new_kind.is_safety(), "only a safety backup overruns");
                } else {
                    prop_assert!(used_after + estimate <= u128::from(limit));
                }
            }
        }
    }
}
