//! Orchestrate bulk trims using pass-local facts and a fresh controller preflight.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    ops::Bound::{Excluded, Unbounded},
    path::PathBuf,
    time::{Duration, Instant},
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::{MemoryTrimSettings, ProcessGuardSettings},
    control::{
        memory_trim::{MemoryTrimController, MemoryTrimOutcome, MemoryTrimPlatform},
        process::{ProcessControlError, ProcessControlTarget},
    },
    cpu::process_cpu_usage_percent,
    features::watchdog::memory_trim::{
        eligible_executable, eligible_generation, retain_failure_history, unmet_load_threshold,
        Attempt, IdleQualification, MemoryTrimMode, SampleDecision, TrimPass, WindowExclusions,
    },
    foreground::{process_executable_path, same_executable_path},
    memory_trim_values::{MemoryTrimReadback, MemoryTrimSnapshot, MemoryTrimStatus},
    memory_units::capacity_label,
    platform::windows::system_memory::system_memory_load_percent,
    process_values::{executable_grouping_key, ProcessCpuSample},
    rules::{execution_failure_suppression_threshold, ExecutionFailureTracker},
    runtime::observations::{CycleObservations, ExecutableObservations},
};

#[derive(Default)]
pub(super) struct MemoryTrimManager {
    tracked: BTreeMap<u32, TrackedProcess>,
    failure_suppression: ExecutionFailureTracker<OsString>,
    last_automatic_trim_pid: u32,
}

#[derive(Clone)]
struct TrackedProcess {
    executable_path: PathBuf,
    creation_time: u64,
    // This baseline expires with the verified PID generation and path.
    previous_cpu_time: Option<ProcessCpuSample>,
    idle: IdleQualification,
}

impl TrackedProcess {
    fn break_idle_interval(&mut self) {
        self.previous_cpu_time = None;
        self.idle.interrupt();
    }

    fn observe_cpu(
        &mut self,
        current: ProcessCpuSample,
        idle_duration: Duration,
        now: Instant,
    ) -> bool {
        let Some(usage) = self.sample_cpu_usage(current) else {
            return false;
        };
        self.idle.ready_to_trim(usage, idle_duration, now)
    }

    fn observe_below_working_set_threshold(&mut self, current: Option<ProcessCpuSample>) {
        let Some(current) = current else {
            self.break_idle_interval();
            return;
        };
        let usage = self.sample_cpu_usage(current);
        self.idle.below_minimum(usage);
    }

    fn sample_cpu_usage(&mut self, current: ProcessCpuSample) -> Option<f32> {
        let previous = self.previous_cpu_time.replace(current);
        let Some(previous) = previous else {
            self.idle.interrupt();
            return None;
        };
        let Some(usage) = process_cpu_usage_percent(previous, current) else {
            self.break_idle_interval();
            return None;
        };
        Some(usage)
    }
}

impl MemoryTrimManager {
    pub(super) fn update(
        &mut self,
        controller: &mut MemoryTrimController,
        settings: &crate::config::Settings,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> MemoryTrimSnapshot {
        self.update_with_mode(
            controller,
            &settings.memory_trim,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            MemoryTrimMode::Automatic,
            observations,
            action_log,
            system_memory_load_percent,
        )
    }

    pub(super) fn trim_now(
        &mut self,
        controller: &mut MemoryTrimController,
        settings: &crate::config::Settings,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> MemoryTrimSnapshot {
        self.update_with_mode(
            controller,
            &settings.memory_trim,
            &settings.advanced.process_guard,
            settings.general.enabled,
            settings.general.allow_cross_session_process_control,
            MemoryTrimMode::Manual,
            observations,
            action_log,
            system_memory_load_percent,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the pass-local observation dependency is clearer here than an unrelated argument bundle"
    )]
    fn update_with_mode<P: MemoryTrimPlatform>(
        &mut self,
        controller: &mut MemoryTrimController<P>,
        settings: &MemoryTrimSettings,
        guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        mode: MemoryTrimMode,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
        read_memory_load: impl FnOnce() -> Result<u8, String>,
    ) -> MemoryTrimSnapshot {
        let enabled = automation_enabled && settings.enabled;
        if !enabled {
            self.clear_tracking();
            if mode == MemoryTrimMode::Automatic {
                self.clear_failure_suppression();
                return MemoryTrimSnapshot {
                    status: if automation_enabled {
                        MemoryTrimStatus::Disabled
                    } else {
                        MemoryTrimStatus::AutomationDisabled
                    },
                    ..Default::default()
                };
            }
        }

        let exclusions = WindowExclusions::from_settings(settings);
        let foreground_process_id = if exclusions.focused {
            observations.foreground_process_id()
        } else {
            None
        };
        if exclusions.focused && foreground_process_id.is_none() {
            self.break_idle_intervals();
            return MemoryTrimSnapshot {
                enabled,
                status: MemoryTrimStatus::ForegroundUnknown,
                ..Default::default()
            };
        }

        let memory_load_percent = match read_memory_load() {
            Ok(percent) => percent,
            Err(err) => {
                self.break_idle_intervals();
                return MemoryTrimSnapshot {
                    enabled,
                    status: MemoryTrimStatus::Error(err.clone()),
                    last_error: Some(err),
                    ..Default::default()
                };
            }
        };

        if let Some(threshold) = unmet_load_threshold(settings, memory_load_percent) {
            self.break_idle_intervals();
            if mode == MemoryTrimMode::Automatic {
                return MemoryTrimSnapshot {
                    enabled,
                    memory_load_percent: Some(memory_load_percent),
                    status: MemoryTrimStatus::WaitingForMemoryLoad {
                        threshold_percent: threshold,
                    },
                    ..Default::default()
                };
            }
        }

        let current_process_id = std::process::id();

        let processes = match observations.processes_with_paths() {
            Ok(processes) => processes,
            Err(err) => {
                self.break_idle_intervals();
                return MemoryTrimSnapshot {
                    enabled,
                    memory_load_percent: Some(memory_load_percent),
                    status: MemoryTrimStatus::Error(err.clone()),
                    last_error: Some(err),
                    ..Default::default()
                };
            }
        };

        let scanned_processes = processes.len();
        let foreground_executable_path =
            foreground_process_id.and_then(|id| observations.foreground_path_in(&processes, id));
        if exclusions.focused && foreground_executable_path.is_none() {
            self.break_idle_intervals();
            return MemoryTrimSnapshot {
                enabled,
                memory_load_percent: Some(memory_load_percent),
                status: MemoryTrimStatus::ForegroundUnknown,
                ..Default::default()
            };
        }
        let visible_processes = if exclusions.visible {
            let Ok(process_ids) = observations.visible_window_process_ids() else {
                self.break_idle_intervals();
                return MemoryTrimSnapshot {
                    enabled,
                    memory_load_percent: Some(memory_load_percent),
                    status: MemoryTrimStatus::VisibleWindowsUnknown,
                    ..Default::default()
                };
            };
            Some(observations.visible_apps_for_owners(&processes, process_ids))
        } else {
            None
        };

        let service_process_ids = match observations.service_process_ids() {
            Ok(ids) => ids,
            Err(err) => {
                self.break_idle_intervals();
                return MemoryTrimSnapshot {
                    enabled,
                    memory_load_percent: Some(memory_load_percent),
                    status: MemoryTrimStatus::Error(err.clone()),
                    last_error: Some(err),
                    ..Default::default()
                };
            }
        };

        let mut target_processes = BTreeMap::new();
        let mut active_target_paths = BTreeSet::new();
        let mut observed_tracked_processes = BTreeSet::new();
        for (index, process) in processes.iter().enumerate() {
            if self.tracked.get(&process.id).is_some_and(|tracked| {
                process
                    .creation_time
                    .is_none_or(|creation_time| creation_time == tracked.creation_time)
            }) {
                observed_tracked_processes.insert(process.id);
            }
            let Some(creation_time) =
                eligible_generation(process, current_process_id, guard, &service_process_ids)
            else {
                continue;
            };
            let Some(executable_path) = process_executable_path(process) else {
                continue;
            };
            let saved = settings.exclusion_match(&executable_path, &ExecutableObservations);
            if retain_failure_history(saved) {
                active_target_paths.insert(executable_grouping_key(&executable_path).into_owned());
            }
            if !eligible_executable(saved) {
                continue;
            }
            let (focused, visible) = observations.process_window_flags(
                index,
                process,
                &executable_path,
                foreground_process_id,
                foreground_executable_path.as_deref(),
                visible_processes.as_deref(),
            );
            if !exclusions.allows(focused, visible) {
                continue;
            }

            target_processes.insert(
                process.id,
                ProcessControlTarget::automatic(
                    process.id,
                    process.name.clone(),
                    executable_path,
                    creation_time,
                )
                .with_process_guard(guard),
            );
        }

        self.tracked.retain(|process_id, tracked| {
            if !observed_tracked_processes.contains(process_id) {
                return false;
            }
            if !target_processes.contains_key(process_id) {
                // A temporary loss of eligibility does not rearm a trimmed idle episode.
                tracked.break_idle_interval();
            }
            true
        });
        self.failure_suppression.retain_keys(&active_target_paths);

        let mut candidate_processes = 0;
        let mut has_deferred_candidates = false;
        let mut trimmed_processes = 0;
        let mut readback = None::<MemoryTrimReadback>;
        let mut skipped_processes = 0;
        let mut failures = MemoryTrimFailures::default();
        let mut auto_excluded_processes = BTreeSet::new();
        let mut successful_trim_paths = BTreeSet::new();
        let mut unresolved_trim_paths = BTreeSet::new();
        let now = Instant::now();

        let mut pass = TrimPass::new(mode, settings);
        let cursor = match mode {
            MemoryTrimMode::Automatic => self.last_automatic_trim_pid,
            MemoryTrimMode::Manual => 0,
        };
        for (_, target) in target_processes
            .range((Excluded(cursor), Unbounded))
            .chain(target_processes.range(..=cursor))
        {
            let process_id = target.id;
            let process_name = target.name.as_str();
            let path_key = executable_grouping_key(&target.executable_path);
            if self.is_process_suppressed(
                target,
                &path_key,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                continue;
            }

            match self.update_process(
                controller,
                target,
                allow_cross_session_process_control,
                settings,
                &mut pass,
                now,
            ) {
                Ok(ProcessUpdate::Waiting) => {}
                Ok(ProcessUpdate::Candidate) => candidate_processes += 1,
                Ok(ProcessUpdate::CoolingDown) => {
                    candidate_processes += 1;
                    unresolved_trim_paths.insert(path_key);
                }
                Ok(ProcessUpdate::Deferred) => {
                    candidate_processes += 1;
                    has_deferred_candidates = true;
                    unresolved_trim_paths.insert(path_key);
                }
                Ok(ProcessUpdate::Trimmed {
                    working_set_reduction_bytes,
                }) => {
                    candidate_processes += 1;
                    trimmed_processes += 1;
                    if let Some(bytes) =
                        working_set_reduction_bytes.filter(|_| mode == MemoryTrimMode::Manual)
                    {
                        let measurement = readback.get_or_insert_default();
                        measurement.processes += 1;
                        measurement.reduction_bytes =
                            measurement.reduction_bytes.saturating_add(bytes);
                    }
                    successful_trim_paths.insert(path_key);
                    action_log.record(
                        ActionLogFeature::MemoryTrim,
                        Some(process_id),
                        process_name,
                        ActionLogResult::Applied,
                        trim_reason(mode, working_set_reduction_bytes),
                    );
                }
                Err(ProcessControlError::ProcessExited) => {
                    skipped_processes += 1;
                    self.tracked.remove(&process_id);
                }
                Err(ProcessControlError::AccessDenied(_)) => {
                    skipped_processes += 1;
                    self.failure_suppression.suppress_key_failure(&*path_key);
                    unresolved_trim_paths.insert(path_key);
                    action_log.record(
                        ActionLogFeature::MemoryTrim,
                        Some(process_id),
                        process_name,
                        ActionLogResult::Skipped,
                        "Access denied when opening process.",
                    );
                }
                Err(err) => {
                    // An unverified open leaves this path unresolved without penalizing it.
                    if err.is_target_failure() {
                        self.failure_suppression.record_key_failure(&*path_key);
                    }
                    unresolved_trim_paths.insert(path_key);
                    failures.record(process_id, process_name, err, action_log);
                }
            }
        }
        // A successful trim cannot clear an unresolved attempt from a same-path sibling.
        for key in successful_trim_paths.difference(&unresolved_trim_paths) {
            self.failure_suppression.clear_key_failure(&**key);
        }

        MemoryTrimSnapshot {
            enabled,
            scanned_processes,
            candidate_processes,
            has_deferred_candidates,
            trimmed_processes,
            readback,
            skipped_processes,
            failed_processes: failures.count,
            memory_load_percent: Some(memory_load_percent),
            auto_excluded_processes: auto_excluded_processes.into_iter().collect(),
            status: match mode {
                MemoryTrimMode::Automatic => MemoryTrimStatus::Active,
                MemoryTrimMode::Manual => MemoryTrimStatus::ManualCompleted,
            },
            last_error: failures.last_error,
        }
    }

    fn update_process<P: MemoryTrimPlatform>(
        &mut self,
        controller: &mut MemoryTrimController<P>,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
        settings: &MemoryTrimSettings,
        pass: &mut TrimPass,
        now: Instant,
    ) -> Result<ProcessUpdate, ProcessControlError> {
        let process_id = target.id;
        if self.tracked.get(&process_id).is_some_and(|state| {
            state.creation_time != target.creation_time
                || !same_executable_path(&state.executable_path, &target.executable_path)
        }) {
            self.tracked.remove(&process_id);
        }
        let sample = match controller.sample(
            target,
            allow_cross_session_process_control,
            pass.needs_cpu(),
        ) {
            Ok(sample) => sample,
            Err(error) => {
                if let Some(state) = self.tracked.get_mut(&process_id) {
                    state.break_idle_interval();
                }
                return Err(error);
            }
        };
        let qualified = match pass.assess(sample) {
            SampleDecision::BelowMinimum => {
                if let Some(state) = self.tracked.get_mut(&process_id) {
                    state.observe_below_working_set_threshold(sample.cpu);
                }
                return Ok(ProcessUpdate::Waiting);
            }
            SampleDecision::Manual => None,
            SampleDecision::MissingCpu => {
                if let Some(state) = self.tracked.get_mut(&process_id) {
                    state.break_idle_interval();
                }
                return Err(ProcessControlError::Failed(
                    "Memory Trim CPU sample is unavailable.".to_owned(),
                ));
            }
            SampleDecision::CheckIdle(cpu_sample) => {
                let executable_path = &target.executable_path;
                let state = self
                    .tracked
                    .entry(process_id)
                    .and_modify(|state| {
                        if state.executable_path.as_os_str() != executable_path.as_os_str() {
                            state.executable_path.clone_from(executable_path);
                        }
                    })
                    .or_insert_with(|| TrackedProcess {
                        executable_path: executable_path.clone(),
                        creation_time: target.creation_time,
                        previous_cpu_time: None,
                        idle: IdleQualification::default(),
                    });

                if !state.observe_cpu(
                    cpu_sample,
                    Duration::from_secs(settings.process_idle_seconds),
                    now,
                ) {
                    return Ok(ProcessUpdate::Candidate);
                }

                match pass.reserve(&mut state.idle, cpu_sample.sampled_at) {
                    Attempt::CoolingDown => return Ok(ProcessUpdate::CoolingDown),
                    Attempt::Deferred => return Ok(ProcessUpdate::Deferred),
                    Attempt::Trim => self.last_automatic_trim_pid = process_id,
                }
                Some(state)
            }
        };
        // Both modes re-open and recheck the working set on the mutation handle.
        let MemoryTrimOutcome::Trimmed {
            working_set_reduction_bytes,
        } = controller.trim(
            target,
            allow_cross_session_process_control,
            pass.minimum_bytes(),
        )?
        else {
            if let Some(state) = self.tracked.get_mut(&process_id) {
                state.break_idle_interval();
            }
            return Ok(ProcessUpdate::Waiting);
        };
        if let Some(state) = qualified {
            state.idle.record_trim();
        }
        Ok(ProcessUpdate::Trimmed {
            working_set_reduction_bytes,
        })
    }

    fn clear_tracking(&mut self) {
        self.tracked.clear();
        self.last_automatic_trim_pid = 0;
    }

    fn break_idle_intervals(&mut self) {
        for state in self.tracked.values_mut() {
            state.break_idle_interval();
        }
    }

    fn clear_failure_suppression(&mut self) {
        self.failure_suppression.clear();
    }

    fn is_process_suppressed(
        &mut self,
        target: &ProcessControlTarget,
        path_key: &OsStr,
        action_log: &mut ActionLog,
        auto_excluded_processes: &mut BTreeSet<String>,
    ) -> bool {
        let suppression = self.failure_suppression.key_suppression(path_key);
        if !suppression.suppressed {
            return false;
        }

        if suppression.newly_suppressed {
            if let Some(path) = target.executable_path.to_str() {
                auto_excluded_processes.insert(path.to_owned());
            }
            action_log.record(
                ActionLogFeature::MemoryTrim,
                Some(target.id),
                &target.name,
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying Memory Trim after {} failed attempts.",
                    execution_failure_suppression_threshold(),
                ),
            );
        }

        true
    }
}

enum ProcessUpdate {
    Waiting,
    Candidate,
    CoolingDown,
    Deferred,
    Trimmed {
        working_set_reduction_bytes: Option<u64>,
    },
}

fn trim_reason(mode: MemoryTrimMode, working_set_reduction_bytes: Option<u64>) -> String {
    let action = match mode {
        MemoryTrimMode::Automatic => "Trimmed working set",
        MemoryTrimMode::Manual => "Manually trimmed working set",
    };
    match working_set_reduction_bytes {
        Some(bytes) => format!("{action}; working-set reduction {}.", capacity_label(bytes)),
        None => format!("{action}; working-set reduction unavailable."),
    }
}

#[derive(Default)]
struct MemoryTrimFailures {
    count: usize,
    last_error: Option<String>,
}

impl MemoryTrimFailures {
    fn record(
        &mut self,
        process_id: u32,
        process_name: &str,
        error: ProcessControlError,
        action_log: &mut ActionLog,
    ) {
        if matches!(&error, ProcessControlError::ProcessExited) {
            return;
        }
        let message = error.to_string();
        self.count += 1;
        if self.last_error.is_none() {
            self.last_error = Some(format!("Trim {process_name} ({process_id}): {message}"));
        }
        action_log.record(
            ActionLogFeature::MemoryTrim,
            Some(process_id),
            process_name,
            ActionLogResult::Failed,
            message,
        );
    }
}

#[cfg(test)]
mod tests;
