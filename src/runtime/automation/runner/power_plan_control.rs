//! Power Plan Control gathers observations once and routes the decision through
//! the shared controller. Rule precedence lives in the decision engine.
use super::*;
use crate::runtime::observations::ExecutableObservations;
use crate::{
    control::power_plan::PowerPlanOwner,
    features::power_plan_control::current_by_time_decision,
    rules::{
        decide,
        decision_engine::{matching_by_focus_rules, ordinary_power_plan_stop},
        ByRunningAppDecision, DecisionInput, DecisionState,
    },
};

struct PlanObservations {
    input: DecisionInput,
    focus_process_name: Option<String>,
}

impl RuntimeCore {
    pub(in crate::runtime::automation) fn run_check(
        &mut self,
        configured_settings: &Arc<Settings>,
        plugged_in: Option<bool>,
        wall_time: Option<&ByTimeClock>,
        activity_state: ActivityState,
        observations: &mut CycleObservations,
    ) -> Result<(), ActivePlanCheckError> {
        if self.power_plan_controller.adaptive_active() {
            self.power_plan_rule_context = None;
            self.by_cpu_load_scheduler.reset();
            return Ok(());
        }

        let active_plan = self
            .power_plan_controller
            .refresh_active_plan_for_status(Instant::now(), false);
        if ordinary_power_plan_waits_for_source(configured_settings, plugged_in) {
            return active_plan;
        }

        if let Err(error) = active_plan {
            self.report_active_plan_read_failure(
                configured_settings,
                plugged_in,
                wall_time,
                activity_state,
                observations,
                &error,
            );
            return Err(error);
        }

        let settings = active_power_source_settings(configured_settings, plugged_in);
        let observed = self.observe_power_plan_rules(
            settings,
            plugged_in,
            wall_time,
            activity_state,
            observations,
        );
        let primary_cpu_load_rule_index = observed
            .input
            .by_cpu_load
            .as_ref()
            .filter(|decision| !decision.is_else())
            .map(|decision| decision.rule_index);
        let decision = decide(settings, observed.input);
        if wall_time.is_none()
            && by_time_rules_required(settings)
            && decision.power_plan_guid.is_none()
            && !matches!(
                decision.state,
                DecisionState::Disabled | DecisionState::PausedWhilePluggedIn
            )
        {
            // Higher-priority matches still apply. Retain plan ownership until By Time can be observed.
            return Ok(());
        }
        self.power_plan_rule_context =
            decision
                .power_plan_guid
                .as_ref()
                .map(|_| PowerPlanRuleContext {
                    settings: Arc::clone(configured_settings),
                    source: active_power_source(plugged_in),
                });
        let result = self
            .power_plan_controller
            .reconcile_ordinary(decision, Instant::now());
        self.report_power_plan_result(
            result,
            primary_cpu_load_rule_index,
            observed.focus_process_name,
        )
    }

    pub(in crate::runtime::automation) fn power_plan_needs_foreground(
        &self,
        settings: &Settings,
    ) -> bool {
        foreground_lookup_required(settings) || self.power_plan_controller.has_focus_plan()
    }

    fn observe_power_plan_rules(
        &mut self,
        settings: &Settings,
        plugged_in: Option<bool>,
        wall_time: Option<&ByTimeClock>,
        activity_state: ActivityState,
        observations: &mut CycleObservations,
    ) -> PlanObservations {
        let by_time_decision =
            wall_time.and_then(|clock| current_by_time_decision(&settings.by_time, clock.local()));
        self.by_cpu_load_scheduler
            .observe_active_plan(self.power_plan_controller.current_guid());

        let cpu_sample = if by_cpu_load_sample_required(settings, plugged_in) {
            self.refresh_cpu_usage();
            self.cpu_usage
                .percent
                .zip(self.cpu_usage_sampled_at)
                .filter(|(usage, _)| usage.is_finite() && (0.0..=100.0).contains(usage))
        } else {
            None
        };
        let observe_foreground = ordinary_power_plan_stop(settings, plugged_in).is_none()
            && self.power_plan_needs_foreground(settings);
        let foreground_process_id = observe_foreground
            .then(|| observations.foreground_process_id())
            .flatten();
        let (foreground_executable_path, focus_process_name) = observe_foreground
            .then(|| observations.noncritical_foreground_process())
            .flatten()
            .map(|process| (process.executable_path, process.name))
            .unzip();
        let by_cpu_load_decision = self.by_cpu_load_scheduler.current_decision_for_sample_at(
            &settings.by_cpu_load,
            cpu_sample,
            Instant::now(),
        );
        let by_running_app = self.by_running_app_manager.active_decision().map(
            |(rule_index, rule_name, process_name, power_plan_guid)| ByRunningAppDecision {
                rule_index,
                rule_name,
                process_name,
                power_plan_guid,
            },
        );
        let decision_input = DecisionInput {
            activity_state,
            foreground_executable_path,
            foreground_process_id,
            by_running_app_known: self.by_running_app_manager.observation_known(),
            cpu_load_known: cpu_sample.is_some(),
            plugged_in,
            by_running_app,
            by_time: by_time_decision,
            by_cpu_load: by_cpu_load_decision,
        };
        PlanObservations {
            input: decision_input,
            focus_process_name,
        }
    }

    fn report_active_plan_read_failure(
        &mut self,
        configured_settings: &Arc<Settings>,
        plugged_in: Option<bool>,
        wall_time: Option<&ByTimeClock>,
        activity_state: ActivityState,
        observations: &CycleObservations,
        error: &ActivePlanCheckError,
    ) {
        let settings = active_power_source_settings(configured_settings, plugged_in);
        let by_time_unavailable = wall_time.is_none() && by_time_rules_required(settings);
        let by_time_decision =
            wall_time.and_then(|clock| current_by_time_decision(&settings.by_time, clock.local()));
        self.by_cpu_load_scheduler.reset();
        let status = self.power_plan_controller.status();
        let activity_conflicts_with_choice = matches!(
            (status.decision_state, activity_state),
            (Some(DecisionState::ByActivityIdle), ActivityState::Active)
                | (Some(DecisionState::ByActivityActive), ActivityState::Idle)
        );
        let schedule_conflicts_with_choice = status.decision_state == Some(DecisionState::ByTime)
            && !by_time_unavailable
            && !by_time_decision.as_ref().is_some_and(|decision| {
                status.rule_index == Some(decision.rule_index)
                    && status.target_guid.as_deref().is_some_and(|target| {
                        target.eq_ignore_ascii_case(&decision.power_plan_guid)
                    })
            });
        if self
            .power_plan_rule_context
            .as_ref()
            .is_some_and(|context| {
                let focus_conflicts_with_choice = status.decision_state
                    == Some(DecisionState::ByFocus)
                    && observations
                        .cached_foreground_executable_path()
                        .is_some_and(|path| {
                            !settings.by_focus.enabled
                                || !matching_by_focus_rules(
                                    &settings.by_focus,
                                    &settings.advanced.process_guard,
                                    path,
                                )
                                .next()
                                .is_some_and(|(index, _, plan)| {
                                    status.rule_index == Some(index)
                                        && status
                                            .target_guid
                                            .as_deref()
                                            .is_some_and(|target| target.eq_ignore_ascii_case(plan))
                                })
                        });
                activity_conflicts_with_choice
                    || focus_conflicts_with_choice
                    || schedule_conflicts_with_choice
                    || (status.decision_state == Some(DecisionState::ByRunningApp)
                        && status.rule_index.is_some_and(|index| {
                            self.by_running_app_manager.rules_out_selection(index)
                        }))
                    || (!Arc::ptr_eq(&context.settings, configured_settings)
                        && !ordinary_power_plan_choice_matches(
                            &status,
                            active_power_source_settings(&context.settings, plugged_in),
                            settings,
                        ))
            })
        {
            self.power_plan_rule_context = None;
        }
        if let Some(feature) = status
            .decision_state
            .and_then(power_plan_action_log_feature)
        {
            self.action_log.record(
                feature,
                None,
                String::new(),
                ActionLogResult::Failed,
                format!("Refreshing the active power plan failed: {error}"),
            );
        }
    }

    fn report_power_plan_result(
        &mut self,
        result: Result<bool, String>,
        primary_cpu_load_rule_index: Option<usize>,
        focus_process_name: Option<String>,
    ) -> Result<(), ActivePlanCheckError> {
        match &result {
            Ok(applied) => {
                // Even an unchanged plan can confirm or end a By CPU Load hold.
                let selected = primary_cpu_load_rule_index.filter(|&index| {
                    self.power_plan_controller.cpu_load_rule_index() == Some(index)
                });
                self.by_cpu_load_scheduler.confirm_applied_rule(
                    selected,
                    self.power_plan_controller.current_guid(),
                    Instant::now(),
                );
                if !applied {
                    return Ok(());
                }
            }
            Err(_) => self
                .by_cpu_load_scheduler
                .confirm_applied_rule(None, None, Instant::now()),
        }

        // Only a switch or an error needs an owned snapshot for the Action Log.
        let status = self.power_plan_controller.status();
        if let Some(feature) = status
            .decision_state
            .and_then(power_plan_action_log_feature)
        {
            let process_name = match (status.decision_state, status.rule_index) {
                (Some(DecisionState::ByFocus), Some(_)) => focus_process_name,
                (Some(DecisionState::ByRunningApp), Some(_)) => self
                    .by_running_app_manager
                    .active_process_name()
                    .map(str::to_owned),
                _ => None,
            }
            .unwrap_or_default();
            let reason = status.reason.unwrap_or_default();
            let (outcome, message) = match &result {
                Ok(_) => {
                    let target_guid = status.target_guid.unwrap_or_default();
                    (
                        ActionLogResult::Applied,
                        format!("{reason} Applied power plan {target_guid}."),
                    )
                }
                Err(error) => (
                    ActionLogResult::Failed,
                    format!("{reason} Power plan switch failed: {error}"),
                ),
            };
            self.action_log
                .record(feature, None, process_name, outcome, message);
        }
        result.map(|_| ()).map_err(ActivePlanCheckError::Operation)
    }

    pub(in crate::runtime::automation) fn has_temporary_power_plan(&self) -> bool {
        self.power_plan_controller.has_temporary_plan()
    }

    pub(in crate::runtime::automation) fn paused_cpu_load_readback_delay(
        &self,
        settings: &Settings,
        plugged_in: Option<bool>,
        now: Instant,
    ) -> Option<Duration> {
        if matches!(
            ordinary_power_plan_stop(settings, plugged_in),
            Some((DecisionState::PausedWhilePluggedIn, _))
        ) {
            self.power_plan_controller
                .idle_active_plan_refresh_delay(now)
        } else {
            None
        }
    }

    pub(in crate::runtime::automation) fn temporary_power_plan_retry_delay(
        &self,
    ) -> Option<Duration> {
        self.power_plan_controller.temporary_release_retry_delay()
    }

    pub(super) fn switch_power_plan(
        &mut self,
        settings: &Settings,
        guid: &str,
    ) -> Result<(), RuntimeCommandError> {
        let plans =
            crate::power::powercfg::list_plans().map_err(RuntimeCommandError::CommandFailed)?;
        let Some(plan) = plans
            .into_iter()
            .find(|plan| plan.guid.eq_ignore_ascii_case(guid))
        else {
            return Err(RuntimeCommandError::PowerPlanUnavailable);
        };
        if plan.managed_adaptive {
            return Err(ManualPowerPlanError::ManagedTarget.into());
        }
        let now = Instant::now();
        // Finish Adaptive Processor Power cleanup when the current policy allows it.
        let adaptive_active = settings.general.enabled && adaptive_power_plan_required(settings);
        if !(adaptive_active || self.adaptive_power_plan_waiting_for_source())
            && self.power_plan_controller.has_pending_cleanup()
        {
            self.power_plan_controller
                .release_adaptive(now)
                .map_err(ManualPowerPlanError::SwitchFailed)?;
        }
        let result = self.power_plan_controller.switch_manual(&plan.guid, now);
        if matches!(
            result,
            Ok(true) | Err(ManualPowerPlanError::ActiveRecoveryPending(_))
        ) {
            self.by_cpu_load_scheduler
                .observe_active_plan(Some(&plan.guid));
        }
        result.map(|_| ()).map_err(Into::into)
    }

    pub(in crate::runtime::automation) fn refresh_active_plan(
        &mut self,
        force: bool,
    ) -> Result<(), ActivePlanCheckError> {
        self.power_plan_controller
            .refresh_active_plan_for_status(Instant::now(), force)
    }

    pub(in crate::runtime::automation) fn power_plan_status(
        &mut self,
    ) -> (PowerPlanStatus, Option<&PowerPlanRuleContext>) {
        let adaptive_waits_for_source = self.adaptive_power_plan_waiting_for_source();
        // Cleanup can complete between Adaptive Processor Power updates.
        if self.adaptive_processor_power_error.is_some()
            && !self.power_plan_controller.has_pending_cleanup()
            && (adaptive_waits_for_source
                || self.last_settings.as_ref().is_some_and(|observed| {
                    let settings = observed.effective();
                    !feature_refresh_required(settings, adaptive_power_plan_required(settings))
                }))
        {
            self.adaptive_processor_power_error = None;
        }
        let mut status = self.power_plan_controller.status();
        status.adaptive_processor_power_error = self.adaptive_processor_power_error.clone();
        status.adaptive_processor_power_waiting_for_source = adaptive_waits_for_source;
        let stop_state = self.last_settings.as_ref().and_then(|settings| {
            ordinary_power_plan_stop(settings.effective(), settings.plugged_in)
                .map(|(state, _)| state)
        });
        let waits_for_source = self.last_settings.as_ref().is_some_and(|settings| {
            ordinary_power_plan_waits_for_source(&settings.configured, settings.plugged_in)
        });
        if status.owner == Some(PowerPlanOwner::AdaptiveProcessorPower)
            || (!waits_for_source
                && (status.owner != Some(PowerPlanOwner::OrdinaryAutomation)
                    || (status.restoring_previous
                        && (stop_state.is_none() || self.has_temporary_power_plan()))))
        {
            self.power_plan_rule_context = None;
            return (status, None);
        }
        if waits_for_source {
            self.power_plan_rule_context = None;
        }
        let context = self.power_plan_rule_context.as_ref();
        if let Some(decision_state) = waits_for_source
            .then_some(DecisionState::WaitingForObservation)
            .or(stop_state)
            .or_else(|| {
                context
                    .is_none()
                    .then_some(DecisionState::WaitingForObservation)
            })
        {
            // This is a display projection. The controller still owns any pending restoration.
            return (
                PowerPlanStatus {
                    active_plan_read_error: status.active_plan_read_error,
                    adaptive_processor_power_error: status.adaptive_processor_power_error,
                    adaptive_processor_power_waiting_for_source: adaptive_waits_for_source,
                    current_guid: status.current_guid,
                    decision_state: Some(decision_state),
                    ..Default::default()
                },
                None,
            );
        }
        let rule_context = context.filter(|_| status.rule_index.is_some());
        (status, rule_context)
    }

    pub(in crate::runtime::automation) fn clear_ordinary_power_plan_decision(&mut self) {
        self.power_plan_controller.clear_ordinary_decision();
    }
}

pub(super) fn ordinary_power_plan_choice_matches(
    status: &PowerPlanStatus,
    previous: &Settings,
    current: &Settings,
) -> bool {
    let previous_activity = &previous.by_activity;
    let activity = &current.by_activity;
    let same_target = match status.decision_state {
        Some(DecisionState::ByActivityIdle) => {
            activity.power_plans.power_save_guid == previous_activity.power_plans.power_save_guid
        }
        Some(DecisionState::ByActivityActive) => {
            activity.switch_to_performance_on_resume
                && activity.power_plans.performance_guid
                    == previous_activity.power_plans.performance_guid
        }
        _ => return indexed_power_plan_rule_matches(status, previous, current),
    };
    same_target
        && activity.enabled
        && activity.idle_timeout_seconds == previous_activity.idle_timeout_seconds
        && activity.input_detection == previous_activity.input_detection
}

pub(super) fn indexed_power_plan_rule_matches(
    status: &PowerPlanStatus,
    previous: &Settings,
    current: &Settings,
) -> bool {
    let Some(index) = status.rule_index else {
        return false;
    };
    macro_rules! same_rule {
        ($feature:ident) => {
            current.$feature.enabled
                && current
                    .$feature
                    .rules
                    .get(index)
                    .is_some_and(|rule| previous.$feature.rules.get(index) == Some(rule))
        };
    }
    match status.decision_state {
        Some(DecisionState::ByFocus) => {
            same_rule!(by_focus)
                && !current.advanced.process_guard.changed_for_selector(
                    &previous.advanced.process_guard,
                    &current.by_focus.rules[index].selector,
                    &ExecutableObservations,
                )
        }
        Some(DecisionState::ByRunningApp) => {
            same_rule!(by_running_app)
                && !current.advanced.process_guard.changed_for_selector(
                    &previous.advanced.process_guard,
                    &current.by_running_app.rules[index].selector,
                    &ExecutableObservations,
                )
        }
        Some(DecisionState::ByCpuLoad) => same_rule!(by_cpu_load),
        Some(DecisionState::ByTime) => same_rule!(by_time),
        _ => false,
    }
}

pub(in crate::runtime::automation) fn power_plan_action_log_feature(
    state: DecisionState,
) -> Option<ActionLogFeature> {
    match state {
        DecisionState::ByFocus => Some(ActionLogFeature::ByFocus),
        DecisionState::ByRunningApp => Some(ActionLogFeature::ByRunningApp),
        DecisionState::ByTime => Some(ActionLogFeature::ByTime),
        DecisionState::ByCpuLoad => Some(ActionLogFeature::ByCpuLoad),
        DecisionState::ByActivityIdle | DecisionState::ByActivityActive => {
            Some(ActionLogFeature::ByActivity)
        }
        DecisionState::Disabled
        | DecisionState::PausedWhilePluggedIn
        | DecisionState::WaitingForObservation
        | DecisionState::NoPowerPlanSelected => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ByCpuLoadRule, ByFocusRule, ExecutableSelector};

    #[test]
    fn ac_pause_skips_cpu_and_foreground_reads_even_with_configured_rules() {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.general.pause_power_plan_switching_while_plugged_in = true;
        settings.by_focus.enabled = true;
        settings.by_focus.rules = vec![ByFocusRule {
            enabled: true,
            name: "Editor".into(),
            selector: ExecutableSelector::ExactPath {
                executable_path: r"C:\Apps\editor.exe".into(),
            },
            power_plan_guid: Some("focus".into()),
        }];
        settings.by_cpu_load.enabled = true;
        settings.by_cpu_load.rules = vec![ByCpuLoadRule {
            enabled: true,
            power_plan_guid: Some("load".into()),
            ..Default::default()
        }];
        assert!(foreground_lookup_required(&settings));
        assert!(by_cpu_load_sample_required(&settings, Some(false)));
        let mut runner = RuntimeCore::default();
        runner.shutdown_started = true;
        let mut observations = CycleObservations::default()
            .with_foreground_source(|| panic!("paused rules must not request focus"));
        let observed = runner.observe_power_plan_rules(
            &settings,
            Some(true),
            None,
            ActivityState::Active,
            &mut observations,
        );
        assert!(observed.input.foreground_process_id.is_none());
        assert!(observed.input.foreground_executable_path.is_none());
        assert!(!observed.input.cpu_load_known);
        assert!(runner.cpu_usage_sampled_at.is_none());
    }
}
