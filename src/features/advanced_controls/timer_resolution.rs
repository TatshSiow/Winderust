//! Select one borrowed foreground request and define when to release it.
use crate::config::{
    ExecutableIdentity, ProcessGuardSettings, TimerResolutionRule, TimerResolutionSettings,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Release {
    AutomationDisabled,
    ControlDisabled,
    NoRules,
    NoMatch,
    UnknownForeground,
    UnknownPower,
    PeriodChangedWithoutBounds,
}

impl Release {
    pub(crate) fn enabled(self) -> bool {
        !matches!(self, Self::AutomationDisabled | Self::ControlDisabled)
    }

    pub(crate) fn refresh_bounds(self) -> bool {
        !matches!(
            self,
            Self::NoRules | Self::UnknownPower | Self::PeriodChangedWithoutBounds
        )
    }

    pub(crate) fn observation_paused(self) -> bool {
        matches!(self, Self::UnknownForeground | Self::UnknownPower)
    }
}

pub(crate) enum Decision<'a> {
    Request(&'a str, u32),
    Release(Release),
}

fn configured_rules(
    settings: &TimerResolutionSettings,
) -> impl Iterator<Item = &TimerResolutionRule> {
    settings
        .rules
        .iter()
        .filter(|rule| rule.enabled && rule.selector.is_configured())
}

pub(crate) fn configured(settings: &TimerResolutionSettings) -> bool {
    settings.enabled && configured_rules(settings).next().is_some()
}

pub(crate) fn same_policy(
    left: Option<&TimerResolutionSettings>,
    right: Option<&TimerResolutionSettings>,
) -> bool {
    fn intents(active: Option<&TimerResolutionSettings>) -> impl Iterator<Item = (u8, &str, u32)> {
        active.into_iter().flat_map(configured_rules).map(|rule| {
            (
                rule.selector.specificity(),
                rule.selector.value().trim_start(),
                rule.desired_100ns,
            )
        })
    }

    intents(left).eq(intents(right))
}

pub(crate) fn select<'a>(
    settings: &'a TimerResolutionSettings,
    guard: &ProcessGuardSettings,
    automation_enabled: bool,
    foreground: Option<(&str, &impl ExecutableIdentity)>,
) -> Decision<'a> {
    if !automation_enabled {
        return Decision::Release(Release::AutomationDisabled);
    }
    if !settings.enabled {
        return Decision::Release(Release::ControlDisabled);
    }
    if !configured(settings) {
        return Decision::Release(Release::NoRules);
    }
    let Some((path, identity)) = foreground.filter(|(path, _)| !path.trim().is_empty()) else {
        return Decision::Release(Release::UnknownForeground);
    };
    match settings.desired_resolution_for_foreground(path, guard, identity) {
        Ok(Some((process, requested))) => Decision::Request(process, requested),
        Ok(None) => Decision::Release(Release::NoMatch),
        Err(_) => Decision::Release(Release::UnknownForeground),
    }
}

pub(crate) fn release_without_bounds(active_ms: Option<u32>, requested_ms: u32) -> Option<Release> {
    active_ms
        .filter(|&previous| previous != requested_ms)
        .map(|_| Release::PeriodChangedWithoutBounds)
}

pub fn normalize_desired_resolution(
    desired_100ns: u32,
    minimum_100ns: u32,
    maximum_100ns: u32,
) -> u32 {
    let min_100ns = minimum_100ns.min(maximum_100ns).max(1);
    let max_100ns = minimum_100ns.max(maximum_100ns).max(min_100ns);
    let clamped_100ns = desired_100ns.clamp(min_100ns, max_100ns);
    period_ms_to_100ns(resolution_100ns_to_period_ms(clamped_100ns)).clamp(min_100ns, max_100ns)
}

pub(crate) fn resolution_100ns_to_period_ms(value_100ns: u32) -> u32 {
    value_100ns.div_ceil(10_000).max(1)
}

fn period_ms_to_100ns(period_ms: u32) -> u32 {
    period_ms.saturating_mul(10_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_comparison_preserves_configured_rule_order() {
        let mut profile = TimerResolutionSettings {
            enabled: true,
            ..Default::default()
        };
        assert!(same_policy(Some(&profile), None));
        for name in ["editor.exe", "viewer.exe"] {
            profile.rules.push(TimerResolutionRule {
                enabled: true,
                selector: crate::config::ExecutableSelector::from_name(name).unwrap(),
                desired_100ns: 10_000,
            });
        }
        assert!(!same_policy(Some(&profile), None));
        let mut reversed = profile.clone();
        reversed.rules.reverse();
        assert!(!same_policy(Some(&profile), Some(&reversed)));
    }

    #[test]
    fn desired_resolution_is_clamped_between_minimum_and_maximum() {
        assert_eq!(normalize_desired_resolution(1_000, 10_000, 160_000), 10_000);
        assert_eq!(
            normalize_desired_resolution(200_000, 10_000, 160_000),
            160_000
        );
        assert_eq!(
            normalize_desired_resolution(10_000, 10_000, 160_000),
            10_000
        );
    }

    #[test]
    fn desired_resolution_rounds_up_to_whole_milliseconds() {
        assert_eq!(
            normalize_desired_resolution(15_500, 10_000, 160_000),
            20_000
        );
    }

    #[test]
    fn unavailable_bounds_only_withdraw_a_changed_period() {
        assert_eq!(release_without_bounds(None, 2), None);
        assert_eq!(
            release_without_bounds(Some(2), resolution_100ns_to_period_ms(15_001)),
            None
        );
        assert_eq!(
            release_without_bounds(Some(2), 1),
            Some(Release::PeriodChangedWithoutBounds)
        );
    }

    #[test]
    fn release_reasons_preserve_observation_and_query_requirements() {
        use Release::*;
        for (reason, enabled, refresh, paused) in [
            (AutomationDisabled, false, true, false),
            (ControlDisabled, false, true, false),
            (NoRules, true, false, false),
            (NoMatch, true, true, false),
            (UnknownForeground, true, true, true),
            (UnknownPower, true, false, true),
            (PeriodChangedWithoutBounds, true, false, false),
        ] {
            assert_eq!(
                (
                    reason.enabled(),
                    reason.refresh_bounds(),
                    reason.observation_paused()
                ),
                (enabled, refresh, paused)
            );
        }
    }
}
