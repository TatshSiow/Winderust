use crate::{
    application::diagnostics,
    backend::power_source,
    config::PowerSourceProfile,
    platform::windows::power_plan_catalog,
    power::{
        decision::{
            AdaptiveProcessorPowerError, DecisionState, ManualPowerPlanError, PowerPlanOwner,
            PowerPlanStatus,
        },
        plan::ADAPTIVE_PLAN_NAME,
        PowerPlan,
    },
    runtime::automation::{RuntimeCommandError, RuntimeHandle},
};
use rust_i18n::t;
use std::{
    borrow::Cow,
    sync::mpsc::{Receiver, TryRecvError},
};

/// The current plan may be managed. Only user plans can be assigned to rules.
pub(crate) enum PlanQuery {
    All,
    RuleChoices,
}

impl PlanQuery {
    pub(crate) fn read(self) -> Result<Vec<PowerPlan>, String> {
        let mut plans = power_plan_catalog::list_plans()?;
        if matches!(self, Self::RuleChoices) {
            plans.retain(|plan| !plan.managed_adaptive);
        }
        Ok(plans)
    }
}

pub(crate) struct ManualSwitch<'a>(&'a RuntimeHandle);

impl<'a> ManualSwitch<'a> {
    pub(crate) fn new(runtime: &'a RuntimeHandle) -> Self {
        Self(runtime)
    }

    pub(crate) fn request(self, guid: String) -> Result<PendingSwitch, String> {
        self.0
            .request_power_plan_switch(guid)
            .map(PendingSwitch)
            .map_err(switch_error)
    }
}

/// The editor checks for completion on its existing frames without waiting.
pub(crate) struct PendingSwitch(Receiver<Result<(), RuntimeCommandError>>);

impl PendingSwitch {
    pub(crate) fn try_result(&self) -> Option<Result<(), String>> {
        match self.0.try_recv() {
            Ok(result) => Some(result.map_err(switch_error)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(switch_error(RuntimeCommandError::WorkerExited)))
            }
        }
    }
}

fn switch_error(error: RuntimeCommandError) -> String {
    let key = match error {
        RuntimeCommandError::PowerPlanUnavailable => "common.selected_plan_unavailable",
        RuntimeCommandError::PowerPlan(ManualPowerPlanError::ManagedByAdaptive) => {
            "power_plan_control.switch_managed_active"
        }
        RuntimeCommandError::PowerPlan(ManualPowerPlanError::ManagedTarget) => {
            "power_plan_control.switch_managed_target"
        }
        RuntimeCommandError::PowerPlan(ManualPowerPlanError::ActiveRecoveryPending(detail)) => {
            diagnostics::error("power.manual_switch.recovery_pending", &detail);
            "power_plan_control.switch_active_recovery_pending"
        }
        RuntimeCommandError::RuntimeStopped | RuntimeCommandError::WorkerExited => {
            "power_plan_control.switch_runtime_unavailable"
        }
        RuntimeCommandError::QueueFull => "power_plan_control.switch_busy",
        RuntimeCommandError::InvalidRequest(detail)
        | RuntimeCommandError::CommandFailed(detail)
        | RuntimeCommandError::PowerPlan(ManualPowerPlanError::SwitchFailed(detail)) => {
            diagnostics::error("power.manual_switch.failed", &detail);
            "power_plan_control.switch_failed"
        }
    };
    t!(key).into_owned()
}

#[derive(Clone, Copy, Default)]
pub(crate) struct PowerProfileStatus {
    pub(crate) plugged_in: Option<bool>,
    pub(crate) no_system_battery: bool,
}

impl PowerProfileStatus {
    /// Control decisions use the raw AC evidence, even on a battery-less host.
    pub(crate) fn current_source() -> Option<PowerSourceProfile> {
        power_source::is_plugged_in().map(|on_ac| {
            if on_ac {
                PowerSourceProfile::PluggedIn
            } else {
                PowerSourceProfile::OnBattery
            }
        })
    }

    pub(crate) fn read() -> Self {
        let status = power_source::read();
        Self {
            plugged_in: status
                .plugged_in
                .filter(|&on_ac| on_ac || !status.no_system_battery),
            no_system_battery: status.no_system_battery,
        }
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

#[test]
fn manual_switch_reply_distinguishes_pending_success_and_worker_exit() {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let pending = PendingSwitch(receive);
    assert_eq!(pending.try_result(), None);
    send.send(Ok(())).unwrap();
    assert_eq!(pending.try_result(), Some(Ok(())));
    drop(send);
    assert_eq!(
        pending.try_result(),
        Some(Err(
            t!("power_plan_control.switch_runtime_unavailable").into_owned()
        ))
    );
}

#[test]
fn manual_switch_preserves_specific_failure_messages() {
    use ManualPowerPlanError::{
        ActiveRecoveryPending, ManagedByAdaptive, ManagedTarget, SwitchFailed,
    };
    for (error, label) in [
        (
            RuntimeCommandError::PowerPlanUnavailable,
            "common.selected_plan_unavailable",
        ),
        (
            ManagedByAdaptive.into(),
            "power_plan_control.switch_managed_active",
        ),
        (
            ManagedTarget.into(),
            "power_plan_control.switch_managed_target",
        ),
        (
            ActiveRecoveryPending("journal".into()).into(),
            "power_plan_control.switch_active_recovery_pending",
        ),
        (
            RuntimeCommandError::QueueFull,
            "power_plan_control.switch_busy",
        ),
        (
            SwitchFailed("switch".into()).into(),
            "power_plan_control.switch_failed",
        ),
    ] {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        send.send(Err(error)).unwrap();
        assert_eq!(
            PendingSwitch(receive).try_result(),
            Some(Err(t!(label).into_owned()))
        );
    }
}
