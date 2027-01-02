//! Bounded views of published evidence. Neither view samples Windows or acknowledges GUI delivery.
use super::{AutomationWorkerState, RuntimeFeatureStatus, RuntimeHandle};
use crate::{
    features::cpu_control::adaptive_engine_process::RestraintIdlePause,
    process_values::{app_suspension::AppSuspensionStatus, AdaptiveRestraintState},
};
use serde::{Deserialize, Serialize, Serializer};
use std::sync::{MutexGuard, TryLockError};

/// The restraint audit chains multiple controllers' ledgers and is not PID sorted.
pub(crate) const MAX_RESTRAINT_ROWS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReportUnavailable {
    Busy,
    Stopped,
    Poisoned,
}

impl RuntimeHandle {
    fn try_report_state(&self) -> Result<MutexGuard<'_, AutomationWorkerState>, ReportUnavailable> {
        // lock_state() owns poison recovery and can drain commands. A reader must never do that.
        let state = self.shared.state.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => ReportUnavailable::Busy,
            TryLockError::Poisoned(_) => ReportUnavailable::Poisoned,
        })?;
        if state.stop_requested {
            return Err(ReportUnavailable::Stopped);
        }
        Ok(state)
    }

    pub(crate) fn try_status_report(&self) -> Result<StatusReport, ReportUnavailable> {
        let state = self.try_report_state()?;
        let features = &state.status.feature_status;
        let adaptive = &features.adaptive_engine_process;
        let suspension = &features.app_suspension;
        let timer = &features.timer_resolution;
        let sleep = &features.sleep_prevention;
        macro_rules! policy {
            ($name:ident) => {{
                let feature = &features.$name;
                PolicyReport {
                    enabled: feature.enabled,
                    adjusted_processes: feature.adjusted_processes,
                    pause: pause(feature.waiting_for_power_source, feature.observation_paused),
                }
            }};
        }
        Ok(StatusReport {
            generation: state.status.generation,
            // Unchanged samples suppress publication. A status revision is not an observation time.
            observed_age_ms: None,
            worker_accepting_work: state.worker_accepting_work,
            worker_error_pending: state.status.worker_error.is_some(),
            automation_enabled: state.settings.general.enabled,
            process_priority: policy!(process_priority),
            thread_priority: policy!(thread_priority),
            memory_priority: policy!(memory_priority),
            io_priority: policy!(io_priority),
            gpu_priority: policy!(gpu_priority),
            dynamic_priority_boost: policy!(dynamic_priority_boost),
            cpu_sets_soft: policy!(cpu_sets_soft),
            processor_affinity_hard: policy!(processor_affinity_hard),
            adaptive_engine_process: policy!(adaptive_engine_process),
            restraint_pause: adaptive.restraint_idle_pause.map(|pause| match pause {
                RestraintIdlePause::Idle => Pause::Idle,
                RestraintIdlePause::Unavailable => Pause::IdleInputUnavailable,
            }),
            efficiency_mode: PolicyReport {
                enabled: features.efficiency_mode.enabled,
                adjusted_processes: features.efficiency_mode.throttled_processes,
                pause: pause(
                    features.efficiency_mode.waiting_for_power_source,
                    features.efficiency_mode.observation_paused,
                ),
            },
            cpu_limiter: PolicyReport {
                enabled: features.cpu_limiter.enabled,
                adjusted_processes: features.cpu_limiter.limited_processes,
                pause: pause(
                    features.cpu_limiter.waiting_for_power_source,
                    features.cpu_limiter.observation_paused,
                ),
            },
            cpu_limiter_release_pending: features.cpu_limiter.release_pending,
            cpu_limiter_restore_pending_apps: features.cpu_limiter.restore_pending_apps.len(),
            app_suspension: PolicyReport {
                enabled: suspension.enabled,
                adjusted_processes: suspension.suspended_processes,
                pause: match suspension.status {
                    AppSuspensionStatus::ForegroundUnknown => Some(Pause::ForegroundUnknown),
                    AppSuspensionStatus::VisibleWindowsUnknown => {
                        Some(Pause::VisibleWindowsUnknown)
                    }
                    AppSuspensionStatus::SessionUnknown => Some(Pause::SessionUnknown),
                    AppSuspensionStatus::Unsupported => Some(Pause::Unsupported),
                    _ => suspension
                        .status_unknown
                        .then_some(Pause::ObservationUnavailable),
                },
            },
            sleep_prevention_enabled: sleep.enabled,
            system_requested: sleep.system_requested,
            display_requested: sleep.display_requested,
            timer_resolution_enabled: timer.enabled,
            timer_resolution_pause: pause(timer.waiting_for_power_source, timer.observation_paused),
            timer_resolution_requested_100ns: timer.requested_100ns,
            restoring_previous_power_plan: state.status.power_plan_status.restoring_previous,
        })
    }

    pub(crate) fn try_explain_process(&self, pid: u32) -> Result<ProcessReport, ReportUnavailable> {
        let state = self.try_report_state()?;
        Ok(ProcessReport {
            generation: state.status.generation,
            pid,
            observed_age_ms: None,
            evidence: process_evidence(&state.status.feature_status, pid),
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusReport {
    generation: u64,
    observed_age_ms: Option<u64>,
    worker_accepting_work: bool,
    worker_error_pending: bool,
    automation_enabled: bool,
    process_priority: PolicyReport,
    thread_priority: PolicyReport,
    memory_priority: PolicyReport,
    io_priority: PolicyReport,
    gpu_priority: PolicyReport,
    dynamic_priority_boost: PolicyReport,
    cpu_sets_soft: PolicyReport,
    processor_affinity_hard: PolicyReport,
    adaptive_engine_process: PolicyReport,
    restraint_pause: Option<Pause>,
    efficiency_mode: PolicyReport,
    cpu_limiter: PolicyReport,
    cpu_limiter_release_pending: bool,
    cpu_limiter_restore_pending_apps: usize,
    app_suspension: PolicyReport,
    sleep_prevention_enabled: bool,
    system_requested: bool,
    display_requested: bool,
    timer_resolution_enabled: bool,
    timer_resolution_pause: Option<Pause>,
    timer_resolution_requested_100ns: Option<u32>,
    restoring_previous_power_plan: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyReport {
    enabled: bool,
    adjusted_processes: usize,
    pause: Option<Pause>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Pause {
    PowerSourceUnknown,
    ObservationUnavailable,
    Idle,
    IdleInputUnavailable,
    ForegroundUnknown,
    VisibleWindowsUnknown,
    SessionUnknown,
    Unsupported,
}

fn pause(waiting_for_power: bool, observation_paused: bool) -> Option<Pause> {
    if waiting_for_power {
        Some(Pause::PowerSourceUnknown)
    } else {
        observation_paused.then_some(Pause::ObservationUnavailable)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ProcessReport {
    generation: u64,
    pid: u32,
    observed_age_ms: Option<u64>,
    pub(crate) evidence: ProcessEvidence,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ProcessEvidence {
    Unavailable,
    Ambiguous,
    LimitExceeded,
    Observed {
        // FILETIME can exceed the integer precision of JSON consumers.
        #[serde(serialize_with = "decimal_string")]
        creation_time_100ns: u64,
        app_suspension_claim: bool,
        adaptive_restraint: Option<RestraintEvidence>,
    },
}

fn decimal_string<S: Serializer>(time: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(time)
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RestraintEvidence {
    PriorityVerified,
    PlacementVerified,
    ConfirmationPending,
    RestorationPending,
}

fn process_evidence(features: &RuntimeFeatureStatus, pid: u32) -> ProcessEvidence {
    let restraints = features
        .adaptive_engine_process
        .restraint_processes
        .as_deref()
        .unwrap_or_default();
    if restraints.len() > MAX_RESTRAINT_ROWS {
        // A hidden suffix could contain a different generation of the same PID.
        return ProcessEvidence::LimitExceeded;
    }
    let suspended = &features.app_suspension.suspended_process_instances;
    // App Suspension publishes its BTreeMap once per snapshot, one row per PID.
    let mut generation = suspended
        .binary_search_by_key(&pid, |&(id, _)| id)
        .ok()
        .map(|index| suspended[index].1);
    let app_suspension_claim = generation.is_some();
    let mut adaptive_restraint = None;
    for row in restraints.iter().filter(|row| row.process.id == pid) {
        let created = row.process.creation_time;
        if generation.is_some_and(|time| time != created) || adaptive_restraint.is_some() {
            return ProcessEvidence::Ambiguous;
        }
        generation = Some(created);
        adaptive_restraint = Some(match row.state {
            AdaptiveRestraintState::Verified => RestraintEvidence::PriorityVerified,
            AdaptiveRestraintState::PlacementVerified => RestraintEvidence::PlacementVerified,
            AdaptiveRestraintState::ConfirmationPending => RestraintEvidence::ConfirmationPending,
            AdaptiveRestraintState::RestorationPending => RestraintEvidence::RestorationPending,
        });
    }
    match generation {
        Some(creation_time_100ns) if pid != 0 && creation_time_100ns != 0 => {
            ProcessEvidence::Observed {
                creation_time_100ns,
                app_suspension_claim,
                adaptive_restraint,
            }
        }
        _ => ProcessEvidence::Unavailable,
    }
}

#[cfg(test)]
mod tests;
