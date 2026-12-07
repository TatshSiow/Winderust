use super::{section, StatusPanel, StatusRow, StatusSection};
use crate::{
    control::power_plan::{AdaptiveProcessorPowerError, PowerPlanOwner, PowerPlanStatus},
    features::power_plan_control::ByCpuLoadMatch,
    power::{PowerPlan, ADAPTIVE_PLAN_NAME},
    rules::DecisionState,
};
use rust_i18n::t;
use std::borrow::Cow;

pub(super) fn status_panel(
    status: &PowerPlanStatus,
    plans: &[PowerPlan],
    automation_enabled: bool,
) -> StatusPanel {
    let current = current_plan_guid(status, plans);
    let mut summary = vec![StatusRow::Detail {
        label: "common.current_power_plan",
        value: current_plan_name(status, plans),
    }];
    if let Some((value, failed)) =
        status_automation_detail(status, plans, current, automation_enabled)
    {
        let label = "power_plan_control.automation";
        summary.push(if failed {
            StatusRow::Error { label, value }
        } else {
            StatusRow::Detail { label, value }
        });
    }
    if let Some(error) = status
        .active_plan_read_error
        .as_deref()
        .map(Cow::Borrowed)
        .or_else(|| {
            status
                .adaptive_processor_power_error
                .as_ref()
                .map(adaptive_error_message)
        })
    {
        summary.push(StatusRow::Detail {
            label: "sidebar_status.current_error",
            value: error.into_owned(),
        });
    }
    let mut sections = vec![StatusSection {
        title: None,
        rows: summary,
    }];
    let matches: Vec<_> = status
        .competing_modes
        .iter()
        .filter_map(|candidate| {
            let mode = plan_mode_label(candidate.state)?;
            let title = indexed_mode_label(mode, candidate.rule_index);
            let plan = plan_name(plans, &candidate.target_guid);
            let detail = if let Some(reason) = cpu_load_match_label(candidate.cpu_load_match) {
                format!("{reason} · {plan}")
            } else {
                plan
            };
            Some(StatusRow::Pair { title, detail })
        })
        .collect();
    if !matches.is_empty() {
        sections.push(section("power_plan_control.other_matches", matches));
    }
    StatusPanel {
        sections,
        ..StatusPanel::default()
    }
}

pub(crate) fn adaptive_error_message(error: &AdaptiveProcessorPowerError) -> Cow<'_, str> {
    match error {
        AdaptiveProcessorPowerError::Operation(detail) => Cow::Borrowed(detail),
        AdaptiveProcessorPowerError::CleanupRetry(detail) => {
            t!(
                "adaptive_processor_power.cleanup_retry_failed",
                detail = detail
            )
        }
    }
}

pub(crate) fn current_plan_guid<'a>(
    status: &'a PowerPlanStatus,
    plans: &'a [PowerPlan],
) -> Option<&'a str> {
    plans
        .iter()
        .find(|plan| plan.active)
        .map(|plan| plan.guid.as_str())
        .or(status.current_guid.as_deref())
}

pub(crate) fn managed_by_adaptive_processor_power(
    status: &PowerPlanStatus,
    plans: &[PowerPlan],
) -> bool {
    status.owner == Some(PowerPlanOwner::AdaptiveProcessorPower)
        && status
            .target_guid
            .as_deref()
            .zip(current_plan_guid(status, plans))
            .is_some_and(|(target, current)| target.eq_ignore_ascii_case(current))
}

pub(crate) fn current_plan_name(status: &PowerPlanStatus, plans: &[PowerPlan]) -> String {
    if managed_by_adaptive_processor_power(status, plans) {
        return ADAPTIVE_PLAN_NAME.to_owned();
    }
    current_plan_guid(status, plans).map_or_else(
        || t!("common.unknown").to_string(),
        |guid| plan_name(plans, guid),
    )
}

pub(crate) fn plan_name(plans: &[PowerPlan], guid: &str) -> String {
    plans
        .iter()
        .find(|plan| plan.guid.eq_ignore_ascii_case(guid))
        .map(|plan| plan.name.clone())
        .unwrap_or_else(|| t!("common.unknown").to_string())
}

pub(crate) fn automation_detail(
    status: &PowerPlanStatus,
    plans: &[PowerPlan],
    current: Option<&str>,
    automation_enabled: bool,
) -> Option<(String, bool)> {
    if !status.restoring_previous
        && (!automation_enabled || status.decision_state == Some(DecisionState::Disabled))
    {
        return Some((
            t!("power_plan_control.automation_disabled").into_owned(),
            false,
        ));
    }
    let failed = status.owner == Some(PowerPlanOwner::OrdinaryAutomation) && status.apply_failed;
    let mut detail = rule_description(status).unwrap_or_default();
    if let Some(target) = status
        .target_guid
        .as_deref()
        .filter(|_| status.owner == Some(PowerPlanOwner::OrdinaryAutomation))
        .filter(|target| failed || !current.is_some_and(|guid| guid.eq_ignore_ascii_case(target)))
    {
        let plan = plan_name(plans, target);
        let key = if failed {
            "power_plan_control.automation_switch_failed"
        } else {
            "power_plan_control.requested_plan"
        };
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(&t!(key, plan = plan));
    }
    (!detail.is_empty()).then_some((detail, failed))
}

pub(crate) fn status_automation_detail(
    status: &PowerPlanStatus,
    plans: &[PowerPlan],
    current: Option<&str>,
    automation_enabled: bool,
) -> Option<(String, bool)> {
    if managed_by_adaptive_processor_power(status, plans) {
        return Some((t!("nav.adaptive_processor_power").to_string(), false));
    }
    let (mut detail, failed) = automation_detail(status, plans, current, automation_enabled)?;
    let cpu_load_match = status.cpu_load_match.filter(|_| automation_enabled);
    if let Some(reason) = cpu_load_match_label(cpu_load_match) {
        detail.push_str(&format!(" · {reason}"));
    }
    Some((detail, failed))
}

fn cpu_load_match_label(cpu_load_match: Option<ByCpuLoadMatch>) -> Option<String> {
    let key = match cpu_load_match? {
        ByCpuLoadMatch::Condition => return None,
        ByCpuLoadMatch::MinimumHold => "by_cpu_load.minimum_hold",
        ByCpuLoadMatch::ReleaseThreshold => "by_cpu_load.within_release_thresholds",
        ByCpuLoadMatch::Else => "by_cpu_load.else_plan",
    };
    Some(t!(key).to_string())
}

fn rule_description(status: &PowerPlanStatus) -> Option<String> {
    if status.restoring_previous {
        return Some(t!("power_plan_control.previous_plan_restoration").to_string());
    }
    let ordinary = status.owner == Some(PowerPlanOwner::OrdinaryAutomation);
    let mode = status.decision_state.and_then(|state| match state {
        DecisionState::ByActivityIdle | DecisionState::ByActivityActive if !ordinary => None,
        _ => plan_mode_label(state),
    });
    if let Some(mode) = mode {
        return Some(indexed_mode_label(
            mode,
            status.rule_index.filter(|_| ordinary),
        ));
    }
    let key = match status.decision_state {
        Some(DecisionState::PausedWhilePluggedIn) => "power_plan_control.paused_on_ac",
        Some(DecisionState::WaitingForObservation) => "power_plan_control.waiting_for_observation",
        _ => return None,
    };
    Some(t!(key).to_string())
}

fn plan_mode_label(state: DecisionState) -> Option<String> {
    let key = match state {
        DecisionState::ByFocus => "nav.by_focus",
        DecisionState::ByRunningApp => "nav.by_running_app",
        DecisionState::ByCpuLoad => "nav.by_cpu_load",
        DecisionState::ByTime => "nav.by_time",
        DecisionState::ByActivityIdle | DecisionState::ByActivityActive => {
            let selection = if state == DecisionState::ByActivityIdle {
                t!("by_activity.idle_plan")
            } else {
                t!("by_activity.active_plan")
            };
            return Some(format!("{} · {selection}", t!("nav.by_activity")));
        }
        _ => return None,
    };
    Some(t!(key).to_string())
}

fn indexed_mode_label(mode: String, rule_index: Option<usize>) -> String {
    match rule_index {
        Some(index) => format!("{mode} · {}", t!("common.rule", number = index + 1)),
        None => mode,
    }
}

pub(crate) fn power_plan_label(plan: &PowerPlan) -> String {
    if plan.active {
        rust_i18n::t!("common.active_plan_name", name = plan.name.as_str()).to_string()
    } else {
        plan.name.clone()
    }
}

pub(crate) fn runtime_rule_index_in_draft<T: Eq>(
    runtime_rules: Option<&[T]>,
    draft_rules: &[T],
    runtime_index: Option<usize>,
) -> Option<usize> {
    let runtime_rules = runtime_rules?;
    let index = runtime_index?;
    let selected_rule = runtime_rules.get(index)?;
    if runtime_rules == draft_rules {
        return Some(index);
    }
    // An edited list cannot identify which identical saved rule moved.
    if runtime_rules
        .iter()
        .filter(|rule| *rule == selected_rule)
        .nth(1)
        .is_some()
    {
        return None;
    }
    let mut matching = draft_rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| *rule == selected_rule);
    let (index, _) = matching.next()?;
    matching.next().is_none().then_some(index)
}

pub(crate) fn power_rule_status(
    enabled: bool,
    configured: bool,
    selected: bool,
    state: DecisionState,
    plans: [Option<&str>; 2],
    status: &PowerPlanStatus,
) -> &'static str {
    if !enabled {
        "common.inactive"
    } else if !configured || !plans.iter().flatten().any(|guid| !guid.trim().is_empty()) {
        "common.unknown"
    } else if selected
        && status.owner == Some(PowerPlanOwner::OrdinaryAutomation)
        && status.decision_state == Some(state)
        && (status.apply_failed || status.active_plan_read_error.is_some())
        && plans.iter().flatten().any(|guid| {
            status
                .target_guid
                .as_deref()
                .is_some_and(|target| target.eq_ignore_ascii_case(guid))
        })
    {
        "common.error"
    } else if selected
        && status.owner == Some(PowerPlanOwner::OrdinaryAutomation)
        && status.decision_state == Some(state)
        && plans.iter().flatten().any(|guid| {
            status
                .target_guid
                .as_deref()
                .is_some_and(|target| target.eq_ignore_ascii_case(guid))
                && status
                    .current_guid
                    .as_deref()
                    .is_some_and(|current| current.eq_ignore_ascii_case(guid))
        })
    {
        "common.applied"
    } else if status.current_guid.is_none() {
        "common.unknown"
    } else {
        "common.waiting"
    }
}
