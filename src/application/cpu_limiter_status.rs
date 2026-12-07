use rust_i18n::t;

use crate::{
    config::CpuLimiterRule,
    control::cpu_limiter::CpuLimiterActivation,
    features::cpu_control::cpu_limiter::{CpuLimiterAffinityStatus, CpuLimiterSnapshot},
};

pub(super) fn observations_paused(status: &CpuLimiterSnapshot) -> bool {
    status.waiting_for_power_source
        || (status.observation_paused && status.active_affinity.is_empty())
}

pub(crate) fn rule_status(
    rule: &CpuLimiterRule,
    enabled: bool,
    status: Option<&CpuLimiterSnapshot>,
) -> &'static str {
    if !enabled || !rule.enabled {
        return "common.inactive";
    }
    let rule_path = rule.executable_path.trim_start();
    let Some(status) = status.filter(|_| !rule_path.is_empty()) else {
        return "common.unknown";
    };
    let matches_rule = |path: &String| matches_rule_path(rule_path, path);
    if status.failed_apps.iter().any(matches_rule) {
        "common.error"
    } else if status.waiting_for_power_source
        || (rule.affinity_limit.is_none() && status.observation_paused)
    {
        "sidebar_status.paused"
    } else if !status.enabled {
        "common.unknown"
    } else if status.restore_pending_apps.iter().any(matches_rule) {
        "cpu_limiter.restore_pending"
    } else if rule.affinity_limit.is_some() {
        matching_affinity_statuses(rule_path, status)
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
    } else if matching_active_limits(rule_path, status).next().is_some() {
        "common.applied"
    } else {
        "common.waiting"
    }
}

fn matches_rule_path(rule_path: &str, actual_path: &str) -> bool {
    crate::foreground::same_executable_path(
        std::path::Path::new(rule_path),
        std::path::Path::new(actual_path),
    )
}

fn matching_affinity_statuses<'a>(
    rule_path: &'a str,
    status: &'a CpuLimiterSnapshot,
) -> impl Iterator<Item = CpuLimiterAffinityStatus> + 'a {
    status
        .active_affinity
        .iter()
        .filter_map(move |(path, status)| matches_rule_path(rule_path, path).then_some(*status))
}

pub(crate) fn active_affinity_label(
    rule_path: &str,
    status: &CpuLimiterSnapshot,
) -> Option<String> {
    let mut counts =
        matching_affinity_statuses(rule_path, status).filter_map(|status| match status {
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
    rule_path: &'a str,
    status: &'a CpuLimiterSnapshot,
) -> impl Iterator<Item = CpuLimiterActivation> + 'a {
    status
        .active_limits
        .iter()
        .filter_map(move |(path, limit)| matches_rule_path(rule_path, path).then_some(*limit))
}

pub(crate) fn active_limit_label(rule_path: &str, status: &CpuLimiterSnapshot) -> Option<String> {
    use CpuLimiterActivation::{AncestorJob, Job, ThreadFallback};

    let mut limits = matching_active_limits(rule_path, status);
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
