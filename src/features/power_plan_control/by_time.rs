use jiff::{
    civil::{Date, DateTime},
    tz::Offset,
    Span, Timestamp,
};

use crate::config::{ByTimeRule, ByTimeSettings, WeekdaySetting};

const BY_TIME_LOOKAHEAD_DAYS: i64 = 8;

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

/// Resolve only configured boundaries. The caller supplies one sampled local date
/// and a resolver returning the next valid occurrence after that same instant.
pub(crate) fn next_change_at<E>(
    settings: &ByTimeSettings,
    today: Date,
    mut resolve: impl FnMut(DateTime) -> Result<Option<Timestamp>, E>,
) -> Result<Option<Timestamp>, E> {
    if !settings.enabled {
        return Ok(None);
    }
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
                if let Some(candidate) = resolve(DateTime::from_parts(date, time))? {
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
    use jiff::civil::date;

    fn friday_rule() -> ByTimeRule {
        ByTimeRule {
            enabled: true,
            days: vec![WeekdaySetting::Fri],
            start_time: "09:00".parse().unwrap(),
            end_time: "10:00".parse().unwrap(),
            power_plan_guid: Some("selected".into()),
            ..Default::default()
        }
    }

    #[test]
    fn next_change_skips_unconfigured_and_disabled_rules() {
        let mut settings = ByTimeSettings {
            enabled: true,
            rules: vec![
                ByTimeRule {
                    power_plan_guid: None,
                    ..friday_rule()
                },
                ByTimeRule {
                    enabled: false,
                    ..friday_rule()
                },
            ],
        };
        let today = date(2026, 5, 29);
        assert!(current_decision_at(&settings, today.at(9, 15, 0, 0)).is_none());
        let never =
            |_| -> Result<Option<Timestamp>, ()> { panic!("inactive rules requested a boundary") };
        assert_eq!(next_change_at(&settings, today, never), Ok(None));
        settings.rules.push(ByTimeRule {
            days: vec![WeekdaySetting::Mon],
            start_time: "08:00".parse().unwrap(),
            ..friday_rule()
        });
        let start = next_change_at(&settings, today, |civil| {
            Offset::UTC.to_timestamp(civil).map(Some)
        })
        .unwrap();
        assert_eq!(start, Some("2026-06-01T08:00:00Z".parse().unwrap()));
        let workday = date(2026, 6, 1).at(8, 0, 0, 0);
        assert_eq!(
            current_decision_at(&settings, workday).unwrap().rule_index,
            2
        );
        settings.enabled = false;
        assert_eq!(next_change_at(&settings, today, never), Ok(None));
    }

    #[test]
    fn resolution_failure_discards_a_partial_deadline() {
        let settings = ByTimeSettings {
            enabled: true,
            rules: vec![friday_rule()],
        };
        let mut calls = 0;
        let result = next_change_at(&settings, date(2026, 5, 29), |civil| {
            calls += 1;
            if calls == 1 {
                Ok(Some(Offset::UTC.to_timestamp(civil).unwrap()))
            } else {
                Err("unreadable boundary")
            }
        });
        assert_eq!(result, Err("unreadable boundary"));
        assert_eq!(calls, 2);
    }
}
