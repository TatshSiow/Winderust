use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{ExecutableIdentity, TimerResolutionSettings},
    control::timer_resolution::{
        TimerResolutionController, TimerResolutionInfo, TimerResolutionTransitionStage,
    },
    features::advanced_controls::timer_resolution::{
        normalize_desired_resolution, release_without_bounds, resolution_100ns_to_period_ms,
        select, Decision, Release,
    },
    metric_values::timer_resolution::{format_resolution_ms, TimerResolutionSnapshot},
};

const SYSTEM_TARGET_NAME: &str = "System";

struct AppliedRule {
    process: String,
    requested_period_ms: u32,
}

#[derive(Default)]
pub struct TimerResolutionManager {
    active_rule: Option<AppliedRule>,
    last_release_error: Option<String>,
    last_query_error: Option<String>,
}

impl TimerResolutionManager {
    pub fn update(
        &mut self,
        controller: &mut TimerResolutionController,
        settings: &TimerResolutionSettings,
        guard: &crate::config::ProcessGuardSettings,
        automation_enabled: bool,
        foreground: Option<(&str, &impl ExecutableIdentity)>,
        action_log: &mut ActionLog,
    ) -> TimerResolutionSnapshot {
        let (rule_process_name, requested_100ns) =
            match select(settings, guard, automation_enabled, foreground) {
                Decision::Request(process, requested) => (process, requested),
                Decision::Release(reason) => {
                    return self.release_inactive(controller, action_log, reason)
                }
            };
        let requested_period_ms = resolution_100ns_to_period_ms(requested_100ns);
        let info = match controller.query() {
            Ok(info) => {
                self.last_query_error = None;
                info
            }
            Err(error) => {
                record_query_failure(&mut self.last_query_error, action_log, &error);
                if let Some(reason) = release_without_bounds(
                    self.active_rule
                        .as_ref()
                        .map(|rule| rule.requested_period_ms),
                    requested_period_ms,
                ) {
                    let mut status = self.release_inactive(controller, action_log, reason);
                    status.last_error.get_or_insert(error);
                    return status;
                }
                return TimerResolutionSnapshot {
                    enabled: true,
                    requested_100ns: controller.active_request_100ns(),
                    last_error: Some(error),
                    ..Default::default()
                };
            }
        };

        let desired_100ns =
            normalize_desired_resolution(requested_100ns, info.minimum_100ns, info.maximum_100ns);

        let previous_target = self
            .active_rule
            .as_ref()
            .map_or(SYSTEM_TARGET_NAME, |rule| rule.process.as_str());
        let result = controller.set_request(desired_100ns);
        let released = match &result {
            Ok(transition) => transition.released_100ns,
            Err(error) => error.released_100ns,
        };
        if let Some(previous_100ns) = released {
            self.last_release_error = None;
            action_log.record(
                ActionLogFeature::TimerResolution,
                None,
                previous_target,
                ActionLogResult::Restored,
                rust_i18n::t!(
                    "timer_resolution.log_released_previous",
                    resolution = format_resolution_ms(previous_100ns)
                ),
            );
        }
        match result {
            Ok(transition) => {
                if transition.changed {
                    action_log.record(
                        ActionLogFeature::TimerResolution,
                        None,
                        rule_process_name,
                        ActionLogResult::Applied,
                        rust_i18n::t!(
                            "timer_resolution.log_requested",
                            resolution = format_resolution_ms(transition.active_100ns),
                            app = rule_process_name
                        ),
                    );
                }
                match &mut self.active_rule {
                    Some(rule) if rule.process == rule_process_name => {
                        rule.requested_period_ms = requested_period_ms;
                    }
                    _ => {
                        self.active_rule = Some(AppliedRule {
                            process: rule_process_name.to_owned(),
                            requested_period_ms,
                        });
                    }
                }
            }
            Err(error) => {
                let failure = match error.stage {
                    TimerResolutionTransitionStage::ReleasePrevious
                        if remember_error(&mut self.last_release_error, &error.message) =>
                    {
                        Some((
                            previous_target,
                            rust_i18n::t!(
                                "timer_resolution.log_release_previous_failed",
                                error = error.message
                            )
                            .into_owned(),
                        ))
                    }
                    TimerResolutionTransitionStage::ReleasePrevious => None,
                    TimerResolutionTransitionStage::RequestDesired => {
                        self.active_rule = None;
                        Some((rule_process_name, error.message.clone()))
                    }
                };
                if let Some((target, reason)) = failure {
                    action_log.record(
                        ActionLogFeature::TimerResolution,
                        None,
                        target,
                        ActionLogResult::Failed,
                        reason,
                    );
                }
                return snapshot_from_query(
                    true,
                    error.active_100ns,
                    Some(info),
                    Some(error.message),
                    false,
                );
            }
        }

        snapshot_from_query(
            true,
            controller.active_request_100ns(),
            Some(info),
            None,
            false,
        )
    }

    pub(crate) fn pause_for_power_source(
        &mut self,
        controller: &mut TimerResolutionController,
        action_log: &mut ActionLog,
    ) -> TimerResolutionSnapshot {
        self.release_inactive(controller, action_log, Release::UnknownPower)
    }

    fn release_inactive(
        &mut self,
        controller: &mut TimerResolutionController,
        action_log: &mut ActionLog,
        reason: Release,
    ) -> TimerResolutionSnapshot {
        let enabled = reason.enabled();
        if !enabled {
            self.last_query_error = None;
        }
        let mut last_error = match controller.release() {
            Ok(Some(previous_100ns)) => {
                let reason_key = match reason {
                    Release::AutomationDisabled => "timer_resolution.log_automation_disabled",
                    Release::ControlDisabled => "timer_resolution.log_control_disabled",
                    Release::NoRules => "timer_resolution.log_no_active_rules",
                    Release::NoMatch => "timer_resolution.log_no_match",
                    Release::UnknownForeground => "timer_resolution.log_unknown_foreground",
                    Release::UnknownPower => "timer_resolution.log_unknown_power_source",
                    Release::PeriodChangedWithoutBounds => {
                        "timer_resolution.log_period_changed_without_bounds"
                    }
                };
                let previous_target = self
                    .active_rule
                    .take()
                    .map_or_else(|| SYSTEM_TARGET_NAME.to_owned(), |rule| rule.process);
                self.last_release_error = None;
                action_log.record(
                    ActionLogFeature::TimerResolution,
                    None,
                    previous_target,
                    ActionLogResult::Restored,
                    rust_i18n::t!(
                        "timer_resolution.log_released",
                        resolution = format_resolution_ms(previous_100ns),
                        reason = rust_i18n::t!(reason_key)
                    ),
                );
                None
            }
            Ok(None) => None,
            Err(message) => {
                if remember_error(&mut self.last_release_error, &message) {
                    action_log.record(
                        ActionLogFeature::TimerResolution,
                        None,
                        self.active_rule
                            .as_ref()
                            .map_or(SYSTEM_TARGET_NAME, |rule| rule.process.as_str()),
                        ActionLogResult::Failed,
                        message.clone(),
                    );
                }
                Some(message)
            }
        };

        // Releasing the exact owned request does not depend on current device capabilities.
        let info = if reason.refresh_bounds() {
            match controller.query() {
                Ok(info) => {
                    self.last_query_error = None;
                    Some(info)
                }
                Err(error) if enabled && last_error.is_none() => {
                    record_query_failure(&mut self.last_query_error, action_log, &error);
                    last_error = Some(error);
                    None
                }
                Err(_) => None,
            }
        } else {
            None
        };
        let mut status = snapshot_from_query(
            enabled,
            controller.active_request_100ns(),
            info,
            last_error,
            reason.observation_paused(),
        );
        status.waiting_for_power_source = reason == Release::UnknownPower;
        status
    }
}

fn remember_error(last_error: &mut Option<String>, error: &str) -> bool {
    if last_error.as_deref() == Some(error) {
        return false;
    }
    *last_error = Some(error.to_owned());
    true
}

fn record_query_failure(last_error: &mut Option<String>, action_log: &mut ActionLog, error: &str) {
    if !remember_error(last_error, error) {
        return;
    }
    action_log.record(
        ActionLogFeature::TimerResolution,
        None,
        SYSTEM_TARGET_NAME,
        ActionLogResult::Failed,
        error.to_owned(),
    );
}

fn snapshot_from_query(
    enabled: bool,
    requested_100ns: Option<u32>,
    info: Option<TimerResolutionInfo>,
    last_error: Option<String>,
    observation_paused: bool,
) -> TimerResolutionSnapshot {
    TimerResolutionSnapshot {
        enabled,
        requested_100ns,
        maximum_100ns: info.map(|info| info.maximum_100ns),
        minimum_100ns: info.map(|info| info.minimum_100ns),
        observation_paused,
        waiting_for_power_source: false,
        last_error,
    }
}
