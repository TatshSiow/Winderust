use crate::runtime::observations::ExecutableObservations;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    fmt, mem,
    path::{Path, PathBuf},
    ptr,
    ptr::null_mut,
    sync::Arc,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetPerTcp6ConnectionEStats, GetPerTcpConnectionEStats,
        SetPerTcp6ConnectionEStats, SetPerTcpConnectionEStats, TCP_ESTATS_DATA_ROD_v0,
        TCP_ESTATS_DATA_RW_v0, TcpConnectionEstatsData, MIB_TCP6ROW, MIB_TCP6ROW_OWNER_PID,
        MIB_TCPROW_LH, MIB_TCPROW_LH_0, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::{AF_INET, AF_INET6, IN6_ADDR, IN6_ADDR_0},
};

use crate::audio_activity::active_audio_process_ids;

use crate::config::{normalize_path_slashes, AppSuspensionRule, AppSuspensionSettings};
use crate::foreground::{same_executable_path, ProcessActionTarget};
use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    control::{
        process::ProcessTargetKey,
        suspension::{
            self as suspension_control, suspension_error_message, SuspensionController,
            SuspensionFreezeOutcome, SuspensionTarget,
        },
    },
    process_values::SuspensionError,
    rules::{execution_failure_suppression_threshold, ExecutionFailureTracker},
    runtime::observations::CycleObservations,
};

#[cfg(test)]
use crate::config::is_builtin_process_excluded;

const NETWORK_DETECTION_FAILURE_KEY: &str = "network-detection";
const AUDIO_DETECTION_FAILURE_KEY: &str = "audio-detection";
mod targets;
mod wake_activity;

pub(crate) use targets::has_enabled_rules;
#[cfg(test)]
use targets::should_skip_foreground_process;
use targets::{TargetContext, TargetObservationFailure};
use wake_activity::*;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppSuspensionSnapshot {
    pub enabled: bool,
    pub unsupported: bool,
    pub grace_apps: usize,
    pub suspended_processes: usize,
    /// PID and creation time, ordered by PID.
    pub suspended_process_instances: Vec<(u32, u64)>,
    pub temporary_thawed_processes: usize,
    pub background_grace_apps: Vec<String>,
    pub suspended_apps: Vec<String>,
    pub temporary_thawed_apps: Vec<String>,
    pub network_wake_apps: Vec<String>,
    pub audio_wake_apps: Vec<String>,
    pub(crate) wake_detection_unavailable_apps: Vec<String>,
    pub running_apps: Vec<String>,
    pub(crate) observed_rule_paths: Option<Arc<[String]>>,
    pub status_unknown: bool,
    pub skipped_processes: usize,
    pub failed_actions: usize,
    pub auto_excluded_processes: Vec<String>,
    pub status: AppSuspensionStatus,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppSuspensionStatus {
    AutomationDisabled,
    #[default]
    Disabled,
    NoRulesConfigured,
    Unsupported,
    ForegroundUnknown,
    VisibleWindowsUnknown,
    SessionUnknown,
    Active,
    Error(String),
}

impl fmt::Display for AppSuspensionStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = match self {
            Self::AutomationDisabled => "app_suspension.status.automation_disabled",
            Self::Disabled => "app_suspension.status.disabled",
            Self::NoRulesConfigured => "app_suspension.status.no_rules_configured",
            Self::Unsupported => "app_suspension.status.unsupported",
            Self::ForegroundUnknown => "app_suspension.status.foreground_unknown",
            Self::VisibleWindowsUnknown => "app_suspension.status.visible_windows_unknown",
            Self::SessionUnknown => "app_suspension.status.session_unknown",
            Self::Active => "app_suspension.status.active",
            Self::Error(error) => return formatter.write_str(error),
        };
        formatter.write_str(&rust_i18n::t!(key))
    }
}

#[derive(Default)]
pub struct AppSuspensionManager {
    tracked: BTreeMap<String, TrackedApp>,
    suspended: BTreeMap<u32, SuspendedProcess>,
    temporary_thawed: BTreeMap<u32, TemporaryThaw>,
    failure_suppression: ExecutionFailureTracker,
    action_failure_suppression: ExecutionFailureTracker,
    network_snapshot: NetworkConnectionSnapshot,
    network_wake_windows: BTreeMap<String, NetworkWakeWindow>,
    audio_wake_windows: BTreeMap<String, AudioWakeWindow>,
    running_apps: BTreeSet<String>,
    observed_rule_paths: Option<Arc<[String]>>,
    manual_freeze_outcomes: BTreeMap<String, ManualFreezeOutcome>,
    job_freeze_unsupported: bool,
}

type NetworkConnectionSnapshot = BTreeMap<String, NetworkConnections>;
type NetworkConnections = BTreeMap<String, Option<NetworkActivityCounters>>;
type NetworkConnectionsByProcess = BTreeMap<u32, NetworkConnections>;
type NetworkActivityThresholdsByProcess = BTreeMap<String, NetworkActivityThresholds>;

const TCP_STATE_SYN_SENT: u32 = 3;
const TCP_STATE_SYN_RECEIVED: u32 = 4;
const TCP_STATE_ESTABLISHED: u32 = 5;

#[derive(Debug, Clone, Copy)]
struct NetworkWakeWindow {
    wake_until: Instant,
    max_until: Instant,
    suppress_until: Instant,
}

#[derive(Debug, Clone, Copy)]
struct AudioWakeWindow {
    wake_until: Instant,
}

struct TrackedApp {
    background_since: Instant,
}

struct SuspendedProcess {
    process_name: String,
    executable_path: PathBuf,
    creation_time: u64,
    suspended_since: Instant,
    manual: bool,
}

struct TemporaryThaw {
    process_name: String,
    executable_path: PathBuf,
    thaw_until: Instant,
    reason: TemporaryThawReason,
}

#[derive(Default)]
struct ManualFreezeOutcome {
    attempts: usize,
    failures: usize,
    first_error: Option<String>,
}

pub(super) struct TargetProcess {
    process_name: String,
    executable_path: String,
    creation_time: u64,
    is_service_account: Option<bool>,
    wake: WakePolicy,
}

impl TargetProcess {
    fn key(&self) -> String {
        normalize_path_slashes(&self.executable_path).into_owned()
    }

    fn suspension_target(&self, process_id: u32) -> SuspensionTarget {
        SuspensionTarget::automatic(
            process_id,
            self.process_name.clone(),
            Path::new(&self.executable_path).to_path_buf(),
            self.creation_time,
            self.is_service_account,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemporaryThawReason {
    Fallback,
    NetworkWake,
    AudioWake,
    UserIntent,
}

#[derive(Clone, Copy)]
enum WakeActivity {
    Network,
    Audio,
}

const USER_INTENT_THAW_SECONDS: u64 = 10;
const MAX_SUSPENSION_DURATION_SECONDS: u64 = 3_600;
const RULE_NO_LONGER_MATCHES: &str = "process no longer matches an App Suspension rule";
const WINDOW_POLICY_NO_LONGER_APPLIES: &str =
    "App Suspension rule or window policy no longer applies";

fn bounded_suspension_duration(seconds: u64) -> Duration {
    Duration::from_secs(seconds.min(MAX_SUSPENSION_DURATION_SECONDS))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemporaryThawState {
    None,
    Active,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuspensionLifecycleState {
    IntentActive,
    BackgroundGrace,
    ReadyToSuspend,
    ManualFreeze,
}

impl SuspensionLifecycleState {
    fn should_suspend(self) -> bool {
        matches!(self, Self::ReadyToSuspend | Self::ManualFreeze)
    }

    fn waits_for_wake_detection(
        self,
        policy: &WakePolicy,
        detector_failures: &ExecutionFailureTracker,
    ) -> bool {
        self == Self::ReadyToSuspend
            && ((detector_failures.has_key_failure(NETWORK_DETECTION_FAILURE_KEY)
                && policy.network_thresholds.is_some())
                || (detector_failures.has_key_failure(AUDIO_DETECTION_FAILURE_KEY)
                    && policy.audio_enabled))
    }

    fn is_manual_freeze(self) -> bool {
        matches!(self, Self::ManualFreeze)
    }
}

impl AppSuspensionManager {
    pub(crate) fn has_tracked_suspensions(&self) -> bool {
        !self.suspended.is_empty()
    }

    pub(crate) fn frozen_instances<'a>(
        &'a self,
        controller: &'a SuspensionController,
    ) -> impl Iterator<Item = (u32, u64)> + 'a {
        self.suspended.iter().filter_map(|(&pid, process)| {
            let key = ProcessTargetKey::new(pid, process.creation_time, &process.executable_path);
            controller
                .is_frozen_target(&key)
                .then_some((pid, process.creation_time))
        })
    }

    pub fn apply_manual_process_action(
        &mut self,
        controller: &mut SuspensionController,
        target: &ProcessActionTarget,
        suspend: bool,
        allow_cross_session: bool,
        guard: &crate::config::ProcessGuardSettings,
        action_log: &mut ActionLog,
    ) -> Result<(), String> {
        if suspend {
            let suspension_target =
                SuspensionTarget::from_action_target(target).with_process_guard(guard);
            let result = if self.job_freeze_unsupported {
                Err(SuspensionError::Unsupported)
            } else {
                self.suspend_process(
                    controller,
                    &suspension_target,
                    SuspendedProcess {
                        process_name: target.name.clone(),
                        executable_path: target.executable_path.clone(),
                        creation_time: target.creation_time,
                        suspended_since: Instant::now(),
                        manual: true,
                    },
                    allow_cross_session,
                )
            };
            if matches!(&result, Err(SuspensionError::Unsupported)) {
                self.job_freeze_unsupported = true;
            }
            action_log.record(
                ActionLogFeature::AppSuspension,
                Some(target.id),
                target.name.clone(),
                if result.is_ok() {
                    ActionLogResult::Applied
                } else {
                    ActionLogResult::Failed
                },
                result.as_ref().map_or_else(
                    |error| error.to_string(),
                    |_| "Manually suspended process.".to_owned(),
                ),
            );
            result.map(|_| ()).map_err(|error| error.to_string())
        } else {
            let suspension_target =
                SuspensionTarget::from_action_target(target).with_process_guard(guard);
            let result = if controller.matches_target(&suspension_target) {
                let result = controller.thaw_keep_target(&suspension_target).map(|_| ());
                if result.is_ok() || !controller.is_frozen_process(target.id) {
                    self.suspended.remove(&target.id);
                    let now = Instant::now();
                    self.set_temporary_thaw(
                        target.id,
                        target.name.clone(),
                        target.executable_path.clone(),
                        now + Duration::from_secs(USER_INTENT_THAW_SECONDS),
                        TemporaryThawReason::UserIntent,
                    );
                }
                result
            } else {
                match suspension_control::verify_unmanaged_resume_target(
                    &suspension_target,
                    allow_cross_session,
                ) {
                    Ok(()) => return Ok(()),
                    Err(error) => Err(error),
                }
            };
            action_log.record(
                ActionLogFeature::AppSuspension,
                Some(target.id),
                target.name.clone(),
                if result.is_ok() {
                    ActionLogResult::Restored
                } else {
                    ActionLogResult::Failed
                },
                result.as_ref().map_or_else(
                    |error| error.to_string(),
                    |_| "Manually resumed process.".to_owned(),
                ),
            );
            result.map_err(|error| error.to_string())
        }
    }

    pub fn has_suspended_processes(&self, controller: &SuspensionController) -> bool {
        !self.suspended.is_empty() || controller.managed_process_ids().next().is_some()
    }

    pub fn manual_freeze_result(&self, executable_path: &str) -> Result<(), String> {
        let Some(outcome) = self.manual_freeze_outcomes.get(executable_path) else {
            return Err(format!(
                "No App Suspension result was produced for {executable_path}."
            ));
        };
        if outcome.attempts == 0 {
            return Err(format!(
                "No eligible running process matched {executable_path}."
            ));
        }
        if outcome.failures == 0 {
            Ok(())
        } else {
            Err(format!(
                "{} of {} App Suspension actions failed: {}",
                outcome.failures,
                outcome.attempts,
                outcome
                    .first_error
                    .as_deref()
                    .unwrap_or("Unknown App Suspension failure.")
            ))
        }
    }

    pub fn shutdown(
        &mut self,
        controller: &mut SuspensionController,
        action_log: &mut ActionLog,
    ) -> Result<(), String> {
        let failed = self.clear_all(controller, action_log, "Winderust is shutting down");
        if failed == 0 {
            self.suspended.clear();
            self.temporary_thawed.clear();
            Ok(())
        } else {
            Err(format!(
                "Failed to restore {failed} App Suspension process(es)."
            ))
        }
    }

    pub fn release_interactive_process(
        &mut self,
        controller: &mut SuspensionController,
        process_id: u32,
        executable_path: Option<&Path>,
        action_log: &mut ActionLog,
    ) -> Option<AppSuspensionSnapshot> {
        let process_ids = self.interactive_process_ids(controller, process_id, executable_path);
        if process_ids.is_empty() {
            return None;
        }

        let process_ids = process_ids.into_iter().collect::<Vec<_>>();
        let (failed_actions, first_error) = self.release_foreground_processes(
            controller,
            &process_ids,
            action_log,
            "released because the app became interactive",
        );
        Some(self.snapshot(
            true,
            self.job_freeze_unsupported,
            0,
            failed_actions,
            AppSuspensionStatus::Active,
            first_error.as_ref().map(suspension_error_message),
        ))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the pass-local observation dependency is clearer here than an unrelated argument bundle"
    )]
    pub fn update(
        &mut self,
        controller: &mut SuspensionController,
        settings: &AppSuspensionSettings,
        guard: &crate::config::ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        foreground_process_id: Option<u32>,
        manual_freeze_processes: &[String],
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> AppSuspensionSnapshot {
        self.manual_freeze_outcomes.clear();
        for executable_path in manual_freeze_processes {
            self.manual_freeze_outcomes
                .entry(executable_path.clone())
                .or_default();
        }
        let now = Instant::now();
        controller.reconcile_pending(false);
        self.suspended.retain(|&process_id, process| {
            let key =
                ProcessTargetKey::new(process_id, process.creation_time, &process.executable_path);
            if process.manual {
                controller.release_empty_app_suspension(&key);
            }
            controller.is_frozen_target(&key)
        });

        let guarded: Vec<_> = self
            .suspended
            .iter()
            .filter_map(|(&id, process)| {
                (process.manual && guard.excludes(&process.process_name)).then_some(id)
            })
            .collect();
        let mut failed_actions =
            self.release_processes(controller, &guarded, action_log, "Process Guard enabled");
        if !automation_enabled {
            failed_actions += self.clear_automatic(controller, action_log, "automation disabled");
            self.failure_suppression.clear();
            self.action_failure_suppression.clear();
            return self.snapshot(
                false,
                self.job_freeze_unsupported,
                0,
                failed_actions,
                AppSuspensionStatus::AutomationDisabled,
                None,
            );
        }

        if !settings.enabled {
            failed_actions +=
                self.clear_automatic(controller, action_log, "App Suspension disabled");
            self.failure_suppression.clear();
            self.action_failure_suppression.clear();
            return self.snapshot(
                false,
                self.job_freeze_unsupported,
                0,
                failed_actions,
                AppSuspensionStatus::Disabled,
                None,
            );
        }

        if !has_enabled_rules(settings, guard) {
            failed_actions += self.clear_automatic(
                controller,
                action_log,
                "no App Suspension rules are enabled",
            );
            self.failure_suppression.clear();
            self.action_failure_suppression.clear();
            return self.snapshot(
                true,
                self.job_freeze_unsupported,
                0,
                failed_actions,
                AppSuspensionStatus::NoRulesConfigured,
                None,
            );
        }

        if self.job_freeze_unsupported {
            failed_actions +=
                self.clear_automatic(controller, action_log, "Job Object freeze unsupported");
            return self.snapshot(
                true,
                true,
                0,
                failed_actions,
                AppSuspensionStatus::Unsupported,
                None,
            );
        }

        let Some(foreground_process_id) = foreground_process_id else {
            return self.pause_for_unknown_observations(
                controller,
                settings,
                AppSuspensionStatus::ForegroundUnknown,
                failed_actions,
                None,
                action_log,
            );
        };

        let current_process_id = std::process::id();
        let Some(current_session_id) = observations.current_session_id() else {
            return self.pause_for_unknown_observations(
                controller,
                settings,
                AppSuspensionStatus::SessionUnknown,
                failed_actions,
                None,
                action_log,
            );
        };

        let target_processes = match self.match_targets(
            settings,
            guard,
            TargetContext {
                foreground_process_id,
                current_process_id,
                current_session_id,
                allow_cross_session_process_control,
            },
            manual_freeze_processes,
            observations,
        ) {
            Ok(targets) => targets,
            Err(failure) => {
                let (status, error) = match failure {
                    TargetObservationFailure::ProcessList(error) => {
                        failed_actions += 1;
                        (AppSuspensionStatus::Error(error.clone()), Some(error))
                    }
                    TargetObservationFailure::ForegroundUnknown => {
                        (AppSuspensionStatus::ForegroundUnknown, None)
                    }
                    TargetObservationFailure::VisibleWindowsUnknown(ineligible_targets) => {
                        failed_actions += self.release_processes(
                            controller,
                            &ineligible_targets,
                            action_log,
                            WINDOW_POLICY_NO_LONGER_APPLIES,
                        );
                        (AppSuspensionStatus::VisibleWindowsUnknown, None)
                    }
                };
                return self.pause_for_unknown_observations(
                    controller,
                    settings,
                    status,
                    failed_actions,
                    error,
                    action_log,
                );
            }
        };
        let delay = Duration::from_secs(settings.background_delay_seconds);

        let stale_process_ids = target_processes
            .iter()
            .filter_map(|(process_id, process)| {
                let managed = self.suspended.contains_key(process_id)
                    || self.temporary_thawed.contains_key(process_id)
                    || controller.contains_process(*process_id);
                (managed && !controller.matches_target(&process.suspension_target(*process_id)))
                    .then_some(*process_id)
            })
            .collect::<Vec<_>>();
        for process_id in stale_process_ids {
            let _ = self.release_process_state(
                controller,
                process_id,
                action_log,
                "process instance changed",
            );
        }

        let target_ids = target_processes.keys().copied().collect::<BTreeSet<_>>();
        let active_target_paths = target_processes
            .values()
            .map(TargetProcess::key)
            .collect::<BTreeSet<_>>();
        self.failure_suppression.retain_keys(&active_target_paths);
        let mut active_action_failure_keys = BTreeSet::new();
        if settings.network_wake_enabled {
            active_action_failure_keys.insert(NETWORK_DETECTION_FAILURE_KEY.to_owned());
        }
        if settings.audio_wake_enabled {
            active_action_failure_keys.insert(AUDIO_DETECTION_FAILURE_KEY.to_owned());
        }
        self.action_failure_suppression
            .retain_keys(&active_action_failure_keys);
        failed_actions += self.release_non_targets(
            controller,
            &target_ids,
            action_log,
            WINDOW_POLICY_NO_LONGER_APPLIES,
        );
        self.tracked
            .retain(|path, _process| active_target_paths.contains(path));
        self.temporary_thawed
            .retain(|process_id, _process| target_ids.contains(process_id));
        let wake = self.sample_wake_activity(
            settings,
            &target_processes,
            manual_freeze_processes,
            now,
            action_log,
        );
        failed_actions += wake.failed_actions;
        let mut last_error = wake.last_error;
        let mut skipped_processes = 0;
        let mut unsupported = false;
        for activity in [WakeActivity::Network, WakeActivity::Audio] {
            failed_actions +=
                self.apply_activity_wake(controller, &target_processes, activity, now, action_log);
        }
        if let Some(snapshot) = wake.network_snapshot {
            self.network_snapshot = snapshot;
        }
        failed_actions +=
            self.release_for_temporary_thaw(controller, settings, &target_ids, now, action_log);

        let mut auto_excluded_processes = BTreeSet::new();
        let mut wake_detection_unavailable_apps = BTreeSet::new();
        let mut suspended_app_names = BTreeSet::new();
        for (process_id, process) in target_processes {
            let process_name = process.process_name.clone();
            let manual_freeze_path =
                matching_process_path(manual_freeze_processes, &process.executable_path);
            if self.suspended.contains_key(&process_id) {
                if controller.matches_target(&process.suspension_target(process_id)) {
                    if let Some(requested_path) = manual_freeze_path {
                        self.record_manual_freeze_result(requested_path, Ok(()));
                    }
                    continue;
                }
                let _ = self.release_process_state(
                    controller,
                    process_id,
                    action_log,
                    "process instance changed",
                );
            }

            if self.is_process_suppressed(
                process_id,
                &process_name,
                &process.executable_path,
                action_log,
                &mut auto_excluded_processes,
            ) {
                skipped_processes += 1;
                if let Some(requested_path) = manual_freeze_path {
                    self.record_manual_freeze_result(
                        requested_path,
                        Err(
                            "The process is excluded after repeated suspension failures."
                                .to_owned(),
                        ),
                    );
                }
                continue;
            }

            let lifecycle = self.suspension_lifecycle_state(
                controller,
                process_id,
                &process,
                now,
                delay,
                manual_freeze_path.is_some(),
            );
            if !lifecycle.should_suspend() {
                continue;
            }
            if lifecycle.waits_for_wake_detection(&process.wake, &self.action_failure_suppression) {
                wake_detection_unavailable_apps.insert(process.key());
                continue;
            }

            match self.suspend_process(
                controller,
                &process
                    .suspension_target(process_id)
                    .with_process_guard(guard),
                SuspendedProcess {
                    process_name: process_name.clone(),
                    executable_path: process.executable_path.clone().into(),
                    creation_time: process.creation_time,
                    suspended_since: now,
                    manual: false,
                },
                allow_cross_session_process_control,
            ) {
                Ok(()) => {
                    if let Some(requested_path) = manual_freeze_path {
                        self.record_manual_freeze_result(requested_path, Ok(()));
                    }
                    self.failure_suppression
                        .clear_process_failure(&process.key());
                    action_log.record(
                        ActionLogFeature::AppSuspension,
                        Some(process_id),
                        process_name.clone(),
                        ActionLogResult::Applied,
                        if lifecycle.is_manual_freeze() {
                            "Suspended manually."
                        } else {
                            "Suspended after the configured delay."
                        },
                    );
                    suspended_app_names.insert(process.key());
                }
                Err(error @ SuspensionError::ProcessExited) => {
                    if let Some(requested_path) = manual_freeze_path {
                        self.record_manual_freeze_result(requested_path, Err(error.to_string()));
                    }
                    skipped_processes += 1;
                    let _ = self.release_process_state(
                        controller,
                        process_id,
                        action_log,
                        "process exited",
                    );
                }
                Err(error @ (SuspensionError::AccessDenied | SuspensionError::NotSupported)) => {
                    if let Some(requested_path) = manual_freeze_path {
                        self.record_manual_freeze_result(requested_path, Err(error.to_string()));
                    }
                    self.failure_suppression
                        .suppress_process_failure(&process.key());
                    skipped_processes += 1;
                    action_log.record(
                        ActionLogFeature::AppSuspension,
                        Some(process_id),
                        process_name,
                        ActionLogResult::Skipped,
                        "Process cannot be suspended.",
                    );
                }
                Err(error @ SuspensionError::Unsupported) => {
                    if let Some(requested_path) = manual_freeze_path {
                        self.record_manual_freeze_result(requested_path, Err(error.to_string()));
                    }
                    skipped_processes += 1;
                    unsupported = true;
                    self.job_freeze_unsupported = true;
                    action_log.record(
                        ActionLogFeature::AppSuspension,
                        Some(process_id),
                        process_name,
                        ActionLogResult::Skipped,
                        "Windows does not support Job Object freeze.",
                    );
                    failed_actions += self.clear_automatic(
                        controller,
                        action_log,
                        "Job Object freeze unsupported",
                    );
                    break;
                }
                Err(
                    error @ (SuspensionError::Failed(_)
                    | SuspensionError::IdentityUnavailable(_)
                    | SuspensionError::Recovery(_)
                    | SuspensionError::RetryPending(_)),
                ) => {
                    if let Some(requested_path) = manual_freeze_path {
                        self.record_manual_freeze_result(requested_path, Err(error.to_string()));
                    }
                    if error.should_report() {
                        failed_actions += 1;
                        let message =
                            self.record_freeze_failure(process_id, process, error, action_log);
                        last_error.get_or_insert(message);
                    }
                }
            }
        }
        for process_name in suspended_app_names {
            self.tracked.remove(&process_name);
        }

        let mut snapshot = self.snapshot(
            true,
            unsupported,
            skipped_processes,
            failed_actions,
            if unsupported {
                AppSuspensionStatus::Unsupported
            } else {
                AppSuspensionStatus::Active
            },
            last_error,
        );
        snapshot.auto_excluded_processes = auto_excluded_processes.into_iter().collect();
        snapshot.wake_detection_unavailable_apps =
            wake_detection_unavailable_apps.into_iter().collect();
        snapshot
    }

    fn release_non_targets(
        &mut self,
        controller: &mut SuspensionController,
        target_ids: &BTreeSet<u32>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> usize {
        let process_ids = self
            .managed_process_ids(controller)
            .into_iter()
            .filter(|process_id| {
                !target_ids.contains(process_id)
                    && !self
                        .suspended
                        .get(process_id)
                        .is_some_and(|process| process.manual)
            })
            .collect::<Vec<_>>();

        self.release_processes(controller, &process_ids, action_log, reason)
    }

    fn clear_all(
        &mut self,
        controller: &mut SuspensionController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> usize {
        self.tracked.clear();
        self.network_snapshot.clear();
        self.network_wake_windows.clear();
        self.audio_wake_windows.clear();
        self.running_apps.clear();
        self.observed_rule_paths = None;
        let process_ids = self
            .managed_process_ids(controller)
            .into_iter()
            .collect::<Vec<_>>();
        let failed = self.release_processes(controller, &process_ids, action_log, reason);
        self.temporary_thawed.clear();
        failed
    }

    fn clear_automatic(
        &mut self,
        controller: &mut SuspensionController,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> usize {
        self.tracked.clear();
        self.network_snapshot.clear();
        self.network_wake_windows.clear();
        self.audio_wake_windows.clear();
        self.running_apps.clear();
        self.observed_rule_paths = None;
        let manual_process_ids = self
            .suspended
            .iter()
            .filter_map(|(process_id, process)| process.manual.then_some(*process_id))
            .collect::<BTreeSet<_>>();
        let process_ids = self
            .managed_process_ids(controller)
            .into_iter()
            .filter(|process_id| !manual_process_ids.contains(process_id))
            .collect::<Vec<_>>();
        let failed = self.release_processes(controller, &process_ids, action_log, reason);
        self.temporary_thawed.clear();
        failed
    }

    fn pause_for_unknown_observations(
        &mut self,
        controller: &mut SuspensionController,
        settings: &AppSuspensionSettings,
        status: AppSuspensionStatus,
        mut failed_actions: usize,
        last_error: Option<String>,
        action_log: &mut ActionLog,
    ) -> AppSuspensionSnapshot {
        self.tracked.clear();
        self.network_snapshot.clear();
        self.observed_rule_paths = None;
        let process_ids_without_rules = self
            .suspended
            .iter()
            .filter_map(|(&process_id, process)| {
                (!process.manual
                    && !process.executable_path.to_str().is_some_and(|path| {
                        settings.suspendable_app_enabled_for(path, &ExecutableObservations)
                    }))
                .then_some(process_id)
            })
            .collect::<Vec<_>>();
        failed_actions += self.release_processes(
            controller,
            &process_ids_without_rules,
            action_log,
            RULE_NO_LONGER_MATCHES,
        );
        let mut snapshot = self.snapshot(
            true,
            self.job_freeze_unsupported,
            0,
            failed_actions,
            status,
            last_error,
        );
        snapshot.status_unknown = true;
        snapshot
    }

    fn release_processes(
        &mut self,
        controller: &mut SuspensionController,
        process_ids: &[u32],
        action_log: &mut ActionLog,
        reason: &str,
    ) -> usize {
        let mut failed = 0;
        for process_id in process_ids {
            let process_name = self
                .controlled_process_name(*process_id)
                .unwrap_or("")
                .to_owned();
            let was_suspended = self.suspended.contains_key(process_id);
            match controller.release_process(*process_id, false) {
                Ok(_) => {
                    self.suspended.remove(process_id);
                    if was_suspended {
                        action_log.record(
                            ActionLogFeature::AppSuspension,
                            Some(*process_id),
                            process_name,
                            ActionLogResult::Restored,
                            reason.to_owned(),
                        );
                    }
                }
                Err(err) => {
                    if !controller.is_frozen_process(*process_id) {
                        self.suspended.remove(process_id);
                    }
                    if err.should_report() {
                        failed += 1;
                        action_log.record(
                            ActionLogFeature::AppSuspension,
                            Some(*process_id),
                            process_name,
                            ActionLogResult::Failed,
                            suspension_error_message(&err),
                        );
                    }
                }
            }
            self.temporary_thawed.remove(process_id);
        }
        failed
    }

    fn release_process_state(
        &mut self,
        controller: &mut SuspensionController,
        process_id: u32,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> Result<(), SuspensionError> {
        if let Some(process_key) = self.controlled_process_key(process_id) {
            self.tracked.remove(&process_key);
        }
        let process_name = self
            .controlled_process_name(process_id)
            .unwrap_or("")
            .to_owned();
        let result = controller.release_process(process_id, false).map(|_| ());
        if result.is_ok() || !controller.is_frozen_process(process_id) {
            self.suspended.remove(&process_id);
        }
        self.temporary_thawed.remove(&process_id);
        if let Err(error) = &result {
            if error.should_report() {
                action_log.record(
                    ActionLogFeature::AppSuspension,
                    Some(process_id),
                    process_name,
                    ActionLogResult::Failed,
                    format!("{reason}: {error}"),
                );
            }
        }
        result
    }

    fn release_foreground_processes(
        &mut self,
        controller: &mut SuspensionController,
        process_ids: &[u32],
        action_log: &mut ActionLog,
        reason: &str,
    ) -> (usize, Option<SuspensionError>) {
        let mut failed = 0;
        let mut first_error = None;
        for process_id in process_ids {
            let process_name = self.controlled_process_name(*process_id).map(str::to_owned);
            let was_suspended = self.suspended.contains_key(process_id);
            match controller.release_process(*process_id, true) {
                Ok(_) => {
                    if was_suspended {
                        if let Some(process_name) = process_name.clone() {
                            action_log.record(
                                ActionLogFeature::AppSuspension,
                                Some(*process_id),
                                process_name,
                                ActionLogResult::Restored,
                                reason.to_owned(),
                            );
                        }
                    }
                }
                Err(err) => {
                    if !controller.is_frozen_process(*process_id) {
                        self.suspended.remove(process_id);
                    }
                    failed += 1;
                    if err.should_report() {
                        action_log.record(
                            ActionLogFeature::AppSuspension,
                            Some(*process_id),
                            process_name.unwrap_or_default(),
                            ActionLogResult::Failed,
                            suspension_error_message(&err),
                        );
                    }
                    first_error.get_or_insert(err);
                    continue;
                }
            }

            if let Some(process_key) = self.controlled_process_key(*process_id) {
                self.tracked.remove(&process_key);
            }
            self.suspended.remove(process_id);
            self.temporary_thawed.remove(process_id);
        }

        (failed, first_error)
    }

    pub fn release_window_owner_processes_for_user_intent(
        &mut self,
        controller: &mut SuspensionController,
        window_owner_process_ids: &BTreeSet<u32>,
        action_log: &mut ActionLog,
    ) -> Option<AppSuspensionSnapshot> {
        let process_ids = window_owner_process_ids
            .iter()
            .copied()
            .filter(|id| self.suspended.contains_key(id))
            .collect::<Vec<_>>();
        if process_ids.is_empty() {
            return None;
        }
        Some(self.release_process_ids_for_user_intent(controller, &process_ids, action_log))
    }

    pub fn release_all_suspended_processes_for_user_intent(
        &mut self,
        controller: &mut SuspensionController,
        action_log: &mut ActionLog,
    ) -> Option<AppSuspensionSnapshot> {
        let process_ids = self.suspended.keys().copied().collect::<Vec<_>>();
        if process_ids.is_empty() {
            return None;
        }
        Some(self.release_process_ids_for_user_intent(controller, &process_ids, action_log))
    }

    pub fn release_suspended_path_for_user_intent(
        &mut self,
        controller: &mut SuspensionController,
        executable_path: &Path,
        action_log: &mut ActionLog,
    ) -> AppSuspensionSnapshot {
        let process_ids = controller
            .managed_process_paths()
            .filter_map(|(id, path)| {
                (self.suspended.contains_key(&id) && same_executable_path(path, executable_path))
                    .then_some(id)
            })
            .collect::<Vec<_>>();
        self.release_process_ids_for_user_intent(controller, &process_ids, action_log)
    }

    fn release_process_ids_for_user_intent(
        &mut self,
        controller: &mut SuspensionController,
        process_ids: &[u32],
        action_log: &mut ActionLog,
    ) -> AppSuspensionSnapshot {
        let (failed_actions, first_error) = self.thaw_processes_for_user_intent(
            controller,
            process_ids,
            Instant::now(),
            action_log,
        );
        self.snapshot(
            true,
            self.job_freeze_unsupported,
            0,
            failed_actions,
            AppSuspensionStatus::Active,
            first_error.as_ref().map(suspension_error_message),
        )
    }

    fn thaw_processes_for_user_intent(
        &mut self,
        controller: &mut SuspensionController,
        process_ids: &[u32],
        now: Instant,
        action_log: &mut ActionLog,
    ) -> (usize, Option<SuspensionError>) {
        let mut failed = 0;
        let mut first_error = None;
        for process_id in process_ids {
            let process = self
                .controlled_process(*process_id)
                .map(|(name, path)| (name.to_owned(), path.to_owned()));
            if let Some((process_name, executable_path)) = process.clone() {
                if !self.managed_process_matches_target(controller, *process_id, &executable_path) {
                    if let Err(error) = self.release_process_state(
                        controller,
                        *process_id,
                        action_log,
                        "process instance changed",
                    ) {
                        failed += 1;
                        first_error.get_or_insert(error);
                    }
                    continue;
                }
                if self.suspended.contains_key(process_id) {
                    match controller.thaw_keep_process(*process_id, true) {
                        Ok(_) => {
                            action_log.record(
                                ActionLogFeature::AppSuspension,
                                Some(*process_id),
                                process_name.clone(),
                                ActionLogResult::Restored,
                                "Thawed because the user interacted with the window.",
                            );
                        }
                        Err(err) => {
                            failed += 1;
                            let thawed = !controller.is_frozen_process(*process_id);
                            if thawed {
                                if let Some(process_key) = self.controlled_process_key(*process_id)
                                {
                                    self.tracked.remove(&process_key);
                                }
                                self.suspended.remove(process_id);
                                self.set_temporary_thaw(
                                    *process_id,
                                    process_name.clone(),
                                    executable_path.clone(),
                                    now + Duration::from_secs(USER_INTENT_THAW_SECONDS),
                                    TemporaryThawReason::UserIntent,
                                );
                            }
                            if err.should_report() {
                                action_log.record(
                                    ActionLogFeature::AppSuspension,
                                    Some(*process_id),
                                    process_name,
                                    ActionLogResult::Failed,
                                    suspension_error_message(&err),
                                );
                            }
                            first_error.get_or_insert(err);
                            continue;
                        }
                    }
                }
            }

            if let Some(process_key) = self.controlled_process_key(*process_id) {
                self.tracked.remove(&process_key);
            }
            self.suspended.remove(process_id);
            if let Some((process_name, executable_path)) = process {
                self.set_temporary_thaw(
                    *process_id,
                    process_name,
                    executable_path,
                    now + Duration::from_secs(USER_INTENT_THAW_SECONDS),
                    TemporaryThawReason::UserIntent,
                );
            } else {
                self.temporary_thawed.remove(process_id);
            }
        }

        (failed, first_error)
    }

    fn managed_process_ids(&self, controller: &SuspensionController) -> BTreeSet<u32> {
        self.suspended
            .keys()
            .copied()
            .chain(controller.managed_process_ids())
            .chain(self.temporary_thawed.keys().copied())
            .collect()
    }

    fn interactive_process_ids(
        &self,
        controller: &SuspensionController,
        process_id: u32,
        executable_path: Option<&Path>,
    ) -> BTreeSet<u32> {
        let mut process_ids = BTreeSet::new();
        if self.suspended.contains_key(&process_id)
            || self.temporary_thawed.contains_key(&process_id)
            || controller.contains_process(process_id)
        {
            process_ids.insert(process_id);
        }

        let executable_path = executable_path.or_else(|| {
            self.controlled_process(process_id)?;
            controller
                .managed_process_paths()
                .find_map(|(id, path)| (id == process_id).then_some(path))
        });
        if let Some(executable_path) = executable_path {
            process_ids.extend(controller.managed_process_paths().filter_map(|(id, path)| {
                (self.controlled_process(id).is_some()
                    && same_executable_path(path, executable_path))
                .then_some(id)
            }));
        }
        process_ids
    }

    fn controlled_process(&self, process_id: u32) -> Option<(&str, &Path)> {
        self.suspended
            .get(&process_id)
            .map(|process| {
                (
                    process.process_name.as_str(),
                    process.executable_path.as_path(),
                )
            })
            .or_else(|| {
                self.temporary_thawed.get(&process_id).map(|process| {
                    (
                        process.process_name.as_str(),
                        process.executable_path.as_path(),
                    )
                })
            })
    }

    fn managed_process_matches_target(
        &self,
        controller: &SuspensionController,
        process_id: u32,
        executable_path: &Path,
    ) -> bool {
        self.controlled_process(process_id).is_some_and(
            |(_process_name, managed_executable_path)| {
                same_executable_path(managed_executable_path, executable_path)
            },
        ) && controller.matches_process_path(process_id, executable_path)
    }

    fn controlled_process_name(&self, process_id: u32) -> Option<&str> {
        self.controlled_process(process_id)
            .map(|(process_name, _executable_path)| process_name)
    }

    fn controlled_process_key(&self, process_id: u32) -> Option<String> {
        let (_process_name, path) = self.controlled_process(process_id)?;
        path.to_str()
            .map(|path| normalize_path_slashes(path).into_owned())
    }

    fn release_for_temporary_thaw(
        &mut self,
        controller: &mut SuspensionController,
        settings: &AppSuspensionSettings,
        target_ids: &BTreeSet<u32>,
        now: Instant,
        action_log: &mut ActionLog,
    ) -> usize {
        let Some((interval, duration)) = scheduled_thaw(settings) else {
            return 0;
        };
        let process_ids = self
            .suspended
            .iter()
            .filter(|(process_id, process)| {
                target_ids.contains(process_id)
                    && now.duration_since(process.suspended_since) >= interval
            })
            .map(|(process_id, _process)| *process_id)
            .collect::<Vec<_>>();

        let mut failed = 0;
        for process_id in process_ids {
            if let Some(process) = self.suspended.get(&process_id) {
                let process_name = process.process_name.clone();
                let executable_path = process.executable_path.clone();
                match controller.thaw_keep_process(process_id, false) {
                    Ok(_) => {
                        self.suspended.remove(&process_id);
                        action_log.record(
                            ActionLogFeature::AppSuspension,
                            Some(process_id),
                            process_name.clone(),
                            ActionLogResult::Restored,
                            "Temporary thaw interval elapsed.",
                        );
                        self.set_temporary_thaw(
                            process_id,
                            process_name,
                            executable_path,
                            now + duration,
                            TemporaryThawReason::Fallback,
                        );
                    }
                    Err(error) => {
                        let thawed = !controller.is_frozen_process(process_id);
                        if thawed {
                            self.suspended.remove(&process_id);
                        }
                        if error.should_report() {
                            failed += 1;
                            action_log.record(
                                ActionLogFeature::AppSuspension,
                                Some(process_id),
                                process_name.clone(),
                                ActionLogResult::Failed,
                                suspension_error_message(&error),
                            );
                        }
                        if thawed {
                            self.set_temporary_thaw(
                                process_id,
                                process_name,
                                executable_path,
                                now + duration,
                                TemporaryThawReason::Fallback,
                            );
                        }
                    }
                }
            }
        }

        failed
    }

    fn apply_activity_wake(
        &mut self,
        controller: &mut SuspensionController,
        target_processes: &BTreeMap<u32, TargetProcess>,
        activity: WakeActivity,
        now: Instant,
        action_log: &mut ActionLog,
    ) -> usize {
        let (has_windows, reason, restored_message) = match activity {
            WakeActivity::Network => (
                !self.network_wake_windows.is_empty(),
                TemporaryThawReason::NetworkWake,
                "Resumed: network activity.",
            ),
            WakeActivity::Audio => (
                !self.audio_wake_windows.is_empty(),
                TemporaryThawReason::AudioWake,
                "Resumed: audio activity.",
            ),
        };
        if !has_windows {
            return 0;
        }

        let mut failed = 0;
        for (&process_id, process) in target_processes {
            let key = normalize_path_slashes(&process.executable_path);
            let Some(thaw_until) = self.activity_wake_until(activity, key.as_ref(), now) else {
                continue;
            };
            if self.suspended.contains_key(&process_id) {
                let thawed = match controller.thaw_keep_process(process_id, false) {
                    Ok(_) => true,
                    Err(error) => {
                        let still_frozen = controller.is_frozen_process(process_id);
                        if error.should_report() {
                            failed += 1;
                            action_log.record(
                                ActionLogFeature::AppSuspension,
                                Some(process_id),
                                &process.process_name,
                                ActionLogResult::Failed,
                                suspension_error_message(&error),
                            );
                        }
                        if still_frozen {
                            continue;
                        }
                        false
                    }
                };
                self.suspended.remove(&process_id);
                if thawed {
                    action_log.record(
                        ActionLogFeature::AppSuspension,
                        Some(process_id),
                        &process.process_name,
                        ActionLogResult::Restored,
                        restored_message,
                    );
                }
            }
            self.tracked.remove(key.as_ref());
            self.set_temporary_thaw(
                process_id,
                process.process_name.clone(),
                PathBuf::from(&process.executable_path),
                thaw_until,
                reason,
            );
        }
        failed
    }

    fn set_temporary_thaw(
        &mut self,
        process_id: u32,
        process_name: String,
        executable_path: PathBuf,
        thaw_until: Instant,
        reason: TemporaryThawReason,
    ) {
        if let Some(existing) = self.temporary_thawed.get_mut(&process_id) {
            if same_executable_path(&existing.executable_path, &executable_path) {
                existing.process_name = process_name;
                existing.executable_path = executable_path;
                if existing.thaw_until < thaw_until {
                    existing.thaw_until = thaw_until;
                    existing.reason = reason;
                }
                return;
            }
        }
        self.temporary_thawed.insert(
            process_id,
            TemporaryThaw {
                process_name,
                executable_path,
                thaw_until,
                reason,
            },
        );
    }

    fn extend_network_wake_windows(
        &mut self,
        settings: &AppSuspensionSettings,
        network_process_names: &BTreeSet<String>,
        now: Instant,
    ) {
        let Some(duration) = network_wake_duration(settings) else {
            return;
        };

        for process_name in network_process_names {
            let wake_until = now + duration;
            let max_until = now + duration.saturating_mul(2);
            let suppress_until = now + duration.saturating_mul(3);
            self.network_wake_windows
                .entry(process_name.clone())
                .and_modify(|window| {
                    if now < window.max_until {
                        window.wake_until = window.wake_until.max(wake_until.min(window.max_until));
                    }
                })
                .or_insert(NetworkWakeWindow {
                    wake_until,
                    max_until,
                    suppress_until,
                });
        }
    }

    fn prune_network_wake_windows(&mut self, is_target: impl Fn(&str) -> bool, now: Instant) {
        self.network_wake_windows
            .retain(|path, window| is_target(path) && now < window.suppress_until);
    }

    fn extend_audio_wake_windows(
        &mut self,
        settings: &AppSuspensionSettings,
        audio_process_names: &BTreeSet<String>,
        now: Instant,
    ) {
        let Some(duration) = audio_wake_duration(settings) else {
            return;
        };

        for process_name in audio_process_names {
            self.audio_wake_windows.insert(
                process_name.clone(),
                AudioWakeWindow {
                    wake_until: now + duration,
                },
            );
        }
    }

    fn prune_audio_wake_windows(&mut self, target_process_names: &BTreeSet<String>, now: Instant) {
        self.audio_wake_windows.retain(|process_name, window| {
            target_process_names.contains(process_name) && now < window.wake_until
        });
    }

    fn activity_wake_until(
        &self,
        activity: WakeActivity,
        key: &str,
        now: Instant,
    ) -> Option<Instant> {
        let wake_until = match activity {
            WakeActivity::Network => self.network_wake_windows.get(key)?.wake_until,
            WakeActivity::Audio => self.audio_wake_windows.get(key)?.wake_until,
        };
        (now < wake_until).then_some(wake_until)
    }

    fn temporary_thaw_state(
        &mut self,
        controller: &mut SuspensionController,
        process_id: u32,
        process_name: &str,
        executable_path: &str,
        now: Instant,
    ) -> TemporaryThawState {
        if self.temporary_thawed.contains_key(&process_id)
            && !self.managed_process_matches_target(
                controller,
                process_id,
                Path::new(executable_path),
            )
        {
            self.temporary_thawed.remove(&process_id);
            return TemporaryThawState::None;
        }
        let Some(thaw) = self.temporary_thawed.get_mut(&process_id) else {
            return TemporaryThawState::None;
        };

        thaw.process_name = process_name.to_owned();
        thaw.executable_path = executable_path.into();
        if now < thaw.thaw_until {
            TemporaryThawState::Active
        } else {
            TemporaryThawState::Expired
        }
    }

    fn record_manual_freeze_result(&mut self, executable_path: &str, result: Result<(), String>) {
        let outcome = self
            .manual_freeze_outcomes
            .entry(executable_path.to_owned())
            .or_default();
        outcome.attempts += 1;
        if let Err(error) = result {
            outcome.failures += 1;
            outcome.first_error.get_or_insert(error);
        }
    }

    fn suspension_lifecycle_state(
        &mut self,
        controller: &mut SuspensionController,
        process_id: u32,
        process: &TargetProcess,
        now: Instant,
        delay: Duration,
        manual_freeze: bool,
    ) -> SuspensionLifecycleState {
        let process_name = process.process_name.as_str();
        let executable_path = process.executable_path.as_str();
        let app_key = process.key();
        if manual_freeze {
            self.temporary_thawed.remove(&process_id);
            self.tracked.remove(&app_key);
            return SuspensionLifecycleState::ManualFreeze;
        }

        match self.temporary_thaw_state(controller, process_id, process_name, executable_path, now)
        {
            TemporaryThawState::Active => SuspensionLifecycleState::IntentActive,
            TemporaryThawState::Expired => {
                self.tracked.insert(
                    app_key,
                    TrackedApp {
                        background_since: now.checked_sub(delay).unwrap_or(now),
                    },
                );
                SuspensionLifecycleState::ReadyToSuspend
            }
            TemporaryThawState::None => {
                let tracked = self.tracked.entry(app_key).or_insert_with(|| TrackedApp {
                    background_since: now,
                });
                if now.duration_since(tracked.background_since) < delay {
                    SuspensionLifecycleState::BackgroundGrace
                } else {
                    SuspensionLifecycleState::ReadyToSuspend
                }
            }
        }
    }

    fn suspend_process(
        &mut self,
        controller: &mut SuspensionController,
        target: &SuspensionTarget,
        process: SuspendedProcess,
        allow_cross_session_process_control: bool,
    ) -> Result<(), SuspensionError> {
        let process_id = target.process.id;
        let result = controller.freeze(target, allow_cross_session_process_control);
        if result.is_ok() || controller.is_frozen_process(process_id) {
            self.suspended.insert(process_id, process);
            self.temporary_thawed.remove(&process_id);
        }
        result.map(|_outcome: SuspensionFreezeOutcome| ())
    }

    fn record_freeze_failure(
        &mut self,
        process_id: u32,
        process: TargetProcess,
        error: SuspensionError,
        action_log: &mut ActionLog,
    ) -> String {
        if !matches!(
            error,
            SuspensionError::Recovery(_) | SuspensionError::IdentityUnavailable(_)
        ) {
            self.failure_suppression
                .record_process_failure(&process.key());
        }
        let message = error.to_string();
        action_log.record(
            ActionLogFeature::AppSuspension,
            Some(process_id),
            process.process_name,
            ActionLogResult::Failed,
            message.clone(),
        );
        message
    }

    fn snapshot(
        &self,
        enabled: bool,
        unsupported: bool,
        skipped_processes: usize,
        failed_actions: usize,
        status: AppSuspensionStatus,
        last_error: Option<String>,
    ) -> AppSuspensionSnapshot {
        AppSuspensionSnapshot {
            enabled,
            unsupported,
            grace_apps: self.tracked.len(),
            suspended_processes: self.suspended.len(),
            suspended_process_instances: self
                .suspended
                .iter()
                .map(|(&id, process)| (id, process.creation_time))
                .collect(),
            temporary_thawed_processes: self.temporary_thawed.len(),
            background_grace_apps: self.tracked.keys().cloned().collect(),
            suspended_apps: self
                .suspended
                .values()
                .filter_map(|process| process.executable_path.to_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            temporary_thawed_apps: self
                .temporary_thawed
                .values()
                .filter_map(|process| process.executable_path.to_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            network_wake_apps: self
                .temporary_thawed
                .values()
                .filter(|process| process.reason == TemporaryThawReason::NetworkWake)
                .filter_map(|process| process.executable_path.to_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            audio_wake_apps: self
                .temporary_thawed
                .values()
                .filter(|process| process.reason == TemporaryThawReason::AudioWake)
                .filter_map(|process| process.executable_path.to_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            wake_detection_unavailable_apps: Vec::new(),
            running_apps: self.running_apps.iter().cloned().collect(),
            observed_rule_paths: self.observed_rule_paths.clone(),
            status_unknown: false,
            skipped_processes,
            failed_actions,
            auto_excluded_processes: Vec::new(),
            status,
            last_error,
        }
    }

    fn is_process_suppressed(
        &mut self,
        process_id: u32,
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

        if suppression.newly_suppressed {
            auto_excluded_processes.insert(executable_path.to_owned());
            action_log.record(
                ActionLogFeature::AppSuspension,
                Some(process_id),
                process_name.to_owned(),
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying App Suspension after {} failed attempts.",
                    execution_failure_suppression_threshold(),
                ),
            );
        }

        true
    }

    fn is_action_suppressed(
        &mut self,
        key: &str,
        action_label: &str,
        action_log: &mut ActionLog,
    ) -> bool {
        let suppression = self.action_failure_suppression.key_suppression(key);
        if !suppression.suppressed {
            return false;
        }

        if suppression.newly_suppressed {
            action_log.record(
                ActionLogFeature::AppSuspension,
                None,
                "",
                ActionLogResult::Skipped,
                format!(
                    "Stopped retrying App Suspension {action_label} after {} failed attempts.",
                    execution_failure_suppression_threshold(),
                ),
            );
        }

        true
    }
}

fn scheduled_thaw(settings: &AppSuspensionSettings) -> Option<(Duration, Duration)> {
    (settings.temporary_thaw_enabled
        && settings.temporary_thaw_interval_seconds > 0
        && settings.temporary_thaw_duration_seconds > 0)
        .then(|| {
            (
                Duration::from_secs(settings.temporary_thaw_interval_seconds),
                bounded_suspension_duration(settings.temporary_thaw_duration_seconds),
            )
        })
}

#[cfg(test)]
pub fn process_is_suspendable(target: &ProcessActionTarget) -> bool {
    suspension_control::process_is_suspendable(target)
}

pub fn contains_process(list: &[String], executable_path: &str) -> bool {
    matching_process_path(list, executable_path).is_some()
}

fn matching_process_path<'a>(list: &'a [String], executable_path: &str) -> Option<&'a str> {
    list.iter()
        .map(String::as_str)
        .find(|path| same_executable_path(Path::new(path), Path::new(executable_path)))
}

#[cfg(test)]
mod tests;
