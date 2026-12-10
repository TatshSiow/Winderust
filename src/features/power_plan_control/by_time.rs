use std::{io, time::Duration};

use jiff::{
    civil::{Date, DateTime, Time},
    tz::Offset,
    Span, Timestamp, ZonedDateTime,
};

use crate::config::{ByTimeRule, ByTimeSettings, WeekdaySetting};
use crate::platform::windows::local_clock::LocalZone;

const BY_TIME_LOOKAHEAD_DAYS: i64 = 8;
const MIN_BY_TIME_DELAY: Duration = Duration::from_secs(1);

pub(crate) struct ByTimeClock {
    zone: LocalZone,
    now: ZonedDateTime,
}

impl ByTimeClock {
    pub(crate) fn capture() -> io::Result<Self> {
        let zone = LocalZone::current()?;
        let now = zone.at(Timestamp::now())?;
        Ok(Self { zone, now })
    }

    pub(crate) fn local(&self) -> DateTime {
        self.now.datetime()
    }

    #[cfg(test)]
    pub(crate) fn fixture(zone: LocalZone, instant: Timestamp) -> Self {
        let now = zone.at(instant).unwrap();
        Self { zone, now }
    }
}

#[derive(Debug, Clone)]
pub struct ByTimeDecision {
    pub rule_index: usize,
    pub rule_name: String,
    pub power_plan_guid: String,
}

pub(crate) fn current_decision_at(
    settings: &ByTimeSettings,
    now: DateTime,
) -> Option<ByTimeDecision> {
    if !settings.enabled {
        return None;
    }

    settings
        .rules
        .iter()
        .enumerate()
        .find_map(|(rule_index, rule)| {
            let power_plan_guid = matching_plan(rule, now)?;
            Some(ByTimeDecision {
                rule_index,
                rule_name: rule.name.clone(),
                power_plan_guid: power_plan_guid.to_owned(),
            })
        })
}

pub(crate) fn next_change_delay(
    settings: &ByTimeSettings,
    clock: &ByTimeClock,
) -> Option<Duration> {
    next_change_at(settings, clock)
        .ok()?
        .and_then(|next| Duration::try_from(next.duration_since(clock.now.timestamp())).ok())
        .map(|delay| delay.max(MIN_BY_TIME_DELAY))
}

fn matching_plan(rule: &ByTimeRule, now: DateTime) -> Option<&str> {
    let plan = rule.configured_plan()?;
    let start = rule.start_time.as_time();
    let end = rule.end_time.as_time();
    let today = WeekdaySetting::from_weekday(now.weekday());
    let now_time = now.time();
    let matches = if start < end {
        rule.days.contains(&today) && now_time >= start && now_time < end
    } else {
        let yesterday = WeekdaySetting::from_weekday(now.weekday().previous());
        (rule.days.contains(&today) && now_time >= start)
            || (rule.days.contains(&yesterday) && now_time < end)
    };
    matches.then_some(plan)
}

fn next_change_at(settings: &ByTimeSettings, clock: &ByTimeClock) -> io::Result<Option<Timestamp>> {
    if !settings.enabled {
        return Ok(None);
    }
    let today = clock.local().date();
    let first_year = today.yesterday().unwrap_or(today).year();
    let now = clock.now.timestamp();
    // The bounded scan can touch two calendar years, including overnight boundaries.
    let mut years = [None, None];
    let mut resolve = |date: Date, time: Time| {
        let year = date.year();
        let slot = &mut years[usize::from(year != first_year)];
        let rules = match slot {
            Some(rules) => rules,
            None => slot.insert(clock.zone.year(year)?),
        };
        rules.next_after(DateTime::from_parts(date, time), now)
    };

    let mut next: Option<Timestamp> = None;
    for day_offset in -1..=BY_TIME_LOOKAHEAD_DAYS {
        let Ok(start_date) = today.checked_add(Span::new().days(day_offset)) else {
            continue;
        };
        // A supported local offset can move a given boundary one UTC date earlier.
        if next.is_some_and(|next| {
            Offset::UTC
                .to_datetime(next)
                .date()
                .tomorrow()
                .is_ok_and(|latest| start_date > latest)
        }) {
            break;
        }
        let weekday = WeekdaySetting::from_weekday(start_date.weekday());
        for rule in &settings.rules {
            if rule.configured_plan().is_none() || !rule.days.contains(&weekday) {
                continue;
            }
            let start = rule.start_time.as_time();
            let end = rule.end_time.as_time();
            let end_date = if start < end {
                Some(start_date)
            } else {
                start_date.tomorrow().ok()
            };
            for (date, time) in [(Some(start_date), start), (end_date, end)] {
                let Some(date) = date else { continue };
                if let Some(candidate) = resolve(date, time)? {
                    next = Some(next.map_or(candidate, |next| next.min(candidate)));
                }
            }
        }
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::local_clock::test_zone;
    use jiff::civil::date;

    fn rule(day: WeekdaySetting, start: &str, end: &str) -> ByTimeRule {
        ByTimeRule {
            enabled: true,
            name: "Run".into(),
            days: vec![day],
            start_time: start.parse().unwrap(),
            end_time: end.parse().unwrap(),
            power_plan_guid: Some("selected".into()),
        }
    }

    fn settings(rule: ByTimeRule) -> ByTimeSettings {
        ByTimeSettings {
            enabled: true,
            rules: vec![rule],
        }
    }

    fn clock(zone_name: &str, instant: &str) -> ByTimeClock {
        ByTimeClock::fixture(test_zone(zone_name), instant.parse().unwrap())
    }

    #[test]
    fn schedule_observes_both_fold_occurrences_and_excludes_exact_boundaries() {
        let settings = settings(rule(WeekdaySetting::Sun, "01:15", "01:30"));
        for (now, expected_next, active) in [
            ("2026-11-01T05:14:59Z", "2026-11-01T05:15:00Z", false),
            ("2026-11-01T05:15:00Z", "2026-11-01T05:30:00Z", true),
            ("2026-11-01T05:30:00Z", "2026-11-01T06:15:00Z", false),
            ("2026-11-01T06:15:00Z", "2026-11-01T06:30:00Z", true),
            ("2026-11-01T06:30:00Z", "2026-11-08T06:15:00Z", false),
        ] {
            let clock = clock("Eastern Standard Time", now);
            let decision = current_decision_at(&settings, clock.local());
            assert_eq!(decision.is_some(), active);
            if let Some(decision) = decision {
                assert_eq!(decision.rule_index, 0);
                assert_eq!(decision.rule_name, "Run");
                assert_eq!(decision.power_plan_guid, "selected");
            }
            assert_eq!(
                next_change_at(&settings, &clock).unwrap(),
                Some(expected_next.parse().unwrap())
            );
        }
    }

    #[test]
    fn schedule_skips_a_dst_gap_and_retains_the_one_second_floor() {
        let settings = settings(rule(WeekdaySetting::Sun, "02:10", "03:30"));
        let end = "2026-03-08T07:30:00Z".parse().unwrap();
        let before_gap = clock("Eastern Standard Time", "2026-03-08T06:50:00Z");
        assert!(current_decision_at(&settings, before_gap.local()).is_none());
        assert_eq!(next_change_at(&settings, &before_gap).unwrap(), Some(end));
        let before_end = clock("Eastern Standard Time", "2026-03-08T07:29:59.900Z");
        assert!(current_decision_at(&settings, before_end.local()).is_some());
        assert_eq!(next_change_at(&settings, &before_end).unwrap(), Some(end));
        assert_eq!(
            next_change_delay(&settings, &before_end),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn overnight_rule_finishes_on_the_next_calendar_year() {
        let settings = settings(rule(WeekdaySetting::Thu, "22:00", "08:00"));
        let clock = clock("Nepal Standard Time", "2026-12-31T20:15:00Z");
        assert_eq!(clock.local(), date(2027, 1, 1).at(2, 0, 0, 0));
        assert!(current_decision_at(&settings, clock.local()).is_some());
        assert_eq!(
            next_change_at(&settings, &clock).unwrap(),
            Some("2027-01-01T02:15:00Z".parse().unwrap())
        );
    }

    #[test]
    fn next_change_skips_unconfigured_and_disabled_rules() {
        let mut active = rule(WeekdaySetting::Fri, "09:00", "10:00");
        active.power_plan_guid = None;
        let mut settings = settings(active);
        let mut disabled = rule(WeekdaySetting::Fri, "09:01", "10:00");
        disabled.enabled = false;
        settings.rules.push(disabled);
        let now = clock("UTC", "2026-05-29T09:15:00Z");
        assert!(current_decision_at(&settings, now.local()).is_none());
        assert_eq!(next_change_at(&settings, &now).unwrap(), None);
        settings
            .rules
            .push(rule(WeekdaySetting::Mon, "08:00", "10:00"));
        let start = next_change_at(&settings, &now).unwrap().unwrap();
        assert_eq!(start, "2026-06-01T08:00:00Z".parse().unwrap());
        let workday = clock("UTC", "2026-06-01T08:00:00Z");
        assert_eq!(
            current_decision_at(&settings, workday.local())
                .unwrap()
                .rule_index,
            2
        );
    }

    #[test]
    fn clock_changes_recheck_rules_without_waiting_for_monotonic_deadline() {
        use crate::runtime::scheduler::{RefreshDomain, RefreshScheduler, SchedulerEvent};
        use std::time::Instant;

        let settings = settings(rule(WeekdaySetting::Fri, "09:00", "10:00"));
        let monotonic = Instant::now();
        let mut scheduler = RefreshScheduler::new(monotonic);
        for (hour, active) in [(8, false), (9, true), (10, false), (9, true), (8, false)] {
            scheduler.schedule_after(
                RefreshDomain::PowerPlanCheck,
                monotonic,
                Duration::from_secs(1800),
            );
            assert!(!scheduler.is_due(RefreshDomain::PowerPlanCheck, monotonic));
            scheduler.invalidate(SchedulerEvent::ClockChanged, monotonic);
            assert!(scheduler.is_due(RefreshDomain::PowerPlanCheck, monotonic));
            let instant = format!("2026-05-29T{hour:02}:30:00Z");
            let clock = clock("UTC", &instant);
            assert_eq!(
                current_decision_at(&settings, clock.local()).is_some(),
                active
            );
            let delay = next_change_delay(&settings, &clock).unwrap();
            assert!(!delay.is_zero());
            scheduler.schedule_after(RefreshDomain::PowerPlanCheck, monotonic, delay);
            assert!(!scheduler.is_due(RefreshDomain::PowerPlanCheck, monotonic));
        }
    }
}
