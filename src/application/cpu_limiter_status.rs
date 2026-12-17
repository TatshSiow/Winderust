use crate::platform::windows::executable_identity::WindowsIdentity;
use std::path::Path;

use rust_i18n::t;

use crate::{
    config::{CpuLimiterRule, CpuLimiterSettings},
    features::cpu_control::cpu_limiter::matching_rule,
    process_values::cpu_limiter::{
        CpuLimiterActivation, CpuLimiterAffinityStatus, CpuLimiterSnapshot,
    },
};

pub(crate) fn rule_status(
    settings: &CpuLimiterSettings,
    rule: &CpuLimiterRule,
    enabled: bool,
    status: Option<&CpuLimiterSnapshot>,
) -> &'static str {
    if !enabled || !rule.enabled {
        return "common.inactive";
    }
    let selector = &rule.selector;
    let Some(status) = status.filter(|_| selector.is_configured()) else {
        return "common.unknown";
    };
    let matches_rule = |path: &String| rule_owns_path(settings, rule, path);
    if status.failed_apps.iter().any(matches_rule) {
        "common.error"
    } else if status.waiting_for_power_source
        || (rule.affinity_limit.is_none() && status.observation_paused)
    {
        "feature_status.paused"
    } else if !status.enabled {
        "common.unknown"
    } else if status.restore_pending_apps.iter().any(matches_rule) {
        "cpu_limiter.restore_pending"
    } else if rule.affinity_limit.is_some() {
        matching_affinity_statuses(settings, rule, status)
            .map(|status| match status {
                CpuLimiterAffinityStatus::RestorationPending => (0, "cpu_limiter.restore_pending"),
                CpuLimiterAffinityStatus::Active(_) => (1, "common.applied"),
                CpuLimiterAffinityStatus::Unavailable => (2, "common.unavailable"),
                CpuLimiterAffinityStatus::Shadowed => (3, "cpu_limiter.affinity_shadowed"),
                CpuLimiterAffinityStatus::CoolingDown => (4, "cpu_limiter.affinity_cooling_down"),
                CpuLimiterAffinityStatus::Qualifying => (5, "cpu_limiter.affinity_qualifying"),
            })
            .min_by_key(|(priority, _)| *priority)
            .map_or("common.waiting", |(_, key)| key)
    } else if matching_active_limits(settings, rule, status)
        .next()
        .is_some()
    {
        "common.applied"
    } else {
        "common.waiting"
    }
}

fn rule_owns_path(settings: &CpuLimiterSettings, rule: &CpuLimiterRule, path: &str) -> bool {
    let path = Path::new(path);
    rule.selector.matches_path(path, &WindowsIdentity)
        && (rule.selector.exact_path().is_some()
            || matching_rule(
                settings,
                path,
                &crate::runtime::observations::ExecutableObservations,
            )
            .is_some_and(|winner| std::ptr::eq(winner, rule)))
}

fn matching_affinity_statuses<'a>(
    settings: &'a CpuLimiterSettings,
    rule: &'a CpuLimiterRule,
    status: &'a CpuLimiterSnapshot,
) -> impl Iterator<Item = CpuLimiterAffinityStatus> + 'a {
    status
        .active_affinity
        .iter()
        .filter_map(move |(path, status)| rule_owns_path(settings, rule, path).then_some(*status))
}

pub(crate) fn active_affinity_label(
    settings: &CpuLimiterSettings,
    rule: &CpuLimiterRule,
    status: &CpuLimiterSnapshot,
) -> Option<String> {
    let mut counts =
        matching_affinity_statuses(settings, rule, status).filter_map(|status| match status {
            CpuLimiterAffinityStatus::Active(count) => Some(count),
            _ => None,
        });
    let count = counts.next()?;
    Some(if counts.all(|other| count == other) {
        count.to_string()
    } else {
        t!("cpu_limiter.active_varies").into_owned()
    })
}

fn matching_active_limits<'a>(
    settings: &'a CpuLimiterSettings,
    rule: &'a CpuLimiterRule,
    status: &'a CpuLimiterSnapshot,
) -> impl Iterator<Item = CpuLimiterActivation> + 'a {
    status
        .active_limits
        .iter()
        .filter_map(move |(path, limit)| rule_owns_path(settings, rule, path).then_some(*limit))
}

pub(crate) fn active_limit_label(
    settings: &CpuLimiterSettings,
    rule: &CpuLimiterRule,
    status: &CpuLimiterSnapshot,
) -> Option<String> {
    use CpuLimiterActivation::{AncestorJob, Job, ThreadFallback};

    let mut limits = matching_active_limits(settings, rule, status);
    let first = limits.next()?;
    let label = if limits.all(|limit| limit == first) {
        match first {
            Job(percent) => t!("cpu_limiter.active_app_group", percent = percent),
            AncestorJob(percent) => t!("cpu_limiter.active_inherited", percent = percent),
            ThreadFallback(percent) => t!("cpu_limiter.active_thread_fallback", percent = percent),
        }
    } else {
        t!("cpu_limiter.active_varies")
    };
    Some(label.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::process_rules::new_cpu_limiter_rule, config::ExecutableSelector};

    #[test]
    fn activity_belongs_to_the_winning_target_rule() {
        let path = r"C:\Apps\worker.exe";
        let settings = CpuLimiterSettings {
            rules: vec![
                new_cpu_limiter_rule(ExecutableSelector::from_name("worker*.exe").unwrap()),
                new_cpu_limiter_rule(path.into()),
            ],
            ..Default::default()
        };
        let snapshot = CpuLimiterSnapshot {
            enabled: true,
            active_limits: vec![(path.to_owned(), CpuLimiterActivation::Job(50))],
            ..Default::default()
        };
        assert_eq!(
            rule_status(&settings, &settings.rules[0], true, Some(&snapshot)),
            "common.waiting"
        );
        assert_eq!(
            rule_status(&settings, &settings.rules[1], true, Some(&snapshot)),
            "common.applied"
        );
    }
}
