//! Decide which CPU Limiter rules apply to a verified observation.
//! Control must reauthorize the selected instance before making any change.
use crate::{
    config::{
        normalize_path_slashes, CpuLimiterRule, CpuLimiterSettings, ExecutableIdentity,
        ExecutableSelector, ProcessGuardSettings, ProcessRuleMode,
    },
    process_values::ProcessInfo,
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
pub(crate) mod affinity;

fn power_profile_executable_path_key(path: &str) -> Cow<'_, str> {
    let normalized = normalize_path_slashes(path);
    // Preserve verbatim paths, including spellings that normalize to the verbatim prefix.
    if normalized.starts_with(r"\\?\") {
        Cow::Borrowed(path)
    } else {
        normalized
    }
}

pub(crate) fn eligible_process(
    process: &ProcessInfo,
    self_id: u32,
    session: Option<u32>,
    process_guard: &ProcessGuardSettings,
) -> bool {
    process.id != 0
        && process.id != self_id
        && process.is_critical == Some(false)
        && process.can_set_information
        && process.is_service_account == Some(false)
        && process.session_id.is_some_and(|session| session != 0)
        && !process_guard.excludes(&process.name)
        && session.is_none_or(|session| process.session_id == Some(session))
}

fn valid_rule(rule: &CpuLimiterRule) -> bool {
    rule.enabled
        && rule.selector.is_configured()
        && (rule.affinity_limit.is_some() || rule.has_valid_allowed_cpu_time())
}

fn valid_duty_rule(rule: &CpuLimiterRule) -> bool {
    rule.affinity_limit.is_none() && valid_rule(rule)
}

pub(crate) fn matching_rule<'a>(
    settings: &'a CpuLimiterSettings,
    executable_path: &Path,
    identity: &impl ExecutableIdentity,
) -> Option<&'a CpuLimiterRule> {
    // An explicit path rule can pause the limit for one installation of a name match.
    ExecutableSelector::select_rule(&settings.rules, executable_path, identity, |rule| {
        (rule.selector.exact_path().is_some() || valid_rule(rule)).then_some(&rule.selector)
    })
    .ok()
    .flatten()
    .filter(|rule| valid_rule(rule))
}

pub(crate) fn resolved_allowed_cpu_time_percent(
    settings: &CpuLimiterSettings,
    rule: &CpuLimiterRule,
    focus: bool,
    visible_window: bool,
) -> Option<u8> {
    let (mode, custom, page_default) = if focus {
        (
            rule.focus_mode,
            rule.focus_allowed_cpu_time_percent,
            Some(settings.focus_allowed_cpu_time_percent),
        )
    } else if visible_window {
        (
            rule.visible_window_mode,
            rule.visible_window_allowed_cpu_time_percent,
            Some(settings.visible_window_allowed_cpu_time_percent),
        )
    } else {
        (
            rule.background_mode,
            rule.background_allowed_cpu_time_percent,
            Some(settings.background_allowed_cpu_time_percent),
        )
    };
    match mode {
        ProcessRuleMode::Default => page_default,
        ProcessRuleMode::Enabled => Some(custom),
        ProcessRuleMode::Disabled => None,
    }
    // A 100% target applies no CPU time cap and creates no limiter schedule.
    .filter(|percent| (1..=99).contains(percent))
}

pub(crate) fn requires_foreground_observation(settings: &CpuLimiterSettings) -> bool {
    settings
        .rules
        .iter()
        .filter(|rule| valid_duty_rule(rule))
        .any(|rule| {
            let focus = resolved_allowed_cpu_time_percent(settings, rule, true, false);
            focus != resolved_allowed_cpu_time_percent(settings, rule, false, true)
                || focus != resolved_allowed_cpu_time_percent(settings, rule, false, false)
        })
}

pub(crate) fn has_finite_limits(settings: &CpuLimiterSettings) -> bool {
    has_duty_cycle_limits(settings) || has_affinity_rules(settings)
}

pub(crate) fn has_affinity_rules(settings: &CpuLimiterSettings) -> bool {
    settings
        .rules
        .iter()
        .any(|rule| valid_rule(rule) && rule.affinity_limit.is_some())
}

pub(crate) fn has_duty_cycle_limits(settings: &CpuLimiterSettings) -> bool {
    settings.rules.iter().any(|rule| {
        valid_duty_rule(rule)
            && [(true, false), (false, true), (false, false)]
                .into_iter()
                .any(|(focus, visible_window)| {
                    resolved_allowed_cpu_time_percent(settings, rule, focus, visible_window)
                        .is_some()
                })
    })
}

pub(crate) fn same_limit_policy(
    ac: &CpuLimiterSettings,
    battery: &CpuLimiterSettings,
    identity: &impl ExecutableIdentity,
) -> bool {
    fn resolved_rules(
        settings: &CpuLimiterSettings,
    ) -> impl Iterator<
        Item = (
            &crate::config::ExecutableSelector,
            Option<&crate::config::CpuLimiterAffinityLimit>,
            [Option<u8>; 3],
        ),
    > {
        let has_name_targets = settings
            .rules
            .iter()
            .any(|rule| rule.selector.exact_path().is_none() && valid_rule(rule));
        settings
            .rules
            .iter()
            .filter(move |rule| {
                valid_rule(rule)
                    || (has_name_targets
                        && rule
                            .selector
                            .exact_path()
                            .is_some_and(|path| Path::new(path.trim_start()).is_absolute()))
            })
            .map(|rule| {
                let enabled = valid_rule(rule);
                (
                    &rule.selector,
                    rule.affinity_limit.as_ref().filter(|_| enabled),
                    [(true, false), (false, true), (false, false)].map(|(focused, visible)| {
                        if !enabled || rule.affinity_limit.is_some() {
                            None
                        } else {
                            resolved_allowed_cpu_time_percent(settings, rule, focused, visible)
                        }
                    }),
                )
            })
    }
    let mut battery_rules = resolved_rules(battery);
    resolved_rules(ac).all(|(target, affinity, limits)| {
        battery_rules
            .next()
            .is_some_and(|(other_target, other_affinity, other_limits)| {
                let same_target = match (target.exact_path(), other_target.exact_path()) {
                    (Some(path), Some(other)) => {
                        power_profile_executable_path_key(path.trim_start())
                            == power_profile_executable_path_key(other.trim_start())
                    }
                    (None, None) => target.same_target(other_target, identity),
                    _ => false,
                };
                same_target && affinity == other_affinity && limits == other_limits
            })
    }) && battery_rules.next().is_none()
}

pub(crate) fn requires_visible_window_observation(settings: &CpuLimiterSettings) -> bool {
    settings
        .rules
        .iter()
        .filter(|rule| valid_duty_rule(rule))
        .any(|rule| {
            resolved_allowed_cpu_time_percent(settings, rule, false, true)
                != resolved_allowed_cpu_time_percent(settings, rule, false, false)
        })
}

pub(crate) fn verified_ancestor_process_ids(
    process: &ProcessInfo,
    processes_by_id: &BTreeMap<u32, &ProcessInfo>,
) -> Vec<u32> {
    let mut ancestors = Vec::new();
    let mut seen = BTreeSet::from([process.id]);
    let mut child = process;
    while let Some(parent_id) = child.parent_id {
        if !seen.insert(parent_id) {
            break;
        }
        let Some(parent) = processes_by_id.get(&parent_id).copied() else {
            break;
        };
        let (Some(child_created), Some(parent_created)) =
            (child.creation_time, parent.creation_time)
        else {
            break;
        };
        if child_created < parent_created {
            break;
        }
        ancestors.push(parent_id);
        child = parent;
    }
    ancestors
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::runtime::observations::ExecutableObservations;
    pub(crate) fn test_allowed_cpu_time(focus: bool, visible: bool) -> Option<u8> {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 60,
            background_allowed_cpu_time_percent: 25,
            rules: Vec::new(),
        };
        let mut rule = rule();
        rule.focus_mode = ProcessRuleMode::Enabled;
        rule.visible_window_mode = ProcessRuleMode::Enabled;
        rule.background_mode = ProcessRuleMode::Enabled;
        rule.focus_allowed_cpu_time_percent = 75;
        rule.visible_window_allowed_cpu_time_percent = 50;
        rule.background_allowed_cpu_time_percent = 25;

        resolved_allowed_cpu_time_percent(&settings, &rule, focus, visible)
    }

    #[test]
    fn detected_tier_selects_its_allowed_cpu_time() {
        assert_eq!(test_allowed_cpu_time(true, false), Some(75));
        assert_eq!(test_allowed_cpu_time(false, true), Some(50));
        assert_eq!(test_allowed_cpu_time(false, false), Some(25));
    }

    pub(crate) fn rule() -> CpuLimiterRule {
        CpuLimiterRule {
            enabled: true,
            selector: r"C:\Apps\encoder.exe".into(),
            focus_mode: ProcessRuleMode::Default,
            visible_window_mode: ProcessRuleMode::Default,
            background_mode: ProcessRuleMode::Default,
            focus_allowed_cpu_time_percent: 50,
            visible_window_allowed_cpu_time_percent: 50,
            background_allowed_cpu_time_percent: 50,
            affinity_limit: None,
        }
    }

    #[test]
    fn disabling_process_guard_keeps_cpu_limiter_session_and_service_safety() {
        let mut process = ProcessInfo {
            id: 7,
            creation_time: Some(7),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "audiodg.exe".into(),
            image_path: Some(Path::new(r"C:\Fixture\audiodg.exe").to_path_buf()),
        };
        let mut guard = ProcessGuardSettings::default();
        assert!(!eligible_process(&process, 99, Some(1), &guard));
        guard.set_enabled(&process.name, false);
        assert!(eligible_process(&process, 99, Some(1), &guard));
        process.is_service_account = Some(true);
        assert!(!eligible_process(&process, 99, None, &guard));
        process.is_service_account = Some(false);
        process.session_id = Some(0);
        assert!(!eligible_process(&process, 99, None, &guard));
    }

    #[test]
    fn matching_rule_preserves_literal_executable_path_suffix() {
        let ordinary = r"C:\Apps\encoder.exe";
        let distinct = concat!(r"C:\Apps\encoder.exe", "\u{3000}");
        let mut rule = rule();
        rule.selector = format!(" {distinct}").into();
        let mut settings = CpuLimiterSettings {
            rules: vec![rule],
            ..Default::default()
        };

        assert!(matching_rule(&settings, Path::new(ordinary), &ExecutableObservations).is_none());
        assert!(matching_rule(&settings, Path::new(distinct), &ExecutableObservations).is_some());
        settings.rules[0].selector = ordinary.into();
        assert!(matching_rule(&settings, Path::new(ordinary), &ExecutableObservations).is_some());
        assert!(matching_rule(&settings, Path::new(distinct), &ExecutableObservations).is_none());
    }

    #[test]
    fn a_disabled_path_overrides_name_limits_without_releasing_other_installations() {
        let exact = CpuLimiterRule {
            enabled: false,
            ..rule()
        };
        let name = |name| CpuLimiterRule {
            selector: crate::config::ExecutableSelector::from_name(name).unwrap(),
            ..rule()
        };
        let settings = CpuLimiterSettings {
            rules: vec![name("enc*.exe"), name("encoder.exe"), exact],
            ..Default::default()
        };
        let uncertain = crate::config::executable_identity::ComparisonFixture {
            name: Some(true),
            path: None,
        };
        assert!(matching_rule(&settings, Path::new(r"C:\Apps\ENCODER.exe"), &uncertain).is_none());
        assert!(matching_rule(
            &settings,
            Path::new(r"C:\Apps\encoder.exe"),
            &ExecutableObservations
        )
        .is_none());
        assert_eq!(
            matching_rule(
                &settings,
                Path::new(r"D:\Other\Encoder.EXE"),
                &ExecutableObservations
            ),
            Some(&settings.rules[1])
        );
        assert_eq!(
            matching_rule(
                &settings,
                Path::new(r"D:\Other\enc64.exe"),
                &ExecutableObservations
            ),
            Some(&settings.rules[0])
        );
        let mut without_override = settings.clone();
        without_override.rules.pop();
        assert!(!same_limit_policy(
            &settings,
            &without_override,
            &ExecutableObservations
        ));
    }

    #[test]
    fn tier_specific_percentages_require_tier_observations() {
        let mut rule = rule();
        rule.focus_mode = ProcessRuleMode::Enabled;
        rule.visible_window_mode = ProcessRuleMode::Enabled;
        rule.background_mode = ProcessRuleMode::Enabled;
        rule.focus_allowed_cpu_time_percent = 75;
        rule.visible_window_allowed_cpu_time_percent = 50;
        rule.background_allowed_cpu_time_percent = 25;
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 60,
            background_allowed_cpu_time_percent: 25,
            rules: vec![rule],
        };

        assert!(requires_foreground_observation(&settings));
        assert!(requires_visible_window_observation(&settings));
    }

    #[test]
    fn matching_focus_and_visible_tiers_still_require_foreground_when_background_differs() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 100,
            background_allowed_cpu_time_percent: 25,
            rules: vec![rule()],
        };

        assert!(requires_foreground_observation(&settings));
        assert!(requires_visible_window_observation(&settings));
    }

    #[test]
    fn default_rule_uses_all_page_percentages_and_100_is_unlimited() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 75,
            visible_window_allowed_cpu_time_percent: 100,
            background_allowed_cpu_time_percent: 25,
            rules: Vec::new(),
        };
        let rule = rule();

        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, true, false),
            Some(75)
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, true),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, false),
            Some(25)
        );
    }

    #[test]
    fn custom_and_unlimited_modes_override_page_percentages() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 60,
            background_allowed_cpu_time_percent: 25,
            rules: Vec::new(),
        };
        let mut rule = rule();

        rule.focus_mode = ProcessRuleMode::Enabled;
        rule.visible_window_mode = ProcessRuleMode::Disabled;
        rule.focus_allowed_cpu_time_percent = 100;

        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, true, false),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, true),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, false),
            Some(25)
        );
    }

    #[test]
    fn invalid_page_percentages_do_not_reach_the_limiter() {
        let settings = CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 0,
            background_allowed_cpu_time_percent: 101,
            rules: Vec::new(),
        };
        let rule = rule();

        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, true),
            None
        );
        assert_eq!(
            resolved_allowed_cpu_time_percent(&settings, &rule, false, false),
            None
        );
    }

    #[test]
    fn runnable_rule_percentages_are_limited_to_one_through_one_hundred() {
        let mut rule = rule();
        assert!(valid_rule(&rule));
        rule.focus_allowed_cpu_time_percent = 0;
        assert!(!valid_rule(&rule));
        rule.focus_allowed_cpu_time_percent = 1;
        rule.visible_window_allowed_cpu_time_percent = 100;
        assert!(valid_rule(&rule));
        rule.visible_window_allowed_cpu_time_percent = 101;
        assert!(!valid_rule(&rule));
        rule.visible_window_allowed_cpu_time_percent = 50;
        rule.background_allowed_cpu_time_percent = 0;
        assert!(!valid_rule(&rule));
    }

    #[test]
    fn child_target_records_its_verified_ancestor_chain() {
        let process = |id, parent_id| ProcessInfo {
            id,
            creation_time: Some(u64::from(id)),
            parent_id,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: format!("process-{id}.exe"),
            image_path: Some(format!(r"C:\Apps\process-{id}.exe").into()),
        };
        let processes = [process(1, None), process(2, Some(1)), process(3, Some(2))];
        let processes_by_id = processes
            .iter()
            .map(|process| (process.id, process))
            .collect::<BTreeMap<_, _>>();

        assert_eq!(
            verified_ancestor_process_ids(&processes[2], &processes_by_id),
            vec![2, 1]
        );
    }

    #[test]
    fn power_profile_keys_preserve_verbatim_path_spellings() {
        for (left, right, equivalent) in [
            (r"C:\Apps\worker.exe", "C:/Apps/worker.exe", true),
            (
                r"\\server\share\Apps\worker.exe",
                "//server/share/Apps/worker.exe",
                true,
            ),
            (r"\\?\C:\Apps\worker.exe", r"\\?\C:\Apps/worker.exe", false),
            (r"\\?\C:\Apps\worker.exe", "//?/C:/Apps/worker.exe", false),
            (
                r"\\?\UNC\server\share\Apps\worker.exe",
                r"\\?\UNC\server\share\Apps/worker.exe",
                false,
            ),
        ] {
            assert_eq!(
                power_profile_executable_path_key(left) == power_profile_executable_path_key(right),
                equivalent
            );
        }
    }
}
