//! Acquire one cycle of CPU Limiter evidence and reconcile through the existing controllers.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
mod affinity;
pub(super) use affinity::{AffinityLimiter, AffinityLimiterCycle};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{CpuLimiterSettings, ProcessGuardSettings},
    control::{
        cpu_limiter::{
            CpuLimiterController, CpuLimiterTarget, CpuLimiterTargetError,
            CpuLimiterTargetObservation,
        },
        suspension::SuspensionTarget,
    },
    features::cpu_control::cpu_limiter::{
        eligible_process, has_duty_cycle_limits, matching_rule, requires_foreground_observation,
        requires_visible_window_observation, resolved_allowed_cpu_time_percent,
        verified_ancestor_process_ids,
    },
    foreground::process_list::verified_process_executable_path,
    process_values::{
        cpu_limiter::{CpuLimiterActivation, CpuLimiterSnapshot},
        ProcessTargetKey,
    },
    rules::{
        execution_failure::process_failure_key, execution_failure_suppression_threshold,
        ExecutionFailureTracker,
    },
    runtime::observations::CycleObservations,
};

#[derive(Default)]
pub(super) struct CpuLimiterManager {
    limited: BTreeMap<ProcessTargetKey, LimitedProcess>,
    failure_suppression: ExecutionFailureTracker,
    release_pending: bool,
}

struct LimitedProcess {
    process_id: u32,
    process_name: String,
    executable_path: String,
}

struct SelectedTarget {
    control: CpuLimiterTarget,
    process_name: String,
    executable_path: String,
}

pub(super) struct DutyLimiterCycle<'a> {
    pub(crate) settings: &'a CpuLimiterSettings,
    pub(crate) process_guard: &'a ProcessGuardSettings,
    pub(crate) automation_enabled: bool,
    pub(crate) allow_cross_session_process_control: bool,
    pub(crate) affinity_targets: &'a BTreeSet<ProcessTargetKey>,
}

impl CpuLimiterManager {
    pub(crate) fn update(
        &mut self,
        controller: &mut CpuLimiterController,
        cycle: DutyLimiterCycle<'_>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> CpuLimiterSnapshot {
        let DutyLimiterCycle {
            settings,
            process_guard,
            automation_enabled,
            allow_cross_session_process_control,
            affinity_targets,
        } = cycle;
        if !automation_enabled || !settings.enabled {
            return self.clear(controller, action_log, false);
        }
        if !has_duty_cycle_limits(settings) {
            self.failure_suppression.clear();
            return self.clear(controller, action_log, true);
        }

        let needs_foreground = requires_foreground_observation(settings);
        let foreground_process_id = needs_foreground
            .then(|| observations.foreground_process_id())
            .flatten();
        if needs_foreground && foreground_process_id.is_none() {
            return self.paused(controller, action_log);
        }

        let needs_visible_windows = requires_visible_window_observation(settings);
        let visible_window_process_ids = if needs_visible_windows {
            let Ok(process_ids) = observations.visible_window_process_ids() else {
                return self.paused(controller, action_log);
            };
            Some(process_ids)
        } else {
            None
        };

        let current_process_id = std::process::id();
        let current_session_id = if allow_cross_session_process_control {
            None
        } else {
            let Some(session_id) = observations.current_session_id() else {
                return self.paused(controller, action_log);
            };
            Some(session_id)
        };
        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(error) => {
                let mut snapshot = self.paused(controller, action_log);
                snapshot.last_error.get_or_insert(error);
                return snapshot;
            }
        };
        let foreground_executable_path =
            foreground_process_id.and_then(|id| observations.foreground_path_in(&processes, id));
        if needs_foreground && foreground_executable_path.is_none() {
            return self.paused(controller, action_log);
        }
        self.release_pending = false;

        let scanned_processes = processes.len();
        let visible_processes = visible_window_process_ids
            .map(|owners| observations.visible_apps_for_owners(&processes, owners));
        let processes_by_id = processes
            .iter()
            .map(|process| (process.id, process))
            .collect::<BTreeMap<_, _>>();
        let mut skipped_processes = 0;
        let mut auto_excluded_processes = BTreeSet::new();
        let mut selected = BTreeMap::new();
        let mut active_failure_keys = BTreeSet::new();
        for (index, process) in processes.iter().enumerate() {
            let (Some(creation_time), Some(executable_path)) = (
                process.creation_time,
                verified_process_executable_path(process),
            ) else {
                continue;
            };
            let Some(rule) = matching_rule(
                settings,
                &executable_path,
                &crate::runtime::observations::ExecutableObservations,
            )
            .filter(|rule| rule.affinity_limit.is_none()) else {
                continue;
            };
            // Duty-only passes have no affinity owners to check. Avoid normalizing
            // and allocating a path key for every matching process in that case.
            if !affinity_targets.is_empty()
                && affinity_targets.contains(&ProcessTargetKey::new(
                    process.id,
                    creation_time,
                    &executable_path,
                ))
            {
                continue;
            }
            let (focus, visible_window) = observations.process_window_flags(
                index,
                process,
                &executable_path,
                foreground_process_id,
                foreground_executable_path.as_deref(),
                visible_processes.as_deref(),
            );
            let executable_path = executable_path.to_string_lossy().into_owned();
            let failure_key = process_failure_key(&executable_path);
            active_failure_keys.insert(failure_key);
            if !eligible_process(
                process,
                current_process_id,
                current_session_id,
                process_guard,
            ) {
                skipped_processes += 1;
                continue;
            }
            let Some(allowed_cpu_time_percent) =
                resolved_allowed_cpu_time_percent(settings, rule, focus, visible_window)
            else {
                continue;
            };
            if self.is_suppressed(
                &process.name,
                &executable_path,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }
            let mut suspension_target = SuspensionTarget::automatic(
                process.id,
                process.name.clone(),
                Path::new(&executable_path).to_path_buf(),
                creation_time,
                process.is_service_account,
            );
            suspension_target.process = suspension_target.process.with_process_guard(process_guard);
            selected.insert(
                suspension_target.key(),
                SelectedTarget {
                    control: CpuLimiterTarget {
                        suspension_target,
                        allowed_cpu_time_percent,
                        allow_cross_session_process_control,
                        ancestor_process_ids: verified_ancestor_process_ids(
                            process,
                            &processes_by_id,
                        ),
                    },
                    process_name: process.name.clone(),
                    executable_path,
                },
            );
        }
        self.failure_suppression.retain_keys(&active_failure_keys);

        let controls = selected
            .values()
            .map(|target| target.control.clone())
            .collect();
        match controller.replace_targets_with_inventory(controls, Some(&processes_by_id)) {
            Ok(expired) => {
                // Exited children need no restore operation.
                for key in expired {
                    self.limited.remove(&key);
                }
            }
            Err(error) => {
                self.limited.clear();
                return CpuLimiterSnapshot {
                    enabled: true,
                    scanned_processes,
                    tracked_processes: selected.len(),
                    failed_apps: selected
                        .values()
                        .map(|target| target.executable_path.clone())
                        .collect(),
                    skipped_processes,
                    last_error: Some(error),
                    ..Default::default()
                };
            }
        }

        let mut failed_apps = BTreeSet::new();
        let mut failed_keys = BTreeSet::new();
        let mut last_error = None;
        let mut failed_processes = 0;
        match controller.drain_failures() {
            Ok(failures) => {
                for failure in failures {
                    let key = failure.suspension_target.key();
                    let executable_path = failure
                        .suspension_target
                        .process
                        .executable_path
                        .to_string_lossy()
                        .into_owned();
                    let process_name = failure.suspension_target.process.name.clone();
                    self.track_target_failure(&executable_path, &failure.error);
                    if failure.error.should_report() {
                        failed_apps.insert(executable_path.clone());
                        failed_processes += 1;
                        last_error = Some(failure.error.to_string());
                        action_log.record(
                            ActionLogFeature::CpuLimiter,
                            Some(failure.suspension_target.process.id),
                            process_name,
                            ActionLogResult::Failed,
                            failure.error.to_string(),
                        );
                    } else {
                        skipped_processes += 1;
                    }
                    failed_keys.insert(key);
                }
            }
            Err(error) => {
                self.limited.clear();
                return CpuLimiterSnapshot {
                    enabled: true,
                    scanned_processes,
                    tracked_processes: selected.len(),
                    failed_apps: selected
                        .values()
                        .map(|target| target.executable_path.clone())
                        .collect(),
                    skipped_processes,
                    last_error: Some(error),
                    ..Default::default()
                };
            }
        }

        let tracked_processes = selected.len();
        selected.retain(|key, _| !failed_keys.contains(key));
        let mut by_key = match controller.target_observations() {
            Ok(by_key) => {
                retain_owned_limits(
                    &mut self.limited,
                    &selected,
                    |key| by_key.contains_key(key),
                    action_log,
                );
                by_key
            }
            Err(error) => {
                last_error.get_or_insert(error);
                BTreeMap::new()
            }
        };
        let mut active_limits = Vec::new();
        let mut restore_pending_apps = BTreeSet::new();
        for (key, target) in selected {
            let activation = match by_key.remove(&key) {
                Some(CpuLimiterTargetObservation::Active(activation)) => activation,
                Some(CpuLimiterTargetObservation::ReleasePending) => {
                    restore_pending_apps.insert(target.executable_path);
                    continue;
                }
                None => continue,
            };
            active_limits.push((target.executable_path.clone(), activation));
            if !self.limited.contains_key(&key) {
                action_log.record(
                    ActionLogFeature::CpuLimiter,
                    Some(target.control.suspension_target.process.id),
                    target.process_name.clone(),
                    ActionLogResult::Applied,
                    limiter_activation_detail(activation),
                );
            }
            self.limited.insert(
                key,
                LimitedProcess {
                    process_id: target.control.suspension_target.process.id,
                    process_name: target.process_name,
                    executable_path: target.executable_path,
                },
            );
        }

        for executable_path in settings
            .rules
            .iter()
            .filter_map(|rule| rule.selector.exact_path().map(str::trim_start))
        {
            if self
                .failure_suppression
                .has_key_failure(&process_failure_key(executable_path))
                && !self.limited.values().any(|process| {
                    crate::foreground::same_executable_path(
                        Path::new(&process.executable_path),
                        Path::new(executable_path),
                    )
                })
            {
                failed_apps.insert(executable_path.to_owned());
            }
        }
        CpuLimiterSnapshot {
            source: None,
            enabled: true,
            observation_paused: false,
            waiting_for_power_source: false,
            release_pending: false,
            scanned_processes,
            limited_processes: active_limits.len(),
            failed_apps: failed_apps.into_iter().collect(),
            tracked_processes,
            skipped_processes,
            failed_processes,
            active_limits,
            active_affinity: Vec::new(),
            restore_pending_apps: restore_pending_apps.into_iter().collect(),
            auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
            last_error,
        }
    }

    pub(crate) fn paused(
        &mut self,
        controller: &mut CpuLimiterController,
        action_log: &mut ActionLog,
    ) -> CpuLimiterSnapshot {
        let mut snapshot = self.clear(controller, action_log, true);
        snapshot.observation_paused = true;
        snapshot
    }

    fn clear(
        &mut self,
        controller: &mut CpuLimiterController,
        action_log: &mut ActionLog,
        enabled: bool,
    ) -> CpuLimiterSnapshot {
        let mut last_error = controller.replace_targets(Vec::new()).err();
        let mut release_error = None;
        if let Ok(failures) = controller.drain_failures() {
            for failure in failures {
                let error = failure.error.to_string();
                action_log.record(
                    ActionLogFeature::CpuLimiter,
                    Some(failure.suspension_target.process.id),
                    failure.suspension_target.process.name,
                    ActionLogResult::Failed,
                    format!("Release retry pending: {error}"),
                );
                release_error = Some(error);
            }
        }
        match controller.managed_target_keys() {
            Ok(keys) => {
                self.release_pending = !keys.is_empty();
                retain_owned_limits(
                    &mut self.limited,
                    &BTreeMap::new(),
                    |key| keys.contains(key),
                    action_log,
                );
            }
            Err(error) => {
                last_error.get_or_insert(error);
                self.release_pending = true;
            }
        }
        CpuLimiterSnapshot {
            enabled,
            release_pending: self.release_pending,
            last_error: release_error
                .filter(|_| self.release_pending)
                .or(last_error),
            ..Default::default()
        }
    }

    pub(crate) fn release_pending(&self) -> bool {
        self.release_pending
    }

    fn track_target_failure(&mut self, executable_path: &str, error: &CpuLimiterTargetError) {
        if error.is_access_denied() {
            self.failure_suppression
                .suppress_process_failure(executable_path);
        } else if error.is_target_failure() {
            self.failure_suppression
                .record_process_failure(executable_path);
        }
    }

    fn is_suppressed(
        &mut self,
        process_name: &str,
        executable_path: &str,
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        let suppression = self
            .failure_suppression
            .process_suppression(executable_path);
        if !suppression.suppressed {
            return false;
        }
        auto_excluded_processes.insert(executable_path.to_owned());
        if suppression.newly_suppressed {
            action_log.record(
                ActionLogFeature::CpuLimiter,
                None,
                process_name.to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying CPU Limiter after {} failed attempts.",
                    execution_failure_suppression_threshold()
                ),
            );
        }
        true
    }
}

fn limiter_activation_detail(activation: CpuLimiterActivation) -> String {
    let (allowed_cpu_time_percent, detail) = match activation {
        CpuLimiterActivation::Job(percent) => (percent, ""),
        CpuLimiterActivation::AncestorJob(_) => {
            return "Managed under its ancestor app group's CPU Limiter target.".to_owned();
        }
        CpuLimiterActivation::ThreadFallback(percent) => (
            percent,
            " Automatic thread fallback was used because Windows kept the app in another Job Object.",
        ),
    };
    format!("Set the managed app group's Allowed CPU Time target to {allowed_cpu_time_percent}%.{detail}")
}

fn retain_owned_limits(
    limited: &mut BTreeMap<ProcessTargetKey, LimitedProcess>,
    selected: &BTreeMap<ProcessTargetKey, SelectedTarget>,
    has_managed_key: impl Fn(&ProcessTargetKey) -> bool,
    action_log: &mut ActionLog,
) {
    limited.retain(|key, process| {
        if selected.contains_key(key) || has_managed_key(key) {
            return true;
        }
        action_log.record(
            ActionLogFeature::CpuLimiter,
            Some(process.process_id),
            std::mem::take(&mut process.process_name),
            ActionLogResult::Restored,
            "Released the CPU Limiter duty cycle.".to_owned(),
        );
        false
    });
}

#[cfg(test)]
mod tests;
