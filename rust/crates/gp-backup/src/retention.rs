//! Which backups to delete. Pure functions over [`Item`]s: no file is touched, and the caller deletes what the plan
//! names. Same rules as `applyRetention`, `pickRetained`, `makeRoomUnderLimit` and `trimDestination` in backupService.js
//! and backupDestinations.js, quirks included (ADR-014 item 10).

use std::collections::HashSet;

use chrono::{DateTime, Datelike, NaiveDate, Utc};

use crate::types::{BackupError, Kind};

/// The newest this many `pre-restore` and of `pre-update` backups are always kept. Not configurable.
pub const SAFETY_KEEP: usize = 3;

const DAY_MS: i64 = 86_400_000;

/// A calendar period a backup falls in (day, week or month), as a text key.
type PeriodKey = fn(DateTime<Utc>) -> String;

/// One backup as the rules see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The archive's file name, with its extension. Destinations delete by this.
    pub name: String,
    /// The backup id, the name without its extension. The local folder deletes by this.
    pub id: String,
    /// The kind: from the record locally, from the id's suffix at a destination.
    pub kind: Kind,
    /// The creation time as written: ISO text from the record, or the file's modified time. Unparseable text is allowed.
    pub when: String,
    pub size_bytes: u64,
}

/// The local keep rules, already resolved (a server's own setting, else the panel-wide one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalRules {
    pub keep_count: i64,
    pub keep_days: i64,
    pub keep_daily: i64,
    pub keep_weekly: i64,
    pub keep_monthly: i64,
    pub keep_manual: i64,
}

/// The rules at an offsite destination (count and age only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DestinationRules {
    pub keep_count: i64,
    pub keep_days: i64,
}

/// How many periods of each calendar unit the tiered rules keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tiers {
    pub daily: i64,
    pub weekly: i64,
    pub monthly: i64,
}

/// The result of [`plan_make_room`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomPlan {
    /// The ids to delete, oldest scheduled backup first.
    pub remove: Vec<String>,
    /// True when a safety backup is made although it still does not fit (the caller logs `backup.over_budget`).
    pub over_budget: bool,
}

/// Reads a backup's creation time. ISO 8601 with a zone, as the records hold. `None` when it does not parse.
pub fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|when| when.with_timezone(&Utc))
}

fn day_key(when: DateTime<Utc>) -> String {
    when.format("%Y-%m-%d").to_string()
}

fn month_key(when: DateTime<Utc>) -> String {
    when.format("%Y-%m").to_string()
}

/// The Monday that starts the week of `when`, in UTC. Sunday is the last day of its week.
fn week_key(when: DateTime<Utc>) -> String {
    let date = when.date_naive();
    let since_monday = u64::from(date.weekday().num_days_from_monday());
    let monday: NaiveDate = date
        .checked_sub_days(chrono::Days::new(since_monday))
        .unwrap_or(date);
    monday.format("%Y-%m-%d").to_string()
}

fn newest_first(items: &[Item]) -> Vec<&Item> {
    let mut sorted: Vec<&Item> = items.iter().collect();
    sorted.sort_by(|a, b| b.when.cmp(&a.when));
    sorted
}

/// The ids to keep under the tiered rules. Each rule keeps the newest backup of each of the most recent periods that
/// hold one, so a stretch without backups never empties the folder. The newest dated backup is always kept.
/// Items whose date does not parse are ignored.
pub fn pick_retained(items: &[Item], tiers: Tiers) -> HashSet<String> {
    let refs: Vec<&Item> = items.iter().collect();
    retained_refs(&refs, tiers)
}

fn retained_refs(items: &[&Item], tiers: Tiers) -> HashSet<String> {
    let mut dated: Vec<(DateTime<Utc>, &str)> = items
        .iter()
        .filter_map(|item| parse_time(&item.when).map(|when| (when, item.id.as_str())))
        .collect();
    // Newest first. The first backup seen in a period is that period's newest.
    dated.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut keep = HashSet::new();
    let Some(&(_, newest)) = dated.first() else {
        return keep;
    };
    keep.insert(newest.to_string());

    let rules: [(i64, PeriodKey); 3] = [
        (tiers.daily, day_key),
        (tiers.weekly, week_key),
        (tiers.monthly, month_key),
    ];
    for (count, period_of) in rules {
        if count <= 0 {
            continue;
        }
        let mut seen_periods: HashSet<String> = HashSet::new();
        let mut newest_ids: Vec<&str> = Vec::new();
        for (when, id) in &dated {
            if seen_periods.insert(period_of(*when)) {
                newest_ids.push(id);
            }
        }
        for id in newest_ids.into_iter().take(count as usize) {
            keep.insert(id.to_string());
        }
    }
    keep
}

/// Collects names or ids once each, in the order they were first added.
#[derive(Default)]
struct Doomed<'a> {
    order: Vec<&'a str>,
    seen: HashSet<&'a str>,
}

impl<'a> Doomed<'a> {
    fn add(&mut self, text: &'a str) {
        if self.seen.insert(text) {
            self.order.push(text);
        }
    }

    fn into_strings(self) -> Vec<String> {
        self.order.into_iter().map(str::to_string).collect()
    }
}

fn cutoff_ms(now: DateTime<Utc>, keep_days: i64) -> i64 {
    now.timestamp_millis() - keep_days * DAY_MS
}

fn older_than(when: &str, cutoff: i64) -> bool {
    parse_time(when).is_some_and(|t| t.timestamp_millis() < cutoff)
}

/// The ids the local folder deletes under the keep rules (`applyRetention`). The rules, in order:
/// 1. Scheduled: with any tier above 0, keep the tiers' picks and drop the other dated ones. Otherwise keep the newest
///    `keep_count` (at least 1), and if `keep_days` is above 0 also drop those older than that.
/// 2. Manual: with `keep_manual` above 0, drop everything after the newest `keep_manual`.
/// 3. Safety kinds: drop everything after the newest [`SAFETY_KEEP`] of each.
///
/// Unknown kinds are never deleted by these rules.
pub fn plan_retention(items: &[Item], rules: &LocalRules, now: DateTime<Utc>) -> Vec<String> {
    let sorted = newest_first(items);
    let scheduled: Vec<&Item> = sorted
        .iter()
        .copied()
        .filter(|item| item.kind == Kind::Scheduled)
        .collect();
    let tiers = Tiers {
        daily: rules.keep_daily,
        weekly: rules.keep_weekly,
        monthly: rules.keep_monthly,
    };
    let mut doomed = Doomed::default();

    if tiers.daily > 0 || tiers.weekly > 0 || tiers.monthly > 0 {
        let keep = retained_refs(&scheduled, tiers);
        for item in &scheduled {
            if parse_time(&item.when).is_some() && !keep.contains(&item.id) {
                doomed.add(&item.id);
            }
        }
    } else {
        let keep_count = rules.keep_count.max(1) as usize;
        for item in scheduled.iter().skip(keep_count) {
            doomed.add(&item.id);
        }
        if rules.keep_days > 0 {
            let cutoff = cutoff_ms(now, rules.keep_days);
            for item in &scheduled {
                if older_than(&item.when, cutoff) {
                    doomed.add(&item.id);
                }
            }
        }
    }

    if rules.keep_manual > 0 {
        for item in sorted
            .iter()
            .filter(|item| item.kind == Kind::Manual)
            .skip(rules.keep_manual as usize)
        {
            doomed.add(&item.id);
        }
    }
    for kind in [Kind::PreRestore, Kind::PreUpdate] {
        for item in sorted
            .iter()
            .filter(|item| item.kind == kind)
            .skip(SAFETY_KEEP)
        {
            doomed.add(&item.id);
        }
    }
    doomed.into_strings()
}

/// The archive names an offsite destination deletes (`trimDestination`). Counts across every format together, so a
/// `.zip` and a `.tar.zst` are two backups. Scheduled: keep `keep_count` (at least 1), and drop those older than
/// `keep_days` when it is above 0. Safety kinds keep the newest [`SAFETY_KEEP`] of each. Manual backups are never removed.
pub fn plan_destination_trim(
    items: &[Item],
    rules: &DestinationRules,
    now: DateTime<Utc>,
) -> Vec<String> {
    let sorted = newest_first(items);
    let scheduled: Vec<&Item> = sorted
        .iter()
        .copied()
        .filter(|item| item.kind == Kind::Scheduled)
        .collect();
    let keep_count = rules.keep_count.max(1) as usize;
    let mut doomed = Doomed::default();

    for item in scheduled.iter().skip(keep_count) {
        doomed.add(&item.name);
    }
    if rules.keep_days > 0 {
        let cutoff = cutoff_ms(now, rules.keep_days);
        for item in &scheduled {
            if older_than(&item.when, cutoff) {
                doomed.add(&item.name);
            }
        }
    }
    for kind in [Kind::PreRestore, Kind::PreUpdate] {
        for item in sorted
            .iter()
            .filter(|item| item.kind == kind)
            .skip(SAFETY_KEEP)
        {
            doomed.add(&item.name);
        }
    }
    doomed.into_strings()
}

/// Makes room under the size limit for a backup about to be made (`makeRoomUnderLimit`). The new backup is estimated at
/// the newest backup's size, or 60% of the source size when there is none. While it would not fit, the oldest scheduled
/// backup (never the newest of any kind) is removed. If clearing every scheduled backup would still not fit, a manual or
/// scheduled backup is refused, and nothing is removed. A safety backup is always made, and flagged when it overruns.
pub fn plan_make_room(
    server_name: &str,
    items: &[Item],
    new_kind: Kind,
    source_bytes: u64,
    limit: u64,
) -> Result<RoomPlan, BackupError> {
    let sorted = newest_first(items);
    let newest_id = sorted.first().map(|item| item.id.as_str());
    let estimate: i128 = match sorted.first() {
        Some(newest) => i128::from(newest.size_bytes),
        None => (source_bytes as f64 * 0.6).round() as i128,
    };
    let limit = i128::from(limit);
    let mut used: i128 = sorted.iter().map(|item| i128::from(item.size_bytes)).sum();
    let mut candidates: Vec<&Item> = sorted
        .iter()
        .copied()
        .filter(|item| item.kind == Kind::Scheduled && Some(item.id.as_str()) != newest_id)
        .collect();
    candidates.reverse();
    let freeable: i128 = candidates
        .iter()
        .map(|item| i128::from(item.size_bytes))
        .sum();

    let refuse = || {
        BackupError::new(
            "over_budget",
            409,
            format!("Backups for {server_name} would use more than the {} limit. Delete some, or raise the limit.", format_bytes(limit as u64)),
        )
    };
    if used - freeable + estimate > limit && !new_kind.is_safety() {
        return Err(refuse());
    }

    let mut remove = Vec::new();
    for candidate in candidates {
        if used + estimate <= limit {
            break;
        }
        remove.push(candidate.id.clone());
        used -= i128::from(candidate.size_bytes);
    }
    if used + estimate <= limit {
        return Ok(RoomPlan {
            remove,
            over_budget: false,
        });
    }
    if new_kind.is_safety() {
        return Ok(RoomPlan {
            remove,
            over_budget: true,
        });
    }
    Err(refuse())
}

/// Bytes as Node's `formatBytes` writes them: whole bytes, or one decimal from KB up.
fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut scaled = bytes as f64;
    let mut unit = 0usize;
    while scaled >= 1024.0 && unit < UNITS.len() - 1 {
        scaled /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{scaled:.0} {}", UNITS[unit])
    } else {
        format!("{scaled:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn item(id: &str, kind: Kind, when: &str, size: u64) -> Item {
        Item {
            name: format!("{id}.zip"),
            id: id.to_string(),
            kind,
            when: when.to_string(),
            size_bytes: size,
        }
    }

    fn rules() -> LocalRules {
        LocalRules {
            keep_count: 10,
            keep_days: 0,
            keep_daily: 0,
            keep_weekly: 0,
            keep_monthly: 0,
            keep_manual: 0,
        }
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0)
            .single()
            .expect("time")
    }

    fn day(n: u32) -> String {
        format!("2026-03-{n:02}T02:00:00Z")
    }

    fn march(n: u32) -> Item {
        item(&format!("m{n:02}"), Kind::Scheduled, &day(n), 1)
    }

    #[test]
    fn keeps_the_newest_of_each_recent_day_week_and_month() {
        // Mar 2 2026 is a Monday, so the weeks start on Mar 2, 9, 16, 23 and 30.
        let items: Vec<Item> = (2..=31).map(march).collect();
        let kept = pick_retained(
            &items,
            Tiers {
                daily: 7,
                weekly: 4,
                monthly: 3,
            },
        );
        let mut kept: Vec<String> = kept.into_iter().collect();
        kept.sort();
        let expected: Vec<String> = [15u32, 22, 25, 26, 27, 28, 29, 30, 31]
            .iter()
            .map(|n| format!("m{n:02}"))
            .collect();
        assert_eq!(kept, expected);
    }

    #[test]
    fn only_the_newest_of_two_backups_on_one_day() {
        let items = vec![
            item("early", Kind::Scheduled, "2026-03-10T02:00:00Z", 1),
            item("late", Kind::Scheduled, "2026-03-10T14:00:00Z", 1),
        ];
        let kept: Vec<String> = pick_retained(
            &items,
            Tiers {
                daily: 1,
                weekly: 0,
                monthly: 0,
            },
        )
        .into_iter()
        .collect();
        assert_eq!(kept, vec!["late".to_string()]);
    }

    #[test]
    fn all_zero_keeps_only_the_newest() {
        let items = vec![
            item("a", Kind::Scheduled, "2026-03-01T00:00:00Z", 1),
            item("b", Kind::Scheduled, "2026-03-09T00:00:00Z", 1),
            item("c", Kind::Scheduled, "2026-03-05T00:00:00Z", 1),
        ];
        let kept: Vec<String> = pick_retained(&items, Tiers::default())
            .into_iter()
            .collect();
        assert_eq!(kept, vec!["b".to_string()]);
    }

    #[test]
    fn monthly_keeps_the_newest_of_the_recent_months_that_have_one() {
        let items = vec![
            item("jan15", Kind::Scheduled, "2026-01-15T02:00:00Z", 1),
            item("feb10", Kind::Scheduled, "2026-02-10T02:00:00Z", 1),
            item("feb20", Kind::Scheduled, "2026-02-20T02:00:00Z", 1),
            item("mar05", Kind::Scheduled, "2026-03-05T02:00:00Z", 1),
        ];
        let mut kept: Vec<String> = pick_retained(
            &items,
            Tiers {
                daily: 0,
                weekly: 0,
                monthly: 2,
            },
        )
        .into_iter()
        .collect();
        kept.sort();
        assert_eq!(kept, vec!["feb20".to_string(), "mar05".to_string()]);
    }

    #[test]
    fn unparseable_dates_are_ignored_and_an_empty_list_gives_nothing() {
        let items = vec![
            item("bad", Kind::Scheduled, "not a date", 1),
            item("missing", Kind::Scheduled, "", 1),
            item("ok", Kind::Scheduled, "2026-03-01T00:00:00Z", 1),
        ];
        let kept: Vec<String> = pick_retained(
            &items,
            Tiers {
                daily: 3,
                weekly: 0,
                monthly: 0,
            },
        )
        .into_iter()
        .collect();
        assert_eq!(kept, vec!["ok".to_string()]);
        assert!(pick_retained(
            &[],
            Tiers {
                daily: 3,
                weekly: 2,
                monthly: 1
            }
        )
        .is_empty());
    }

    #[test]
    fn week_starts_on_monday_in_utc_and_sunday_closes_the_week() {
        let sunday = parse_time("2026-03-08T23:30:00Z").expect("time");
        let monday = parse_time("2026-03-09T00:30:00Z").expect("time");
        assert_eq!(week_key(sunday), "2026-03-02");
        assert_eq!(week_key(monday), "2026-03-09");
        // The day boundary is UTC: 23:30 and 00:30 the next day are different days.
        assert_ne!(
            day_key(parse_time("2026-03-09T23:30:00Z").expect("time")),
            day_key(parse_time("2026-03-10T00:30:00Z").expect("time"))
        );
    }

    #[test]
    fn keeps_newest_count_and_never_below_one() {
        let items: Vec<Item> = (1..=4)
            .map(|n| {
                item(
                    &format!("s{n}"),
                    Kind::Scheduled,
                    &format!("2026-01-0{n}T00:00:00Z"),
                    1,
                )
            })
            .collect();
        let mut two = rules();
        two.keep_count = 2;
        let mut removed = plan_retention(&items, &two, now());
        removed.sort();
        assert_eq!(removed, vec!["s1".to_string(), "s2".to_string()]);

        let mut zero = rules();
        zero.keep_count = 0;
        assert_eq!(
            plan_retention(&items, &zero, now()).len(),
            3,
            "a stored 0 still keeps the newest one"
        );
    }

    #[test]
    fn keep_days_removes_older_scheduled_backups() {
        let items = vec![
            item("new", Kind::Scheduled, "2026-03-30T00:00:00Z", 1),
            item("old", Kind::Scheduled, "2026-01-01T00:00:00Z", 1),
            item("bad", Kind::Scheduled, "garbage", 1),
        ];
        let mut keep = rules();
        keep.keep_days = 30;
        let removed = plan_retention(&items, &keep, now());
        assert_eq!(
            removed,
            vec!["old".to_string()],
            "an unparseable date is left alone"
        );
    }

    #[test]
    fn tiers_replace_the_count_and_leave_manual_and_unknown_alone() {
        let mut items: Vec<Item> = (2..=31).map(march).collect();
        items.push(item("manual_jan", Kind::Manual, "2026-01-01T00:00:00Z", 1));
        items.push(item(
            "unknown_jan",
            Kind::Unknown,
            "2026-01-01T00:00:00Z",
            1,
        ));
        let mut tiered = rules();
        tiered.keep_daily = 7;
        tiered.keep_weekly = 4;
        tiered.keep_monthly = 3;
        tiered.keep_count = 1;
        let removed = plan_retention(&items, &tiered, now());
        assert_eq!(removed.len(), 21, "thirty scheduled, nine kept");
        assert!(!removed.contains(&"manual_jan".to_string()));
        assert!(!removed.contains(&"unknown_jan".to_string()));
    }

    #[test]
    fn manual_backups_trim_to_keep_manual_newest_first() {
        let items: Vec<Item> = (1..=4)
            .map(|n| {
                item(
                    &format!("man{n}"),
                    Kind::Manual,
                    &format!("2026-02-0{n}T02:00:00Z"),
                    1,
                )
            })
            .collect();
        assert!(
            plan_retention(&items, &rules(), now()).is_empty(),
            "unset: nothing is removed"
        );
        let mut two = rules();
        two.keep_manual = 2;
        let mut removed = plan_retention(&items, &two, now());
        removed.sort();
        assert_eq!(removed, vec!["man1".to_string(), "man2".to_string()]);
    }

    #[test]
    fn safety_kinds_keep_the_newest_three_of_each() {
        let mut items: Vec<Item> = (1..=5)
            .map(|n| {
                item(
                    &format!("r{n}"),
                    Kind::PreRestore,
                    &format!("2026-02-0{n}T02:00:00Z"),
                    1,
                )
            })
            .collect();
        items.extend((1..=3).map(|n| {
            item(
                &format!("u{n}"),
                Kind::PreUpdate,
                &format!("2026-02-0{n}T02:00:00Z"),
                1,
            )
        }));
        let mut removed = plan_retention(&items, &rules(), now());
        removed.sort();
        assert_eq!(removed, vec!["r1".to_string(), "r2".to_string()]);
    }

    #[test]
    fn destination_trim_counts_formats_together_and_keeps_manual() {
        let items = vec![
            item("a", Kind::Scheduled, "2026-01-01T00:00:00Z", 1),
            item("b", Kind::Scheduled, "2026-01-02T00:00:00Z", 1),
            item("c", Kind::Scheduled, "2026-01-03T00:00:00Z", 1),
            item("d", Kind::Scheduled, "2026-01-04T00:00:00Z", 1),
            item("m", Kind::Manual, "2025-01-01T00:00:00Z", 1),
        ];
        let mut removed = plan_destination_trim(
            &items,
            &DestinationRules {
                keep_count: 2,
                keep_days: 0,
            },
            now(),
        );
        removed.sort();
        assert_eq!(removed, vec!["a.zip".to_string(), "b.zip".to_string()]);
    }

    #[test]
    fn make_room_removes_oldest_scheduled_first_and_never_the_newest() {
        let items = vec![
            item("new", Kind::Scheduled, "2026-03-03T00:00:00Z", 40),
            item("mid", Kind::Scheduled, "2026-03-02T00:00:00Z", 40),
            item("old", Kind::Scheduled, "2026-03-01T00:00:00Z", 40),
        ];
        // Estimate 40 (the newest's size), limit 100, 120 used. Clearing both older ones frees 80: 40 used + 40 fits.
        let plan = plan_make_room("S", &items, Kind::Manual, 0, 100).expect("fits after removal");
        assert_eq!(
            plan.remove,
            vec!["old".to_string(), "mid".to_string()],
            "oldest first, and only as many as needed"
        );
        assert!(!plan.over_budget);
    }

    #[test]
    fn make_room_stops_as_soon_as_it_fits() {
        let items = vec![
            item("new", Kind::Scheduled, "2026-03-03T00:00:00Z", 40),
            item("mid", Kind::Scheduled, "2026-03-02T00:00:00Z", 40),
            item("old", Kind::Scheduled, "2026-03-01T00:00:00Z", 40),
        ];
        // Limit 130: 120 used + 40 estimate = 160, removing "old" gives 80 + 40 = 120, which fits.
        let plan = plan_make_room("S", &items, Kind::Manual, 0, 130).expect("fits");
        assert_eq!(plan.remove, vec!["old".to_string()]);
    }

    #[test]
    fn make_room_refuses_a_manual_backup_when_no_scheduled_can_free_enough() {
        let items = vec![
            item("new", Kind::Manual, "2026-03-03T00:00:00Z", 60),
            item("sched", Kind::Scheduled, "2026-03-02T00:00:00Z", 10),
        ];
        let err = plan_make_room("Fake", &items, Kind::Manual, 0, 100).expect_err("over budget");
        assert_eq!(err.code, "over_budget");
        assert_eq!(err.status, 409);
        assert!(err.message.contains("Fake") && err.message.contains("100 B limit"));
    }

    #[test]
    fn make_room_lets_a_safety_backup_overrun_and_flags_it() {
        let items = vec![item("manual", Kind::Manual, "2026-03-03T00:00:00Z", 90)];
        let plan = plan_make_room("Fake", &items, Kind::PreRestore, 0, 100).expect("never refused");
        assert!(plan.remove.is_empty());
        assert!(plan.over_budget);
    }

    #[test]
    fn make_room_estimates_from_the_source_when_there_is_no_backup() {
        // 60% of 200 is 120, which does not fit in 100 even with nothing else there.
        let err = plan_make_room("S", &[], Kind::Scheduled, 200, 100).expect_err("refused");
        assert_eq!(err.code, "over_budget");
        assert!(
            plan_make_room("S", &[], Kind::Scheduled, 100, 100).is_ok(),
            "60 fits"
        );
    }

    #[test]
    fn format_bytes_matches_node() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GB");
    }
}
