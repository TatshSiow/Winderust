use super::*;
use crate::features::watchdog::memory_trim::eligible_executable;
use crate::runtime::observations::ExecutableObservations;
use std::collections::btree_map::Entry;

const RESOURCE_THRESHOLDS_RESTART_COOLDOWN: Duration = Duration::from_secs(60);
const RESOURCE_THRESHOLDS_TRIM_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceThresholdsRestartOutcome {
    Applied,
    Cancelled,
    AlreadyRestarted,
    CoolingDown,
    BlockedByAppSuspension,
}

#[derive(Default)]
struct ResourceThresholdsActionCycle {
    termination_handled: BTreeSet<(u32, u64)>,
    restarts: std::collections::BTreeMap<
        Vec<(u32, u64)>,
        Result<ResourceThresholdsRestartOutcome, String>,
    >,
}

impl ResourceThresholdsActionCycle {
    fn skipped_termination_reason(
        &self,
        targets: &[crate::foreground::ProcessActionTarget],
    ) -> Option<&'static str> {
        if targets.is_empty()
            || targets.iter().any(|target| {
                !self
                    .termination_handled
                    .contains(&(target.id, target.creation_time))
            })
        {
            return None;
        }
        let mut key: Vec<_> = targets
            .iter()
            .map(|target| (target.id, target.creation_time))
            .collect();
        key.sort_unstable();
        Some(match self.restarts.get(&key) {
            Some(Ok(ResourceThresholdsRestartOutcome::Applied)) => {
                "resource_thresholds.already_restarted"
            }
            _ => "resource_thresholds.termination_already_handled",
        })
    }

    fn restart_once(
        &mut self,
        targets: &[crate::foreground::ProcessActionTarget],
        cooldowns: &mut Vec<(PathBuf, Instant)>,
        now: Instant,
        blocked_by_app_suspension: impl FnOnce() -> Result<bool, String>,
        restart: impl FnOnce() -> crate::control::process_restart::RestartResult,
    ) -> Result<ResourceThresholdsRestartOutcome, String> {
        use crate::control::process_restart::RestartOutcome;

        let mut key: Vec<_> = targets
            .iter()
            .map(|target| (target.id, target.creation_time))
            .collect();
        key.sort_unstable();
        let entry = match self.restarts.entry(key) {
            Entry::Occupied(entry) => {
                return match entry.get() {
                    Ok(ResourceThresholdsRestartOutcome::Applied) => {
                        Ok(ResourceThresholdsRestartOutcome::AlreadyRestarted)
                    }
                    outcome => outcome.clone(),
                };
            }
            Entry::Vacant(entry) => entry,
        };
        let outcome = (|| {
            cooldowns.retain(|(_, deadline)| now < *deadline);
            let path = targets.first().map(|target| &target.executable_path);
            if path.is_some_and(|path| {
                cooldowns
                    .iter()
                    .any(|(active_path, _)| same_executable_path(active_path, path))
            }) {
                return Ok(ResourceThresholdsRestartOutcome::CoolingDown);
            }
            if blocked_by_app_suspension()? {
                return Ok(ResourceThresholdsRestartOutcome::BlockedByAppSuspension);
            }
            let outcome = restart();
            if let Some(path) = path.filter(|_| outcome.result != Ok(RestartOutcome::Cancelled)) {
                cooldowns.push((path.clone(), now + RESOURCE_THRESHOLDS_RESTART_COOLDOWN));
            }
            self.termination_handled.extend(outcome.termination_handled);
            outcome.result.map(|result| match result {
                RestartOutcome::Relaunched => ResourceThresholdsRestartOutcome::Applied,
                RestartOutcome::Cancelled => ResourceThresholdsRestartOutcome::Cancelled,
            })
        })();
        entry.insert(outcome).clone()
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
        // Prepare replacements first and skip trimming a process already stopped in this pass.
        events.sort_by_key(|event| match event.response.action {
            ResourceThresholdsAction::Restart => 0,
            ResourceThresholdsAction::TrimMemory => 2,
            _ => 1,
        });
        let mut actions = ResourceThresholdsActionCycle::default();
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
                    actions
                        .restart_once(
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
                                    seconds = RESOURCE_THRESHOLDS_RESTART_COOLDOWN.as_secs()
                                ),
                            ),
                            ResourceThresholdsRestartOutcome::BlockedByAppSuspension => (
                                ActionLogResult::Skipped,
                                t!("resource_thresholds.restart_app_suspended"),
                            ),
                        })
                } else if let Some(reason) = actions.skipped_termination_reason(&event.targets) {
                    Ok((ActionLogResult::Skipped, t!(reason)))
                } else {
                    self.keep_running.pause_targets(
                        &event.targets,
                        PauseReason::ResourceThresholds,
                        &current.advanced.process_guard,
                    );
                    let targets = event
                        .targets
                        .iter()
                        .filter(|target| {
                            !actions
                                .termination_handled
                                .contains(&(target.id, target.creation_time))
                        })
                        .cloned()
                        .collect();
                    let batch = self.process_termination_controller.terminate_batch(
                        targets,
                        settings.general.allow_cross_session_process_control,
                        &current.advanced.process_guard,
                    );
                    for result in &batch.results {
                        if result.outcome == crate::control::process_termination::ProcessTerminationOutcome::Requested {
                            actions.termination_handled.insert((result.target.id, result.target.creation_time));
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
        actions: &ResourceThresholdsActionCycle,
        observations: &mut CycleObservations,
    ) -> Result<(ActionLogResult, std::borrow::Cow<'static, str>), String> {
        let mut targets = targets.iter().filter(|target| {
            !actions
                .termination_handled
                .contains(&(target.id, target.creation_time))
        });
        let Some(first) = targets.next() else {
            return Ok((
                ActionLogResult::Skipped,
                t!("resource_thresholds.trim_no_targets"),
            ));
        };
        let path = &first.executable_path;
        let saved = settings
            .memory_trim
            .exclusion_match(path, &ExecutableObservations);
        if !eligible_executable(saved) {
            return Ok((
                ActionLogResult::Skipped,
                t!("resource_thresholds.trim_excluded"),
            ));
        }
        let Some(foreground) = observations
            .foreground_process()
            .filter(|process| process.executable_path.is_absolute())
        else {
            return Ok((
                ActionLogResult::Skipped,
                t!("memory_trim.manual_foreground_unknown"),
            ));
        };
        if same_executable_path(path, &foreground.executable_path) {
            return Ok((
                ActionLogResult::Skipped,
                t!("resource_thresholds.trim_foreground"),
            ));
        }
        let now = Instant::now();
        let cooldowns = &mut self.resource_thresholds_trim_cooldowns;
        cooldowns.retain(|(_, deadline)| now < *deadline);
        if cooldowns
            .iter()
            .any(|(active_path, _)| same_executable_path(active_path, path))
        {
            return Ok((
                ActionLogResult::Skipped,
                t!(
                    "resource_thresholds.trim_cooldown",
                    seconds = RESOURCE_THRESHOLDS_TRIM_COOLDOWN.as_secs()
                ),
            ));
        }
        cooldowns.push((path.clone(), now + RESOURCE_THRESHOLDS_TRIM_COOLDOWN));
        let mut trimmed = 0;
        let mut failed = 0;
        let mut first_error = None;
        for target in std::iter::once(first).chain(targets) {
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
