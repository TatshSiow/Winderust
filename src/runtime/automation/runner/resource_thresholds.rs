use super::*;
use crate::features::watchdog::resource_thresholds::actions::{
    dispatch_order, ActionCycle, ResourceThresholdsRestartOutcome, RestartPlan, TerminationSkip,
    TrimSkip, RESTART_COOLDOWN, TRIM_COOLDOWN,
};

fn restart_once(
    actions: &mut ActionCycle,
    targets: &[ProcessActionTarget],
    cooldowns: &mut Vec<(PathBuf, Instant)>,
    now: Instant,
    blocked_by_app_suspension: impl FnOnce() -> Result<bool, String>,
    restart: impl FnOnce() -> crate::control::process_restart::RestartResult,
) -> Result<ResourceThresholdsRestartOutcome, String> {
    use crate::control::process_restart::RestartOutcome;

    match actions.plan_restart(
        targets,
        cooldowns,
        now,
        &ExecutableObservations,
        blocked_by_app_suspension,
    ) {
        RestartPlan::Resolved(outcome) => outcome,
        RestartPlan::Attempt(attempt) => {
            let outcome = restart();
            let result = outcome.result.map(|result| match result {
                RestartOutcome::Relaunched => ResourceThresholdsRestartOutcome::Applied,
                RestartOutcome::Cancelled => ResourceThresholdsRestartOutcome::Cancelled,
            });
            attempt.complete(result, outcome.termination_handled)
        }
    }
}

impl RuntimeCore {
    pub(in crate::runtime::automation) fn run_resource_thresholds_update(
        &mut self,
        shared: &SharedAutomationState,
        settings: &Settings,
        restore_affinity_before_restart: bool,
        observations: &mut CycleObservations,
    ) -> ResourceThresholdsSnapshot {
        use crate::config::ResourceThresholdsAction;
        use rust_i18n::t;
        let (mut snapshot, mut events) = self.resource_thresholds_manager.update(
            &settings.resource_thresholds,
            &settings.advanced.process_guard,
            settings.general.enabled,
            observations,
        );
        events.sort_by_key(|event| dispatch_order(event.response.action));
        let mut actions = ActionCycle::default();
        let mut notification_error = None;
        for event in events {
            let level = t!(if event.critical {
                "resource_thresholds.critical"
            } else {
                "resource_thresholds.warning"
            });
            let metric = t!(event.metric.label_key());
            let process_id = event.process_id;
            let value = format!("{:.1}", event.value);
            let detail = t!(
                "resource_thresholds.trigger_detail",
                level = level,
                app = &event.name,
                count = event.process_count,
                metric = metric,
                value = value,
                comparison = "≥",
                threshold = event.response.threshold
            )
            .into_owned();
            let Some(current) =
                current_resource_thresholds_settings(shared, settings, None, &event.name)
            else {
                continue;
            };
            let mut action_detail = t!("resource_thresholds.alert").into_owned();
            if event.response.action.mutates_process() {
                let restarting = event.response.action == ResourceThresholdsAction::Restart;
                let result = if event.response.action == ResourceThresholdsAction::TrimMemory {
                    self.trim_resource_thresholds_targets(
                        &current,
                        &event.targets,
                        &actions,
                        observations,
                    )
                } else if restarting {
                    restart_once(
                            &mut actions,
                            &event.targets,
                            &mut self.resource_thresholds_restart_cooldowns,
                            Instant::now(),
                            || {
                                self.app_suspension_controller
                                    .lock()
                                    .map_err(|_| {
                                        "Shared suspension state is unavailable.".to_owned()
                                    })?
                                    .app_suspension_blocks_restart(
                                        &event.targets,
                                        settings.general.allow_cross_session_process_control,
                                        &current.advanced.process_guard,
                                    )
                            },
                            || {
                                crate::control::process_restart::restart_app(
                                    event.targets.clone(),
                                    settings.general.allow_cross_session_process_control,
                                    |parent| {
                                        if restore_affinity_before_restart
                                            && self.cpu_allocation_coordinator.restore_adaptive_affinity_before_restart(
                                                parent,
                                                settings.general.allow_cross_session_process_control,
                                            )?
                                        {
                                            self.action_log.record(
                                                ActionLogFeature::AdaptiveEngine,
                                                Some(parent.id),
                                                &parent.name,
                                                ActionLogResult::Restored,
                                                "Restored the original processor affinity before restarting the app.",
                                            );
                                        }
                                        Ok(())
                                    },
                                    || {
                                        // Commit only after native preflight. Later settings apply to
                                        // future incidents while this exact batch finishes.
                                        let Some(latest) = current_resource_thresholds_settings(shared, settings, None, &event.name) else {
                                            return false;
                                        };
                                        self.keep_running.pause_targets(&event.targets, PauseReason::ResourceThresholds, &latest.advanced.process_guard);
                                        true
                                    },
                                    &current.advanced.process_guard,
                                )
                            },
                        )
                        .map(|outcome| match outcome {
                            ResourceThresholdsRestartOutcome::Applied => (
                                ActionLogResult::Applied,
                                t!("resource_thresholds.restarted", count = event.targets.len()),
                            ),
                            ResourceThresholdsRestartOutcome::Cancelled => (
                                ActionLogResult::Skipped,
                                t!("resource_thresholds.restart_cancelled"),
                            ),
                            ResourceThresholdsRestartOutcome::AlreadyRestarted => (
                                ActionLogResult::Skipped,
                                t!("resource_thresholds.restart_already_restarted"),
                            ),
                            ResourceThresholdsRestartOutcome::CoolingDown => (
                                ActionLogResult::Skipped,
                                t!(
                                    "resource_thresholds.restart_cooldown",
                                    seconds = RESTART_COOLDOWN.as_secs()
                                ),
                            ),
                            ResourceThresholdsRestartOutcome::BlockedByAppSuspension => (
                                ActionLogResult::Skipped,
                                t!("resource_thresholds.restart_app_suspended"),
                            ),
                        })
                } else if let Some(reason) = actions.skipped_termination_reason(&event.targets) {
                    let message = match reason {
                        TerminationSkip::Restarted => t!("resource_thresholds.already_restarted"),
                        TerminationSkip::Handled => {
                            t!("resource_thresholds.termination_already_handled")
                        }
                    };
                    Ok((ActionLogResult::Skipped, message))
                } else {
                    self.keep_running.pause_targets(
                        &event.targets,
                        PauseReason::ResourceThresholds,
                        &current.advanced.process_guard,
                    );
                    let targets = actions.remaining(&event.targets).cloned().collect();
                    let batch = self.process_termination_controller.terminate_batch(
                        targets,
                        settings.general.allow_cross_session_process_control,
                        &current.advanced.process_guard,
                    );
                    for result in &batch.results {
                        if result.outcome == crate::control::process_termination::ProcessTerminationOutcome::Requested {
                            actions.note_termination(result.target.id, result.target.creation_time);
                        }
                    }
                    batch.into_termination_result().map(|count| {
                        (
                            ActionLogResult::Applied,
                            t!("resource_thresholds.termination_requested", count = count),
                        )
                    })
                };
                let outcome = match result {
                    Ok((outcome, message)) => {
                        action_detail = message.into_owned();
                        outcome
                    }
                    Err(error) => {
                        snapshot.last_error = Some(error.clone());
                        action_detail = t!(
                            match event.response.action {
                                ResourceThresholdsAction::TrimMemory =>
                                    "resource_thresholds.trim_failed",
                                ResourceThresholdsAction::Restart =>
                                    "resource_thresholds.restart_failed",
                                _ => "resource_thresholds.termination_failed",
                            },
                            error = error
                        )
                        .to_string();
                        ActionLogResult::Failed
                    }
                };
                self.action_log.record(
                    ActionLogFeature::ResourceThresholds,
                    process_id,
                    &event.name,
                    outcome,
                    format!("{detail}. {action_detail}"),
                );
            }
            if event.notify
                && current_resource_thresholds_settings(
                    shared,
                    settings,
                    Some(event.rule_index),
                    &event.name,
                )
                .is_some()
            {
                let result = tray::show_notification(
                    &format!("Winderust {} · {level}", t!("nav.resource_thresholds")),
                    &t!(
                        "resource_thresholds.notification_body",
                        action = action_detail,
                        detail = detail
                    ),
                    event.critical,
                );
                let (outcome, reason) = match result {
                    Ok(()) => (
                        ActionLogResult::Applied,
                        format!("{detail}. {}", t!("resource_thresholds.notification_sent")),
                    ),
                    Err(error) => {
                        let error = error.localized();
                        notification_error = Some(error.clone());
                        (ActionLogResult::Failed, format!("{detail}. {error}"))
                    }
                };
                self.action_log.record(
                    ActionLogFeature::ResourceThresholds,
                    process_id,
                    &event.name,
                    outcome,
                    reason,
                );
            } else if event.response.action == ResourceThresholdsAction::Alert {
                self.action_log.record(
                    ActionLogFeature::ResourceThresholds,
                    process_id,
                    &event.name,
                    ActionLogResult::Applied,
                    detail,
                );
            }
        }
        snapshot.last_error = snapshot.last_error.or(notification_error);
        snapshot
    }

    fn trim_resource_thresholds_targets(
        &mut self,
        settings: &Settings,
        targets: &[ProcessActionTarget],
        actions: &ActionCycle,
        observations: &mut CycleObservations,
    ) -> Result<(ActionLogResult, std::borrow::Cow<'static, str>), String> {
        let targets = match actions.reserve_trim(
            targets,
            &settings.memory_trim,
            &ExecutableObservations,
            || observations.foreground_process(),
            &mut self.resource_thresholds_trim_cooldowns,
            Instant::now,
        ) {
            Ok(targets) => targets,
            Err(reason) => {
                let message = match reason {
                    TrimSkip::NoTargets => t!("resource_thresholds.trim_no_targets"),
                    TrimSkip::Excluded => t!("resource_thresholds.trim_excluded"),
                    TrimSkip::ForegroundUnknown => t!("memory_trim.manual_foreground_unknown"),
                    TrimSkip::Foreground => t!("resource_thresholds.trim_foreground"),
                    TrimSkip::CoolingDown => t!(
                        "resource_thresholds.trim_cooldown",
                        seconds = TRIM_COOLDOWN.as_secs()
                    ),
                };
                return Ok((ActionLogResult::Skipped, message));
            }
        };
        let mut trimmed = 0;
        let mut failed = 0;
        let mut first_error = None;
        for target in targets {
            match self.memory_trim_controller.trim(
                &ProcessControlTarget::from_action_target(target)
                    .with_process_guard(&settings.advanced.process_guard),
                settings.general.allow_cross_session_process_control,
                0,
            ) {
                Ok(_) => trimmed += 1,
                Err(error) => {
                    failed += 1;
                    first_error.get_or_insert(error);
                }
            }
        }
        if let Some(error) = first_error {
            return Err(format!(
                "{} {error}",
                t!(
                    "memory_trim.manual_failed",
                    trimmed = trimmed,
                    failed = failed
                )
            ));
        }
        Ok((
            ActionLogResult::Applied,
            t!("resource_thresholds.trimmed", count = trimmed),
        ))
    }
}

#[cfg(test)]
mod resource_thresholds_action_tests;
