//! Translate By Time boundaries from one captured clock into worker delays.
use super::ByTimeClock;
use crate::{
    config::ByTimeSettings, features::power_plan_control::by_time::next_change_at as next_boundary,
};
use jiff::Timestamp;
use std::{io, time::Duration};

const MIN_BY_TIME_DELAY: Duration = Duration::from_secs(1);

fn next_change_at(settings: &ByTimeSettings, clock: &ByTimeClock) -> io::Result<Option<Timestamp>> {
    next_boundary(settings, clock.local().date(), clock.boundary_resolver())
}

pub(super) fn next_by_time_change_delay(
    settings: &ByTimeSettings,
    clock: &ByTimeClock,
) -> Option<Duration> {
    next_change_at(settings, clock)
        .ok()?
        .and_then(|next| Duration::try_from(next.duration_since(clock.timestamp())).ok())
        .map(|delay| delay.max(MIN_BY_TIME_DELAY))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{ByTimeRule, WeekdaySetting},
        features::power_plan_control::current_by_time_decision as current_decision_at,
        platform::windows::local_clock::test_zone,
    };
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
            next_by_time_change_delay(&settings, &before_end),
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
            let delay = next_by_time_change_delay(&settings, &clock).unwrap();
            assert!(!delay.is_zero());
            scheduler.schedule_after(RefreshDomain::PowerPlanCheck, monotonic, delay);
            assert!(!scheduler.is_due(RefreshDomain::PowerPlanCheck, monotonic));
        }
    }
}
